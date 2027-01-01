use super::{
    AgentPidState, AppState, AppliedCommands, AttachmentMetadata, DEFUNCT_ORPHAN_GRACE_MS,
    EventFileCursor, GIT_DIFF_CACHE_TTL, GIT_READ_CACHE_TTL, GLOBAL_FANOUT_CAPACITY, GitReadCache,
    MAX_IMAGE_ATTACHMENT_BYTES, MachineInfo, ReapReason, RemoteFanout, RequestAck, SafeSendRequest,
    SessionFanout, TermInputRequest, TermState, TungMessage, WsEvent, accepted_peer_shares,
    attachment_type_from_id, auth_middleware, authenticate_paired_machine_headers,
    daemon_reap_reason, deregister_peer_connection, detect_image_attachment_type,
    enforce_origin_policy, federation_writer_loop, handle_fed_client_frame,
    is_finish_backstop_candidate, is_remote_session, load_retained_peer_shares,
    merge_projected_machines, mirror_remote_session, peer_connection_is_current,
    register_peer_connection, remote_session_id_available_for_peer, safe_attachment_id, safe_send,
    save_retained_peer_shares, store_attachment, term_input_client, token_from_sync_subprotocol,
};
use crate::delivery::SendPriority;
use crate::federation::FedServerMsg;
use crate::harness::Harness;
use crate::session::{PendingQuestion, SessionKind, SessionRecord};
use crate::share::{ShareItem, ShareKind};
use crate::state::State;
use crate::turns::TimelineKind;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{RwLock, broadcast};

fn test_actor() -> crate::authorization::Actor {
    let now_ms = crate::session::now_ms();
    crate::authorization::Actor {
        reply_source_session: None,
        claim_version: crate::authorization::ACTOR_CLAIM_VERSION,
        permission_profile: None,
        large_model: false,
        kind: crate::authorization::ActorKind::Service,
        id: "serve-test".to_string(),
        grants: crate::authorization::Action::ALL
            .into_iter()
            .map(|action| crate::authorization::ActorGrant {
                action: action.as_str().to_string(),
                scope: crate::config_engine::PermissionScope::Relationship(
                    crate::config_engine::RelationshipScope::Network,
                ),
            })
            .collect(),
        issued_at_ms: now_ms,
        expires_at_ms: now_ms + 5 * 60 * 1_000,
        machine_id: Some("machine-a".to_string()),
        project_id: None,
        parent_id: None,
        team_run_id: None,
    }
}

#[tokio::test(flavor = "current_thread")]
async fn task_list_cli_contract_preserves_lanes_filters_bodies_and_partial() {
    let (_env, home) = crate::test_env::EnvGuard::isolated_home();
    let repo = home.path().join("list-repo");
    std::fs::create_dir_all(&repo).unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success()
    );
    let mut engine = crate::config_engine::EngineFile::default();
    engine.projects.roots.push(repo.clone());
    let engine_path = crate::paths::config_file("engine.yaml").unwrap();
    std::fs::create_dir_all(engine_path.parent().unwrap()).unwrap();
    std::fs::write(engine_path, serde_yaml::to_string(&engine).unwrap()).unwrap();
    crate::config_engine::forget_runtime_global_snapshot_for_test().unwrap();
    let dir = crate::tasks::project_dir_for_write(&repo).unwrap();
    let project = crate::tasks::create(
        &dir,
        None,
        crate::tasks::TaskPatch {
            title: Some("project task".into()),
            body: Some("project body".into()),
            add_labels: vec!["first".into(), "second".into()],
            add_assignees: vec!["alice".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let global_dir = crate::tasks::global_tasks_dir().unwrap();
    let global = crate::tasks::create(
        &global_dir,
        None,
        crate::tasks::TaskPatch {
            title: Some("global task".into()),
            status: Some(crate::tasks::TaskStatus::Done),
            body: Some("global body".into()),
            parent_id: Some(project.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let state = test_app_state(
        Arc::new(crate::machine::Machine::load_or_init().unwrap()),
        false,
    );
    let request = |value| axum::extract::Query(serde_json::from_value(value).unwrap());
    let axum::Json(response) = super::tasks_list_handler(
            axum::extract::State(state.clone()), axum::Extension(test_actor()),
            request(json!({"cwd": repo, "assignee": "alice", "labels": "[\"first\",\"second\"]", "bodies": true})),
        ).await.unwrap();
    assert_eq!(response["partial"], false);
    assert_eq!(response["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(response["tasks"][0]["id"], project.id);
    assert_eq!(response["tasks"][0]["body"], "project body");

    let axum::Json(response) = super::tasks_list_handler(
        axum::extract::State(state.clone()),
        axum::Extension(test_actor()),
        request(json!({"cwd": repo, "global": true, "status": "done", "parent_id": project.id})),
    )
    .await
    .unwrap();
    assert_eq!(response["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(response["tasks"][0]["id"], global.id);
    assert!(response["tasks"][0].get("body").is_none());

    let axum::Json(response) = super::tasks_list_handler(
        axum::extract::State(state.clone()),
        axum::Extension(test_actor()),
        request(json!({"cwd": repo, "global": true, "all": true, "parent_id": "t-missing"})),
    )
    .await
    .unwrap();
    assert!(response["tasks"].as_array().unwrap().is_empty());

    let axum::Json(response) = super::tasks_list_handler(
        axum::extract::State(state.clone()),
        axum::Extension(test_actor()),
        request(
            json!({"cwd": repo, "global": true, "assignee": "alice", "other_project_count": true}),
        ),
    )
    .await
    .unwrap();
    assert_eq!(response["tasks"].as_array().unwrap().len(), 0);
    assert_eq!(response["other_project_count"], 1);

    #[cfg(unix)]
    {
        use base64::Engine as _;
        use std::os::unix::ffi::OsStrExt;
        let encoded =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(repo.as_os_str().as_bytes());
        let axum::Json(response) = super::tasks_list_handler(
            axum::extract::State(state.clone()),
            axum::Extension(test_actor()),
            request(json!({"cwd_bytes": encoded, "assignee": "alice"})),
        )
        .await
        .unwrap();
        assert_eq!(response["tasks"][0]["id"], project.id);
    }

    crate::tasks::write_record(&global_dir, &project).unwrap();
    let axum::Json(response) = super::tasks_list_handler(
        axum::extract::State(state.clone()),
        axum::Extension(test_actor()),
        request(json!({"cwd": repo, "all_projects": true, "all": true})),
    )
    .await
    .unwrap();
    let ids: std::collections::BTreeSet<_> = response["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| task["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [project.id.as_str(), global.id.as_str()].into());
    assert_eq!(response["tasks"].as_array().unwrap().len(), ids.len());
    std::fs::remove_file(global_dir.join(format!("{}.md", project.id))).unwrap();

    std::fs::write(global_dir.join("unreadable.md"), "invalid task").unwrap();
    let axum::Json(response) = super::tasks_list_handler(
        axum::extract::State(state),
        axum::Extension(test_actor()),
        request(json!({"cwd": repo, "bodies": true})),
    )
    .await
    .unwrap();
    assert_eq!(response["partial"], true);
    assert_eq!(response["errors"].as_array().unwrap().len(), 1);
    assert_eq!(response["tasks"][0]["id"], project.id);
}

#[tokio::test(flavor = "current_thread")]
async fn task_cli_update_keeps_claim_and_patch_atomic() {
    let (_env, home) = crate::test_env::EnvGuard::temp_state_home();
    let repo = home.path().join("task-update-repo");
    std::fs::create_dir_all(&repo).unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success()
    );
    let dir = crate::tasks::project_dir_for_write(&repo).unwrap();
    let task = crate::tasks::create(
        &dir,
        None,
        crate::tasks::TaskPatch {
            title: Some("original".into()),
            body: Some("first".into()),
            add_labels: vec!["old".into()],
            add_assignees: vec!["alice".into()],
            ..Default::default()
        },
    )
    .unwrap();
    crate::tasks::claim_unheld(&dir, &task.id, "holder", None).unwrap();
    let machine = Arc::new(crate::machine::Machine::load_or_init().unwrap());
    let state = test_app_state(machine, false);
    let request = serde_json::from_value(json!({
        "cwd": repo,
        "title": "must not persist",
        "claim": "other"
    }))
    .unwrap();
    assert!(
        super::task_update_handler(
            axum::extract::State(state.clone()),
            axum::Extension(test_actor()),
            axum::extract::Path(task.id.clone()),
            axum::Json(request),
        )
        .await
        .is_err()
    );
    let unchanged = crate::tasks::load_record_for_read(&dir, &task.id).unwrap();
    assert_eq!(unchanged.title, "original");
    assert_eq!(unchanged.claimed_by.as_deref(), Some("holder"));

    let request = serde_json::from_value(json!({
        "cwd": repo,
        "append": "second",
        "unassign": ["alice"],
        "remove_labels": ["old"],
        "release": true
    }))
    .unwrap();
    let axum::Json(updated) = super::task_update_handler(
        axum::extract::State(state),
        axum::Extension(test_actor()),
        axum::extract::Path(task.id.clone()),
        axum::Json(request),
    )
    .await
    .unwrap();
    assert_eq!(updated["id"], task.id);
    assert_eq!(updated["body"], "first\n\nsecond");
    assert!(updated["claimed_by"].is_null());
    let saved = crate::tasks::load_record_for_read(&dir, &task.id).unwrap();
    assert!(saved.assignees.is_empty());
    assert!(saved.labels.is_empty());
}

/// a multi-id update against a real bare origin: every id is authorized before any write, records return in request order, and the publisher pushes the batch once (the origin's pre-receive hook counts pushes).
#[tokio::test(flavor = "current_thread")]
async fn task_batch_update_publishes_each_lane_once() {
    if crate::test_env::run_in_isolated_process() {
        return;
    }
    let (mut env, home) = crate::test_env::EnvGuard::isolated_home();
    std::fs::write(
        home.join("config/engine.yaml"),
        "schema: 1\ntasks: {store: git}\n",
    )
    .unwrap();
    let spawn_log = home.path().join("sync-spawns.log");
    env.set_var("TM_TEST_SYNC_SPAWN_LOG", &spawn_log);
    let repo = home.path().join("batch-repo");
    let remote = home.path().join("batch-remote.git");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |cwd: &std::path::Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args([
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    git(&repo, &["init", "-q"]);
    git(&repo, &["commit", "--allow-empty", "-qm", "fixture"]);
    git(
        home.path(),
        &["init", "-q", "--bare", remote.to_str().unwrap()],
    );
    git(
        &repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(
        &remote,
        &[
            "config",
            "core.hooksPath",
            remote.join("hooks").to_str().unwrap(),
        ],
    );
    let dir = crate::tasks::project_dir_for_write(&repo).unwrap();
    let ids: Vec<String> = (0..3)
        .map(|n| {
            crate::tasks::create(
                &dir,
                None,
                crate::tasks::TaskPatch {
                    title: Some(format!("batch {n}")),
                    add_assignees: vec!["p9old".into()],
                    ..Default::default()
                },
            )
            .unwrap()
            .id
        })
        .collect();
    crate::tasks::publish_acked(&dir, &ids).unwrap();
    let counter = home.path().join("pushes");
    std::fs::write(&counter, "").unwrap();
    let hook = remote.join("hooks/pre-receive");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\ncat >/dev/null\necho x >> '{}'\n",
            counter.display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    crate::tasks::publish_in_process();
    let machine = Arc::new(crate::machine::Machine::load_or_init().unwrap());
    let state = test_app_state(machine, false);
    let send = |actor: crate::authorization::Actor, body: serde_json::Value| {
        let state = state.clone();
        async move {
            super::task_batch_update_handler(
                axum::extract::State(state),
                axum::Extension(actor),
                axum::Json(serde_json::from_value(body).unwrap()),
            )
            .await
        }
    };
    let transfer = |ids: &[String]| json!({"cwd": repo, "ids": ids, "assignees": ["p9new"], "unassign": ["p9old"]});
    let mut unauthorized = test_actor();
    unauthorized.grants.clear();
    assert!(send(unauthorized, transfer(&ids)).await.is_err());
    let mut missing = ids.clone();
    missing.push("t-missing-0000".into());
    assert!(send(test_actor(), transfer(&missing)).await.is_err());
    let doubled = vec![ids[0].clone(), ids[0].clone()];
    assert!(send(test_actor(), transfer(&doubled)).await.is_err());
    let mut claim = transfer(&ids);
    claim["claim"] = json!("p9new");
    assert!(send(test_actor(), claim).await.is_err());
    let mut retry = transfer(&ids);
    retry["request_id"] = json!("t-batch-1");
    assert!(send(test_actor(), retry).await.is_err());
    for id in &ids {
        assert_eq!(
            crate::tasks::load_record(&dir, id).unwrap().assignees,
            ["p9old"]
        );
    }
    assert_eq!(std::fs::read_to_string(&counter).unwrap(), "");

    let reversed: Vec<String> = ids.iter().rev().cloned().collect();
    let axum::Json(updated) = send(test_actor(), transfer(&reversed)).await.unwrap();
    let updated = updated.as_array().unwrap();
    assert_eq!(
        updated
            .iter()
            .map(|task| task["id"].clone())
            .collect::<Vec<_>>(),
        reversed.iter().map(|id| json!(id)).collect::<Vec<_>>()
    );
    assert!(
        updated
            .iter()
            .all(|task| task["assignees"] == json!(["p9new"]))
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while ids
        .iter()
        .any(|id| crate::tasks::task_publication_pending(&dir, id))
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        ids.iter()
            .all(|id| !crate::tasks::task_publication_pending(&dir, id)),
        "the batch never reached the origin"
    );
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().lines().count(),
        1,
        "three tasks in one lane share one push"
    );
    for id in &ids {
        let shown = git(&remote, &["show", &format!("refs/team-machine/tasks/{id}")]);
        let published = crate::tasks::parse(&shown).unwrap();
        assert_eq!(published.assignees, ["p9new"]);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn task_cli_create_uses_caller_lane_and_returns_body() {
    let (_env, home) = crate::test_env::EnvGuard::isolated_home();
    std::fs::write(
        home.join("config/engine.yaml"),
        "schema: 1\ntasks: {store: git}\n",
    )
    .unwrap();
    let repo = home.path().join("task-create-repo");
    std::fs::create_dir_all(&repo).unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success()
    );
    let machine = Arc::new(crate::machine::Machine::load_or_init().unwrap());
    let state = test_app_state(machine, false);
    let body = json!({
        "request_id": "t-create-retry-1",
        "title": "caller lane task",
        "body": "acceptance body",
        "labels": ["scope"],
        "cwd": repo.display().to_string(),
    });
    let request = serde_json::from_value(body.clone()).unwrap();
    let mut actor = test_actor();
    actor.kind = crate::authorization::ActorKind::AgentSession;
    actor.id = "s-test-creator".into();
    let mut creator = session_record();
    creator.id = actor.id.clone();
    creator.cwd = repo.display().to_string();
    crate::session::write_record(&creator).unwrap();
    let global = json!({
        "request_id": "t-global-retry-1",
        "global": true,
        "title": "global task",
        "body": "global body",
    });
    let axum::Json(global_created) = super::task_create_handler(
        axum::extract::State(state.clone()),
        axum::Extension(actor.clone()),
        axum::Json(serde_json::from_value(global.clone()).unwrap()),
    )
    .await
    .unwrap();
    let global_dir = crate::tasks::global_tasks_dir().unwrap();
    let global_saved = crate::tasks::load_record_for_read(&global_dir, "t-global-retry-1").unwrap();
    assert_eq!(global_saved.body, "global body");
    let axum::Json(global_retry) = super::task_create_handler(
        axum::extract::State(state.clone()),
        axum::Extension(actor.clone()),
        axum::Json(serde_json::from_value(global).unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(global_created["id"], global_retry["id"]);
    let axum::Json(created) = super::task_create_handler(
        axum::extract::State(state.clone()),
        axum::Extension(actor.clone()),
        axum::Json(request),
    )
    .await
    .unwrap();
    let id = created["id"].as_str().expect("created id").to_string();
    assert_eq!(created["title"], "caller lane task");
    assert_eq!(created["body"], "acceptance body");
    let dir = crate::tasks::project_dir_for_write(&repo).unwrap();
    let saved = crate::tasks::load_record_for_read(&dir, &id).unwrap();
    assert_eq!(saved.title, "caller lane task");
    assert_eq!(saved.body, "acceptance body");
    assert_eq!(
        saved.extra.get("created_by"),
        Some(&json!("s-test-creator"))
    );
    assert_eq!(saved.labels, vec!["scope".to_string()]);

    crate::tasks::apply_patch(
        &dir,
        &id,
        crate::tasks::TaskPatch {
            body: Some("later edit".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let axum::Json(retried) = super::task_create_handler(
        axum::extract::State(state.clone()),
        axum::Extension(actor.clone()),
        axum::Json(serde_json::from_value(body.clone()).unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(retried["id"], id);
    assert_eq!(retried["body"], "later edit");
    let mut conflict = body;
    conflict["title"] = json!("different request");
    assert!(
        super::task_create_handler(
            axum::extract::State(state.clone()),
            axum::Extension(actor),
            axum::Json(serde_json::from_value(conflict).unwrap()),
        )
        .await
        .is_err()
    );

    #[cfg(unix)]
    {
        use base64::Engine as _;
        use std::os::unix::ffi::OsStrExt;

        #[cfg(target_os = "linux")]
        let cwd = {
            use std::os::unix::ffi::OsStringExt;
            let cwd = repo.join(std::ffi::OsString::from_vec(b"nested-\xff".to_vec()));
            std::fs::create_dir_all(&cwd).unwrap();
            cwd
        };
        // macOS filesystems reject non-UTF-8 names, so use a real byte path only on Linux.
        #[cfg(not(target_os = "linux"))]
        let cwd = repo.clone();
        let encoded =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(cwd.as_os_str().as_bytes());
        let bytes_body = json!({
            "request_id": "t-create-bytes-1",
            "title": "byte path task",
            "body": "byte path body",
            "cwd": home.path().join("wrong-lane"),
            "cwd_bytes": encoded,
        });
        let mut denied = test_actor();
        denied.grants.clear();
        let error = super::task_create_handler(
            axum::extract::State(state.clone()),
            axum::Extension(denied),
            axum::Json(serde_json::from_value(bytes_body.clone()).unwrap()),
        )
        .await
        .expect_err("byte paths must not bypass task authorization");
        assert_eq!(error.status, StatusCode::FORBIDDEN);
        let request = || axum::Json(serde_json::from_value(bytes_body.clone()).unwrap());
        let axum::Json(first) = super::task_create_handler(
            axum::extract::State(state.clone()),
            axum::Extension(test_actor()),
            request(),
        )
        .await
        .unwrap();
        let axum::Json(retry) = super::task_create_handler(
            axum::extract::State(state.clone()),
            axum::Extension(test_actor()),
            request(),
        )
        .await
        .unwrap();
        assert_eq!(first["id"], "t-create-bytes-1");
        assert_eq!(retry["id"], first["id"]);
        assert_eq!(first["body"], "byte path body");
        let saved = crate::tasks::load_record_for_read(&dir, "t-create-bytes-1").unwrap();
        assert_eq!(saved.title, "byte path task");
        let error = super::task_create_handler(
            axum::extract::State(state.clone()),
            axum::Extension(test_actor()),
            axum::Json(
                serde_json::from_value(json!({
                    "title": "invalid bytes",
                    "cwd_bytes": "!",
                }))
                .unwrap(),
            ),
        )
        .await
        .expect_err("invalid cwd bytes must be refused");
        assert_eq!(error.status, StatusCode::BAD_REQUEST);
    }

    std::fs::create_dir_all(home.join("config/hooks.d")).unwrap();
    std::fs::write(
            home.join("config/hooks.d/10-global-guard.yaml"),
            concat!(
                "hooks:\n",
                "  - id: global-create-guard\n",
                "    \"on\": task.create.before\n",
                "    run: [\"printf\", '{\"decision\":\"block\",\"say\":\"global create hook ran\"}']\n",
                "  - id: global-update-guard\n",
                "    \"on\": task.update.before\n",
                "    run: [\"printf\", '{\"decision\":\"block\",\"say\":\"global update hook ran\"}']\n",
            ),
        )
        .unwrap();
    crate::config_engine::current_runtime_global_snapshot().unwrap();
    let blocked_create = super::task_create_handler(
        axum::extract::State(state.clone()),
        axum::Extension(test_actor()),
        axum::Json(
            serde_json::from_value(json!({
                "request_id": "t-global-hook-1",
                "global": true,
                "title": "blocked global task",
            }))
            .unwrap(),
        ),
    )
    .await
    .expect_err("global create must still run global task.create.before hooks");
    assert_eq!(blocked_create.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        blocked_create.message.contains("global create hook ran"),
        "unexpected error: {}",
        blocked_create.message
    );
    let blocked_update = super::task_update_handler(
        axum::extract::State(state),
        axum::Extension(test_actor()),
        axum::extract::Path("t-global-retry-1".into()),
        axum::Json(serde_json::from_value(json!({ "title": "updated global" })).unwrap()),
    )
    .await
    .expect_err("legacy global update must still run global task.update.before hooks");
    assert_eq!(blocked_update.status, StatusCode::BAD_REQUEST);
    assert!(
        blocked_update.message.contains("global update hook ran"),
        "unexpected error: {}",
        blocked_update.message
    );
}

fn worker_actor(now_ms: u64) -> crate::authorization::Actor {
    use crate::authorization::{Action, ActorGrant, ActorKind};
    use crate::config_engine::{PermissionScope, RelationshipScope};
    crate::authorization::Actor {
        reply_source_session: None,
        claim_version: crate::authorization::ACTOR_CLAIM_VERSION,
        permission_profile: None,
        large_model: false,
        kind: ActorKind::AgentSession,
        id: "worker-self".to_string(),
        grants: vec![
            ActorGrant {
                action: Action::SessionContentRead.as_str().to_string(),
                scope: PermissionScope::Relationship(RelationshipScope::Self_),
            },
            ActorGrant {
                action: Action::SessionSend.as_str().to_string(),
                scope: PermissionScope::Relationship(RelationshipScope::Network),
            },
            ActorGrant {
                action: Action::SessionControl.as_str().to_string(),
                scope: PermissionScope::Relationship(RelationshipScope::Self_),
            },
        ],
        issued_at_ms: now_ms,
        expires_at_ms: now_ms + 5 * 60 * 1_000,
        machine_id: crate::machine::this_machine_id(),
        project_id: None,
        parent_id: Some("worker-parent".to_string()),
        team_run_id: None,
    }
}

struct ReapConfig {
    _env: crate::test_env::EnvGuard,
    home: tempfile::TempDir,
}

impl ReapConfig {
    fn new() -> Self {
        let home = tempfile::tempdir().expect("reaper config home");
        let mut env = crate::test_env::EnvGuard::new();
        env.set_var("TM_HOME", home.path());
        let write = |relative: &str, body: &str| {
            let path = home.path().join("config").join(relative);
            std::fs::create_dir_all(path.parent().expect("config parent"))
                .expect("create config parent");
            std::fs::write(path, body).expect("write config fixture");
        };
        write(
            "runners/shell.yaml",
            "schema: 1\nadapter: shell\ncommand: [sh]\nmode: terminal\ncapture_provider_raw: false\npresentation:\n  label: Shell\n",
        );
        write(
            "permissions/test.yaml",
            "schema: 1\ngrants:\n  - action: session.send\n    scope: network\n",
        );
        for (id, auto_reap) in [("reap", true), ("persistent", false)] {
            write(
                &format!("profiles/{id}/profile.md"),
                &format!(
                    "---\nschema: 1\npermissions: global:test\nrunner: shell\nspawn_parenting: owned\nlifecycle:\n  activation: manual\n  placement: machine\n  restart: never\n  auto_reap: {auto_reap}\n  project_activity: false\nworkspace:\n  kind: state\npresentation:\n  label: {id}\n---\n{id}\n"
                ),
            );
        }
        Self { _env: env, home }
    }

    fn bind(&self, record: &mut SessionRecord, agent: &str) {
        record.agent = Some(format!("global:{agent}"));
        record.permissions = None;
        record.config_context = Some(self.home.path().to_string_lossy().into_owned());
    }
}

#[test]
fn durable_federation_delivers_only_verified_and_current_peer_messages() {
    {
        let item = |id: &str, session_id: Option<&str>, kind| ShareItem {
            share_id: id.into(),
            kind,
            title: id.into(),
            subtitle: None,
            path: Some("proof.md".into()),
            url: None,
            mime_type: Some("text/markdown".into()),
            image_dimensions: None,
            project_id: Some("proj-peer".into()),
            session_id: session_id.map(str::to_string),
            machine_id: None,
            created_at_ms: 1,
            auto_open: true,
        };
        let accepted = accepted_peer_shares(vec![
            item("live-owner", Some("ab-peer-live"), ShareKind::File),
            item("exited-owner", Some("ab-peer-gone"), ShareKind::File),
            item("folder", Some("ab-peer-gone"), ShareKind::Folder),
            item("unowned", None, ShareKind::File),
            item("derived", Some("ab-peer-live"), ShareKind::Session),
        ]);

        // the owner decides when an artifact retires, so a share whose session exited is still servable. session-kind rows point at a live session and unowned rows have nothing to authorize against.
        assert_eq!(accepted.len(), 3);
        assert!(accepted.contains_key("live-owner"));
        assert!(accepted.contains_key("exited-owner"));
        assert!(accepted.contains_key("folder"));
        assert!(!accepted.contains_key("unowned"));
        assert!(!accepted.contains_key("derived"));
    }

    {
        let _home = IsolatedHome::new();

        let shares: HashMap<String, ShareItem> = ["share-a"]
            .into_iter()
            .map(|id| (id.to_string(), retained_test_item(id)))
            .collect();
        save_retained_peer_shares(
            crate::paths::peer_shares_path("mc-peer"),
            "mc-peer",
            &shares,
            1_000,
        );
        let corrupt = crate::paths::peer_shares_path("mc-broken").expect("shares path");
        std::fs::write(&corrupt, b"not json").expect("write corrupt snapshot");

        let loaded = load_retained_peer_shares(2_000);
        assert_eq!(loaded.len(), 1);
        let entry = loaded.get("mc-peer").expect("peer's snapshot loads");
        assert_eq!(entry.updated_at_ms, 1_000);
        assert!(entry.shares.contains_key("share-a"));
        assert_eq!(
            entry.disconnected_at_ms,
            Some(2_000),
            "boot starts every entry's grace from then; live peers clear it on connect"
        );
    }
}

fn retained_test_item(id: &str) -> ShareItem {
    ShareItem {
        share_id: id.into(),
        kind: ShareKind::File,
        title: id.into(),
        subtitle: None,
        path: Some("proof.md".into()),
        url: None,
        mime_type: Some("text/markdown".into()),
        image_dimensions: None,
        project_id: Some("proj-peer".into()),
        session_id: Some("ab-peer-live".into()),
        machine_id: None,
        created_at_ms: 1,
        auto_open: true,
    }
}

#[test]
fn persisted_streams_and_attachment_paths_are_safe() {
    {
        use base64::Engine as _;
        use std::io::Write;
        use std::os::fd::AsRawFd;
        use std::os::unix::net::UnixStream;

        let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
        let mut record = session_record();
        record.id = "ab-command-streams".into();
        record.pty_log_path = crate::paths::pty_log_path(&record.scope, &record.id).unwrap();
        record.command_streams = true;
        record.state = State::Exited;
        record.exit_code = Some(7);
        crate::session::write_record(&record).unwrap();
        let transcript =
            crate::transcript::Transcript::create(record.pty_log_path.clone()).unwrap();
        let logs = crate::transcript::create_command_streams(&record.pty_log_path).unwrap();
        let gate = crate::child_startup::ChildStartup::new().unwrap();
        let capture = gate.capture_output().unwrap();
        let (pty, child_pty) = UnixStream::pair().unwrap();
        let fd = pty.as_raw_fd();
        let mut reader = crate::child_startup::OutputReader::new(Box::new(pty), fd, Some(capture));
        let stdout = b"{\"ok\":true}\0\xff";
        let secret = "sk-1234567890abcdefghijklmnopqrstuvwxyz";
        let stderr = format!("ERR {secret}\n");
        for (name, bytes) in [
            ("stdout.sock", stdout.as_slice()),
            ("stderr.sock", stderr.as_bytes()),
        ] {
            let mut stream = UnixStream::connect(gate.output_directory().join(name)).unwrap();
            stream.write_all(bytes).unwrap();
        }
        drop(child_pty);
        let mut buffer = [0; 8192];
        loop {
            let (count, source) = reader.read(&mut buffer).unwrap();
            if count == 0 {
                break;
            }
            let bytes = &buffer[..count];
            logs[source.unwrap()].write(bytes).unwrap();
            transcript.write(bytes).unwrap();
        }
        drop(logs);
        drop(transcript);
        let first = crate::transcript::command_output_since(&record.id, 0, 0).unwrap();
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&first.bytes_b64)
                .unwrap(),
            stdout
        );
        let error = first.stderr.as_ref().unwrap();
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&error.bytes_b64)
                .unwrap(),
            stderr.as_bytes()
        );
        assert_eq!(first.exit_code, Some(7));
        let resumed = crate::transcript::command_output_since(&record.id, first.next, 4).unwrap();
        assert!(resumed.bytes_b64.is_empty());
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(resumed.stderr.unwrap().bytes_b64)
                .unwrap(),
            &stderr.as_bytes()[4..]
        );
        let mut rendered = serde_json::to_value(
            super::build_transcript_response(
                &record.id,
                serde_json::from_value(json!({})).unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
        crate::redaction::redact_json_value(&mut rendered);
        let text = rendered.to_string();
        assert!(text.contains("ERR "));
        assert!(text.contains("ok"));
        assert!(!text.contains(secret));
        let size = crate::transcript::storage_size(&record.pty_log_path);
        assert!(size >= 2 * (stdout.len() + stderr.len()) as u64);
        assert_eq!(
            crate::transcript::remove_storage(&record.pty_log_path).unwrap(),
            size
        );
        assert!(crate::transcript::command_output_since(&record.id, 0, 0).is_err());
    }

    {
        assert_eq!(super::sanitize_device_key(Some("ab12CD-_")), "ab12CD-_");
        assert_eq!(
            super::sanitize_device_key(Some("../../etc/passwd")),
            "etcpasswd"
        );
        assert_eq!(super::sanitize_device_key(Some("")), "unknown");
        assert_eq!(super::sanitize_device_key(None), "unknown");

        let (_env, home) = crate::test_env::EnvGuard::temp_state_home();

        let body = super::DeviceLogUpload {
            device: super::DeviceLogDevice {
                id: Some("dev01".into()),
                platform: Some("ios".into()),
                os_version: Some("18.0".into()),
                app_version: None,
                channel: None,
                update_id: None,
            },
            events: vec![
                serde_json::json!({ "seq": 1, "name": "overview.load.error" }),
                serde_json::json!({ "seq": 2, "name": "conn.reresolved" }),
            ],
        };
        super::write_device_log("dev01", &body).expect("write batch 1");
        super::write_device_log("dev01", &body).expect("write batch 2");

        let path = crate::paths::device_log_path("dev01").expect("device log path");
        let text = std::fs::read_to_string(&path).expect("read device log");

        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 6, "both batches appended");
        assert!(
            path.starts_with(home.join("logs/device-logs")),
            "log stays inside the device-logs dir"
        );

        let total_generations = super::DEVICE_LOG_MAX_BACKUPS + 2;
        for generation in 0..total_generations {
            let mut batch = body.clone();
            batch.device.id = Some("rot01".into());
            batch.events =
                vec![serde_json::json!({ "seq": generation, "name": format!("gen-{generation}") })];
            super::write_device_log_with_max_bytes("rot01", &batch, 1)
                .expect("write rotated batch");
        }
        let rot_path = crate::paths::device_log_path("rot01").expect("rot device log path");
        let latest_gen = total_generations - 1;
        let current = std::fs::read_to_string(&rot_path).expect("read current rotated log");
        assert!(
            current.contains(&format!("\"gen-{latest_gen}\"")),
            "active file holds latest generation"
        );
        for idx in 1..=super::DEVICE_LOG_MAX_BACKUPS {
            let backup = super::device_log_backup_path(&rot_path, idx);
            let content = std::fs::read_to_string(&backup)
                .unwrap_or_else(|e| panic!("read backup .{idx}: {e}"));
            let expected_gen = latest_gen - idx;
            assert!(
                content.contains(&format!("\"gen-{expected_gen}\"")),
                "backup .{idx} holds generation {expected_gen}, got: {content}"
            );
            assert!(
                !content.contains("\"gen-0\""),
                "dropped generation 0 must not remain in backup .{idx}"
            );
        }
        assert!(
            !super::device_log_backup_path(&rot_path, super::DEVICE_LOG_MAX_BACKUPS + 1).exists(),
            "no backup beyond .{}",
            super::DEVICE_LOG_MAX_BACKUPS
        );
    }

    {
        assert!(safe_attachment_id("att-abcdef0123.png"));
        assert!(attachment_type_from_id("att-abcdef0123.png").is_some());
        assert!(!safe_attachment_id("../att-abcdef0123.png"));
        assert!(!safe_attachment_id("att-../../secret.png"));
        assert_eq!(
            attachment_type_from_id("att-abcdef0123.txt").map(|kind| kind.mime),
            Some("text/plain")
        );
        assert_eq!(
            attachment_type_from_id("att-abcdef0123.pdf").map(|kind| kind.mime),
            Some(super::OPAQUE_ATTACHMENT_MIME)
        );
        assert!(attachment_type_from_id("att-abcdef0123.PDF").is_none());
    }

    {
        use std::fmt::Write as _;
        use std::os::unix::fs::MetadataExt;

        let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();

        let mut record = session_record();
        record.id = "ab-bounded-timeline".to_string();
        record.scope = "bounded-timeline".to_string();
        record.state = State::Exited;
        record.exited_at_ms = Some(1_000);
        record.events_path =
            crate::paths::events_path(&record.scope, &record.id).expect("events path");
        if let Some(parent) = record.events_path.parent() {
            std::fs::create_dir_all(parent).expect("create events parent");
        }
        let mut events = String::new();
        for seq in 1..=70 {
            writeln!(
                events,
                "{{\"kind\":\"activity\",\"ts_ms\":{seq},\"source\":\"test\",\"confidence\":\"exact\",\"type\":\"assistant_message\",\"text\":\"message {seq}\",\"model\":null}}"
            )
            .expect("format event");
        }
        let final_event = "{\"kind\":\"activity\",\"ts_ms\":71,\"source\":\"test\",\"confidence\":\"exact\",\"type\":\"assistant_message\",\"text\":\"message 71\",\"model\":null}";
        let partial_len = final_event.len() / 2;
        std::fs::write(
            &record.events_path,
            format!("{events}{}", &final_event[..partial_len]),
        )
        .expect("write events with partial append");
        crate::session::write_record(&record).expect("write record");

        let snapshot = super::build_timeline_response(&record.id, 0, Some(3), None, None)
            .expect("bounded timeline snapshot");
        assert_eq!(
            snapshot
                .entries
                .iter()
                .map(|entry| entry.seq)
                .collect::<Vec<_>>(),
            vec![69, 70, 70]
        );
        assert_eq!(snapshot.entries[2].kind, TimelineKind::Notice);
        assert_eq!(snapshot.next_seq, 70);
        let persisted = super::load_event_file_cursor(&record.events_path)
            .expect("load timeline cursor")
            .expect("timeline cursor");
        assert_eq!(persisted.offset, events.len() as u64);
        assert_eq!(persisted.line_seq, 70);

        let cursor_path = super::event_file_cursor_path(&record.events_path);
        let cursor_inode = std::fs::metadata(&cursor_path)
            .expect("cursor metadata")
            .ino();
        let unchanged = super::build_timeline_response(&record.id, 70, Some(3), None, None)
            .expect("timeline delta with partial append");
        assert_eq!(unchanged.entries.len(), 1);
        assert_eq!(unchanged.entries[0].kind, TimelineKind::Notice);
        assert_eq!(unchanged.next_seq, 70);
        let current = super::build_timeline_response(
            &record.id,
            70,
            Some(3),
            None,
            snapshot.aux_cursor.as_deref(),
        )
        .unwrap();
        assert!(current.entries.is_empty());
        assert_eq!(current.aux_cursor, snapshot.aux_cursor);
        assert_eq!(
            std::fs::metadata(&cursor_path)
                .expect("cursor metadata")
                .ino(),
            cursor_inode
        );

        let delta = super::build_timeline_response(
            &record.id,
            68,
            Some(3),
            Some(EventFileCursor {
                offset: events.len() as u64,
                line_seq: 70,
            }),
            None,
        )
        .expect("bounded timeline delta");
        assert_eq!(
            delta
                .entries
                .iter()
                .map(|entry| entry.seq)
                .collect::<Vec<_>>(),
            vec![69, 70, 70]
        );
        assert_eq!(delta.next_seq, 70);

        let appended = format!("{events}{final_event}\n");
        std::fs::write(&record.events_path, &appended).expect("append event");
        let refreshed = super::build_timeline_response(&record.id, 0, Some(2), None, None)
            .expect("timeline snapshot after append");
        assert_eq!(
            refreshed
                .entries
                .iter()
                .map(|entry| entry.seq)
                .collect::<Vec<_>>(),
            vec![71, 71]
        );
        assert_eq!(refreshed.next_seq, 71);
        let persisted = super::load_event_file_cursor(&record.events_path)
            .expect("reload timeline cursor")
            .expect("timeline cursor");
        assert_eq!(persisted.offset, appended.len() as u64);
        assert_eq!(persisted.line_seq, 71);
    }
}

fn session_record() -> SessionRecord {
    SessionRecord {
        execution_target: None,
        successor_id: None,
        successor_request_id: None,
        successor_committed_at_ms: None,
        provider_threads: Default::default(),
        tier_authority: None,
        compact_at_override: None,
        compact_at: None,
        finish_notice_muted: false,
        id: "ab-remote".into(),
        machine_id: Some("mc-peer".into()),
        project_id: None,
        worktree_id: None,
        wrapper_pid: None,
        pid: 42,
        command: vec!["codex".into()],
        cwd: "/tmp/project".into(),
        scope: "project".into(),
        harness: crate::harness::Harness::Codex,
        kind: SessionKind::Worker,
        headless: false,
        wrapper_protocol_version: Some(crate::session::WRAPPER_PROTOCOL_CURRENT),
        build_sha_short: Some("test-build".to_string()),
        build_dirty: false,
        agent: None,
        permissions: Some("global:test".to_string()),
        permission_override: None,
        authorization_token_hash: None,
        runner: None,
        runner_mode: Some(crate::config_engine::RunnerMode::Control),
        runner_options: std::collections::BTreeMap::new(),
        runner_schema: None,
        agent_commands: Vec::new(),
        config_revision: None,
        launch_receipt: None,
        config_context: None,
        lifecycle_managed: false,
        roster_hidden: Some(false),
        team_run_id: None,
        parent_id: None,
        spawner_id: None,
        has_launched_worker: false,
        workflow: None,
        sidecars_off: false,
        throttle_interval_ms: None,
        chat_controls: Default::default(),
        state: State::Running,
        input_ready_at_ms: None,
        awaiting_answer: false,
        pending_question: None,
        provider_limit_wedge: None,
        awaiting_since_ms: None,
        latest_summary: None,
        last_error: None,
        activity_status: None,
        last_action: None,
        last_action_ts_ms: None,
        last_agent_message_ts_ms: None,
        title: None,
        slug: None,
        slug_pinned: false,
        harness_session_id: None,
        claude_session_uuids: Vec::new(),
        model: None,
        effort: None,
        privilege_origin: None,
        launch_actor_kind: None,
        started_at_ms: 1,
        last_state_change_ms: 1,
        socket_path: PathBuf::from("ab-remote.sock"),
        pty_log_path: PathBuf::from("ab-remote.pty.log"),
        pty_attempt_start_offset: 0,
        pty_retained_start_offset: 0,
        pty_history_truncated: false,
        pty_history_reaped: None,
        pause: None,
        pty_raw_output: false,
        command_streams: false,
        command_exit_observed_at_ms: None,
        events_path: PathBuf::from("ab-remote.events.jsonl"),
        summary_path: PathBuf::from("ab-remote.md"),
        exited_at_ms: None,
        terminal_detached_at_ms: None,
        exit_code: None,
        exit_reason: None,
        startup_failed: false,
        claude_config_dir: None,
        provider_env: Default::default(),
        launch_account: None,
        finished_at_ms: None,
        finish_grace_ms: None,
        finish_backstop: false,
        finish_notified_at_ms: None,
        finish_result: None,
        finish_refusal: None,
        launch_token: None,
    }
}

#[test]
fn local_and_forwarded_actions_require_current_permissions() {
    {
        let now_ms = crate::session::now_ms();
        let machine_id = "machine-a";
        let denied = super::require_config_catalog_actor(&worker_actor(now_ms), machine_id)
            .expect_err("worker without fleet.observe must not read configuration catalogs");
        assert_eq!(denied.status, StatusCode::FORBIDDEN);

        super::require_config_catalog_actor(&test_actor(), machine_id)
            .expect("network fleet.observe grant reads configuration catalogs");

        let mut machine = worker_actor(now_ms);
        machine.machine_id = Some(machine_id.to_string());
        machine.grants.push(crate::authorization::ActorGrant {
            action: crate::authorization::Action::FleetObserve
                .as_str()
                .to_string(),
            scope: crate::config_engine::PermissionScope::Relationship(
                crate::config_engine::RelationshipScope::Machine,
            ),
        });
        super::require_config_catalog_actor(&machine, machine_id)
            .expect("machine fleet.observe grant reads its catalog");
        assert!(super::require_config_catalog_actor(&machine, "machine-b").is_err());

        let mut project = worker_actor(now_ms);
        project.project_id = Some("project-a".to_string());
        project.grants.push(crate::authorization::ActorGrant {
            action: crate::authorization::Action::FleetObserve
                .as_str()
                .to_string(),
            scope: crate::config_engine::PermissionScope::Relationship(
                crate::config_engine::RelationshipScope::Project,
            ),
        });
        assert!(super::require_config_catalog_actor(&project, machine_id).is_err());
    }

    {
        use crate::authorization::{Action, Resource};

        let denied = worker_actor(crate::session::now_ms());
        let machine = || Resource::machine("machine-a");
        let project = || Resource::project("project-a", Some("machine-a".to_string()));
        let task = || {
            Resource::task(
                "task-a",
                Some("project-a".to_string()),
                Some("machine-a".to_string()),
            )
        };
        for (action, resource) in [
            (Action::AccountRead, machine()),
            (Action::AccountWrite, machine()),
            (Action::CloudRead, machine()),
            (Action::CloudAdmin, machine()),
            (Action::InboxRead, machine()),
            (Action::InboxWrite, machine()),
            (Action::MachineAdmin, machine()),
            (Action::NetworkAdmin, Resource::Network),
            (Action::NotificationSend, Resource::session("session-a")),
            (Action::ServiceRegister, Resource::session("session-a")),
            (Action::SpeechTranscribe, machine()),
            (Action::TaskRead, machine()),
            (Action::TaskWrite, task()),
            (Action::WorkspaceRead, project()),
            (Action::WorkspaceWrite, project()),
            (Action::PolicyWrite, machine()),
            (
                Action::SessionHumanInputBypass,
                Resource::session("session-a"),
            ),
        ] {
            let error = super::require_actor(&denied, action, &resource)
                .expect_err("authenticated actors receive no implicit route authority");
            assert_eq!(error.status, StatusCode::FORBIDDEN, "{}", action.as_str());
            super::require_actor(&test_actor(), action, &resource)
                .unwrap_or_else(|_| panic!("network owner should hold {}", action.as_str()));
        }
    }

    {
        let now_ms = crate::session::now_ms();
        let machine_id = "machine-a";
        let unprivileged = worker_actor(now_ms);
        let reads = [
            crate::federation::MachineAction::Version,
            crate::federation::MachineAction::Inventory {
                known_catalogs_digest: None,
            },
            crate::federation::MachineAction::Endpoints,
            crate::federation::MachineAction::ConfigStatus {
                cwd: None,
                path: None,
            },
            crate::federation::MachineAction::Runners { cwd: None },
            crate::federation::MachineAction::Agents { cwd: None },
            crate::federation::MachineAction::ContextState,
        ];
        let mutations = [
            crate::federation::MachineAction::RestartDaemon,
            crate::federation::MachineAction::InstallBinaryUpdate {
                transfer_id: String::new(),
                sha256: String::new(),
                bytes: 0,
                git_sha: String::new(),
                runtime_sha256: String::new(),
                runtime_bytes: 0,
            },
        ];
        for action in reads.iter().chain(mutations.iter()) {
            assert!(
                super::authorize_local_machine_action(&unprivileged, action, machine_id).is_err(),
                "unprivileged forwarded machine action was accepted: {action:?}"
            );
        }
        assert!(
            super::authorize_local_machine_action(
                &unprivileged,
                &crate::federation::MachineAction::AttachmentRead {
                    attachment_id: "att-owner.png".to_string(),
                },
                machine_id,
            )
            .is_err(),
            "attachment authority must be resolved from persisted owner metadata"
        );

        let mut observer = worker_actor(now_ms);
        observer.machine_id = Some(machine_id.to_string());
        observer.grants.push(crate::authorization::ActorGrant {
            action: crate::authorization::Action::FleetObserve
                .as_str()
                .to_string(),
            scope: crate::config_engine::PermissionScope::Relationship(
                crate::config_engine::RelationshipScope::Machine,
            ),
        });
        for action in &reads {
            super::authorize_local_machine_action(&observer, action, machine_id)
                .unwrap_or_else(|_| panic!("machine observer was denied {action:?}"));
        }
        assert!(
            super::authorize_local_machine_action(
                &observer,
                &crate::federation::MachineAction::Version,
                "machine-b",
            )
            .is_err()
        );
        for action in &mutations {
            assert!(
                super::authorize_local_machine_action(&observer, action, machine_id).is_err(),
                "machine observer mutated its peer with {action:?}"
            );
        }

        let mut administrator = worker_actor(now_ms);
        administrator.machine_id = Some(machine_id.to_string());
        administrator.grants.push(crate::authorization::ActorGrant {
            action: crate::authorization::Action::MachineAdmin
                .as_str()
                .to_string(),
            scope: crate::config_engine::PermissionScope::Relationship(
                crate::config_engine::RelationshipScope::Machine,
            ),
        });
        for action in &mutations {
            super::authorize_local_machine_action(&administrator, action, machine_id)
                .unwrap_or_else(|_| panic!("machine administrator was denied {action:?}"));
        }

        super::authorize_local_machine_action(
            &test_actor(),
            &crate::federation::MachineAction::Version,
            "machine-b",
        )
        .expect("network observer may read a peer");
    }

    {
        let now_ms = crate::session::now_ms();
        let actor = worker_actor(now_ms);
        let mut own = session_record();
        own.id = "worker-self".into();
        own.title = Some("own title".into());
        own.authorization_token_hash = Some("own-secret-hash".into());
        let mut parent = session_record();
        parent.id = "worker-parent".into();
        parent.title = Some("parent title".into());
        parent.pending_question = Some(PendingQuestion {
            prompt: "sensitive prompt".into(),
            options: None,
            ..Default::default()
        });
        let mut sibling = session_record();
        sibling.id = "worker-sibling".into();
        sibling.title = Some("sibling title".into());

        let mut views = vec![
            super::session_view(own, true, false, None),
            super::session_view(parent, true, false, None),
            super::session_view(sibling, true, false, None),
        ];
        super::project_session_views_for_actor(&actor, &mut views);

        assert_eq!(views[0].record.title.as_deref(), Some("own title"));
        assert!(views[0].controls.command);
        assert!(views[0].record.authorization_token_hash.is_none());

        assert_eq!(views[1].record.id, "worker-parent");
        assert_eq!(views[1].record.state, State::Running);
        assert!(views[1].record.title.is_none());
        assert!(views[1].record.pending_question.is_none());
        assert!(views[1].record.cwd.is_empty());
        assert!(views[1].controls.send);
        assert!(!views[1].controls.command);
        assert!(!views[1].controls.terminal);

        assert_eq!(views[2].record.id, "worker-sibling");
        // metadata and the ability to message a sibling are the coordination surface; content is not, and `title` stays hidden because it derives from the sibling's prompts.
        assert!(views[2].record.title.is_none());
        assert!(views[2].record.cwd.is_empty());
        assert!(views[2].controls.send);
        assert!(!views[2].controls.terminal);
        assert!(!views[2].controls.command);
    }

    {
        use crate::route_authorization::{RouteCredential, resolve};

        assert_eq!(
            resolve(&Method::GET, "/health")
                .expect("public route")
                .credential,
            RouteCredential::Public
        );
        assert_eq!(
            resolve(&Method::GET, "/api/sessions/ab-1/terminal")
                .expect("terminal route")
                .credential,
            RouteCredential::Principal
        );
        assert_eq!(
            resolve(&Method::GET, "/ws")
                .expect("websocket route")
                .credential,
            RouteCredential::Principal
        );
    }

    {
        assert!(enforce_origin_policy(&HeaderMap::new()).is_ok());
        for (host, origin, allowed) in [
            ("127.0.0.1:7777", "http://127.0.0.1:7777", true),
            ("127.0.0.1:7777", "http://localhost:4280", true),
            ("127.0.0.1:7777", "http://localhost:5173", true),
            ("127.0.0.1:7777", "http://localhost:31337", false),
            ("127.0.0.1:7777", "https://attacker.example", false),
            ("192.0.2.10:7777", "http://127.0.0.1:4280", false),
            ("192.168.12.176:7777", "http://192.168.12.176:7777", true),
            ("127.0.0.1:7777", "null", false),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, HeaderValue::from_str(host).unwrap());
            headers.insert(header::ORIGIN, HeaderValue::from_str(origin).unwrap());
            match enforce_origin_policy(&headers) {
                Ok(()) => assert!(allowed, "{host} {origin}"),
                Err(error) => {
                    assert!(!allowed, "{host} {origin}");
                    assert_eq!(error.status, axum::http::StatusCode::FORBIDDEN);
                }
            }
        }
    }
}

/// the push acknowledges a mutation before the daemon applies it, so the journal row is the only record. after a restart a replay-safe send is applied again, while a mutation that could repeat its effect is reported as interrupted.
#[tokio::test(flavor = "current_thread")]
async fn journaled_mutations_after_a_restart_are_replayed_or_reported() {
    let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
    let machine = Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
    let state = test_app_state(machine, true);
    let actor = serde_json::to_string(&test_actor()).unwrap();
    // an empty body is rejected at the top of `safe_send`, so the send fails machine-independently.
    let rows = [
        (
            "send",
            "message|send",
            json!({"id":"local:s1:100:1","sessionId":"s1","text":"","tsMs":100}),
        ),
        (
            "command",
            "session|command",
            json!({"id":"s2","text":"/status"}),
        ),
    ];
    for (id, name, args) in rows {
        state
                .sync_engine
                .sql(
                    crate::sync::NAMESPACE,
                    "INSERT INTO _tm_mutation_journal (id, actor, name, args, state) VALUES (?, ?, ?, ?, 'running')",
                    &[
                        sync_core::SqlValue::Text(id.into()),
                        sync_core::SqlValue::Text(actor.clone()),
                        sync_core::SqlValue::Text(name.into()),
                        sync_core::SqlValue::Text(args.to_string()),
                    ],
                )
                .await
                .unwrap();
    }

    let mut client = state.global_tx.subscribe();
    let (_wake, rx) = tokio::sync::mpsc::channel(1);
    tokio::spawn(super::sync_mutation_loop(state.clone(), rx));

    let mut failures = std::collections::BTreeMap::new();
    while failures.len() < 2 {
        let frame = tokio::time::timeout(Duration::from_secs(5), client.recv())
            .await
            .expect("each journaled mutation must settle within 5s")
            .expect("broadcast frame");
        if let WsEvent::MutationFailed {
            session_id,
            client_message_id,
            mutation,
            message,
            ..
        } = frame.as_ref()
        {
            failures.insert(
                mutation.clone(),
                (
                    session_id.clone(),
                    client_message_id.clone(),
                    message.clone(),
                ),
            );
        }
    }
    let (session, client_id, message) = &failures["message|send"];
    assert_eq!(session.as_deref(), Some("s1"));
    assert_eq!(client_id.as_deref(), Some("local:s1:100:1"));
    assert!(!message.is_empty());
    let (session, _, message) = &failures["session|command"];
    assert_eq!(session.as_deref(), Some("s2"));
    assert!(message.contains("may have applied"), "{message}");
    for _ in 0..50 {
        let left = state
            .sync_engine
            .sql(
                crate::sync::NAMESPACE,
                "SELECT id FROM _tm_mutation_journal",
                &[],
            )
            .await
            .unwrap();
        if left.is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("settled mutations must leave the journal");
}

/// every registered route must be in the authorization inventory, both ways: `auth_middleware` falls through to a transport credential for any path outside a product prefix, which is fail-closed only while the two sets agree.
#[test]
fn every_registered_route_is_in_the_authorization_inventory() {
    let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
    let machine = Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
    let state = test_app_state(machine, true);
    let routed = super::routed_app(&state);

    let inventory = crate::route_authorization::ROUTE_AUTHORIZATION_INVENTORY;
    let under_mount = |path: &str| {
        routed
            .mounts
            .iter()
            .any(|mount| path == *mount || path.starts_with(&format!("{mount}/")))
    };
    let unauthorized: Vec<&&str> = routed
        .paths
        .iter()
        .filter(|path| {
            !inventory
                .iter()
                .any(|rule| crate::route_authorization::covers(rule.path, path))
        })
        .collect();
    assert!(
        unauthorized.is_empty(),
        "registered with no authorization rule: {unauthorized:?}"
    );
    // a rule naming a file is served by the SPA asset fallback, not a route.
    let served_as_asset = |path: &str| {
        path.rsplit('/')
            .next()
            .is_some_and(|name| name.contains('.'))
    };
    let unserved: Vec<&str> = inventory
        .iter()
        .map(|rule| rule.path)
        .filter(|path| {
            !under_mount(path)
                && !served_as_asset(path)
                && !routed
                    .paths
                    .iter()
                    .any(|registered| crate::route_authorization::covers(registered, path))
        })
        .collect();
    assert!(
        unserved.is_empty(),
        "authorization rules for routes that are not served: {unserved:?}"
    );
}

#[tokio::test]
async fn daemon_notifications_respect_mutes_and_input_holds() {
    {
        let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
        let machine = Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
        let state = test_app_state(machine, true);
        let mut receiver = state.global_tx.subscribe();
        let alert = |title: &str, project: &str| crate::commands::alert::AlertRequest {
            require_coordinator: false,
            title: title.into(),
            message: "probe returned 500".into(),
            tier: crate::commands::alert::AlertTier::Strong,
            session_id: None,
            session_label: None,
            machine: None,
            project: Some(project.into()),
            severity: Some(crate::commands::alert::AlertSeverity::Critical),
            reference: None,
        };

        crate::inbox::set_thread_muted("soot", true).expect("mute");
        let muted = super::dispatch_alert(&state, alert("Example App CI failed", "soot"))
            .await
            .expect("muted alert");
        assert!(muted.silent && muted.coordinator_accepted && muted.item_id.is_some());

        let first = super::dispatch_alert(&state, alert("prod smoke failed", "ubuntu"))
            .await
            .expect("first alert");
        assert!(!first.silent && !first.suppressed);
        state.recent_alerts.lock().await.clear();
        let repeat = super::dispatch_alert(&state, alert("prod smoke failed", "ubuntu"))
            .await
            .expect("repeat alert");
        assert!(repeat.suppressed);

        let mut titles = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            if let WsEvent::Alert { title, .. } = &*event {
                titles.push(title.clone());
            }
        }
        assert_eq!(titles, vec!["prod smoke failed".to_string()]);
    }

    {
        struct CapturedWriter(Arc<Mutex<Vec<u8>>>);

        impl std::io::Write for CapturedWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0
                    .lock()
                    .expect("captured writer")
                    .extend_from_slice(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();

        let machine = Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
        let state = test_app_state(machine, false);
        let missing = safe_send(
            &state,
            SafeSendRequest {
                id: "ab-safe-send-missing",
                text: "message to a missing session",
                enter: true,
                source_session: None,
                client_message_id: Some("local:missing:1".to_string()),
                bypass_attached_human: false,
                priority: SendPriority::Regular,
                hold: None,
                actor: test_actor(),
            },
        )
        .await
        .expect("missing session returns a delivery result");
        assert!(matches!(
            missing,
            crate::delivery::SendDelivery::Offline { ref reason }
                if reason == "session not found"
        ));
        let session_id = "ab-safe-gui-send";
        let mut record = session_record();
        record.id = session_id.to_string();
        record.scope = "safe-send-test".to_string();
        record.harness = Harness::Other;
        record.command = vec!["test-chat-harness".into()];
        record.socket_path = crate::paths::socket_path(session_id).expect("socket path");
        record.pty_log_path =
            crate::paths::pty_log_path(&record.scope, session_id).expect("pty log path");
        record.events_path =
            crate::paths::events_path(&record.scope, session_id).expect("events path");
        record.summary_path =
            crate::paths::summary_path(&record.scope, session_id).expect("summary path");

        let events_log =
            crate::events::EventLog::create(record.events_path.clone()).expect("event log");
        crate::session::write_record(&record).expect("write record");

        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer = Arc::new(Mutex::new(
            Box::new(CapturedWriter(Arc::clone(&captured))) as Box<dyn std::io::Write + Send>
        ));
        let state_machine = Arc::new(crate::state::StateMachine::new(
            Harness::Other,
            events_log.clone(),
        ));
        crate::control::start_without_term(record.clone(), writer, events_log, state_machine)
            .expect("start control listener");

        let (tx, _) = broadcast::channel(1);
        let term = Arc::new(TermState::new(tx));
        term.set_client_attached(1, true);
        state.fanouts.write().await.insert(
            session_id.to_string(),
            Arc::new(SessionFanout {
                record: Arc::new(std::sync::Mutex::new(record.clone())),
                tx: state.global_tx.clone(),
                refresh_draft: Arc::new(tokio::sync::Notify::new()),
                event_cursor: Arc::new(std::sync::Mutex::new(EventFileCursor::default())),
                fold_now: Default::default(),
                term: Arc::clone(&term),
                _tasks: Vec::new(),
            }),
        );

        let mut notices = state.global_tx.subscribe();
        let _startup_prompt_guard =
            crate::session::StartupPromptGuard::configure(session_id, true).expect("arm gate");
        let startup_held = safe_send(
            &state,
            SafeSendRequest {
                id: session_id,
                text: "mail that arrived during spawn bootstrap",
                enter: true,
                source_session: None,
                client_message_id: Some("local:startup-held".to_string()),
                bypass_attached_human: false,
                priority: SendPriority::Regular,
                hold: None,
                actor: test_actor(),
            },
        )
        .await
        .expect("startup-held safe send");
        assert!(matches!(
            startup_held,
            crate::delivery::SendDelivery::PendingStartup { .. }
        ));
        assert!(captured.lock().expect("captured writer").is_empty());
        assert!(
            startup_held.human_line(session_id).contains(
                "first prompt has not started; stored durably and submitted once it does"
            ),
            "an ordinary hold keeps its promise"
        );
        assert!(
            matches!(notices.try_recv(), Ok(event) if matches!(event.as_ref(), WsEvent::Notice { .. })),
            "the subscribed notice bus must observe the startup hold"
        );
        crate::session::mutate_record(session_id, |record| {
            record.startup_failed = true;
            record.exit_reason =
                Some("startup aborted: harness refused\nstartup output:\nx".into());
        })
        .expect("record startup failure");
        let failed_hold = safe_send(
            &state,
            SafeSendRequest {
                id: session_id,
                text: "mail after the first prompt failed",
                enter: true,
                source_session: None,
                client_message_id: Some("local:startup-failed".to_string()),
                bypass_attached_human: false,
                priority: SendPriority::Regular,
                hold: None,
                actor: test_actor(),
            },
        )
        .await
        .expect("failed-startup safe send");
        match failed_hold {
            crate::delivery::SendDelivery::PendingStartup { reason } => {
                assert!(reason.contains("failed to start (startup aborted: harness refused)"));
                assert!(reason.contains("do not relaunch"));
                assert!(!reason.contains("startup output"));
                let line =
                    crate::delivery::SendDelivery::PendingStartup { reason }.human_line(session_id);
                assert!(
                    line.contains("submitted only if the session does start"),
                    "{line}"
                );
                assert!(!line.contains("submitted once"), "{line}");
            }
            other => panic!("expected a failed-startup hold, got {other:?}"),
        }
        assert!(
            matches!(notices.try_recv(), Ok(_)),
            "the failed hold is announced too"
        );
        crate::session::mutate_record(session_id, |record| {
            record.startup_failed = false;
            record.exit_reason = None;
        })
        .expect("clear startup failure");
        crate::session::clear_startup_prompt(session_id).expect("release gate");

        let empty_delivered = safe_send(
            &state,
            SafeSendRequest {
                id: session_id,
                text: "agent send while attached and empty",
                enter: true,
                source_session: None,
                client_message_id: Some("local:agent-empty".to_string()),
                bypass_attached_human: false,
                priority: SendPriority::Regular,
                hold: None,
                actor: test_actor(),
            },
        )
        .await
        .expect("empty attached safe send");
        assert_eq!(
            empty_delivered,
            crate::delivery::SendDelivery::Delivered,
            "attachment alone must not hold a send when human input is empty"
        );

        // a terminal answers its application's capability probes on the stdin the human types into (Claude Code opens with `\x1b]11;?` and `\x1b[>0q`). reading those answers as an unsubmitted draft held every agent message for a minute.
        const TERMINAL_PROBE_ANSWERS: &[u8] =
            b"\x1b]11;rgb:1e1e/1e1e/1e1e\x07\x1b[?62;4c\x1bP>|iTerm2 3.5.11\x1b\\";
        crate::control::term_input(
            &record.socket_path,
            base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                TERMINAL_PROBE_ANSWERS,
            ),
        )
        .expect("terminal capability answers");

        let after_probe = safe_send(
            &state,
            SafeSendRequest {
                id: session_id,
                text: "agent send after terminal probe",
                enter: true,
                source_session: None,
                client_message_id: Some("local:agent-after-probe".to_string()),
                bypass_attached_human: false,
                priority: SendPriority::Regular,
                hold: None,
                actor: test_actor(),
            },
        )
        .await
        .expect("safe send after terminal probe");
        assert_eq!(
            after_probe,
            crate::delivery::SendDelivery::Delivered,
            "a terminal's answer to a capability probe is not a human draft"
        );

        crate::control::term_input(&record.socket_path, "VU5TVUJNSVRURUQtRFJBRlQ=".to_string())
            .expect("type unsubmitted terminal draft");

        let held = safe_send(
            &state,
            SafeSendRequest {
                id: session_id,
                text: "agent send while human is typing",
                enter: true,
                source_session: None,
                client_message_id: Some("local:agent-held".to_string()),
                bypass_attached_human: false,
                priority: SendPriority::Regular,
                hold: None,
                actor: test_actor(),
            },
        )
        .await
        .expect("safe send with unsubmitted input");
        assert!(matches!(
            held,
            crate::delivery::SendDelivery::PendingHumanAttached { .. }
        ));
        assert!(held.human_line(session_id).is_empty());
        assert_eq!(held.row_status(), "queued");
        assert!(
            matches!(
                notices.try_recv(),
                Err(broadcast::error::TryRecvError::Empty)
            ),
            "a human-input hold emits no client notice"
        );
        assert!(
            crate::mailbox::read_unread(&record.scope, session_id)
                .expect("read queued hold")
                .iter()
                .any(|mail| mail.body == "agent send while human is typing")
        );
        assert!(
            crate::events::read_all(&record.events_path)
                .expect("read held events")
                .iter()
                .all(|event| !matches!(
                    event,
                    crate::events::Event::Send { text, .. }
                        if text == "agent send while human is typing"
                ))
        );

        let mut agent_without_human_bypass = test_actor();
        agent_without_human_bypass.grants.retain(|grant| {
            grant.action != crate::authorization::Action::SessionHumanInputBypass.as_str()
        });
        let forged_bypass = safe_send(
            &state,
            SafeSendRequest {
                id: session_id,
                text: "agent-forged bypass while human is typing",
                enter: true,
                source_session: None,
                client_message_id: Some("local:agent-forged-bypass".to_string()),
                bypass_attached_human: true,
                priority: SendPriority::Regular,
                hold: None,
                actor: agent_without_human_bypass,
            },
        )
        .await
        .expect("unprivileged bypass request");
        assert!(matches!(
            forged_bypass,
            crate::delivery::SendDelivery::PendingHumanAttached { .. }
        ));

        let mut human_gui_actor = test_actor();
        human_gui_actor.kind = crate::authorization::ActorKind::HumanDevice;
        human_gui_actor.id = "phone-gui".to_string();
        let delivered = safe_send(
            &state,
            SafeSendRequest {
                id: session_id,
                text: "gui send while attached",
                enter: true,
                source_session: None,
                client_message_id: Some("local:gui-delivered".to_string()),
                bypass_attached_human: true,
                priority: SendPriority::Regular,
                hold: None,
                actor: human_gui_actor.clone(),
            },
        )
        .await
        .expect("delivered safe send");
        assert_eq!(delivered, crate::delivery::SendDelivery::Delivered);

        let written = String::from_utf8(captured.lock().expect("captured writer").clone())
            .expect("captured utf8");
        assert_eq!(
            written,
            format!(
                "agent send while attached and empty\r{}agent send after terminal probe\rUNSUBMITTED-DRAFTgui send while attached\r",
                String::from_utf8_lossy(TERMINAL_PROBE_ANSWERS)
            ),
            "a human GUI send must reach the agent as exactly the user's words"
        );
        let events = crate::events::read_all(&record.events_path).expect("read delivered events");
        assert!(events.iter().any(|event| {
            matches!(
                event,
                crate::events::Event::Send { text, .. } if text == "gui send while attached"
            )
        }));

        let retry = safe_send(
            &state,
            SafeSendRequest {
                id: session_id,
                text: "gui retry should not inject",
                enter: true,
                source_session: None,
                client_message_id: Some("local:gui-delivered".to_string()),
                bypass_attached_human: true,
                priority: SendPriority::Regular,
                hold: None,
                actor: human_gui_actor,
            },
        )
        .await
        .expect("retry safe send");
        assert_eq!(retry, crate::delivery::SendDelivery::Delivered);

        let after_retry = String::from_utf8(captured.lock().expect("captured writer").clone())
            .expect("captured utf8");
        assert!(!after_retry.contains("gui retry should not inject"));

        crate::session::mutate_record(session_id, |record| {
            record.provider_limit_wedge = Some(crate::session::ProviderLimitWedge {
                provider_event: false,
                detected_at_ms: 7,
                reason: "claude account `personal` is out of quota".to_string(),
                reset_at_ms: Some(1_787_259_600_000),
            });
        })
        .expect("mark provider limit");
        let limit_held = safe_send(
            &state,
            SafeSendRequest {
                id: session_id,
                text: "mail held for provider reset",
                enter: true,
                source_session: Some("worker-self".to_string()),
                client_message_id: Some("local:provider-limit-held".to_string()),
                bypass_attached_human: false,
                priority: SendPriority::Regular,
                hold: None,
                actor: worker_actor(crate::session::now_ms()),
            },
        )
        .await
        .expect("provider-limit-held safe send");
        assert!(matches!(
            limit_held,
            crate::delivery::SendDelivery::PendingProviderLimit {
                reset_at_ms: Some(1_787_259_600_000),
                ..
            }
        ));
        assert!(
            crate::mailbox::read_unread(&record.scope, session_id)
                .expect("read provider-held mail")
                .iter()
                .any(|mail| mail.body == "mail held for provider reset")
        );
        assert_eq!(
            captured.lock().expect("captured writer").as_slice(),
            after_retry.as_bytes(),
            "a limit-held message must not reach the PTY"
        );
        assert!(
            crate::events::read_all(&record.events_path)
                .expect("read held outcome")
                .iter()
                .any(|event| matches!(
                    event,
                    crate::events::Event::SendOutcome {
                        message_id,
                        delivery: crate::delivery::SendDelivery::PendingProviderLimit { .. },
                        ..
                    } if message_id == "local:provider-limit-held"
                )),
            "a held result must survive in the session event log"
        );

        // a person's send still goes through the wedge: it only clears on the next successful model call, which only a submitted prompt produces, so holding a human send made the hold its own cause.
        let before_direct = captured.lock().expect("captured writer").clone();
        let direct_after_limit = safe_send(
            &state,
            SafeSendRequest {
                id: session_id,
                text: "go ahead",
                enter: true,
                source_session: None,
                client_message_id: Some("local:provider-limit-direct".to_string()),
                bypass_attached_human: true,
                priority: SendPriority::Regular,
                hold: None,
                actor: test_actor(),
            },
        )
        .await
        .expect("direct send during provider limit");
        assert_eq!(direct_after_limit, crate::delivery::SendDelivery::Delivered);
        let after_direct = String::from_utf8(captured.lock().expect("captured writer").clone())
            .expect("captured utf8");
        assert_eq!(
            after_direct,
            format!("{}go ahead\r", String::from_utf8_lossy(&before_direct)),
            "a limit-wedged session must still take a person's words"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn launch_reconciliation_fences_retries_and_protects_pending_launches() {
    {
        use crate::authorization::{ActorKind, CLI_ORIGIN_HEADER};
        use crate::cloud_launch_authority::CloudLaunchAuthority;
        use crate::session;
        let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();
        let (target, source) = cloud_proof_test_machines();
        let mut state = test_app_state(Arc::new(target.clone()), false);
        state.token = Some(Arc::from("local-origin-test"));
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            "Bearer local-origin-test".parse().unwrap(),
        );
        let service = super::request_actor(&state, &headers).await.unwrap();
        assert_eq!(service.kind, ActorKind::Service);
        headers.insert(
            CLI_ORIGIN_HEADER,
            crate::authorization::cli_origin_proof(&source.keypair, "resume")
                .unwrap()
                .parse()
                .unwrap(),
        );
        let proof = headers[CLI_ORIGIN_HEADER].to_str().unwrap().to_string();
        headers.insert(CLI_ORIGIN_HEADER, format!("{proof}forged").parse().unwrap());
        assert!(super::request_actor(&state, &headers).await.is_err());
        headers.insert(CLI_ORIGIN_HEADER, proof.parse().unwrap());
        let human = super::request_actor(&state, &headers).await.unwrap();
        assert_eq!(human.kind, ActorKind::LocalCli);
        headers.remove(header::AUTHORIZATION);
        assert!(super::request_actor(&state, &headers).await.is_err());
        state.token = None;
        assert_eq!(
            super::request_actor(&state, &headers).await.unwrap().kind,
            ActorKind::LocalCli
        );
        state.token = Some(Arc::from("local-origin-test"));
        headers.insert(
            header::AUTHORIZATION,
            "Bearer local-origin-test".parse().unwrap(),
        );
        headers.insert(
            crate::authorization::ACTOR_ID_HEADER,
            "forged-session".parse().unwrap(),
        );
        assert!(super::request_actor(&state, &headers).await.is_err());
        headers.remove(crate::authorization::ACTOR_ID_HEADER);
        let mut record = mirror_record("s-finished-relaunch", None);
        record.cwd = home.join("removed-tree").to_string_lossy().into_owned();
        record.socket_path = home.join("session.sock");
        record.events_path = home.join("events.jsonl");
        record.pty_log_path = home.join("pty.log");
        record.summary_path = home.join("summary.md");
        record.machine_id = Some(target.id().into());
        record.state = crate::state::State::Exited;
        record.finished_at_ms = Some(crate::session::now_ms());
        record.spawner_id = Some("original-spawner".into());
        session::write_record(&record).unwrap();
        let pending =
            crate::launch_attempt::begin_for_session("lt-finished-relaunch", Some(&record.id))
                .unwrap();
        pending
            .attribute(&service, "local_spawn", Some(&record.id))
            .unwrap();
        pending.finish(&Err(anyhow::anyhow!(
            "finished-session resume refused by policy"
        )));
        let requester = crate::launch_attempt::requester("lt-finished-relaunch")
            .unwrap()
            .unwrap();
        assert_eq!(requester.actor, crate::events::ActionActor::from(&service));
        assert_eq!(
            requester.adopt_session_id.as_deref(),
            Some(record.id.as_str())
        );
        let receipt = crate::execution_receipt::read("lt-finished-relaunch")
            .unwrap()
            .unwrap();
        assert_eq!(receipt.requester, Some(requester));
        assert!(receipt.error.unwrap().contains("finished"));
        let pending = crate::launch_attempt::begin("lt-origin-handoff").unwrap();
        pending
            .attribute(&human, "local_spawn", Some(&record.id))
            .unwrap();
        let requester = crate::launch_attempt::requester("lt-origin-handoff").unwrap();
        pending.transfer(std::process::id()).unwrap();
        crate::launch_attempt::register_wrapper("lt-origin-handoff").unwrap();
        crate::launch_attempt::PendingAttempt::adopt("lt-origin-handoff")
            .unwrap()
            .finish(&Ok(record.id.clone()));
        crate::launch_attempt::repair("lt-origin-handoff").unwrap();
        assert_eq!(
            crate::launch_attempt::requester("lt-origin-handoff").unwrap(),
            requester
        );
        assert_eq!(
            crate::execution_receipt::read("lt-origin-handoff")
                .unwrap()
                .unwrap()
                .requester,
            requester
        );
        crate::commands::spawn::refuse_blocked_recorded_launch(&record, human.kind.is_human())
            .unwrap();
        assert_eq!(
            session::load_record_readonly(&record.id)
                .unwrap()
                .finished_at_ms,
            record.finished_at_ms
        );

        let mut caller = test_actor();
        caller.kind = ActorKind::LocalCli;
        caller.machine_id = Some(source.id().into());
        caller.project_id = Some("scoped-project".into());
        caller
            .grants
            .iter_mut()
            .find(|grant| grant.action == "session.spawn")
            .unwrap()
            .scope = crate::config_engine::PermissionScope::Relationship(
            crate::config_engine::RelationshipScope::Project,
        );
        let encoded = CloudLaunchAuthority::mint_body(
            &source,
            target.id(),
            "lt-cloud-origin",
            crate::cloud_launch_authority::LaunchOperation::Spawn,
            &caller,
            "body-digest".into(),
            session::now_ms(),
        )
        .unwrap();
        let proof = CloudLaunchAuthority::decode(&encoded).unwrap();
        let forwarded = proof
            .verify_body(
                &target,
                source.id(),
                "lt-cloud-origin",
                crate::cloud_launch_authority::LaunchOperation::Spawn,
                "body-digest",
                session::now_ms(),
            )
            .unwrap();
        assert_eq!(forwarded.kind, ActorKind::LocalCli);
        assert_eq!(forwarded.id, caller.id);
        assert_eq!(forwarded.grants, caller.grants);
        assert!(
            proof
                .verify_body(
                    &target,
                    source.id(),
                    "lt-cloud-origin",
                    crate::cloud_launch_authority::LaunchOperation::Spawn,
                    "changed",
                    session::now_ms()
                )
                .is_err()
        );
        assert!(
            proof
                .verify_body(
                    &target,
                    "another-machine",
                    "lt-cloud-origin",
                    crate::cloud_launch_authority::LaunchOperation::Spawn,
                    "body-digest",
                    session::now_ms()
                )
                .is_err()
        );
    }

    {
        let _home = crate::machine::TempStateHome::new();
        let state = coordinator_state();
        let settled = super::local_launch_settle_handler(
            axum::extract::State(state.clone()),
            axum::Extension(test_actor()),
            axum::Json(super::LaunchLookupBody {
                launch_token: "lt-cloud-settle".to_string(),
            }),
        )
        .await
        .expect("a spawn-authorized settle answers");
        assert_eq!(settled.found, Some(false));
        assert!(
            settled.settled_absent,
            "absence must be fenced, not guessed"
        );
        let error = crate::launch_attempt::begin("lt-cloud-settle")
            .err()
            .expect("a spawn arriving after the settle must not begin");
        assert!(format!("{error:#}").contains("Abandoned"), "{error:#}");

        let mut observer = test_actor();
        observer
            .grants
            .retain(|grant| grant.action == crate::authorization::Action::FleetObserve.as_str());
        let denied = super::local_launch_settle_handler(
            axum::extract::State(state),
            axum::Extension(observer),
            axum::Json(super::LaunchLookupBody {
                launch_token: "lt-cloud-settle-observe".to_string(),
            }),
        )
        .await;
        match denied {
            Err(error) if error.status == axum::http::StatusCode::FORBIDDEN => {}
            Err(error) => panic!("settle denied with the wrong status: {}", error.status),
            Ok(_) => panic!("observation alone must not settle"),
        }
        assert!(
            crate::launch_attempt::peek("lt-cloud-settle-observe")
                .unwrap()
                .is_none(),
            "a denied settle must not mint a receipt"
        );
    }

    {
        let (_env, home) = crate::test_env::EnvGuard::isolated_home();
        let (machine, peer) = cloud_proof_test_machines();
        let mut actor = test_actor();
        actor.machine_id = Some(machine.id().into());
        let state = test_app_state(Arc::new(machine), false);
        let id = "r69035";
        let owner = peer.id();
        state.fleet_session_authorization.write().await.insert(
            id.into(),
            super::FleetSessionAuthorizationContext {
                project_id: Some("project-fixture".into()),
                ..super::FleetSessionAuthorizationContext::owner(owner)
            },
        );
        std::fs::write(home.join("cloud-writer.json"), b"{}").unwrap();
        // isolated HOME hides the mise trust state, so the PATH shim refuses to run.
        let mut writer = tokio::process::Command::new("/usr/bin/python3")
            .args([
                "-c",
                "import time; print('ready', flush=True); time.sleep(120)",
                "team-machine-cloud-writer",
            ])
            .arg(&home)
            .arg("fixture-owner-token")
            .stdout(std::process::Stdio::piped())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut ready = String::new();
        tokio::io::AsyncBufReadExt::read_line(
            &mut tokio::io::BufReader::new(writer.stdout.take().unwrap()),
            &mut ready,
        )
        .await
        .unwrap();
        assert_eq!(ready.trim(), "ready");
        std::fs::write(
            home.join("cloud-writer.pid"),
            serde_json::to_vec(&json!({
                "version": 1, "pid": writer.id().unwrap(), "ownerToken": "fixture-owner-token"
            }))
            .unwrap(),
        )
        .unwrap();
        let (requests_tx, mut requests_rx) = tokio::sync::mpsc::unbounded_channel();
        let instance = "respawn-sidecar";
        let router = axum::Router::new().route("/v1/command.enqueue", axum::routing::post(
            move |axum::Json(request): axum::Json<serde_json::Value>| {
                let requests_tx = requests_tx.clone();
                async move {
                    requests_tx.send(request.clone()).unwrap();
                    axum::Json(json!({
                        "version": 1, "instance_id": instance, "command_id": request["command_id"],
                        "state": "acked-applied", "result": if request["kind"] == "respawn" {
                            json!({"old_id": "r69035", "new_id": "r80577", "resumed": false, "brief_resent": true})
                        } else { json!(null) }
                    }))
                }
            }
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        state
            .fleet_registry
            .register(crate::fleet::Registration {
                version: 1,
                instance_id: instance.into(),
                pid: writer.id().unwrap(),
                port: listener.local_addr().unwrap().port(),
                phase: crate::fleet::SidecarPhase::Serving,
                started_at_ms: crate::session::now_ms(),
            })
            .await;
        let sidecar = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let body = json!({
            "request_id": "logical-respawn", "resume": false, "idle": true, "keep_original": true,
            "handoff": "continue the fix", "agent": "project:worker", "runner": "codex-sol",
            "account": "work", "options": {"effort": "high"}
        });
        let result = super::respawn_session_handler(
            axum::extract::State(state.clone()),
            axum::Extension(actor.clone()),
            HeaderMap::new(),
            axum::extract::Path(id.into()),
            axum::Json(serde_json::from_value(body.clone()).unwrap()),
        )
        .await
        .expect("remote respawn through sidecar")
        .0;
        assert_eq!(result.new_id, "r80577");
        let request = requests_rx.try_recv().unwrap();
        assert_eq!(request["machine_id"], owner);
        assert_eq!(request["session_id"], id);
        assert_eq!(request["kind"], "respawn");
        assert_eq!(request["command_id"], "logical-respawn");
        let origin = crate::cloud_launch_authority::CloudLaunchAuthority::decode(
            request["payload"]["cloud_origin"].as_str().unwrap(),
        )
        .unwrap();
        let body_typed = serde_json::from_value(body.clone()).unwrap();
        let verified = origin
            .verify_body(
                &peer,
                &state.machine_id,
                "logical-respawn",
                crate::cloud_launch_authority::LaunchOperation::Respawn,
                &super::respawn_authority_digest(id, &body_typed).unwrap(),
                crate::session::now_ms(),
            )
            .unwrap();
        assert_eq!(verified.kind, actor.kind);
        assert_eq!(verified.id, actor.id);
        for (key, value) in body.as_object().unwrap() {
            assert_eq!(&request["payload"][key], value);
        }
        assert!(request["deadline_ms"].as_u64().unwrap() >= crate::session::now_ms() + 220_000);
        super::stop_handler(
            axum::extract::State(state),
            axum::Extension(test_actor()),
            axum::extract::Path(result.new_id.clone()),
            axum::extract::Query(super::StopQuery {
                preserve_children: true,
                ..Default::default()
            }),
        )
        .await
        .unwrap_or_else(|error| {
            panic!(
                "preserved remote stop: HTTP {}",
                axum::response::IntoResponse::into_response(error).status()
            )
        });
        let stop = requests_rx.try_recv().unwrap();
        assert_eq!(stop["machine_id"], owner);
        assert_eq!(stop["session_id"], result.new_id);
        assert_eq!(stop["kind"], "stop");
        assert_eq!(stop["payload"], json!({"preserve_children": true}));
        sidecar.abort();
        writer.kill().await.unwrap();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn direct_phone_actor_has_tier_choice_without_human_model_authority() {
    let _home = crate::machine::TempStateHome::new();
    let machine = Arc::new(crate::machine::Machine::load_or_init().unwrap());
    let state = test_app_state(machine, false);
    let mut headers = HeaderMap::new();
    headers.insert("x-team-machine-client", "team-machine-gui".parse().unwrap());
    let actor = super::request_actor(&state, &headers)
        .await
        .expect("direct phone actor");
    assert_eq!(actor.kind, crate::authorization::ActorKind::Service);
    assert!(
        !actor.kind.is_human(),
        "daemon bearer does not prove human presence"
    );
    let command = ["claude", "--model", "beta", "--effort", "high"].map(String::from);
    crate::launch_plan::enforce_tier_rules_for_resolved(
        &crate::test_policy::example_tier_rules(),
        crate::tier_admission::NO_TIER_CALLER,
        &command,
        &std::collections::BTreeMap::new(),
        actor.has_operator_tier_authority(),
        None,
        false,
    )
    .expect("direct phone session can choose Beta high");
    headers.remove("x-team-machine-client");
    let bare = super::request_actor(&state, &headers).await.unwrap();
    assert_eq!(actor.kind, bare.kind);
    assert_eq!(actor.id, bare.id);
    assert_eq!(
        actor.machine_id, bare.machine_id,
        "self-asserted GUI header grants no authority"
    );
    for (kind, id, machine_id) in [
        (
            crate::authorization::ActorKind::AgentSession,
            actor.id.clone(),
            actor.machine_id.clone(),
        ),
        (
            crate::authorization::ActorKind::Service,
            "cloud-writer@fixture".into(),
            actor.machine_id.clone(),
        ),
        (
            crate::authorization::ActorKind::Service,
            actor.id.clone(),
            Some("another-machine".into()),
        ),
        (
            crate::authorization::ActorKind::Service,
            actor.id.clone(),
            None,
        ),
    ] {
        let mut other = actor.clone();
        other.kind = kind;
        other.id = id;
        other.machine_id = machine_id;
        let error = crate::launch_plan::enforce_tier_rules_for_resolved(
            &crate::test_policy::example_tier_rules(),
            crate::tier_admission::NO_TIER_CALLER,
            &command,
            &std::collections::BTreeMap::new(),
            other.has_operator_tier_authority(),
            None,
            false,
        )
        .expect_err("agent and unrelated services retain tier caps");
        assert!(error.to_string().contains("beta-high-plus"), "{error:#}");
    }
    let blocked = vec![crate::policy::BlockedModelRule {
        name: "operator-still-blocked".into(),
        model_regex: "^beta$".into(),
        use_instead: "other-model".into(),
        reason: None,
        except_human: true,
    }];
    let error = crate::launch_plan::enforce_blocked_models(
        &blocked,
        &command,
        &std::collections::BTreeMap::new(),
        actor.kind.is_human(),
    )
    .expect_err("operator tier choice does not grant blocked-model authority");
    assert!(
        error.to_string().contains("operator-still-blocked"),
        "{error:#}"
    );
}

fn test_app_state(machine: Arc<crate::machine::Machine>, coordinator: bool) -> AppState {
    static NEXT_SYNC_STORE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static RUN_SYNC_STORES: std::sync::LazyLock<PathBuf> = std::sync::LazyLock::new(|| {
        let temp = std::env::temp_dir();
        for entry in std::fs::read_dir(&temp).into_iter().flatten().flatten() {
            let exited = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix("team-machine-serve-test-sync-"))
                .and_then(|pid| pid.parse::<u32>().ok())
                .is_some_and(|pid| !crate::governor::pid_alive(pid));
            if exited {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
        temp.join(format!(
            "team-machine-serve-test-sync-{}",
            std::process::id()
        ))
    });
    let sync_store = RUN_SYNC_STORES.join(
        NEXT_SYNC_STORE
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .to_string(),
    );
    let sync_engine =
        Arc::new(crate::sync::SyncEngine::open(sync_store).expect("open test sync engine"));
    let sync_writer = Arc::new(crate::sync::writer::SyncWriter::new(Arc::clone(
        &sync_engine,
    )));
    let (global_tx, _) = broadcast::channel(GLOBAL_FANOUT_CAPACITY);
    let (_, shutdown_rx) = tokio::sync::watch::channel(false);
    AppState {
        token: None,
        sync_engine,
        sync_writer,
        fanouts: Arc::new(RwLock::new(HashMap::new())),
        machine_id: Arc::<str>::from(machine.id().to_string()),
        machine,
        coordinator,
        shutdown_rx,
        boot_started_at_ms: crate::session::now_ms(),
        peer_reconnect_started_at_ms: Arc::new(std::sync::atomic::AtomicU64::new(
            crate::session::now_ms(),
        )),
        live_ledger: Arc::new(crate::session::LiveLedger::new(crate::session::now_ms())),
        participant: false,
        coordinator_link: tokio::sync::watch::channel((false, 0)).0,
        participant_alert_notify: Arc::new(tokio::sync::Notify::new()),
        participant_identity_notify: Arc::new(tokio::sync::Notify::new()),
        peer_drops: Arc::new(std::sync::Mutex::new(HashMap::new())),
        peer_registered: Arc::new(tokio::sync::Notify::new()),
        participant_alert_results: Arc::new(std::sync::Mutex::new(HashMap::new())),
        seen_federated_alerts: Arc::new(tokio::sync::Mutex::new(HashSet::new())),
        recent_alerts: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        standing_mail_alerted: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        peers: Arc::new(RwLock::new(HashMap::new())),
        retained_peer_shares: Arc::new(RwLock::new(HashMap::new())),
        share_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        share_snapshot_pending: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        share_uplink_machine: Arc::new(std::sync::Mutex::new(None)),
        peer_update_sources: Arc::new(std::sync::Mutex::new(HashMap::new())),
        peer_record_locks: Arc::new(std::sync::Mutex::new(HashMap::new())),
        applied_commands: Arc::new(tokio::sync::Mutex::new(AppliedCommands::default())),
        send_resumes: Default::default(),
        spawn_inventory: crate::spawn_inventory::SpawnInventory::shared(),
        terminal_input_streams: Arc::new(Mutex::new(HashMap::new())),
        remote_fanouts: Arc::new(RwLock::new(HashMap::new())),
        remote_term_clients: Arc::new(RwLock::new(HashMap::new())),
        term_detach_sent: Arc::new(std::sync::Mutex::new(HashMap::new())),
        remote_data_inflight: Arc::new(std::sync::Mutex::new(HashMap::new())),
        session_organization_lock: Arc::new(tokio::sync::Mutex::new(())),
        launch_gate: Arc::default(),
        pair_tokens: crate::federation::PairTokenStore::new(),
        local_servers: Arc::new(RwLock::new(Vec::new())),
        sites: Arc::new(RwLock::new(Vec::new())),
        diff_cache: Arc::new(GitReadCache::new(GIT_DIFF_CACHE_TTL)),
        session_git_cache: Arc::new(GitReadCache::new(GIT_DIFF_CACHE_TTL)),
        remote_git_cache: Arc::new(GitReadCache::new(GIT_DIFF_CACHE_TTL)),
        worktrees_cache: Arc::new(GitReadCache::new(GIT_READ_CACHE_TTL)),
        global_tx,
        global_seq: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        event_resources: Arc::new(Mutex::new(HashMap::new())),
        self_port: Arc::new(std::sync::atomic::AtomicU16::new(0)),
        scan_lock: Arc::new(tokio::sync::Mutex::new(())),
        local_server_scanner: Arc::new(std::sync::Mutex::new(
            crate::local_servers::Scanner::default(),
        )),
        agent_lifecycle_last_attempts: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        agent_lifecycle_next_reconcile: Arc::new(tokio::sync::Mutex::new(Instant::now())),
        agent_demand: Arc::new(tokio::sync::Mutex::new(std::collections::HashSet::new())),
        session_projection_fingerprints: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        task_projection_fingerprints: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        task_counts: Arc::new(std::sync::Mutex::new(None)),
        session_enrichment_cache: Arc::new(std::sync::Mutex::new(HashMap::new())),
        reference_projection_next_reconcile: Arc::new(tokio::sync::Mutex::new(Instant::now())),
        session_reconcile_fingerprint: Arc::new(tokio::sync::Mutex::new(None)),
        local_record_identity_cache: Arc::new(std::sync::Mutex::new(HashMap::new())),
        local_project_ids: Arc::new(std::sync::Mutex::new(Vec::new())),
        live_sessions_seeded: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        exited_history_reconciled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        peer_inventories: Arc::new(RwLock::new(HashMap::new())),
        peer_endpoints: Arc::new(RwLock::new(HashMap::new())),
        fleet_endpoints: Arc::new(RwLock::new(None)),
        fleet_endpoint_refresh_lock: Arc::new(tokio::sync::Mutex::new(())),
        own_endpoints: Arc::new(RwLock::new(None)),
        fleet_registry: crate::fleet::Registry::default(),
        fleet_session_authorization: Arc::new(RwLock::new(HashMap::new())),
        fleet_mirror: Arc::new(RwLock::new(None)),
        coordinator_placement: Arc::new(RwLock::new(None)),
        local_machine_samples: Arc::default(),
        local_window_samples: Arc::default(),
        fleet_samples: Arc::default(),
        load_governor: Arc::new(crate::governor::LoadGovernor::new()),
        isolated: true,
    }
}

#[tokio::test(flavor = "current_thread")]
async fn security_daemon_transport_rejects_rebinding_and_unauthenticated_tunnels() {
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use std::net::SocketAddr;
    use tower::ServiceExt as _;

    let _home = IsolatedHome::new();
    let machine = Arc::new(crate::machine::Machine::load_or_init().unwrap());
    for token in [None, Some("transport-test-token")] {
        let mut state = test_app_state(Arc::clone(&machine), false);
        state.token = token.map(Arc::from);
        let app = axum::Router::new()
            .route("/api/version", axum::routing::get(|| async { "ok" }))
            .layer(axum::middleware::from_fn_with_state(state, auth_middleware));
        for (host, tunneled, bearer, expected) in [
            (
                "127.0.0.1:7777",
                false,
                None,
                if token.is_some() {
                    StatusCode::UNAUTHORIZED
                } else {
                    StatusCode::OK
                },
            ),
            (
                "localhost:7777",
                false,
                None,
                if token.is_some() {
                    StatusCode::UNAUTHORIZED
                } else {
                    StatusCode::OK
                },
            ),
            (
                "[::1]:7777",
                false,
                None,
                if token.is_some() {
                    StatusCode::UNAUTHORIZED
                } else {
                    StatusCode::OK
                },
            ),
            (
                "attacker.example:7777",
                false,
                None,
                StatusCode::UNAUTHORIZED,
            ),
            (
                "localhost:7777@attacker.example",
                false,
                None,
                StatusCode::UNAUTHORIZED,
            ),
            (
                "attacker.example@localhost:7777",
                false,
                None,
                StatusCode::UNAUTHORIZED,
            ),
            ("localhost:bad", false, None, StatusCode::UNAUTHORIZED),
            ("localhost:", false, None, StatusCode::UNAUTHORIZED),
            ("localhost:65536", false, None, StatusCode::UNAUTHORIZED),
            ("127.0.0.1:7777", true, None, StatusCode::UNAUTHORIZED),
            (
                "attacker.example:7777",
                false,
                token,
                if token.is_some() {
                    StatusCode::OK
                } else {
                    StatusCode::UNAUTHORIZED
                },
            ),
            (
                "127.0.0.1:7777",
                true,
                token,
                if token.is_some() {
                    StatusCode::OK
                } else {
                    StatusCode::UNAUTHORIZED
                },
            ),
            (
                "127.0.0.1:7777",
                false,
                Some("wrong"),
                if token.is_some() {
                    StatusCode::UNAUTHORIZED
                } else {
                    StatusCode::OK
                },
            ),
        ] {
            let mut request = axum::http::Request::builder()
                .uri("/api/version")
                .header(header::HOST, host);
            if host == "attacker.example:7777" {
                request = request.header(header::ORIGIN, format!("http://{host}"));
            }
            if tunneled {
                request = request.header("x-team-machine-tunnel", "1");
            }
            if let Some(bearer) = bearer {
                request = request.header(header::AUTHORIZATION, format!("Bearer {bearer}"));
            }
            let mut request = request.body(Body::empty()).unwrap();
            request
                .extensions_mut()
                .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12345))));
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(
                response.status(),
                expected,
                "host={host} tunneled={tunneled} configured={}",
                token.is_some()
            );
        }
    }

    let peer_token = "paired-version-token";
    crate::federation::PeerRecord {
        machine_id: machine.id().to_string(),
        label: "builder-64".to_string(),
        session_prefix: machine.session_prefix().to_string(),
        pubkey: machine.keypair.public.clone(),
        token_hash: crate::federation::sha256_hex(peer_token.as_bytes()),
        token_issued_at_ms: crate::session::now_ms(),
        previous_token_hash: None,
        paired_at_ms: crate::session::now_ms(),
        encryption_enrollment: None,
    }
    .persist()
    .expect("persist peer");
    let mut state = test_app_state(Arc::clone(&machine), true);
    state.token = Some(Arc::from("coordinator-ui-bearer"));
    let app = axum::Router::new()
        .route("/api/version", axum::routing::get(|| async { "ok" }))
        .layer(axum::middleware::from_fn_with_state(state, auth_middleware));
    let signed_at_ms = crate::session::now_ms();
    let valid_sig = machine
        .keypair
        .sign(&crate::federation::hello_signing_payload(
            machine.id(),
            peer_token,
            signed_at_ms,
        ))
        .expect("sign version request");
    for (sig, expected) in [
        (valid_sig.as_str(), StatusCode::OK),
        ("Zm9yZ2Vk", StatusCode::UNAUTHORIZED),
    ] {
        let mut request = axum::http::Request::builder()
            .uri("/api/version")
            .header(header::HOST, "100.76.80.58:7777")
            .header(crate::federation::MACHINE_ID_HEADER, machine.id())
            .header(crate::federation::MACHINE_TOKEN_HEADER, peer_token)
            .header(
                crate::federation::MACHINE_SIGNED_AT_HEADER,
                signed_at_ms.to_string(),
            )
            .header(crate::federation::MACHINE_SIGNATURE_HEADER, sig)
            .body(Body::empty())
            .unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([100, 93, 167, 103], 51234))));
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected, "sig={sig}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn fleet_policy_updates_preserve_history_and_authorization() {
    use axum::body::{Body, to_bytes};
    use tower::ServiceExt as _;

    let _home = IsolatedHome::new();
    let machine = Arc::new(crate::machine::Machine::load_or_init().unwrap());
    let state = test_app_state(machine, true);
    let app = super::routed_app(&state).router.with_state(state);
    let writer = test_actor();
    let mut reader = writer.clone();
    reader
        .grants
        .retain(|grant| grant.action == "fleet.observe");
    let request = |actor, method, body: Option<serde_json::Value>| {
        axum::http::Request::builder()
            .uri("/api/fleet/policies")
            .method(method)
            .header(header::CONTENT_TYPE, "application/json")
            .extension(actor)
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
            .unwrap()
    };
    let standing = serde_json::json!({
        "id": "first", "topic": "Account exhaustion", "kind": "standing", "text": "Wait for reset."
    });
    let temporary = serde_json::json!({
        "id": "second", "topic": "Account exhaustion", "kind": "temporary", "text": "Review tonight."
    });
    let edit = serde_json::json!({
        "id": "third", "topic": "Account exhaustion", "kind": "standing", "text": "Wait one hour.", "replaces": "first"
    });
    let remove = serde_json::json!({
        "id": "fourth", "topic": "Account exhaustion", "kind": "standing", "text": "", "replaces": "third", "removed": true
    });
    let edit_temporary = serde_json::json!({
        "id": "fifth", "topic": "Account exhaustion", "kind": "temporary", "text": "Review Sunday night.", "replaces": "second"
    });
    let forbidden = app
        .clone()
        .oneshot(request(
            reader.clone(),
            Method::POST,
            Some(standing.clone()),
        ))
        .await
        .unwrap();
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    for update in [
        standing.clone(),
        temporary,
        standing,
        edit,
        remove.clone(),
        remove,
        edit_temporary,
    ] {
        let appended = app
            .clone()
            .oneshot(request(writer.clone(), Method::POST, Some(update)))
            .await
            .unwrap();
        assert_eq!(appended.status(), StatusCode::OK);
    }
    let stale = serde_json::json!({
        "id": "stale", "topic": "Account exhaustion", "kind": "standing", "text": "Wait two hours.", "replaces": "first"
    });
    let response = app
        .clone()
        .oneshot(request(writer.clone(), Method::POST, Some(stale)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let history = app
        .oneshot(request(reader, Method::GET, None))
        .await
        .unwrap();
    assert_eq!(history.status(), StatusCode::OK);
    let bytes = to_bytes(history.into_body(), 4096).await.unwrap();
    let history: Vec<crate::fleet_policies::Update> = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(history.len(), 5);
    assert_eq!(history[0].draft.text, "Wait for reset.");
    assert!(history[0].created_at_ms > 0);
    assert_eq!(history[0].author, writer.id);
    assert_eq!(
        history[1].draft.kind,
        crate::fleet_policies::Kind::Temporary
    );
    let projection = crate::fleet_policies::summary().unwrap();
    assert!(projection.standing.is_empty());
    assert_eq!(projection.temporary, vec![history[4].clone()]);
    assert_eq!(projection.recent[0], history[4]);
    assert!(history[3].draft.removed);
}

#[tokio::test(flavor = "current_thread")]
async fn messenger_service_credential_cannot_post_or_choose_human_authority() {
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use std::net::SocketAddr;
    use tower::ServiceExt as _;
    let home = IsolatedHome::new();
    let machine = Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
    let mut state = test_app_state(machine, false);
    state.token = Some(Arc::from("owner-transport-test"));
    let write = |relative: &str, body: &str| {
        let path = home.path().join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    };
    write(
        "config/permissions/messenger.yaml",
        "schema: 1\ngrants:\n  - action: session.send\n    scope: network\n  - action: session.content.read\n    scope: network\n",
    );
    write(
        "config/principals/messenger.yaml",
        &format!(
            "schema: 1\nkind: service\nsubject: messenger-bridge@{}\npermissions: global:messenger\n",
            state.machine_id
        ),
    );
    write(
        "config/principals/daemon-client.yaml",
        &format!(
            "schema: 1\nkind: service\nsubject: daemon-client@{}\npermissions: global:messenger\n",
            state.machine_id
        ),
    );
    let service_token = crate::commands::messenger_ingress::register_service_token();
    let schedule_grant = crate::scheduled_commands::messenger_execution_grant(
        "beta-metrics",
        &state.machine_id,
        tm_policy::hooks::ScheduleMessenger {
            account: "partner".into(),
            channels: vec!["CDECLARED".into()],
        },
    );
    let app = axum::Router::new()
        .route(
            "/api/messenger/accounts/{id}/post",
            axum::routing::post(super::messenger_account_post_handler),
        )
        .route(
            "/api/messenger/accounts/{id}/inbound",
            axum::routing::post(super::messenger_account_inbound_handler),
        )
        .route(
            "/api/sessions/{id}/send",
            axum::routing::post(super::send_handler),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ))
        .with_state(state);
    for path in [
        "/api/messenger/accounts/partner/post",
        "/api/sessions/target/send",
    ] {
        let response = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method(Method::POST)
                    .uri(path)
                    .header(header::AUTHORIZATION, format!("Bearer {service_token}"))
                    .header(crate::authorization::ACTOR_ID_HEADER, "owner")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"text":"must not leave the daemon"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "service escaped on {path}"
        );
    }
    let forged = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method(Method::POST)
                    .uri("/api/sessions/target/send")
                    .header(header::AUTHORIZATION, "Bearer owner-transport-test")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"text":"forged external attribution","source_session":"messenger:slack:partner"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
    assert_eq!(forged.status(), StatusCode::FORBIDDEN);
    let forged_body = axum::body::to_bytes(forged.into_body(), 4096)
        .await
        .unwrap();
    assert!(
        std::str::from_utf8(&forged_body)
            .unwrap()
            .contains("messenger source attribution is reserved for ingress")
    );
    let post = |channel: &str, token: &str| {
        axum::http::Request::builder()
            .method(Method::POST)
            .uri("/api/messenger/accounts/partner/post")
            .extension(ConnectInfo(
                "127.0.0.1:12345".parse::<SocketAddr>().unwrap(),
            ))
            .header(header::HOST, "127.0.0.1")
            .header(header::AUTHORIZATION, "Bearer owner-transport-test")
            .header(header::CONTENT_TYPE, "application/json")
            .header(crate::scheduled_commands::MESSENGER_GRANT_HEADER, token)
            .body(Body::from(
                serde_json::json!({ "channel": channel, "text": "test" }).to_string(),
            ))
            .unwrap()
    };
    let refused = app
        .clone()
        .oneshot(post("CUNDECLARED", schedule_grant.token()))
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    let refused = axum::body::to_bytes(refused.into_body(), 4096)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&refused).contains("does not cover this post"));

    let expired = post("CDECLARED", schedule_grant.token());
    drop(schedule_grant);
    let expired = app.clone().oneshot(expired).await.unwrap();
    assert_eq!(expired.status(), StatusCode::FORBIDDEN);
    let expired = axum::body::to_bytes(expired.into_body(), 4096)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&expired).contains("no active schedule messenger grant"));

    let response = app
        .oneshot(
            axum::http::Request::builder()
                .method(Method::POST)
                .uri("/api/messenger/accounts/partner/post")
                .header(header::AUTHORIZATION, "Bearer owner-transport-test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"text":"owner bearer is a service"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    assert!(
        std::str::from_utf8(&body)
            .unwrap()
            .contains("service principal cannot post")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn phone_pairing_requires_the_local_app_on_a_fresh_install() {
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use std::net::SocketAddr;
    use tower::ServiceExt as _;

    let _home = IsolatedHome::new();
    crate::commands::setup::install_principals().unwrap();
    let machine = Arc::new(crate::machine::Machine::load_or_init().unwrap());
    let mut state = test_app_state(machine, true);
    state.token = Some(Arc::from("test-only"));
    let app = super::routed_app(&state)
        .router
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ))
        .with_state(state);
    super::write_serve_info(
        &crate::paths::serve_info_path().unwrap(),
        "127.0.0.1:7777".parse().unwrap(),
        Some("test-only"),
        false,
    )
    .unwrap();
    for (peer, tunnel, expected) in [
        ("192.0.2.1:1234", false, StatusCode::FORBIDDEN),
        ("127.0.0.1:1234", true, StatusCode::FORBIDDEN),
        ("127.0.0.1:1234", false, StatusCode::ACCEPTED),
    ] {
        let mut req = axum::http::Request::post("/api/connect-profile")
            .header("authorization", "Bearer test-only")
            .header("host", "localhost:7777")
            .header("content-type", "application/json")
            .extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        if tunnel {
            req = req.header("x-team-machine-tunnel", "true");
        }
        let res = app
            .clone()
            .oneshot(req.body(Body::from(r#"{"start":false}"#)).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), expected, "{peer} tunneled={tunnel}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn http_middleware_checks_bearers_and_defers_pairing_authentication() {
    {
        use axum::body::Body;
        use tower::ServiceExt as _;

        let _home = IsolatedHome::new();
        let machine = Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
        let mut state = test_app_state(machine, true);
        state.token = Some(Arc::from("middleware-test-token"));
        let deferred = || async { StatusCode::NO_CONTENT };
        let app = axum::Router::new()
            .route("/federation", axum::routing::get(deferred))
            .route("/federation/terminal", axum::routing::get(deferred))
            .route("/pair/{token}", axum::routing::post(deferred))
            .route("/api/connect-profile", axum::routing::get(deferred))
            .route("/api/cloud/connect-profile", axum::routing::post(deferred))
            .route(
                "/api/cloud/trusted-devices",
                axum::routing::get(deferred).post(deferred),
            )
            .route(
                "/api/cloud/trusted-devices/requests/{request_id}",
                axum::routing::get(deferred),
            )
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                auth_middleware,
            ))
            .with_state(state);

        for (method, path) in [
            (Method::GET, "/federation"),
            (Method::GET, "/federation/terminal"),
            (Method::POST, "/pair/token"),
            (Method::GET, "/api/connect-profile"),
            (Method::POST, "/api/cloud/connect-profile"),
            (Method::POST, "/api/cloud/trusted-devices"),
            (Method::GET, "/api/cloud/trusted-devices/requests/request"),
        ] {
            let response = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .method(method)
                        .uri(path)
                        .body(Body::empty())
                        .expect("self-authenticated request"),
                )
                .await
                .expect("self-authenticated response");
            assert_eq!(response.status(), StatusCode::NO_CONTENT, "{path}");
        }

        let stale_carrier = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method(Method::POST)
                    .uri("/api/cloud/trusted-devices")
                    .header("x-agentbus-tunnel", "1")
                    .header(header::AUTHORIZATION, "Bearer middleware-test-token")
                    .body(Body::empty())
                    .expect("stale carrier request"),
            )
            .await
            .expect("stale carrier response");
        assert_eq!(stale_carrier.status(), StatusCode::FORBIDDEN);

        let protected = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/api/cloud/trusted-devices")
                    .body(Body::empty())
                    .expect("principal request"),
            )
            .await
            .expect("principal response");
        assert_ne!(protected.status(), StatusCode::NO_CONTENT);
    }

    {
        let _home = IsolatedHome::new();

        let machine = crate::machine::Machine::load_or_init().expect("machine");
        let initial_token = "token-initial";
        let rotated_token = "token-rotated";

        let mut peer = crate::federation::PeerRecord {
            machine_id: machine.id().to_string(),
            label: "test-peer".to_string(),
            session_prefix: machine.session_prefix().to_string(),
            pubkey: machine.keypair.public.clone(),
            token_hash: crate::federation::sha256_hex(initial_token.as_bytes()),
            token_issued_at_ms: crate::session::now_ms(),
            previous_token_hash: None,
            paired_at_ms: crate::session::now_ms(),
            encryption_enrollment: None,
        };
        peer.persist().expect("persist peer");

        peer.rotate_token(rotated_token).expect("rotate");

        let make_headers = |tok: &str| {
            let signed_at_ms = crate::session::now_ms();
            let signature = machine
                .keypair
                .sign(&crate::federation::hello_signing_payload(
                    machine.id(),
                    tok,
                    signed_at_ms,
                ))
                .expect("sign");
            let mut headers = HeaderMap::new();
            headers.insert(
                crate::federation::MACHINE_ID_HEADER,
                HeaderValue::from_str(machine.id()).unwrap(),
            );
            headers.insert(
                crate::federation::MACHINE_TOKEN_HEADER,
                HeaderValue::from_str(tok).unwrap(),
            );
            headers.insert(
                crate::federation::MACHINE_SIGNED_AT_HEADER,
                HeaderValue::from_str(&signed_at_ms.to_string()).unwrap(),
            );
            headers.insert(
                crate::federation::MACHINE_SIGNATURE_HEADER,
                HeaderValue::from_str(&signature).unwrap(),
            );
            headers
        };

        assert_eq!(
            authenticate_paired_machine_headers(&make_headers(rotated_token))
                .await
                .unwrap(),
            machine.id()
        );

        assert_eq!(
            authenticate_paired_machine_headers(&make_headers(initial_token))
                .await
                .unwrap(),
            machine.id()
        );

        assert_eq!(
            authenticate_paired_machine_headers(&make_headers("never-issued-token"))
                .await
                .unwrap_err()
                .status,
            axum::http::StatusCode::UNAUTHORIZED
        );

        let mut reloaded = crate::federation::PeerRecord::load(machine.id())
            .expect("load")
            .expect("exists");
        reloaded
            .settle_presented_token(rotated_token)
            .expect("settle");

        assert_eq!(
            authenticate_paired_machine_headers(&make_headers(rotated_token))
                .await
                .unwrap(),
            machine.id()
        );
        assert_eq!(
            authenticate_paired_machine_headers(&make_headers(initial_token))
                .await
                .unwrap_err()
                .status,
            axum::http::StatusCode::UNAUTHORIZED
        );
    }
}

/// `/zero` serves the same sessions and messages `/api/*` does, so it gets the same gate; this drives the real middleware over the real engine mount from a non-local peer.
#[tokio::test(flavor = "current_thread")]
async fn a_remote_sync_client_needs_the_bearer_and_a_holder_of_it_still_reads() {
    use axum::Router;
    use axum::body::Body;
    use tower::ServiceExt as _;

    let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();

    let machine = Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
    let mut state = test_app_state(machine, true);
    state.token = Some(Arc::from("zero-gate-token"));
    let app: Router = Router::new()
        .nest_service("/zero", state.sync_engine.router())
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ));

    let pull = |bearer: Option<&str>, peer: std::net::SocketAddr| {
        let app = app.clone();
        let mut builder = axum::http::Request::builder()
            .method("POST")
            .uri("/zero/pull")
            .header("content-type", "application/json");
        if let Some(bearer) = bearer {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {bearer}"));
        }
        let mut request: axum::http::Request<Body> = builder
            .body(Body::from(
                r#"{"clientID":"c","clientGroupID":"g","cookie":null}"#,
            ))
            .unwrap();
        request
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(peer));
        async move { app.oneshot(request).await.unwrap().status() }
    };

    // a tailnet address: the daemon binds 0.0.0.0, so this peer can reach it.
    let remote = std::net::SocketAddr::from(([100, 76, 80, 58], 51000));
    let local = std::net::SocketAddr::from(([127, 0, 0, 1], 51000));

    assert_eq!(
        pull(None, remote).await,
        axum::http::StatusCode::UNAUTHORIZED,
        "a remote client with no credential must not reach the replica"
    );
    assert_eq!(
        pull(Some("not-the-token"), remote).await,
        axum::http::StatusCode::UNAUTHORIZED,
        "nor one with the wrong credential"
    );
    assert_eq!(
        pull(Some("zero-gate-token"), remote).await,
        axum::http::StatusCode::OK,
        "the phone holds the bearer and must still sync"
    );
    assert_eq!(
        pull(None, local).await,
        axum::http::StatusCode::UNAUTHORIZED,
        "loopback alone does not authenticate a local process"
    );
    assert_eq!(
        pull(Some("zero-gate-token"), local).await,
        axum::http::StatusCode::OK,
        "an authenticated process reads /zero on the same terms as /api"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn peer_rows_survive_disconnects_and_require_current_peer_keys() {
    {
        let _home = IsolatedHome::new();
        let machine = Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
        crate::federation::PeerRecord {
            machine_id: "mc-peer-a".to_string(),
            label: "peer-a".to_string(),
            session_prefix: "pa".to_string(),
            pubkey: machine.keypair.public.clone(),
            token_hash: crate::federation::sha256_hex(b"peer-a-token"),
            token_issued_at_ms: crate::session::now_ms(),
            previous_token_hash: None,
            paired_at_ms: crate::session::now_ms(),
            encryption_enrollment: None,
        }
        .persist()
        .expect("persist peer");

        let coordinator = test_app_state(Arc::clone(&machine), true);
        let placeholder = |reported: bool| crate::serve::PeerInventory {
            projects: Vec::new(),
            worktrees: Vec::new(),
            agent_catalogs: Some(Vec::new()),
            fleet_configuration: None,
            catalogs_digest: None,
            reported,
            read_error: None,
            refreshed_at: std::time::Instant::now(),
        };
        assert_eq!(
            crate::serve::unreported_peers(&coordinator).await,
            ["mc-peer-a"],
            "a freshly started coordinator has heard from no peer, so it keeps their rows"
        );
        coordinator
            .peer_inventories
            .write()
            .await
            .insert("mc-peer-a".to_string(), placeholder(false));
        assert_eq!(
            crate::serve::unreported_peers(&coordinator).await,
            ["mc-peer-a"],
            "a failed first request leaves an empty placeholder, which is not a report"
        );
        coordinator
            .peer_inventories
            .write()
            .await
            .insert("mc-peer-a".to_string(), placeholder(true));
        assert!(
            crate::serve::unreported_peers(&coordinator)
                .await
                .is_empty()
        );

        let participant = test_app_state(machine, false);
        assert!(
            crate::serve::unreported_peers(&participant)
                .await
                .is_empty(),
            "a participant derives no peer rows, so it preserves none"
        );
    }

    {
        let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();

        let machine = Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
        let state = test_app_state(machine, true);
        let (first_tx, _first_rx) = tokio::sync::mpsc::channel(1);
        let first = Arc::new(crate::federation::PeerFanout::new(
            "mc-peer".to_string(),
            "p".to_string(),
            "peer".to_string(),
            Some("0.1.0".to_string()),
            crate::federation::PeerHealth::default(),
            crate::federation::FedEventSeqMode::RawEventLine,
            first_tx,
        ));
        let (second_tx, _second_rx) = tokio::sync::mpsc::channel(1);
        let second = Arc::new(crate::federation::PeerFanout::new(
            "mc-peer".to_string(),
            "p".to_string(),
            "peer".to_string(),
            Some("0.1.0".to_string()),
            crate::federation::PeerHealth::default(),
            crate::federation::FedEventSeqMode::RawEventLine,
            second_tx,
        ));

        assert!(
            register_peer_connection(&state, Arc::clone(&first), HashMap::new())
                .await
                .is_none()
        );
        assert!(peer_connection_is_current(&state, &first).await);
        assert!(
            register_peer_connection(&state, Arc::clone(&second), HashMap::new())
                .await
                .is_some()
        );
        assert!(!peer_connection_is_current(&state, &first).await);
        assert!(peer_connection_is_current(&state, &second).await);

        let (stale_ack_tx, stale_ack_rx) = tokio::sync::oneshot::channel();
        first
            .pending
            .lock()
            .await
            .insert("stale-request".to_string(), stale_ack_tx);

        assert!(
            !deregister_peer_connection(&state, &first).await,
            "stale connection must not remove the replacement"
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), stale_ack_rx)
                .await
                .expect("stale connection teardown must release pending requests")
                .is_err(),
            "stale connection teardown must drop pending acknowledgements"
        );
        {
            let peers = state.peers.read().await;
            assert!(
                peers
                    .get("mc-peer")
                    .is_some_and(|current| Arc::ptr_eq(current, &second)),
                "replacement connection should remain registered"
            );
        }

        let (current_ack_tx, current_ack_rx) = tokio::sync::oneshot::channel();
        second
            .pending
            .lock()
            .await
            .insert("current-request".to_string(), current_ack_tx);
        assert!(deregister_peer_connection(&state, &second).await);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), current_ack_rx)
                .await
                .expect("current connection teardown must release pending requests")
                .is_err(),
            "current connection teardown must drop pending acknowledgements"
        );
        assert!(state.peers.read().await.get("mc-peer").is_none());
    }

    {
        let _home = IsolatedHome::new();
        let machine =
            std::sync::Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
        let state = test_app_state(machine, true);
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let peer = std::sync::Arc::new(crate::federation::PeerFanout::new(
            "mc-peer".to_string(),
            "r".to_string(),
            "primary-64".to_string(),
            Some("0.1.0".to_string()),
            crate::federation::PeerHealth::default(),
            crate::federation::FedEventSeqMode::RawEventLine,
            tx,
        ));
        let mut parent = session_record();
        parent.id = "flap-parent".to_string();
        let mut child = session_record();
        child.id = "flap-child".to_string();
        child.parent_id = Some("flap-parent".to_string());
        peer.sessions
            .write()
            .await
            .insert(parent.id.clone(), parent);
        peer.sessions.write().await.insert(child.id.clone(), child);
        register_peer_connection(&state, std::sync::Arc::clone(&peer), HashMap::new()).await;

        let live_ids = |mirrored: &[SessionRecord]| {
            mirrored
                .iter()
                .map(|record| record.id.clone())
                .collect::<Vec<_>>()
        };
        assert!(
            live_ids(&super::peer_sessions_for_zero_mirror(&state).await)
                .contains(&"flap-child".to_string())
        );

        peer.close_connection().await;
        assert!(
            !peer.is_online(),
            "the fixture must actually read as offline"
        );

        let mirrored = super::peer_sessions_for_zero_mirror(&state).await;
        let child = mirrored
            .iter()
            .find(|record| record.id == "flap-child")
            .expect("an offline peer's rows stay mirrored");
        assert!(
            matches!(child.state, State::Running),
            "last-known live state survives the stall, got {:?}",
            child.state
        );
        assert_eq!(
            child.parent_id.as_deref(),
            Some("flap-parent"),
            "the parent link survives with it, so the tree does not flatten"
        );
        assert_eq!(
            child.machine_id.as_deref(),
            Some("mc-peer"),
            "retained rows keep their owner so reads still route at the machine"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn paired_machine_terminal_headers_require_the_pinned_key_and_current_bearer() {
    let _home = IsolatedHome::new();

    let machine = crate::machine::Machine::load_or_init().expect("machine");
    let token = "paired-machine-terminal-token";
    crate::federation::PeerRecord {
        machine_id: machine.id().to_string(),
        label: "air-test".to_string(),
        session_prefix: machine.session_prefix().to_string(),
        pubkey: machine.keypair.public.clone(),
        token_hash: crate::federation::sha256_hex(token.as_bytes()),
        token_issued_at_ms: crate::session::now_ms(),
        previous_token_hash: None,
        paired_at_ms: crate::session::now_ms(),
        encryption_enrollment: None,
    }
    .persist()
    .expect("persist peer");

    let signed_at_ms = crate::session::now_ms();
    let signature = machine
        .keypair
        .sign(&crate::federation::hello_signing_payload(
            machine.id(),
            token,
            signed_at_ms,
        ))
        .expect("sign terminal credential");
    let headers = |signature: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(
            crate::federation::MACHINE_ID_HEADER,
            HeaderValue::from_str(machine.id()).unwrap(),
        );
        headers.insert(
            crate::federation::MACHINE_TOKEN_HEADER,
            HeaderValue::from_static(token),
        );
        headers.insert(
            crate::federation::MACHINE_SIGNED_AT_HEADER,
            HeaderValue::from_str(&signed_at_ms.to_string()).unwrap(),
        );
        headers.insert(
            crate::federation::MACHINE_SIGNATURE_HEADER,
            HeaderValue::from_str(signature).unwrap(),
        );
        headers
    };

    assert_eq!(
        authenticate_paired_machine_headers(&headers(&signature))
            .await
            .unwrap(),
        machine.id()
    );
    assert_eq!(
        authenticate_paired_machine_headers(&headers("Zm9yZ2Vk"))
            .await
            .unwrap_err()
            .status,
        axum::http::StatusCode::UNAUTHORIZED
    );

    let state = test_app_state(Arc::new(machine.clone()), true);
    let mut with_origin = headers(&signature);
    let proof = crate::authorization::cli_origin_proof(&machine.keypair, "resume").unwrap();
    with_origin.insert(
        crate::authorization::CLI_ORIGIN_HEADER,
        HeaderValue::from_str(&format!("{proof}forged")).unwrap(),
    );
    assert!(
        crate::serve::request_actor(&state, &with_origin)
            .await
            .is_err()
    );
    with_origin.insert(
        crate::authorization::CLI_ORIGIN_HEADER,
        HeaderValue::from_str(&proof).unwrap(),
    );
    let person = crate::serve::request_actor(&state, &with_origin)
        .await
        .unwrap();
    assert!(person.launch_kind().is_human());
    assert_eq!(person.machine_id.as_deref(), Some(machine.id()));
    let service = crate::serve::request_actor(&state, &headers(&signature))
        .await
        .unwrap();
    assert!(!service.launch_kind().is_human());
}

fn spawn_test_peer() -> Arc<crate::federation::PeerFanout> {
    spawn_test_peer_for("mc-owner")
}

fn spawn_test_peer_for(machine_id: &str) -> Arc<crate::federation::PeerFanout> {
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    Arc::new(crate::federation::PeerFanout::new(
        machine_id.to_string(),
        "r".to_string(),
        machine_id.to_string(),
        Some("0.1.0".to_string()),
        crate::federation::PeerHealth::default(),
        crate::federation::FedEventSeqMode::RawEventLine,
        tx,
    ))
}

fn mirror_record(id: &str, slug: Option<&str>) -> SessionRecord {
    SessionRecord {
        tier_authority: None,
        id: id.to_string(),
        slug: slug.map(str::to_string),
        ..session_record()
    }
}

fn coordinator_state() -> AppState {
    test_app_state(
        Arc::new(crate::machine::Machine::load_or_init().expect("machine")),
        true,
    )
}

#[tokio::test(flavor = "current_thread")]
async fn lineage_response_keeps_fleet_rows_and_requires_observe() {
    let _home = IsolatedHome::new();
    let state = coordinator_state();
    let mut local = mirror_record("p101", None);
    local.pid = 0;
    local.socket_path = crate::paths::socket_path(&local.id).unwrap();
    let server = crate::test_env::live_socket(&local.socket_path);
    crate::session::write_record(&local).unwrap();
    let peer = spawn_test_peer();
    let mut child = mirror_record("r102", None);
    child.parent_id = Some("p-old".into());
    let mut exited = mirror_record("r103", None);
    exited.state = State::Exited;
    for record in [child, exited] {
        peer.sessions
            .write()
            .await
            .insert(record.id.clone(), record);
    }
    state
        .peers
        .write()
        .await
        .insert(peer.machine_id.clone(), peer);
    let query = |lineage| {
        serde_json::from_value(json!({"all": true, "ended": false, "lineage": lineage})).unwrap()
    };
    let full = super::sessions_handler(
        axum::extract::State(state.clone()),
        axum::Extension(test_actor()),
        axum::extract::Query(query(false)),
    )
    .await
    .unwrap()
    .0;
    let narrow = super::sessions_handler(
        axum::extract::State(state.clone()),
        axum::Extension(test_actor()),
        axum::extract::Query(query(true)),
    )
    .await
    .unwrap()
    .0;
    crate::test_env::close_socket(&local.socket_path);
    server.join().unwrap();
    let full: serde_json::Value = serde_json::from_slice(&full).unwrap();
    let narrow: serde_json::Value = serde_json::from_slice(&narrow).unwrap();
    let fields = |rows: &serde_json::Value| {
        let mut rows = rows
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["id"].clone(),
                    row["parent_id"].clone(),
                    row["state"].clone(),
                    row["live"].clone(),
                )
            })
            .collect::<Vec<_>>();
        rows.sort_by_key(|row| row.0.as_str().unwrap().to_string());
        rows
    };
    assert_eq!(fields(&full), fields(&narrow));
    assert_eq!(narrow.as_array().unwrap().len(), 2);
    assert!(
        narrow
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row.as_object().unwrap().len() == 4 && row["live"] == true)
    );
    let mut unauthorized = test_actor();
    unauthorized.grants.clear();
    assert!(
        super::sessions_handler(
            axum::extract::State(state),
            axum::Extension(unauthorized),
            axum::extract::Query(query(true)),
        )
        .await
        .is_err()
    );
}

fn origin_probe_actor(
    kind: crate::authorization::ActorKind,
    id: &str,
    machine: Option<&str>,
) -> crate::authorization::Actor {
    crate::authorization::Actor {
        reply_source_session: None,
        claim_version: crate::authorization::ACTOR_CLAIM_VERSION,
        permission_profile: None,
        large_model: false,
        kind,
        id: id.to_string(),
        grants: Vec::new(),
        issued_at_ms: 1,
        expires_at_ms: u64::MAX,
        machine_id: machine.map(str::to_string),
        project_id: None,
        parent_id: None,
        team_run_id: None,
    }
}

fn origin_probe_spec(spawner_id: Option<&str>, agent: bool) -> crate::federation::SpawnSpec {
    crate::federation::SpawnSpec {
        launch: crate::commands::spawn::LaunchSpec {
            agent: agent.then(|| "project:agent".to_string()),
            options: std::collections::BTreeMap::new(),
            in_place: true,
            ..Default::default()
        },
        early_receipt: false,
        carried_files: Vec::new(),
        carried_paths: Vec::new(),
        actor: origin_probe_actor(crate::authorization::ActorKind::Service, "probe", None),
        cwd: None,
        parent_id: None,
        spawner_id: spawner_id.map(str::to_string),
        privilege_origin: None,
        adopt_session_id: None,
        command: vec!["/bin/sh".to_string(), "-c".to_string(), "true".to_string()],
        inline_mode: None,
        inline_capture_provider_raw: None,
        sidecars_off: true,
        finish_notice_muted: true,
        lifecycle_managed: false,
        env: std::collections::BTreeMap::new(),
        source_blocked_models: Vec::new(),
        source_tier_rules: Vec::new(),
        source_tier_sizes: Vec::new(),
        source_tier_caller_size: None,
        source_home: None,
        project: None,
        cwd_implicit: false,
        exec_explicit_cwd: false,
        stdin_b64: None,
        pty_raw_output: false,
        task_record: None,
        launch_token: None,
    }
}

const FINISHED_RESUME_TEST_HOOK: &str = r#"hooks:
  - id: resume-policy
    "on": session.resume.before
    required: true
    run:
      - /bin/sh
      - -c
      - |
        payload=$(cat)
        case "$payload" in
          *'"is_human":false'*) printf '%s' '{"decision":"block","say":"session is finished"}' ;;
        esac
"#;

#[tokio::test]
async fn security_finished_resume_requires_approved_device_or_attested_human() {
    use crate::cloud_devices::{self, DeviceRequestProof};
    use crate::cloud_launch_authority::{CloudLaunchAuthority, LaunchOperation};
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

    use tower::ServiceExt as _;

    let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();
    let (target, source) = cloud_proof_test_machines();
    let now = crate::session::now_ms();
    let config: [(&str, String); 7] = [
        ("config/hooks.yaml", FINISHED_RESUME_TEST_HOOK.into()),
        (
            "config/permissions/resume.yaml",
            "schema: 1\ngrants:\n  - action: session.stop\n    scope: network\n".into(),
        ),
        (
            "config/principals/phone.yaml",
            "schema: 1\nkind: human_device\nsubject: phone-1\npermissions: global:resume\n".into(),
        ),
        (
            "config/principals/local.yaml",
            "schema: 1\nkind: local_cli\npermissions: global:resume\n".into(),
        ),
        (
            "config/principals/transport.yaml",
            format!(
                "schema: 1\nkind: service\nsubject: daemon-client@{}\npermissions: global:resume\n",
                target.id()
            ),
        ),
        (
            "config/principals/source.yaml",
            format!(
                "schema: 1\nkind: service\nsubject: {}\npermissions: global:resume\n",
                source.id()
            ),
        ),
        (
            "cloud-control/expected-phone.json",
            json!({"version": 1, "network_id": "net-fixture", "device_id": "phone-1"}).to_string(),
        ),
    ];
    for (path, contents) in config {
        let path = home.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }
    std::fs::set_permissions(
        home.join("cloud-control/expected-phone.json"),
        <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o600),
    )
    .unwrap();
    std::fs::set_permissions(
        home.join("cloud-control"),
        <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
    )
    .unwrap();
    let device_public = x25519_dalek::x25519([9; 32], x25519_dalek::X25519_BASEPOINT_BYTES);
    let pending = cloud_devices::register(
        cloud_devices::RegisterTrustedDeviceV1 {
            version: 1,
            network_id: "net-fixture".into(),
            device_id: "phone-1".into(),
            recipient: cloud_devices::TrustedDeviceRecipientV1 {
                version: 1,
                algorithm: "X25519".into(),
                public_key: URL_SAFE_NO_PAD.encode(device_public),
                key_fingerprint: URL_SAFE_NO_PAD.encode(crate::crypto::sha256(device_public)),
            },
        },
        now,
    )
    .unwrap();
    let cloud_devices::DeviceRecord::Pending(pending) = pending else {
        panic!("pending approval")
    };
    cloud_devices::approve(&pending.request_id, now).unwrap();
    let mut record = session_record();
    record.id = "d101".into();
    record.machine_id = Some(target.id().into());
    record.headless = true;
    record.cwd = home.display().to_string();
    record.finished_at_ms = Some(now);
    record.harness_session_id = Some("native-conversation-fixture".into());
    crate::session::write_record(&record).unwrap();
    let mut state = test_app_state(Arc::new(target.clone()), true);
    state.token = Some(Arc::from("resume-transport"));
    let app = axum::Router::new()
        .route(
            "/api/sessions/{id}/resume",
            axum::routing::post(super::respawn_session_handler),
        )
        .route(
            "/api/sessions/{id}/respawn",
            axum::routing::post(super::respawn_session_handler),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ))
        .with_state(state);
    let path = "/api/sessions/d101/resume";
    let body = r#"{"request_id":"resume-fixture","resume":true,"resume_mode":"check"}"#;
    let request = |path: &str, body: &str| {
        axum::http::Request::builder()
            .method(Method::POST)
            .uri(path)
            .header(header::AUTHORIZATION, "Bearer resume-transport")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-team-machine-client", "gui")
            .body(axum::body::Body::from(body.to_owned()))
            .unwrap()
    };
    let unsigned = app.clone().oneshot(request(path, body)).await.unwrap();
    let status = unsigned.status();
    let error = axum::body::to_bytes(unsigned.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "{}",
        String::from_utf8_lossy(&error)
    );
    assert!(String::from_utf8_lossy(&error).contains("finished"));
    let machine_public = x25519_dalek::x25519(
        target.encryption_private_key().unwrap().unwrap(),
        x25519_dalek::X25519_BASEPOINT_BYTES,
    );
    let shared = x25519_dalek::x25519([9; 32], machine_public);
    let proof = |signed_at_ms, context: Vec<u8>| {
        URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&DeviceRequestProof {
                version: 1,
                device_id: "phone-1".into(),
                signed_at_ms,
                proof: URL_SAFE_NO_PAD.encode(cloud_devices::hmac_sha256(&shared, &context)),
            })
            .unwrap(),
        )
    };
    let valid = proof(
        now,
        cloud_devices::device_request_context(
            target.id(),
            "phone-1",
            now,
            "POST",
            path,
            body.as_bytes(),
        ),
    );
    for (route, payload, signed, expected) in [
        (path, body, valid.clone(), StatusCode::OK),
        (
            "/api/sessions/d101/respawn",
            body,
            valid.clone(),
            StatusCode::UNAUTHORIZED,
        ),
        (
            path,
            r#"{"request_id":"altered","resume":true,"resume_mode":"check"}"#,
            valid.clone(),
            StatusCode::UNAUTHORIZED,
        ),
        (
            path,
            body,
            proof(
                now,
                cloud_devices::device_proof_context(target.id(), "phone-1", now),
            ),
            StatusCode::UNAUTHORIZED,
        ),
        (
            path,
            body,
            proof(
                now - 600_000,
                cloud_devices::device_request_context(
                    target.id(),
                    "phone-1",
                    now - 600_000,
                    "POST",
                    path,
                    body.as_bytes(),
                ),
            ),
            StatusCode::UNAUTHORIZED,
        ),
    ] {
        let mut req = request(route, payload);
        req.headers_mut().insert(
            cloud_devices::DEVICE_REQUEST_HEADER,
            signed.parse().unwrap(),
        );
        let response = app.clone().oneshot(req).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(status, expected, "{}", String::from_utf8_lossy(&bytes));
        if status == StatusCode::OK {
            let result: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(result["new_id"], record.id);
            assert_eq!(result["resumed"], false);
            assert!(result["resume_check"].is_object());
        }
    }
    let writer = crate::cloud_outbox::sidecar_token().unwrap();
    let typed = serde_json::from_str(body).unwrap();
    let digest = super::respawn_authority_digest(&record.id, &typed).unwrap();
    let mut device = super::configured_principal_actor(
        crate::config_engine::PrincipalKind::HumanDevice,
        "phone-1",
        now,
    )
    .unwrap();
    device.machine_id = Some(source.id().into());
    let mut service = device.clone();
    service.kind = crate::authorization::ActorKind::Service;
    let mut agent = device.clone();
    agent.kind = crate::authorization::ActorKind::AgentSession;
    let mut source_state = test_app_state(Arc::new(source.clone()), false);
    source_state.token = Some(Arc::from("resume-transport"));
    let mut cli_request = request(path, body);
    cli_request.headers_mut().insert(
        crate::authorization::CLI_ORIGIN_HEADER,
        crate::authorization::cli_origin_proof(&source.keypair, "resume")
            .unwrap()
            .parse()
            .unwrap(),
    );
    let cli = super::request_actor(&source_state, cli_request.headers())
        .await
        .unwrap();
    for (actor, expected) in [
        (device, StatusCode::OK),
        (cli, StatusCode::OK),
        (service, StatusCode::BAD_REQUEST),
        (agent, StatusCode::BAD_REQUEST),
    ] {
        let origin = CloudLaunchAuthority::mint_body(
            &source,
            target.id(),
            "resume-fixture",
            LaunchOperation::Respawn,
            &actor,
            digest.clone(),
            now,
        )
        .unwrap();
        for (payload, status) in [
            (body, expected),
            (
                r#"{"request_id":"changed","resume":true,"resume_mode":"check"}"#,
                StatusCode::UNAUTHORIZED,
            ),
        ] {
            let mut req = request(path, payload);
            req.headers_mut()
                .insert("x-team-machine-cloud-writer", writer.parse().unwrap());
            req.headers_mut()
                .insert("x-team-machine-cloud-device", source.id().parse().unwrap());
            req.headers_mut().insert(
                crate::cloud_launch_authority::RESPAWN_HEADER,
                origin.parse().unwrap(),
            );
            let response = app.clone().oneshot(req).await.unwrap();
            let actual = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(actual, status, "{}", String::from_utf8_lossy(&bytes));
        }
    }
    cloud_devices::revoke("phone-1", now).unwrap();
    let mut req = request(path, body);
    req.headers_mut()
        .insert(cloud_devices::DEVICE_REQUEST_HEADER, valid.parse().unwrap());
    assert_eq!(
        app.oneshot(req).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let after = crate::session::load_record_readonly(&record.id).unwrap();
    assert_eq!(after.finished_at_ms, record.finished_at_ms);
    assert_eq!(after.harness_session_id, record.harness_session_id);
}

#[tokio::test]
async fn direct_paired_device_enrolls_via_nonce_and_resumes_finished_session() {
    use crate::cloud_devices::{self, DeviceRequestProof};
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use tower::ServiceExt as _;

    let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();
    let (target, _) = cloud_proof_test_machines();
    let now = crate::session::now_ms();
    for (path, contents) in [
        ("config/hooks.yaml", FINISHED_RESUME_TEST_HOOK.into()),
        (
            "config/permissions/resume.yaml",
            "schema: 1\ngrants:\n  - action: session.stop\n    scope: network\n".to_string(),
        ),
        (
            "config/principals/transport.yaml",
            format!(
                "schema: 1\nkind: service\nsubject: daemon-client@{}\npermissions: global:resume\n",
                target.id()
            ),
        ),
    ] {
        let path = home.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }
    let mut record = session_record();
    record.id = "d102".into();
    record.machine_id = Some(target.id().into());
    record.headless = true;
    record.cwd = home.display().to_string();
    record.finished_at_ms = Some(now);
    record.harness_session_id = Some("native-conversation-direct".into());
    crate::session::write_record(&record).unwrap();

    let mut state = test_app_state(Arc::new(target.clone()), true);
    state.token = Some(Arc::from("direct-bearer"));
    let app = axum::Router::new()
        .route(
            "/api/cloud/trusted-devices",
            axum::routing::post(super::cloud_register_trusted_device_handler),
        )
        .route(
            "/api/sessions/{id}/resume",
            axum::routing::post(super::respawn_session_handler),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ))
        .with_state(state);

    let device_private = [13u8; 32];
    let device_public = x25519_dalek::x25519(device_private, x25519_dalek::X25519_BASEPOINT_BYTES);
    let nonce = cloud_devices::arm_direct_pairing_nonce(now).unwrap();
    let enroll_body = json!({
        "version": 1,
        "network_id": cloud_devices::DIRECT_NETWORK_ID,
        "device_id": "direct-sim-1",
        "recipient": {
            "version": 1,
            "algorithm": "X25519",
            "public_key": URL_SAFE_NO_PAD.encode(device_public),
            "key_fingerprint": URL_SAFE_NO_PAD.encode(crate::crypto::sha256(device_public)),
        }
    })
    .to_string();
    let enroll_res = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method(Method::POST)
                .uri("/api/cloud/trusted-devices")
                .header(header::AUTHORIZATION, "Bearer direct-bearer")
                .header(header::CONTENT_TYPE, "application/json")
                .header(cloud_devices::PAIRING_NONCE_HEADER, nonce.as_str())
                .body(axum::body::Body::from(enroll_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(enroll_res.status(), StatusCode::OK);

    let path = "/api/sessions/d102/resume";
    let body = r#"{"request_id":"direct-resume-1","resume":true,"resume_mode":"check"}"#;
    let unsigned = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method(Method::POST)
                .uri(path)
                .header(header::AUTHORIZATION, "Bearer direct-bearer")
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-team-machine-client", "gui")
                .body(axum::body::Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = unsigned.status();
    let error = axum::body::to_bytes(unsigned.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "{}",
        String::from_utf8_lossy(&error)
    );
    assert!(String::from_utf8_lossy(&error).contains("finished"));

    let machine_public = x25519_dalek::x25519(
        target.encryption_private_key().unwrap().unwrap(),
        x25519_dalek::X25519_BASEPOINT_BYTES,
    );
    let shared = x25519_dalek::x25519(device_private, machine_public);
    let context = cloud_devices::device_request_context(
        target.id(),
        "direct-sim-1",
        now,
        "POST",
        path,
        body.as_bytes(),
    );
    let signed = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&DeviceRequestProof {
            version: 1,
            device_id: "direct-sim-1".into(),
            signed_at_ms: now,
            proof: URL_SAFE_NO_PAD.encode(cloud_devices::hmac_sha256(&shared, &context)),
        })
        .unwrap(),
    );
    let ok = app
        .oneshot(
            axum::http::Request::builder()
                .method(Method::POST)
                .uri(path)
                .header(header::AUTHORIZATION, "Bearer direct-bearer")
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-team-machine-client", "gui")
                .header(cloud_devices::DEVICE_REQUEST_HEADER, signed.as_str())
                .body(axum::body::Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = ok.status();
    let bytes = axum::body::to_bytes(ok.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
}

fn cloud_proof_test_machines() -> (crate::machine::Machine, crate::machine::Machine) {
    use crate::federation;
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let mut target = crate::machine::Machine::load_or_init().unwrap();
    target.begin_encryption_enrollment().unwrap();
    let mut source = target.clone();
    source.id = "mc-cloud-source".into();
    source.encryption_keypair = Some(crate::machine::EncryptionKeypair {
        version: 1,
        algorithm: crate::machine::EncryptionKeyAlgorithm::X25519,
        public_key: URL_SAFE_NO_PAD.encode(x25519_dalek::x25519(
            [17; 32],
            x25519_dalek::X25519_BASEPOINT_BYTES,
        )),
        private_key: URL_SAFE_NO_PAD.encode([17; 32]),
    });
    let peer = federation::PeerRecord {
        machine_id: source.id.clone(),
        label: source.label.clone(),
        session_prefix: "test".into(),
        pubkey: source.keypair.public.clone(),
        token_hash: "fixture".into(),
        token_issued_at_ms: 1,
        previous_token_hash: None,
        paired_at_ms: 1,
        encryption_enrollment: Some(Box::new(federation::EncryptionEnrollmentRecordV1 {
            version: 1,
            request_id: "fixture".into(),
            algorithm: crate::machine::EncryptionKeyAlgorithm::X25519,
            public_key: source
                .encryption_keypair
                .as_ref()
                .unwrap()
                .public_key
                .clone(),
            current_epoch: None,
            state: federation::EncryptionEnrollmentState::Pending,
            pairing_challenge: "fixture".into(),
            identity_signature: "fixture".into(),
        })),
    };
    peer.persist().unwrap();
    crate::cloud_fleet::coordinator_snapshot("net-fixture", crate::session::now_ms()).unwrap();
    (target, source)
}

#[test]
fn messenger_fleet_post_binds_live_origin_to_account_channel_and_body() {
    use crate::cloud_launch_authority::{CloudLaunchAuthority, LaunchOperation};
    use crate::commands::messenger_ingress::{MessengerPostRequest, prepare_post};
    let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();
    let (target, source) = cloud_proof_test_machines();
    let mut caller = test_actor();
    caller.kind = crate::authorization::ActorKind::AgentSession;
    caller.id = "s101".into();
    caller.machine_id = Some(source.id().into());
    let account = "fixture";
    crate::paths::atomic_write_json_private(&home.path().join("messenger.json"), &serde_json::json!({
        "version":1, "accounts":[{"platform":"slack","id":account,"teamId":"TTEST",
        "botToken":"xoxb-test","appToken":"xapp-test","session":"global:inbox","allowChannelPosts":false,
        "channelAgents":{"CTEST":[{"session":"s101","postFrom":source.id(),"allowChannelPosts":true}]}}]
    })).unwrap();
    let mut body: MessengerPostRequest = serde_json::from_value(serde_json::json!({
        "channel":"CTEST","thread":"100.101","text":"fixture"
    }))
    .unwrap();
    let now = crate::session::now_ms();
    let op = LaunchOperation::MessengerPost;
    let digest = super::post_digest(&body).unwrap();
    let proof = CloudLaunchAuthority::mint_body(
        &source,
        target.id(),
        account,
        op,
        &caller,
        digest.clone(),
        now,
    )
    .unwrap();
    let proof = CloudLaunchAuthority::decode(&proof).unwrap();
    let actor = proof
        .verify_body(&target, source.id(), account, op, &digest, now)
        .unwrap();
    assert_eq!(
        prepare_post(account, target.id(), &actor, &body)
            .unwrap()
            .session_id(),
        Some(caller.id.as_str())
    );
    assert!(
        proof
            .verify_body(&target, source.id(), "other", op, &digest, now)
            .is_err()
    );
    assert!(
        proof
            .verify_body(&target, source.id(), account, op, &digest, now + 30_001)
            .is_err()
    );
    caller.machine_id = Some(target.id().into());
    assert!(prepare_post(account, target.id(), &caller, &body).is_err());
    caller.machine_id = actor.machine_id.clone();
    caller.id = "s102".into();
    assert!(prepare_post(account, target.id(), &caller, &body).is_err());
    body.channel = Some("COTHER".into());
    assert!(
        proof
            .verify_body(
                &target,
                source.id(),
                account,
                op,
                &super::post_digest(&body).unwrap(),
                now
            )
            .is_err()
    );
    assert!(prepare_post(account, target.id(), &actor, &body).is_err());
}

#[tokio::test]
async fn cloud_request_proofs_preserve_the_real_actor_and_route() {
    {
        use crate::authorization::{Action, Resource};
        use crate::cloud_launch_authority::{CloudLaunchAuthority, LaunchOperation};
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

        use tower::ServiceExt;
        let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();
        let (target, source) = cloud_proof_test_machines();
        let mut state = test_app_state(Arc::new(target.clone()), true);
        state.token = Some(Arc::from("cloud-transport-test"));
        let mut caller = test_actor();
        caller.kind = crate::authorization::ActorKind::AgentSession;
        caller.id = "s101".into();
        caller.machine_id = Some(source.id().into());
        let resource = Resource::machine(target.id());
        for action in [Action::FleetObserve, Action::SessionSpawn] {
            super::require_actor(&caller, action, &resource).unwrap();
        }
        let writer = crate::cloud_outbox::sidecar_token().unwrap();
        let app = axum::Router::new()
            .route(
                "/api/fleet/launch-lookup",
                axum::routing::get(super::local_launch_lookup_handler),
            )
            .route(
                "/api/fleet/launch-settle",
                axum::routing::post(super::local_launch_settle_handler),
            )
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                auth_middleware,
            ))
            .with_state(state.clone());
        for (method, path, body) in [
            (
                Method::GET,
                "/api/fleet/launch-lookup?launch_token=lt-authority-fixture",
                "",
            ),
            (
                Method::POST,
                "/api/fleet/launch-settle",
                r#"{"launch_token":"lt-authority-fixture"}"#,
            ),
        ] {
            let response = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .method(method)
                        .uri(path)
                        .header("x-team-machine-cloud-writer", &writer)
                        .header(header::AUTHORIZATION, "Bearer cloud-transport-test")
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            assert!(
                String::from_utf8_lossy(&bytes).contains(&format!("cloud-writer@{}", target.id()))
            );
        }
        assert!(
            crate::launch_attempt::peek("lt-authority-fixture")
                .unwrap()
                .is_none()
        );
        let now = crate::session::now_ms();
        let fingerprint = URL_SAFE_NO_PAD.encode(crate::crypto::sha256(
            crate::cloud_spawn_privilege::machine_key(source.id()).unwrap(),
        ));
        let mint = |caller: &crate::authorization::Actor, token, operation, now| {
            CloudLaunchAuthority::mint(
                &source,
                target.id(),
                token,
                operation,
                caller,
                now + 30_000,
                now,
            )
        };
        let lookup = mint(
            &caller,
            "lt-authority-fixture",
            LaunchOperation::Lookup,
            now,
        )
        .unwrap();
        let settle = mint(
            &caller,
            "lt-authority-fixture",
            LaunchOperation::Settle,
            now,
        )
        .unwrap();
        let request = |operation: LaunchOperation,
                       token: &str,
                       proof: &str,
                       fingerprint: &str,
                       writer: &str| {
            let (method, path, body) = match operation {
                LaunchOperation::Spawn
                | LaunchOperation::Respawn
                | LaunchOperation::MessengerPost => {
                    unreachable!("launch carries a signed body")
                }
                LaunchOperation::Lookup => (
                    Method::GET,
                    format!("/api/fleet/launch-lookup?launch_token={token}"),
                    String::new(),
                ),
                LaunchOperation::Settle => (
                    Method::POST,
                    "/api/fleet/launch-settle".into(),
                    json!({"launch_token": token}).to_string(),
                ),
            };
            axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header("x-team-machine-cloud-writer", writer)
                .header(header::AUTHORIZATION, "Bearer cloud-transport-test")
                .header("x-team-machine-authorized-device", fingerprint)
                .header(crate::cloud_content_reader::HEADER, proof)
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body))
                .unwrap()
        };
        let response = app
            .clone()
            .oneshot(request(
                LaunchOperation::Lookup,
                "lt-authority-fixture",
                &lookup,
                &fingerprint,
                &writer,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["found"], false);
        assert_ne!(body["settled_absent"], true);
        assert!(
            crate::launch_attempt::peek("lt-authority-fixture")
                .unwrap()
                .is_none()
        );
        let narrowed = CloudLaunchAuthority::decode(&lookup)
            .unwrap()
            .verify(
                &target,
                &fingerprint,
                "lt-authority-fixture",
                LaunchOperation::Lookup,
                now,
            )
            .unwrap();
        assert_eq!(narrowed.id, caller.id);
        assert_eq!(narrowed.kind, caller.kind);
        assert_eq!(narrowed.machine_id, caller.machine_id);
        assert_eq!(narrowed.grants.len(), 1);
        assert_eq!(narrowed.grants[0].action, Action::FleetObserve.as_str());
        let mut denied = caller.clone();
        denied.grants.clear();
        assert!(mint(&denied, "lt-authority-denied", LaunchOperation::Lookup, now).is_err());
        let mut observer = caller.clone();
        observer
            .grants
            .retain(|grant| grant.action == Action::FleetObserve.as_str());
        assert!(
            mint(
                &observer,
                "lt-authority-denied",
                LaunchOperation::Settle,
                now
            )
            .is_err()
        );
        let expired = mint(
            &caller,
            "lt-authority-fixture",
            LaunchOperation::Lookup,
            now - 60_000,
        )
        .unwrap();
        let mut forged: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(&lookup).unwrap()).unwrap();
        forged["actor"]["id"] = json!("s102");
        let forged = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&forged).unwrap());
        let mut forged_scope: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(&lookup).unwrap()).unwrap();
        forged_scope["actor"]["grants"][0]["scope"] = json!("machine");
        let forged_scope = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&forged_scope).unwrap());
        let mut other_target = target.clone();
        other_target.id = "mc-other-target".into();
        assert!(
            CloudLaunchAuthority::decode(&lookup)
                .unwrap()
                .verify(
                    &other_target,
                    &fingerprint,
                    "lt-authority-fixture",
                    LaunchOperation::Lookup,
                    now
                )
                .is_err()
        );
        assert!(
            CloudLaunchAuthority::decode(&lookup)
                .unwrap()
                .verify(
                    &target,
                    &fingerprint,
                    "lt-authority-fixture",
                    LaunchOperation::Lookup,
                    now + 30_000
                )
                .is_err()
        );
        for (label, operation, token, proof, fp, wr) in [
            (
                "forged identity",
                LaunchOperation::Lookup,
                "lt-authority-fixture",
                forged.as_str(),
                fingerprint.as_str(),
                writer.as_str(),
            ),
            (
                "forged scope",
                LaunchOperation::Lookup,
                "lt-authority-fixture",
                forged_scope.as_str(),
                fingerprint.as_str(),
                writer.as_str(),
            ),
            (
                "expired",
                LaunchOperation::Lookup,
                "lt-authority-fixture",
                expired.as_str(),
                fingerprint.as_str(),
                writer.as_str(),
            ),
            (
                "wrong token",
                LaunchOperation::Settle,
                "lt-authority-other",
                settle.as_str(),
                fingerprint.as_str(),
                writer.as_str(),
            ),
            (
                "lookup cannot settle",
                LaunchOperation::Settle,
                "lt-authority-fixture",
                lookup.as_str(),
                fingerprint.as_str(),
                writer.as_str(),
            ),
            (
                "settle cannot read",
                LaunchOperation::Lookup,
                "lt-authority-fixture",
                settle.as_str(),
                fingerprint.as_str(),
                writer.as_str(),
            ),
            (
                "wrong machine",
                LaunchOperation::Lookup,
                "lt-authority-fixture",
                lookup.as_str(),
                "wrong-machine",
                writer.as_str(),
            ),
            (
                "wrong writer",
                LaunchOperation::Lookup,
                "lt-authority-fixture",
                lookup.as_str(),
                fingerprint.as_str(),
                "wrong-writer",
            ),
        ] {
            let response = app
                .clone()
                .oneshot(request(operation, token, proof, fp, wr))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{label}");
            assert!(
                crate::launch_attempt::peek(token).unwrap().is_none(),
                "{label}"
            );
        }
        let mut ambiguous = request(
            LaunchOperation::Lookup,
            "lt-authority-fixture",
            &lookup,
            &fingerprint,
            &writer,
        );
        ambiguous.headers_mut().insert(
            crate::authorization::ACTOR_ID_HEADER,
            "s101".parse().unwrap(),
        );
        assert_eq!(
            app.clone().oneshot(ambiguous).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let mut record = session_record();
        record.id = "d101".into();
        record.machine_id = Some(target.id().into());
        let content = crate::cloud_content_reader::CloudContentReader::mint(
            &source,
            target.id(),
            "d101",
            &caller,
            &Resource::local_session_record(&record, Some(target.id().into())),
            now + 30_000,
            now,
        )
        .unwrap();
        assert_eq!(
            app.clone()
                .oneshot(request(
                    LaunchOperation::Lookup,
                    "lt-authority-fixture",
                    &content,
                    &fingerprint,
                    &writer
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let content_route = axum::Router::new()
            .route(
                "/api/sessions/{id}/transcript",
                axum::routing::get(super::transcript_handler),
            )
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                auth_middleware,
            ))
            .with_state(state.clone());
        let mut outside = request(
            LaunchOperation::Lookup,
            "lt-authority-fixture",
            &lookup,
            &fingerprint,
            &writer,
        );
        *outside.uri_mut() = "/api/sessions/d101/transcript".parse().unwrap();
        assert_eq!(
            content_route.oneshot(outside).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let mut service = caller.clone();
        service.kind = crate::authorization::ActorKind::Service;
        service.id = "launch-fixture-service".into();
        let service_proof = mint(
            &service,
            "lt-authority-fixture",
            LaunchOperation::Lookup,
            now,
        )
        .unwrap();
        assert_eq!(
            app.clone()
                .oneshot(request(
                    LaunchOperation::Lookup,
                    "lt-authority-fixture",
                    &service_proof,
                    &fingerprint,
                    &writer
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        std::fs::create_dir_all(home.join("config/permissions")).unwrap();
        std::fs::create_dir_all(home.join("config/principals")).unwrap();
        std::fs::write(
            home.join("config/permissions/launch-fixture.yaml"),
            "schema: 1\ngrants:\n  - action: fleet.observe\n    scope: network\n",
        )
        .unwrap();
        std::fs::write(home.join("config/principals/launch-fixture.yaml"), "schema: 1\nkind: service\nsubject: launch-fixture-service\npermissions: global:launch-fixture\n").unwrap();
        assert_eq!(
            app.clone()
                .oneshot(request(
                    LaunchOperation::Lookup,
                    "lt-authority-fixture",
                    &service_proof,
                    &fingerprint,
                    &writer
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        std::fs::remove_file(home.join("config/principals/launch-fixture.yaml")).unwrap();
        assert_eq!(
            app.clone()
                .oneshot(request(
                    LaunchOperation::Lookup,
                    "lt-authority-fixture",
                    &service_proof,
                    &fingerprint,
                    &writer
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        let response = app
            .clone()
            .oneshot(request(
                LaunchOperation::Settle,
                "lt-authority-fixture",
                &settle,
                &fingerprint,
                &writer,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["settled_absent"],
            true
        );
        assert!(crate::launch_attempt::begin("lt-authority-fixture").is_err());
        crate::federation::PeerRecord::revoke(source.id()).unwrap();
        crate::cloud_fleet::coordinator_snapshot("net-fixture", crate::session::now_ms()).unwrap();
        assert_eq!(
            app.oneshot(request(
                LaunchOperation::Lookup,
                "lt-authority-fixture",
                &lookup,
                &fingerprint,
                &writer
            ))
            .await
            .unwrap()
            .status(),
            StatusCode::UNAUTHORIZED
        );
    }

    {
        use crate::authorization::{Action, ActorGrant, Resource};
        use crate::config_engine::{PermissionScope, RelationshipScope};
        use crate::session;
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        use serde_json::Value as Json;

        use tower::ServiceExt;
        let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        let (target, source) = cloud_proof_test_machines();
        let mut state = test_app_state(Arc::new(target.clone()), true);
        state.token = Some(Arc::from("cloud-transport-test"));
        let mut record = session_record();
        record.id = "d101".into();
        record.machine_id = Some(target.id().into());
        record.parent_id = Some("s101".into());
        record.state = State::Exited;
        record.exited_at_ms = Some(crate::session::now_ms());
        record.pty_log_path = crate::paths::pty_log_path(&record.scope, &record.id).unwrap();
        record.events_path = crate::paths::events_path(&record.scope, &record.id).unwrap();
        record.socket_path = crate::paths::socket_path(&record.id).unwrap();
        record.pty_raw_output = true;
        std::fs::write(&record.pty_log_path, "TM_CARGO_ADMIT_OK\n").unwrap();
        std::fs::write(&record.events_path, "").unwrap();
        session::write_record(&record).unwrap();
        let loaded = session::load_record(&record.id).unwrap();
        assert_eq!(
            std::fs::read_to_string(&loaded.pty_log_path).unwrap(),
            "TM_CARGO_ADMIT_OK\n"
        );
        let mut caller = test_actor();
        caller.kind = crate::authorization::ActorKind::AgentSession;
        caller.id = "s101".into();
        caller.machine_id = Some(source.id().into());
        caller.grants = vec![
            ActorGrant {
                action: Action::SessionContentRead.as_str().into(),
                scope: PermissionScope::Relationship(RelationshipScope::Children),
            },
            ActorGrant {
                action: Action::SessionStop.as_str().into(),
                scope: PermissionScope::Relationship(RelationshipScope::Network),
            },
        ];
        let now = crate::session::now_ms();
        let resource = Resource::local_session_record(&record, Some(target.id().into()));
        let mint = |caller: &crate::authorization::Actor, now| {
            crate::cloud_content_reader::CloudContentReader::mint(
                &source,
                target.id(),
                "d101",
                caller,
                &resource,
                now + 30_000,
                now,
            )
        };
        let proof = mint(&caller, now).unwrap();
        let fingerprint = URL_SAFE_NO_PAD.encode(crate::crypto::sha256(
            crate::cloud_spawn_privilege::machine_key(source.id()).unwrap(),
        ));
        let writer = crate::cloud_outbox::sidecar_token().unwrap();
        let app = axum::Router::new()
            .route(
                "/api/sessions/{id}/transcript",
                axum::routing::get(super::transcript_handler),
            )
            .route(
                "/api/sessions/{id}/stop",
                axum::routing::post(super::stop_handler),
            )
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                auth_middleware,
            ))
            .with_state(state.clone());
        let request =
            |path: &str, method: Method, proof: Option<&str>, fingerprint: &str, writer: &str| {
                let mut request = axum::http::Request::builder()
                    .method(method)
                    .uri(path)
                    .header("x-team-machine-cloud-writer", writer)
                    .header(header::AUTHORIZATION, "Bearer cloud-transport-test")
                    .header("x-team-machine-authorized-device", fingerprint)
                    .header("x-team-machine-authorized-session", "d101");
                if let Some(proof) = proof {
                    request = request.header(crate::cloud_content_reader::HEADER, proof);
                }
                request.body(axum::body::Body::empty()).unwrap()
            };
        let path = "/api/sessions/d101/transcript?since=0&raw=true";
        let baseline = app
            .clone()
            .oneshot(request(path, Method::GET, None, &fingerprint, &writer))
            .await
            .unwrap();
        assert_eq!(baseline.status(), StatusCode::FORBIDDEN);
        let response = app
            .clone()
            .oneshot(request(
                path,
                Method::GET,
                Some(&proof),
                &fingerprint,
                &writer,
            ))
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(
            status,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&bytes)
        );
        assert!(String::from_utf8_lossy(&bytes).contains("TM_CARGO_ADMIT_OK"));
        let decoded = crate::cloud_content_reader::CloudContentReader::decode(&proof).unwrap();
        let narrowed = decoded.verify(&target, &fingerprint, "d101", now).unwrap();
        assert_eq!(narrowed.id, caller.id);
        assert_eq!(narrowed.kind, caller.kind);
        assert_eq!(narrowed.grants.len(), 1);
        assert_eq!(narrowed.grants[0], caller.grants[0]);
        assert!(
            decoded
                .verify(&target, &fingerprint, "d101", now + 30_000)
                .is_err()
        );
        let mut unauthorized = caller.clone();
        unauthorized.grants.clear();
        assert!(mint(&unauthorized, now).is_err());
        let expired = mint(&caller, now - 60_000).unwrap();
        let mut forged: Json =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(&proof).unwrap()).unwrap();
        forged["actor"]["grants"][0]["scope"] = json!("network");
        let forged = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&forged).unwrap());
        for (label, path, method, proof, fingerprint, writer) in [
            (
                "forged",
                path,
                Method::GET,
                forged.as_str(),
                fingerprint.as_str(),
                writer.as_str(),
            ),
            (
                "expired",
                path,
                Method::GET,
                expired.as_str(),
                fingerprint.as_str(),
                writer.as_str(),
            ),
            (
                "wrong session",
                "/api/sessions/d102/transcript",
                Method::GET,
                proof.as_str(),
                fingerprint.as_str(),
                writer.as_str(),
            ),
            (
                "write",
                "/api/sessions/d101/stop",
                Method::POST,
                proof.as_str(),
                fingerprint.as_str(),
                writer.as_str(),
            ),
            (
                "wrong carrier",
                path,
                Method::GET,
                proof.as_str(),
                "wrong-fingerprint",
                writer.as_str(),
            ),
            (
                "wrong writer",
                path,
                Method::GET,
                proof.as_str(),
                fingerprint.as_str(),
                "wrong-writer",
            ),
        ] {
            let response = app
                .clone()
                .oneshot(request(path, method, Some(proof), fingerprint, writer))
                .await
                .unwrap();
            assert!(
                response.status().is_client_error(),
                "{label}: {}",
                response.status()
            );
        }
        let mut other_target = target.clone();
        other_target.id = "mc-other-target".into();
        assert!(
            decoded
                .verify(&other_target, &fingerprint, "d101", now)
                .is_err()
        );
        record.parent_id = Some("s102".into());
        session::write_record(&record).unwrap();
        let denied = app
            .clone()
            .oneshot(request(
                path,
                Method::GET,
                Some(&proof),
                &fingerprint,
                &writer,
            ))
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            decoded
                .verify(&target, &fingerprint, "d101", now)
                .unwrap()
                .id,
            "s101"
        );
        let mut other_caller = caller.clone();
        other_caller.id = "s102".into();
        let other_proof = crate::cloud_content_reader::CloudContentReader::mint(
            &source,
            target.id(),
            "d101",
            &other_caller,
            &Resource::local_session_record(&record, Some(target.id().into())),
            now + 30_000,
            now,
        )
        .unwrap();
        let substituted = app
            .clone()
            .oneshot(request(
                path,
                Method::GET,
                Some(&other_proof),
                &fingerprint,
                &writer,
            ))
            .await
            .unwrap();
        assert_eq!(substituted.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(substituted.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("TM_CARGO_ADMIT_OK"));
        record.parent_id = Some("s101".into());
        record.machine_id = Some("mc-moved".into());
        session::write_record(&record).unwrap();
        let denied = app
            .oneshot(request(
                path,
                Method::GET,
                Some(&proof),
                &fingerprint,
                &writer,
            ))
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        crate::federation::PeerRecord::revoke(source.id()).unwrap();
        crate::cloud_fleet::coordinator_snapshot("net-fixture", crate::session::now_ms()).unwrap();
        assert!(decoded.verify(&target, &fingerprint, "d101", now).is_err());
    }

    {
        let (_guard, _temp) = crate::test_env::EnvGuard::temp_state_home();
        let (target, source) = cloud_proof_test_machines();
        let state = test_app_state(Arc::new(target.clone()), true);
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-team-machine-cloud-writer",
            crate::cloud_outbox::sidecar_token()
                .unwrap()
                .parse()
                .unwrap(),
        );
        headers.insert("x-team-machine-cloud-device", source.id.parse().unwrap());
        let carrier = super::request_actor(&state, &headers).await.unwrap();
        let mut original = test_actor();
        original.id = format!("daemon-client@{}", source.id);
        original.machine_id = Some(source.id.clone());
        let service = crate::service_sender::register(
            &crate::paths::state_dir().unwrap(),
            source.id(),
            "ops",
            &original,
            crate::session::now_ms(),
        )
        .unwrap();
        let mut body: super::ControlBody = serde_json::from_value(json!({
            "text": "private monitor notice", "source_session": service.id,
            "client_message_id": "cloud-command-id",
        }))
        .unwrap();
        body.cloud_service_sender = Some(
            crate::service_sender::CloudServiceSender::mint(
                &source,
                target.id(),
                "never-deliver",
                &service,
                body.service_digest().unwrap(),
            )
            .unwrap(),
        );
        let mut wire = serde_json::to_value(&body).unwrap();
        wire["client_message_id"] = json!("cloud-command-id");
        let mut received: super::ControlBody = serde_json::from_value(wire).unwrap();
        assert_eq!(
            received
                .cloud_service_actor(&state, &carrier, &headers, "never-deliver")
                .unwrap(),
            Some(service.clone())
        );
        assert_eq!(service.grants, original.grants);
        assert_eq!(service.expires_at_ms, original.expires_at_ms);
        assert!(!service.kind.is_human());
        assert!(
            received
                .cloud_service_actor(&state, &carrier, &headers, "other-target")
                .is_err()
        );
        received.text.push_str(" changed");
        assert!(
            received
                .cloud_service_actor(&state, &carrier, &headers, "never-deliver")
                .is_err()
        );
        received.text.truncate("private monitor notice".len());
        received.client_message_id = Some("other-command".into());
        assert!(
            received
                .cloud_service_actor(&state, &carrier, &headers, "never-deliver")
                .is_err()
        );
        received.client_message_id = Some("cloud-command-id".into());
        let mut other = carrier.clone();
        other.id = "other-machine".into();
        assert!(
            received
                .cloud_service_actor(&state, &other, &headers, "never-deliver")
                .is_err()
        );
        other = carrier.clone();
        other.kind = crate::authorization::ActorKind::HumanDevice;
        assert!(
            received
                .cloud_service_actor(&state, &other, &headers, "never-deliver")
                .is_err()
        );
        headers.insert(
            "x-team-machine-cloud-writer",
            "invalid-writer".parse().unwrap(),
        );
        assert!(
            received
                .cloud_service_actor(&state, &carrier, &headers, "never-deliver")
                .is_err()
        );
    }

    {
        let (_guard, _temp) = crate::test_env::EnvGuard::temp_state_home();
        let (target, source) = cloud_proof_test_machines();
        let state = test_app_state(Arc::new(target.clone()), true);
        let mut spec = origin_probe_spec(None, false);
        spec.cwd = Some("/tmp".into());
        spec.launch_token = Some("lt-cloud-privilege-fixture".into());
        let origin = crate::policy::PrivilegeOrigin {
            session: "source-lg".into(),
            model: Some("gpt-6.1-sol".into()),
            effort: Some("high".into()),
            runner: Some("codex".into()),
        };
        spec.privilege_origin = Some(origin.clone());
        let mut body = super::cloud_spawn_body(&spec).unwrap();
        assert!(body.cloud_privilege.is_none());
        let unsigned_digest = body.privilege_digest().unwrap();
        body.cloud_privilege = Some(
            crate::cloud_spawn_privilege::CloudSpawnPrivilege::mint(
                &source,
                target.id(),
                "source-lg",
                origin.clone(),
                body.privilege_digest().unwrap(),
            )
            .unwrap(),
        );
        assert_eq!(
            body.privilege_digest().unwrap(),
            unsigned_digest,
            "attaching proof must preserve the unsigned body digest"
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-team-machine-cloud-writer",
            crate::cloud_outbox::sidecar_token()
                .unwrap()
                .parse()
                .unwrap(),
        );
        headers.insert("x-team-machine-cloud-device", source.id.parse().unwrap());
        let actor = super::request_actor(&state, &headers).await.unwrap();
        assert_eq!(actor.kind, crate::authorization::ActorKind::Service);
        let mut received: super::LocalSpawnBody =
            serde_json::from_value(serde_json::to_value(&body).unwrap()).unwrap();
        assert_eq!(
            body.privilege_digest().unwrap(),
            received.privilege_digest().unwrap(),
            "spawn body digest must survive JSON bridge"
        );
        received
            .cloud_privilege
            .as_ref()
            .unwrap()
            .verify(
                &target,
                source.id(),
                &received.privilege_digest().unwrap(),
                crate::session::now_ms(),
            )
            .unwrap();
        assert_eq!(
            received
                .cloud_privilege_origin(&target, &actor, &headers)
                .unwrap(),
            Some(origin)
        );
        received.command.push("changed".into());
        assert!(
            received
                .cloud_privilege_origin(&target, &actor, &headers)
                .is_err()
        );
        received.command.pop();
        received.agent = Some("global:own-model".into());
        assert!(
            received
                .cloud_privilege_origin(&target, &actor, &headers)
                .is_err()
        );
        received.agent = None;
        received.launch_token = None;
        assert!(
            received
                .cloud_privilege_origin(&target, &actor, &headers)
                .is_err()
        );
        let human = origin_probe_actor(
            crate::authorization::ActorKind::HumanDevice,
            source.id(),
            None,
        );
        assert!(
            body.cloud_privilege_origin(&target, &human, &headers)
                .is_err()
        );
        let other = origin_probe_actor(crate::authorization::ActorKind::Service, "other", None);
        assert!(
            body.cloud_privilege_origin(&target, &other, &headers)
                .is_err()
        );
        headers.insert(
            "x-team-machine-cloud-device",
            "unapproved-machine".parse().unwrap(),
        );
        assert!(super::request_actor(&state, &headers).await.is_err());
        headers.insert("x-team-machine-cloud-device", source.id.parse().unwrap());
        headers.insert(
            "x-team-machine-cloud-writer",
            "forged-writer".parse().unwrap(),
        );
        assert!(super::request_actor(&state, &headers).await.is_err());
        assert!(
            body.cloud_privilege_origin(&target, &actor, &headers)
                .is_err()
        );
        headers.remove("x-team-machine-cloud-writer");
        assert!(super::request_actor(&state, &headers).await.is_err());
    }

    {
        let (_guard, _temp) = crate::test_env::EnvGuard::temp_state_home();
        let state = coordinator_state();
        let local_machine = state.machine_id.to_string();
        let source = spawn_test_peer_for("mc-source");
        let mut spawner = mirror_record("r9001", None);
        spawner.model = Some("gpt-6.1-sol".to_string());
        spawner.effort = Some("high".to_string());
        spawner.runner = Some("codex".to_string());
        source
            .sessions
            .write()
            .await
            .insert(spawner.id.clone(), spawner);
        let mut transit = mirror_record("r9002", None);
        transit.privilege_origin = Some(crate::policy::PrivilegeOrigin {
            session: "origin-lg".to_string(),
            model: Some("gpt-6.1-sol".to_string()),
            effort: Some("high".to_string()),
            runner: Some("codex".to_string()),
        });
        source
            .sessions
            .write()
            .await
            .insert(transit.id.clone(), transit);
        state
            .peers
            .write()
            .await
            .insert(source.machine_id.clone(), source);
        let other = spawn_test_peer_for("mc-other");
        let mut foreign = mirror_record("q9003", None);
        foreign.model = Some("gpt-6.1-sol".to_string());
        foreign.effort = Some("high".to_string());
        other
            .sessions
            .write()
            .await
            .insert(foreign.id.clone(), foreign);
        state
            .peers
            .write()
            .await
            .insert(other.machine_id.clone(), other);
        let mut local = mirror_record("p9004", None);
        local.machine_id = Some(local_machine.clone());
        local.model = Some("muse-spark-1.3-contributor".to_string());
        local.effort = Some("max".to_string());
        local.runner = Some("muse".to_string());
        crate::session::write_record(&local).expect("persist local spawner");

        let actor = origin_probe_actor(
            crate::authorization::ActorKind::AgentSession,
            "p9004",
            Some(&local_machine),
        );
        let origin =
            super::resolve_spawn_privilege_origin(&state, &actor, &origin_probe_spec(None, false))
                .await
                .unwrap();
        assert_eq!(origin.session, "p9004");
        assert_eq!(origin.effort.as_deref(), Some("max"));

        let actor = origin_probe_actor(
            crate::authorization::ActorKind::Service,
            "mc-source",
            Some("mc-source"),
        );
        let origin = super::resolve_spawn_privilege_origin(
            &state,
            &actor,
            &origin_probe_spec(Some("r9001"), false),
        )
        .await
        .unwrap();
        assert_eq!(origin.session, "r9001");
        assert_eq!(origin.model.as_deref(), Some("gpt-6.1-sol"));
        let origin = super::resolve_spawn_privilege_origin(
            &state,
            &actor,
            &origin_probe_spec(Some("r9002"), false),
        )
        .await
        .unwrap();
        assert_eq!(origin.session, "origin-lg");

        assert!(
            super::resolve_spawn_privilege_origin(
                &state,
                &actor,
                &origin_probe_spec(Some("q9003"), false)
            )
            .await
            .is_none(),
            "a caller can never borrow another machine's size"
        );
        assert!(
            super::resolve_spawn_privilege_origin(
                &state,
                &actor,
                &origin_probe_spec(Some("r9999"), false)
            )
            .await
            .is_none()
        );
        assert!(
            super::resolve_spawn_privilege_origin(&state, &actor, &origin_probe_spec(None, false))
                .await
                .is_none()
        );
        assert!(
            super::resolve_spawn_privilege_origin(
                &state,
                &actor,
                &origin_probe_spec(Some("r9001"), true)
            )
            .await
            .is_none(),
            "agent launches carry their own model"
        );
        let human = origin_probe_actor(
            crate::authorization::ActorKind::HumanDevice,
            "human",
            Some(&local_machine),
        );
        assert!(
            super::resolve_spawn_privilege_origin(
                &state,
                &human,
                &origin_probe_spec(Some("r9001"), false)
            )
            .await
            .is_none()
        );
        let loopback = origin_probe_actor(
            crate::authorization::ActorKind::Service,
            &format!("daemon-client@{local_machine}"),
            Some(&local_machine),
        );
        assert!(
            super::resolve_spawn_privilege_origin(
                &state,
                &loopback,
                &origin_probe_spec(Some("p9004"), false)
            )
            .await
            .is_none(),
            "the loopback bypass proves the uid, not the session"
        );
    }
}

#[tokio::test]
async fn transcript_read_stays_retryable_when_the_caller_loses_its_route() {
    use crate::fleet::FleetErrorCode;
    use tower::ServiceExt as _;

    let (_env, home) = crate::test_env::EnvGuard::isolated_home();
    let state = coordinator_state();
    let id = "d321003";
    std::fs::write(home.join("cloud-writer.json"), b"{}").unwrap();
    state.fleet_session_authorization.write().await.insert(
        id.into(),
        super::FleetSessionAuthorizationContext {
            project_id: Some("project-fixture".into()),
            ..super::FleetSessionAuthorizationContext::owner("mc-offline-owner")
        },
    );
    let app = axum::Router::new()
        .route(
            "/api/sessions/{id}/transcript",
            axum::routing::get(super::transcript_handler),
        )
        .with_state(state);
    let read = |actor| {
        app.clone().oneshot(
            axum::http::Request::builder()
                .uri(format!("/api/sessions/{id}/transcript?since=3&raw=true"))
                .extension(actor)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
    };
    let mut actor = test_actor();
    let unavailable = read(actor.clone()).await.unwrap();
    assert_eq!(unavailable.status(), StatusCode::BAD_GATEWAY);
    let body = axum::body::to_bytes(unavailable.into_body(), 2048)
        .await
        .unwrap();
    let error = crate::fleet::decode_error_envelope(&body).unwrap();
    assert_eq!(error.code, FleetErrorCode::RouteUnavailable);
    assert!(crate::commands::spawn::waited_transport_unavailable(
        &error.into()
    ));

    actor.grants.clear();
    assert_eq!(read(actor).await.unwrap().status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn terminal_and_remote_command_reads_bind_the_owner_and_preserve_output() {
    // a remote command session that completed and exited retains its completion output and exit status without session-not-found.
    {
        use tower::ServiceExt as _;

        let (_guard, _temp) = crate::test_env::EnvGuard::temp_state_home();
        let state = coordinator_state();
        let owner = "primary-64";

        let owner_machine = Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
        let owner_state = test_app_state(owner_machine, false);

        let session_id = "r78965";
        let mut record = session_record();
        record.id = session_id.into();
        record.machine_id = Some(owner.to_string());
        record.pty_log_path = crate::paths::pty_log_path(&record.scope, &record.id).unwrap();
        record.state = State::Exited;
        record.exit_code = Some(42); // Nonzero exit code: proves non-default exit status
        record.exited_at_ms = Some(crate::events::now_ms());
        crate::session::write_record(&record).unwrap();

        let transcript =
            crate::transcript::Transcript::create(record.pty_log_path.clone()).unwrap();
        let expected_output = "sim-claim release failed with exit 42\n";
        transcript.write(expected_output.as_bytes()).unwrap();

        let (outbound, _outbound_rx) = tokio::sync::mpsc::channel(8);
        let (control, mut requests) = tokio::sync::mpsc::channel(8);
        let peer = Arc::new(crate::federation::PeerFanout::with_lanes(
            owner.to_string(),
            "r".to_string(),
            "primary-64".to_string(),
            Some("0.1.0".to_string()),
            crate::federation::PeerHealth::default(),
            crate::federation::FedEventSeqMode::RawEventLine,
            outbound,
            control,
        ));
        register_peer_connection(&state, Arc::clone(&peer), HashMap::new()).await;

        let actor = test_actor();
        let app = axum::Router::new()
            .route(
                "/api/sessions/{id}/transcript",
                axum::routing::get(super::transcript_handler),
            )
            .layer(axum::Extension(actor.clone()))
            .with_state(state.clone());

        let app_clone = app.clone();
        let target_uri = format!("/api/sessions/{session_id}/transcript?since=0&raw=true");
        let handler_task = tokio::spawn(async move {
            app_clone
                .oneshot(
                    axum::http::Request::builder()
                        .uri(target_uri)
                        .body(axum::body::Body::empty())
                        .expect("router request"),
                )
                .await
        });

        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), requests.recv())
            .await
            .expect("owner received transcript request")
            .expect("peer request");

        let crate::federation::FedServerMsg::AuthorizedDataRequest {
            request_id,
            session_id: target,
            kind,
            params,
            ..
        } = frame
        else {
            panic!("unexpected peer message");
        };

        assert_eq!(target, session_id);
        assert_eq!(kind, crate::federation::DataRequestKind::Transcript);

        let compute_state = owner_state.clone();
        let compute_target = target.clone();
        let compute_actor = actor.clone();
        let completion_payload = tokio::task::spawn_blocking(move || {
            super::apply_local_data_request(
                &compute_state,
                &compute_actor,
                &compute_target,
                kind,
                params,
            )
        })
        .await
        .expect("join owner request")
        .expect("apply local data request from real owner state");

        peer.pending
            .lock()
            .await
            .remove(&request_id)
            .expect("pending request")
            .send(crate::federation::FedServerMsg::DataAck {
                request_id,
                ok: true,
                error: None,
                error_code: None,
                payload: Some(completion_payload),
            })
            .expect("send completion ack");

        let response = handler_task
            .await
            .expect("join transcript handler")
            .expect("transcript response");

        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let content_type = response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert!(
            content_type.starts_with("application/json"),
            "expected application/json, got: {content_type}"
        );

        let body_bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read body");
        let parsed: super::TranscriptResponse =
            serde_json::from_slice(&body_bytes).expect("parse transcript response");

        let raw = parsed.raw.expect("raw command output");
        assert_eq!(raw.text, expected_output);
        assert_eq!(raw.state, crate::state::State::Exited);
        assert_eq!(raw.exit_code, Some(42));
        assert!(!raw.live);

        let not_found = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/api/sessions/x99999/transcript?since=0&raw=true")
                    .body(axum::body::Body::empty())
                    .expect("negative request"),
            )
            .await
            .expect("negative response");
        assert_eq!(not_found.status(), axum::http::StatusCode::NOT_FOUND);
    }

    {
        struct CapturedWriter(Arc<Mutex<Vec<u8>>>);

        impl std::io::Write for CapturedWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0
                    .lock()
                    .expect("captured writer")
                    .extend_from_slice(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();

        let machine = Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
        let state = test_app_state(machine, false);
        let session_id = "ab-terminal-resume";
        let mut record = session_record();
        record.id = session_id.to_string();
        record.scope = "terminal-resume-test".to_string();
        record.harness = Harness::Shell;
        record.socket_path = crate::paths::socket_path(session_id).expect("socket path");
        record.pty_log_path =
            crate::paths::pty_log_path(&record.scope, session_id).expect("pty log path");
        record.events_path =
            crate::paths::events_path(&record.scope, session_id).expect("events path");
        record.summary_path =
            crate::paths::summary_path(&record.scope, session_id).expect("summary path");
        let events_log =
            crate::events::EventLog::create(record.events_path.clone()).expect("event log");
        crate::session::write_record(&record).expect("write record");

        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer = Arc::new(Mutex::new(
            Box::new(CapturedWriter(Arc::clone(&captured))) as Box<dyn std::io::Write + Send>
        ));
        crate::control::start_without_term(
            record,
            writer,
            events_log.clone(),
            Arc::new(crate::state::StateMachine::new(Harness::Shell, events_log)),
        )
        .expect("start control listener");

        let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(8);
        let subs = HashMap::new();
        term_input_client(
            &state,
            session_id,
            1,
            TermInputRequest {
                stream_id: "term:phone-1".to_string(),
                input_seq: 1,
                bytes_b64: "QQ==".to_string(),
            },
            &out_tx,
            &subs,
        )
        .await;
        assert!(matches!(
            out_rx.recv().await.as_deref(),
            Some(WsEvent::TermInputAck {
                stream_id,
                input_seq: 1,
                ..
            }) if stream_id == "term:phone-1"
        ));

        term_input_client(
            &state,
            session_id,
            2,
            TermInputRequest {
                stream_id: "term:phone-1".to_string(),
                input_seq: 1,
                bytes_b64: "WA==".to_string(),
            },
            &out_tx,
            &subs,
        )
        .await;
        assert!(matches!(
            out_rx.recv().await.as_deref(),
            Some(WsEvent::TermInputAck { input_seq: 1, .. })
        ));

        state
            .terminal_input_streams
            .lock()
            .expect("terminal input streams")
            .clear();

        term_input_client(
            &state,
            session_id,
            2,
            TermInputRequest {
                stream_id: "term:phone-1".to_string(),
                input_seq: 2,
                bytes_b64: "Qg==".to_string(),
            },
            &out_tx,
            &subs,
        )
        .await;
        assert!(matches!(
            out_rx.recv().await.as_deref(),
            Some(WsEvent::TermInputReset {
                stream_id,
                next_input_seq: 1,
                ..
            }) if stream_id == "term:phone-1"
        ));

        term_input_client(
            &state,
            session_id,
            2,
            TermInputRequest {
                stream_id: "term:phone-2".to_string(),
                input_seq: 1,
                bytes_b64: "Qg==".to_string(),
            },
            &out_tx,
            &subs,
        )
        .await;
        assert!(matches!(
            out_rx.recv().await.as_deref(),
            Some(WsEvent::TermInputAck {
                stream_id,
                input_seq: 1,
                ..
            }) if stream_id == "term:phone-2"
        ));
        assert_eq!(
            captured.lock().expect("captured writer").as_slice(),
            b"AB",
            "duplicate and out-of-order batches must not reach the PTY"
        );
    }
}

#[tokio::test]
async fn standing_send_waits_for_live_successor_and_keeps_explicit_history_offline() {
    let fixture = ReapConfig::new();
    let state = coordinator_state();
    let mut old = mirror_record("p101", Some("persistent"));
    fixture.bind(&mut old, "persistent");
    old.machine_id = Some(state.machine_id.to_string());
    old.state = State::Exited;
    old.exited_at_ms = Some(2);
    crate::session::write_record(&old).unwrap();
    crate::names::register_explicit_slug("persistent", &old.id).unwrap();
    let send = |id: &'static str| super::SafeSendRequest {
        id,
        text: "route this CI failure",
        enter: true,
        source_session: None,
        client_message_id: Some(format!("standing-send:{id}")),
        bypass_attached_human: false,
        priority: SendPriority::Regular,
        hold: None,
        actor: test_actor(),
    };
    assert!(matches!(
        super::safe_send(&state, send("persistent")).await.unwrap(),
        crate::delivery::SendDelivery::PendingOffline { .. }
    ));
    assert!(matches!(
        super::safe_send(&state, send("p101")).await.unwrap(),
        crate::delivery::SendDelivery::Offline { .. }
    ));
    assert!(matches!(
        super::safe_send(&state, send("unknown-agent"))
            .await
            .unwrap(),
        crate::delivery::SendDelivery::Offline { .. }
    ));
    super::safe_send(&state, send("persistent")).await.unwrap();
    let (waiting, result) = super::deliver_standing_sends(&state).await;
    result.unwrap();
    assert_eq!(
        waiting
            .iter()
            .map(|wait| (wait.agent.as_str(), wait.queued))
            .collect::<Vec<_>>(),
        [("global:persistent", 1)]
    );
    let unread =
        || crate::mailbox::read_unread(super::STANDING_SEND_SCOPE, "global:persistent").unwrap();
    assert_eq!(unread().len(), 1);
    let mut denied = send("persistent");
    denied.actor.grants.clear();
    assert_eq!(
        super::safe_send(&state, denied).await.unwrap_err().status,
        axum::http::StatusCode::FORBIDDEN
    );
    assert_eq!(unread().len(), 1);

    let mut live = mirror_record("p102", Some("persistent"));
    fixture.bind(&mut live, "persistent");
    live.machine_id = Some(state.machine_id.to_string());
    live.socket_path = crate::paths::socket_path(&live.id).unwrap();
    live.events_path = crate::paths::events_path(&live.scope, &live.id).unwrap();
    crate::events::EventLog::create(live.events_path.clone()).unwrap();
    let _listener = std::os::unix::net::UnixListener::bind(&live.socket_path).unwrap();
    let _startup = crate::session::StartupPromptGuard::configure(&live.id, true).unwrap();
    crate::session::write_record(&live).unwrap();
    crate::mailbox::deliver(
        super::STANDING_SEND_SCOPE,
        "tester",
        "global:persistent",
        "not json",
        Some("standing-send:malformed"),
        None,
    )
    .unwrap();
    assert!(super::deliver_standing_sends(&state).await.1.is_err());
    let left = unread();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].body, "not json");
    crate::mailbox::consume_seqs(
        super::STANDING_SEND_SCOPE,
        "global:persistent",
        &[left[0].seq],
    )
    .unwrap();
    let mail = crate::mailbox::read_unread(&live.scope, &live.id).unwrap();
    assert_eq!(mail.len(), 1);
    assert_eq!(mail[0].body, "route this CI failure");
    assert_eq!(
        mail[0].client_message_id.as_deref(),
        Some("standing-send:persistent")
    );
    super::deliver_standing_sends(&state).await.1.unwrap();
    assert_eq!(
        crate::mailbox::read_unread(&live.scope, &live.id)
            .unwrap()
            .len(),
        1
    );
}

async fn serve_fleet_fixture(
    state: &AppState,
    home: &std::path::Path,
    instance_id: &str,
    router: axum::Router,
) -> (tokio::process::Child, tokio::task::JoinHandle<()>) {
    std::fs::write(home.join("cloud-writer.json"), b"{}").expect("cloud marker");
    let mut writer = tokio::process::Command::new("/usr/bin/python3")
        .args([
            "-c",
            "import sys; print(\"ready\", flush=True); sys.stdin.read()",
            "team-machine-cloud-writer",
        ])
        .arg(home)
        .arg("fixture-owner-token")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .expect("fixture writer");
    let mut ready = String::new();
    tokio::io::AsyncBufReadExt::read_line(
        &mut tokio::io::BufReader::new(writer.stdout.take().expect("writer stdout")),
        &mut ready,
    )
    .await
    .expect("writer startup handshake");
    assert_eq!(ready.trim(), "ready");
    let writer_pid = writer.id().expect("writer pid");
    std::fs::write(
        home.join("cloud-writer.pid"),
        serde_json::to_vec(&json!({
            "version": 1, "pid": writer_pid, "ownerToken": "fixture-owner-token"
        }))
        .expect("writer receipt"),
    )
    .expect("write writer receipt");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    state
        .fleet_registry
        .register(crate::fleet::Registration {
            version: 1,
            instance_id: instance_id.into(),
            pid: writer_pid,
            port: listener.local_addr().unwrap().port(),
            phase: crate::fleet::SidecarPhase::Serving,
            started_at_ms: crate::session::now_ms(),
        })
        .await;
    let sidecar = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (writer, sidecar)
}

#[tokio::test(flavor = "current_thread")]
async fn pausing_an_agent_without_a_session_is_recorded_only_by_its_host() {
    use crate::agent_desired_state::{self as desired, DesiredRuntimeState};
    use crate::pause::PauseOp;

    let (_env, home) = crate::test_env::EnvGuard::temp_state_home();
    let state = coordinator_state();
    let here = state.machine_id.to_string();
    let agent = "global:disposable";
    let instance = "pause-sidecar";
    let sidecar = axum::Router::new().route(
        "/v1/command.enqueue",
        axum::routing::post(
            move |axum::Json(request): axum::Json<serde_json::Value>| async move {
                assert_eq!(request["kind"], "pause");
                assert_eq!(request["machine_id"], "mc-host");
                assert_eq!(request["session_id"], agent);
                assert_eq!(request["payload"], json!({"op": "pause"}));
                axum::Json(json!({
                    "version": 1, "instance_id": instance,
                    "command_id": request["command_id"], "state": "acked-applied",
                    "result": {"session": agent, "paused": true, "delivered": 0, "backlog": 0},
                }))
            },
        ),
    );
    let (_writer, task) = serve_fleet_fixture(&state, &home, instance, sidecar).await;
    let pause = |host: &str, op| {
        let (state, host) = (state.clone(), host.to_string());
        async move {
            super::pause_unheld_agent(&state, &test_actor(), agent.into(), host, op)
                .await
                .map_err(|error| error.client_message())
        }
    };

    assert!(pause("mc-host", PauseOp::Pause).await.unwrap().paused);
    assert_eq!(
        desired::get(agent, &here).unwrap(),
        DesiredRuntimeState::Running,
        "another machine's agent leaves no state here"
    );

    assert!(pause(&here, PauseOp::Pause).await.unwrap().paused);
    assert_eq!(
        desired::get(agent, &here).unwrap(),
        DesiredRuntimeState::Paused
    );
    assert!(!pause(&here, PauseOp::Resume).await.unwrap().paused);

    desired::set(agent, &here, DesiredRuntimeState::Stopped).unwrap();
    for op in [PauseOp::Pause, PauseOp::Resume] {
        let refused = pause(&here, op).await.unwrap_err();
        assert!(refused.contains("is stopped"), "{refused}");
    }
    assert_eq!(
        desired::get(agent, &here).unwrap(),
        DesiredRuntimeState::Stopped
    );
    task.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn project_only_share_preview_routes_to_inventory_owner() {
    use tower::ServiceExt as _;

    let (_env, home) = crate::test_env::EnvGuard::temp_state_home();
    let state = test_app_state(
        Arc::new(crate::machine::Machine::load_or_init().unwrap()),
        true,
    );
    let owner = "mc-project-owner";
    let project = crate::projects::ProjectRecord::derive(&home.join("peer-checkout"), Some(owner));
    let project_id = project.project_id.clone();
    state.peer_inventories.write().await.insert(
        owner.into(),
        super::PeerInventory {
            projects: vec![project],
            worktrees: Vec::new(),
            agent_catalogs: None,
            fleet_configuration: None,
            catalogs_digest: None,
            reported: true,
            read_error: None,
            refreshed_at: Instant::now(),
        },
    );

    let instance = "share-preview-sidecar";
    let source = "export const fixture = true;\n";
    let expected_args = json!({
        "project_id": project_id.as_str(), "path": "src/example.ts", "content": "source", "preview": true,
    });
    let sidecar = axum::Router::new()
        .route(
            "/v1/fleet.snapshot",
            axum::routing::post(move || async move {
                axum::Json(json!({
                    "version": 1, "instance_id": instance, "complete": false,
                    "membership_source": "fixture", "truncated": false, "next_cursor": null,
                    "continuation": null, "machines": [],
                }))
            }),
        )
        .route(
            "/v1/capability.fetch",
            axum::routing::post(move |axum::Json(request): axum::Json<serde_json::Value>| {
                let expected_args = expected_args.clone();
                async move {
                    assert_eq!(request["kind"], "workspace_file");
                    assert_eq!(request["target"]["machine_id"], owner);
                    assert_eq!(request["args"], expected_args);
                    (
                        [
                            ("x-team-machine-instance-id", instance),
                            ("x-team-machine-key-verified", "true"),
                            ("x-team-machine-remote-machine-id", owner),
                            ("x-team-machine-carrier", "cloud"),
                            ("x-team-machine-truncated", "false"),
                            ("x-team-machine-remote-status", "200"),
                            ("x-team-machine-dropped-bytes", "0"),
                        ],
                        source,
                    )
                }
            }),
        );
    let (_writer, task) = serve_fleet_fixture(&state, &home, instance, sidecar).await;

    let app = axum::Router::new()
        .route(
            "/api/share/view/{*path}",
            axum::routing::get(super::share_view_handler),
        )
        .with_state(state)
        .layer(axum::Extension(test_actor()));
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri(format!(
                    "/api/share/view/src/example.ts?project_id={project_id}&content=source&preview=true"
                ))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    task.abort();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap(),
        source.as_bytes(),
    );
}

#[tokio::test(flavor = "current_thread")]
async fn reconcile_lost_spawn_token_uses_cloud_owner_without_a_peer() {
    let (_env, home) = crate::test_env::EnvGuard::temp_state_home();
    let (source, target) = cloud_proof_test_machines();
    let state = test_app_state(Arc::new(source.clone()), true);
    let mut caller = test_actor();
    caller.kind = crate::authorization::ActorKind::LocalCli;
    caller.machine_id = Some(source.id().into());

    assert!(state.peers.read().await.is_empty());
    let instance_id = "launch-lookup-fixture";
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let replies = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from([
        json!({"pending": true}),
        json!({"session_id": "s38268", "live": true}),
    ])));
    let router = axum::Router::new().route(
        "/v1/capability.fetch",
        axum::routing::post({
            let requests = Arc::clone(&requests);
            let replies = Arc::clone(&replies);
            move |axum::Json(request): axum::Json<serde_json::Value>| {
                requests.lock().unwrap().push(request);
                let body = replies
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("one owner response per lookup");
                async move {
                    (
                        [
                            ("x-team-machine-instance-id", instance_id),
                            ("x-team-machine-key-verified", "true"),
                            ("x-team-machine-remote-machine-id", "mc-cloud-source"),
                            ("x-team-machine-carrier", "cloud"),
                            ("x-team-machine-truncated", "false"),
                            ("x-team-machine-remote-status", "200"),
                            ("x-team-machine-dropped-bytes", "0"),
                        ],
                        axum::Json(body),
                    )
                }
            }
        }),
    );
    let (_writer, sidecar) = serve_fleet_fixture(&state, &home, instance_id, router).await;
    let proof = super::machine_launch_lookup_handler(
        axum::extract::State(state.clone()),
        axum::Extension(caller.clone()),
        axum::extract::Path(target.id().into()),
        axum::Json(super::MachineLaunchLookupBody {
            launch_token: "lt-cloud-recovery".into(),
            settle: false,
        }),
    )
    .await
    .expect("fixture provides a valid authenticated owner receipt");
    assert!(proof.pending);
    {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let encoded = requests[0]["caller_authority"]
            .as_str()
            .expect("caller proof on the actual fetch request");
        let fingerprint = URL_SAFE_NO_PAD.encode(crate::crypto::sha256(
            crate::cloud_spawn_privilege::machine_key(source.id()).unwrap(),
        ));
        let actor = crate::cloud_launch_authority::CloudLaunchAuthority::decode(encoded)
            .unwrap()
            .verify(
                &target,
                &fingerprint,
                "lt-cloud-recovery",
                crate::cloud_launch_authority::LaunchOperation::Lookup,
                crate::session::now_ms(),
            )
            .unwrap();
        assert_eq!(actor.id, caller.id);
    }
    requests.lock().unwrap().clear();
    replies.lock().unwrap().push_front(json!({"pending": true}));
    let result = super::reconcile_lost_spawn_token_until(
        &state,
        &caller,
        target.id(),
        "lt-cloud-recovery",
        false,
        launch_lookup_deadline(),
    )
    .await;
    assert_eq!(
        result.expect("cloud owner resolves the lost reply"),
        "s38268"
    );
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        for request in requests.iter() {
            assert_eq!(request["target"]["machine_id"], target.id());
            assert_eq!(request["kind"], "launch_settle");
            assert_eq!(request["args"]["launch_token"], "lt-cloud-recovery");
            use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

            let fingerprint = URL_SAFE_NO_PAD.encode(crate::crypto::sha256(
                crate::cloud_spawn_privilege::machine_key(source.id()).unwrap(),
            ));
            let actor = crate::cloud_launch_authority::CloudLaunchAuthority::decode(
                request["caller_authority"].as_str().unwrap(),
            )
            .unwrap()
            .verify(
                &target,
                &fingerprint,
                "lt-cloud-recovery",
                crate::cloud_launch_authority::LaunchOperation::Settle,
                crate::session::now_ms(),
            )
            .unwrap();
            assert_eq!(actor.id, caller.id);
            assert_eq!(actor.grants.len(), 1);
            assert_eq!(
                actor.grants[0].action,
                crate::authorization::Action::SessionSpawn.as_str()
            );
        }
    }
    for (response, terminal, expected) in [
        (
            json!({"session_id": "s38268", "live": false, "exit_reason": ""}),
            true,
            None,
        ),
        (
            json!({"session_id": "s38268", "live": false}),
            false,
            Some("exited while it was starting"),
        ),
        (
            json!({"session_id": "s38268", "live": true, "exit_reason": "startup refused", "startup_failed": true}),
            false,
            Some("startup refused"),
        ),
        (
            json!({"found": false, "failed": "input rejected"}),
            false,
            Some("input rejected"),
        ),
        (
            json!({"found": false, "settled_absent": true}),
            false,
            Some("never reached"),
        ),
    ] {
        replies.lock().unwrap().push_back(response);
        let result = super::reconcile_lost_spawn_token_until(
            &state,
            &caller,
            target.id(),
            "lt-cloud-recovery",
            terminal,
            launch_lookup_deadline(),
        )
        .await;
        match expected {
            None => assert_eq!(
                result.expect("finished terminal retains its receipt"),
                "s38268"
            ),
            Some(reason) => {
                let error = result.expect_err("owner failure stays rejected");
                assert!(
                    matches!(error, super::PeerRequestError::Rejected(_)),
                    "{error:?}"
                );
                assert!(error.to_string().contains(reason), "{error}");
            }
        }
    }
    // its own launch is answered from local records; the fixture has no cloud reply left to give.
    requests.lock().unwrap().clear();
    let own = super::reconcile_lost_spawn_token_until(
        &state,
        &caller,
        source.id(),
        "lt-5b2c95c27e83de2f06d00428c0925fd6",
        false,
        launch_lookup_deadline(),
    )
    .await
    .expect_err("no local launch carries this token");
    assert!(
        matches!(own, super::PeerRequestError::Rejected(_)),
        "{own:?}"
    );
    assert!(requests.lock().unwrap().is_empty());
    sidecar.abort();
}

fn launch_lookup_deadline() -> tokio::time::Instant {
    tokio::time::Instant::now() + Duration::from_secs(5)
}

#[tokio::test(flavor = "current_thread")]
async fn stop_unknown_target_never_reports_a_confirmed_stop() {
    use axum::response::IntoResponse as _;
    let (_env, home) = crate::test_env::EnvGuard::temp_state_home();
    crate::test_loopback::serve_empty_fleet();
    let machine = Arc::new(crate::machine::Machine::load_or_init().unwrap());
    let state = test_app_state(machine.clone(), false);
    let mut known = session_record();
    known.id = "r999998".into();
    known.pid = 0;
    known.machine_id = Some(machine.id().to_string());
    known.state = State::Exited;
    known.socket_path = home.join("never-listened.sock");
    known.events_path = home.join("known.events.jsonl");
    known.pty_log_path = home.join("known.pty.log");
    known.summary_path = home.join("known.md");
    known.cwd = home.to_string_lossy().into_owned();
    known.launch_actor_kind = Some(crate::authorization::ActorKind::HumanDevice);
    crate::session::write_record(&known).unwrap();
    let full = test_actor();
    let mut denied = full.clone();
    denied.grants.clear();
    let mut expired = full.clone();
    expired.expires_at_ms = crate::session::now_ms() - 1;
    let mut agent = full.clone();
    agent.kind = crate::authorization::ActorKind::AgentSession;
    for (id, actor, preserve, expected) in [
        ("r999999", full.clone(), false, StatusCode::BAD_REQUEST),
        ("r999998", denied, false, StatusCode::FORBIDDEN),
        ("r999998", expired, false, StatusCode::FORBIDDEN),
        ("r999998", agent, false, StatusCode::FORBIDDEN),
        ("r999998", full.clone(), false, StatusCode::NO_CONTENT),
        ("r999998", full, true, StatusCode::NO_CONTENT),
    ] {
        let result = super::stop_handler(
            axum::extract::State(state.clone()),
            axum::Extension(actor),
            axum::extract::Path(id.into()),
            axum::extract::Query(super::StopQuery {
                preserve_children: preserve,
                ..Default::default()
            }),
        )
        .await;
        let status = match result {
            Ok(status) => status,
            Err(error) => error.into_response().status(),
        };
        assert_eq!(
            status, expected,
            "target {id}, preserve_children={preserve}"
        );
    }
    let coordinator = test_app_state(machine.clone(), true);
    let peer = spawn_test_peer();
    coordinator
        .peers
        .write()
        .await
        .insert(peer.machine_id.clone(), peer);
    let result = super::stop_handler(
        axum::extract::State(coordinator),
        axum::Extension(test_actor()),
        axum::extract::Path("r999999".into()),
        axum::extract::Query(super::StopQuery::default()),
    )
    .await;
    let status = match result {
        Ok(status) => status,
        Err(error) => error.into_response().status(),
    };
    assert_eq!(
        status,
        StatusCode::BAD_GATEWAY,
        "a missing mirror is not a stop receipt"
    );
    crate::session::write_record(&known).unwrap();
    let participant = test_app_state(machine, false);
    let limits = super::FederatedReadLimits {
        bulk: Arc::new(tokio::sync::Semaphore::new(super::FED_DATA_CONCURRENCY)),
        metadata: Arc::new(tokio::sync::Semaphore::new(super::FED_METADATA_CONCURRENCY)),
        command_output: Arc::new(tokio::sync::Semaphore::new(
            super::FED_COMMAND_OUTPUT_CONCURRENCY,
        )),
        session_view: Arc::new(tokio::sync::Semaphore::new(
            super::FED_SESSION_VIEW_CONCURRENCY,
        )),
        inflight: Arc::new(std::sync::Mutex::new(HashMap::new())),
    };
    let mut agent = test_actor();
    agent.kind = crate::authorization::ActorKind::AgentSession;
    let (control_tx, mut control_rx) = tokio::sync::mpsc::channel(1);
    let (bulk_tx, _bulk_rx) = tokio::sync::mpsc::channel(1);
    let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::channel(1);
    super::dispatch_fed_server_frame(
        &participant,
        &control_tx,
        &bulk_tx,
        &cmd_tx,
        &limits,
        crate::federation::FEDERATION_PROTOCOL_CURRENT,
        FedServerMsg::AuthorizedLifecycle {
            actor: agent,
            session_id: known.id,
            request_id: "protected-owner-stop".into(),
            action: crate::federation::LifecycleAction::Stop,
        },
    )
    .await;
    let frame = tokio::time::timeout(Duration::from_secs(5), control_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let ack: FedServerMsg = serde_json::from_str(frame.to_text().unwrap()).unwrap();
    assert!(
        matches!(ack, FedServerMsg::CommandAck { ok: false, error: Some(ref error), .. } if error == "human_launched_target"),
        "owner omitted launch protection: {ack:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn move_rejects_a_cycle_that_crosses_machine_mirrors() {
    let _home = IsolatedHome::new();
    let machine = Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
    let state = test_app_state(machine, true);

    let (first_tx, _first_rx) = tokio::sync::mpsc::channel(1);
    let first = Arc::new(crate::federation::PeerFanout::new(
        "mc-first".to_string(),
        "r".to_string(),
        "first".to_string(),
        Some("0.1.0".to_string()),
        crate::federation::PeerHealth::default(),
        crate::federation::FedEventSeqMode::RawEventLine,
        first_tx,
    ));
    let mut parent = session_record();
    parent.id = "r100".to_string();
    parent.machine_id = Some("mc-first".to_string());
    parent.parent_id = Some("q100".to_string());
    first
        .sessions
        .write()
        .await
        .insert(parent.id.clone(), parent.clone());
    register_peer_connection(&state, first, HashMap::new()).await;

    let (second_tx, _second_rx) = tokio::sync::mpsc::channel(1);
    let second = Arc::new(crate::federation::PeerFanout::new(
        "mc-second".to_string(),
        "q".to_string(),
        "second".to_string(),
        Some("0.1.0".to_string()),
        crate::federation::PeerHealth::default(),
        crate::federation::FedEventSeqMode::RawEventLine,
        second_tx,
    ));
    let mut intermediate = session_record();
    intermediate.id = "q100".to_string();
    intermediate.machine_id = Some("mc-second".to_string());
    intermediate.parent_id = Some("p100".to_string());
    second
        .sessions
        .write()
        .await
        .insert(intermediate.id.clone(), intermediate);
    register_peer_connection(&state, second, HashMap::new()).await;

    let error = super::validate_reparent(&state, &test_actor(), "p100", &parent)
        .await
        .expect_err("the peer-spanning ancestry reaches the child");
    assert!(error.message.contains("would create a cycle"));
}

/// callers give up on a session list while a slow link holds the queue: each one that left must not
/// cost another full read, and nobody may be answered from a read that began before they asked.
#[tokio::test]
async fn a_slow_link_reads_a_session_list_once_for_everyone_waiting() {
    use axum::extract::{Extension, Path, Query, State};
    use futures::{StreamExt as _, poll};
    let _home = IsolatedHome::new();
    let state = coordinator_state();
    let (bulk, mut requests) = tokio::sync::mpsc::channel(8);
    let mut peer = spawn_test_peer();
    Arc::get_mut(&mut peer).unwrap().outbound = bulk;
    peer.set_protocol_version(crate::federation::FEDERATION_PROTOCOL_CURRENT);
    let id = &peer.machine_id;
    state.peers.write().await.insert(id.clone(), peer.clone());

    let now = crate::session::now_ms();
    let cutoff = now / 60_000 * 60_000 - 1_800_000;
    let ask = |age: u64, scoped, internal| {
        let mut actor = test_actor();
        actor.issued_at_ms = now - age;
        actor.expires_at_ms = actor.issued_at_ms + 300_000;
        if scoped {
            actor
                .grants
                .retain(|g| g.action == crate::authorization::Action::FleetObserve.as_str());
        }
        let path = crate::commands::list::census_path(id, Some(cutoff - age), internal).unwrap();
        let uri = path.parse().unwrap();
        Box::pin(super::machine_complete_sessions_handler(
            State(state.clone()),
            Extension(actor),
            Path(id.clone()),
            Query::try_from_uri(&uri).unwrap(),
            Query::try_from_uri(&uri).unwrap(),
        ))
    };
    let mut readers = [4, 3, 2, 1].map(|age| ask(age, false, false));
    for read in &mut readers {
        assert!(poll!(read).is_pending());
    }
    let [first, left, mut second, third] = readers;
    drop(left);
    assert_eq!(requests.len(), 1);
    for mut separate in [ask(1, true, false), ask(1, false, true)] {
        assert!(poll!(&mut separate).is_pending());
    }
    assert_eq!(requests.len(), 3);
    drop(first);
    assert!(poll!(&mut second).is_pending());

    requests.close();
    let (_, control) = tokio::sync::mpsc::channel(1);
    let (ws_tx, ws_rx) = futures::channel::mpsc::unbounded();
    super::federation_peer_writer_loop(
        control,
        requests,
        ws_tx,
        crate::federation::FEDERATION_PROTOCOL_LEGACY,
        peer.clone(),
    )
    .await;
    let sent: Vec<_> = ws_rx.collect().await;
    assert_eq!(sent.len(), 1);
    let frame: serde_json::Value = serde_json::from_str(sent[0].to_text().unwrap()).unwrap();
    assert_eq!(frame["actor"]["issued_at_ms"], now - 3);
    assert_eq!(frame["params"]["roster_only"], true);
    let request_id = frame["request_id"].as_str().unwrap().to_owned();
    let reply = peer.pending.lock().await.remove(&request_id).unwrap();
    reply
        .send(FedServerMsg::DataAck {
            request_id,
            ok: true,
            error: None,
            error_code: None,
            payload: Some(json!({"sessions": []})),
        })
        .unwrap();
    second.await.unwrap();
    third.await.unwrap();
}

#[tokio::test]
async fn a_replacement_link_routes_only_after_its_handshake() {
    use futures::StreamExt as _;
    const PAIRED_AT_MS: u64 = 7;
    let _home = IsolatedHome::new();
    let machine = Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
    crate::federation::PeerRecord {
        machine_id: "mc-peer".to_string(),
        label: "peer".to_string(),
        session_prefix: "p".to_string(),
        pubkey: machine.keypair.public.clone(),
        token_hash: String::new(),
        token_issued_at_ms: 0,
        previous_token_hash: None,
        paired_at_ms: PAIRED_AT_MS,
        encryption_enrollment: None,
    }
    .persist()
    .expect("persist peer");
    let state = test_app_state(machine, true);
    let link = || {
        let (bulk_tx, bulk_rx) = tokio::sync::mpsc::channel(4);
        let (control_tx, control_rx) = tokio::sync::mpsc::channel(4);
        let peer = Arc::new(crate::federation::PeerFanout::with_lanes(
            "mc-peer".to_string(),
            "p".to_string(),
            "peer".to_string(),
            None,
            crate::federation::PeerHealth::default(),
            crate::federation::FedEventSeqMode::RawEventLine,
            bulk_tx,
            control_tx,
        ));
        (peer, (control_rx, bulk_rx))
    };
    let open = |peer, lanes, paired_at_ms| {
        // a full channel stands in for a socket whose peer stopped reading
        let (ws_tx, ws_rx) = futures::channel::mpsc::channel(0);
        let state = state.clone();
        let opening = tokio::spawn(async move {
            super::open_peer_link(
                &state,
                &peer,
                paired_at_ms,
                ws_tx,
                lanes,
                crate::federation::FEDERATION_PROTOCOL_LEGACY,
                FedServerMsg::Kick {
                    reason: "hello".into(),
                },
                HashMap::new(),
            )
            .await
            .map(drop)
        });
        (opening, ws_rx)
    };

    let (old, _old_lanes) = link();
    register_peer_connection(&state, Arc::clone(&old), HashMap::new()).await;
    let lookup = |peer: Arc<crate::federation::PeerFanout>| {
        tokio::spawn(async move {
            super::peer_request(&peer, Duration::from_secs(5), |request_id| {
                FedServerMsg::SpawnLookup {
                    request_id,
                    launch_token: "lt-test".into(),
                    read_only: true,
                }
            })
            .await
        })
    };
    let stuck = lookup(Arc::clone(&old));
    let (late, late_lanes) = link();
    let (new, new_lanes) = link();

    let (opening, mut socket) = open(Arc::clone(&new), new_lanes, PAIRED_AT_MS);
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(!opening.is_finished());
    let routed = super::online_peer(&state, "mc-peer").await.expect("a link");
    assert!(Arc::ptr_eq(&routed, &old), "a half-open link is not routed");
    assert!(!stuck.is_finished());

    socket.next().await.expect("the hello ack");
    opening.await.unwrap().expect("the link opens");
    let routed = super::online_peer(&state, "mc-peer").await.expect("a link");
    assert!(Arc::ptr_eq(&routed, &new));
    assert!(
        matches!(
            stuck.await.unwrap(),
            Err(super::PeerRequestError::Unreachable(_))
        ),
        "a lookup on the replaced link ends unknown, never absent"
    );
    let _answering = lookup(routed);
    let Some(super::Message::Text(frame)) = socket.next().await else {
        panic!("the lookup reaches the socket");
    };
    assert!(frame.contains("lt-test"));

    let (repaired, repaired_lanes) = link();
    for (peer, lanes, paired_at_ms) in [
        (late, late_lanes, PAIRED_AT_MS),
        (repaired, repaired_lanes, PAIRED_AT_MS - 1),
    ] {
        let (opening, mut socket) = open(peer, lanes, paired_at_ms);
        socket.next().await.expect("the hello ack");
        opening
            .await
            .unwrap()
            .expect_err("an outdated link stays out");
        let routed = super::online_peer(&state, "mc-peer").await.expect("a link");
        assert!(Arc::ptr_eq(&routed, &new));
    }
}

#[tokio::test]
async fn federation_writer_prioritizes_control_and_keeps_current_peer_state() {
    {
        use std::pin::Pin;
        use std::sync::{Arc, Mutex};
        use std::task::{Context, Poll};

        struct RecordingSink(Arc<Mutex<Vec<String>>>);
        impl futures::Sink<TungMessage> for RecordingSink {
            type Error = std::convert::Infallible;

            fn poll_ready(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
            ) -> Poll<Result<(), Self::Error>> {
                Poll::Ready(Ok(()))
            }

            fn start_send(self: Pin<&mut Self>, item: TungMessage) -> Result<(), Self::Error> {
                if let TungMessage::Text(text) = item {
                    self.0
                        .lock()
                        .expect("recording sink")
                        .push(text.to_string());
                }
                Ok(())
            }

            fn poll_flush(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
            ) -> Poll<Result<(), Self::Error>> {
                Poll::Ready(Ok(()))
            }

            fn poll_close(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
            ) -> Poll<Result<(), Self::Error>> {
                Poll::Ready(Ok(()))
            }
        }

        let recorded = Arc::new(Mutex::new(Vec::new()));
        let (control_tx, control_rx) = tokio::sync::mpsc::channel(4);
        let (bulk_tx, bulk_rx) = tokio::sync::mpsc::channel(4);
        bulk_tx
            .send(TungMessage::Text("bulk-1".into()))
            .await
            .expect("queue bulk frame");
        bulk_tx
            .send(TungMessage::Text("bulk-2".into()))
            .await
            .expect("queue bulk frame");
        control_tx
            .send(TungMessage::Text("control".into()))
            .await
            .expect("queue control frame");
        drop(control_tx);
        drop(bulk_tx);

        federation_writer_loop(control_rx, bulk_rx, RecordingSink(Arc::clone(&recorded))).await;

        assert_eq!(
            recorded.lock().expect("recorded frames").as_slice(),
            ["control", "bulk-1", "bulk-2"]
        );
    }

    {
        let _home = IsolatedHome::new();
        let machine = Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
        let state = test_app_state(Arc::clone(&machine), true);
        let (outbound, mut outbound_rx) = tokio::sync::mpsc::channel(16);
        let peer = Arc::new(crate::federation::PeerFanout::with_lanes(
            "mc-peer".to_string(),
            "p".to_string(),
            "peer".to_string(),
            Some("0.1.0".to_string()),
            crate::federation::PeerHealth::default(),
            crate::federation::FedEventSeqMode::RawEventLine,
            outbound.clone(),
            outbound,
        ));
        state
            .peers
            .write()
            .await
            .insert("mc-peer".to_string(), Arc::clone(&peer));

        let actor = test_actor();
        let lookup = super::reconcile_lost_spawn_token_until(
            &state,
            &actor,
            "mc-peer",
            "lt-lost",
            false,
            launch_lookup_deadline(),
        );
        tokio::pin!(lookup);
        assert!(futures::poll!(&mut lookup).is_pending());
        let FedServerMsg::SpawnLookup { request_id, .. } = outbound_rx.try_recv().unwrap() else {
            panic!("expected launch lookup");
        };
        // another peer must be able to reconnect while this owner is still answering.
        drop(state.peers.try_write().expect("reconnect during lookup"));
        peer.pending
            .lock()
            .await
            .remove(&request_id)
            .unwrap()
            .send(FedServerMsg::CommandAck {
                request_id,
                ok: false,
                error: Some("refused".into()),
                error_status: Some(403),
                session_id: None,
                payload: None,
            })
            .unwrap();
        assert!(matches!(
            lookup.await,
            Err(super::PeerRequestError::Unreachable(_))
        ));

        peer.set_protocol_version(crate::federation::FEDERATION_PROTOCOL_SHARE_SNAPSHOT);
        let mut projection = vec![
            (retained_test_item("share-file-p1-a-b-1"), None),
            (
                retained_test_item("share-file-p2-a-b-2"),
                Some("mc-other".into()),
            ),
            (retained_test_item("share-file-p3-a-b-3"), None),
        ];
        use crate::federation::{FEDERATION_PROTOCOL_CURRENT, FEDERATION_PROTOCOL_INSTALL_RELEASE};
        for msg in [
            FedServerMsg::ShareSnapshot {
                machine_id: machine.id().into(),
                shares: projection.iter().map(|(item, _)| item.clone()).collect(),
            },
            FedServerMsg::HelloAck {
                network_id: "net-test".into(),
                protocol_version: FEDERATION_PROTOCOL_CURRENT,
                protocol_min_supported: crate::federation::FEDERATION_PROTOCOL_MIN_SUPPORTED,
                resume_from: HashMap::from([("p101".into(), 123)]),
                coordinator_lan: vec![],
            },
        ] {
            let super::Message::Text(legacy) =
                super::server_frame(FEDERATION_PROTOCOL_INSTALL_RELEASE, &msg).unwrap()
            else {
                panic!("older peers require text");
            };
            let super::Message::Binary(gzip) =
                super::server_frame(FEDERATION_PROTOCOL_CURRENT, &msg).unwrap()
            else {
                panic!("snapshot was not compressed");
            };
            let decoded = TungMessage::Binary(gzip);
            assert_eq!(super::server_frame_text(&decoded).unwrap(), legacy.as_str());
        }
        let mut last = HashMap::new();
        let mut reconnect = HashMap::new();
        for expected in [vec![1, 2], vec![2], vec![], vec![1, 2], vec![1], vec![]] {
            let snapshot = super::share_snapshot_view(&projection, machine.id());
            super::push_share_snapshot(&state, snapshot, &mut last, &reconnect).await;
            let mut sizes = Vec::new();
            while let Ok(FedServerMsg::ShareSnapshot { machine_id, shares }) =
                outbound_rx.try_recv()
            {
                assert_eq!(machine_id, machine.id());
                assert!(
                    shares
                        .iter()
                        .all(|row| row.machine_id == shares[0].machine_id)
                );
                sizes.push(shares.len());
            }
            sizes.sort_unstable();
            assert_eq!(sizes, expected);
            projection[0].0.title = "updated".into();
            if expected.is_empty() {
                reconnect.insert(peer.machine_id.clone(), HashMap::new());
            } else if let Some(known) = reconnect.get_mut(&peer.machine_id) {
                for (owner, rows) in &last {
                    known.insert(owner.clone(), super::share_digest(rows.iter().rev()));
                }
                if expected.len() == 2 {
                    projection[1].0.title = "changed offline".into();
                }
            }
        }

        let mut initial_session = session_record();
        initial_session.id = "p-101".to_string();
        initial_session.slug = Some("initial-slug".to_string());
        initial_session.title = Some("initial-title".to_string());

        handle_fed_client_frame(
            &state,
            &peer,
            &mut super::FederatedMirrorBatch::default(),
            crate::federation::FedClientMsg::SessionStart {
                machine_id: "mc-peer".to_string(),
                session: Box::new(initial_session.clone()),
            },
        )
        .await;

        {
            let mirrored = peer.sessions.read().await;
            assert_eq!(
                mirrored.get("p-101").and_then(|s| s.slug.as_deref()),
                Some("initial-slug")
            );
        }

        let mut renamed_session = initial_session.clone();
        renamed_session.slug = Some("renamed-slug".to_string());
        renamed_session.title = Some("renamed-title".to_string());
        renamed_session.slug_pinned = true;

        handle_fed_client_frame(
            &state,
            &peer,
            &mut super::FederatedMirrorBatch::default(),
            crate::federation::FedClientMsg::SessionStart {
                machine_id: "mc-peer".to_string(),
                session: Box::new(renamed_session.clone()),
            },
        )
        .await;

        {
            let mirrored = peer.sessions.read().await;
            assert_eq!(
                mirrored.get("p-101").and_then(|s| s.slug.as_deref()),
                Some("renamed-slug")
            );
            assert_eq!(
                mirrored.get("p-101").and_then(|s| s.title.as_deref()),
                Some("renamed-title")
            );
            assert_eq!(mirrored.get("p-101").map(|s| s.slug_pinned), Some(true));
        }

        {
            let mut mirrored = peer.sessions.write().await;
            let retired = mirrored.get_mut("p-101").unwrap();
            retired.state = crate::state::State::Exited;
            retired.exit_code = Some(17);
            retired.exited_at_ms = Some(1234);
        }
        let mut sync_session = renamed_session.clone();
        sync_session.slug = Some("sync-renamed-slug".to_string());
        sync_session.title = Some("sync-renamed-title".to_string());
        sync_session.parent_id = Some("p-new-parent".to_string());

        handle_fed_client_frame(
            &state,
            &peer,
            &mut super::FederatedMirrorBatch::default(),
            crate::federation::FedClientMsg::SessionSync {
                machine_id: "mc-peer".to_string(),
                sessions: vec![sync_session],
            },
        )
        .await;

        {
            let mirrored = peer.sessions.read().await;
            assert_eq!(
                mirrored.get("p-101").and_then(|s| s.slug.as_deref()),
                Some("sync-renamed-slug")
            );
            assert_eq!(
                mirrored.get("p-101").and_then(|s| s.title.as_deref()),
                Some("sync-renamed-title")
            );
            let refreshed = mirrored.get("p-101").unwrap();
            assert_eq!(refreshed.parent_id.as_deref(), Some("p-new-parent"));
            assert_eq!(refreshed.state, crate::state::State::Exited);
            assert_eq!(refreshed.exit_code, Some(17));
            assert_eq!(refreshed.exited_at_ms, Some(1234));
        }
    }

    {
        use axum::Extension;
        use axum::body::to_bytes;
        use axum::extract::{Path, State};
        use axum::http::{HeaderMap, HeaderValue, header};

        let _home = IsolatedHome::new();
        let machine = Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
        let state = test_app_state(Arc::clone(&machine), true);
        let transfer_id = "0123456789abcdef0123456789abcdef";
        state
            .peer_update_sources
            .lock()
            .expect("peer update sources")
            .insert(
                transfer_id.to_string(),
                super::PeerUpdateSource {
                    machine_id: machine.id().to_string(),
                    binary: Arc::from(&b"0123456789"[..]),
                    runtime: Arc::from(&b"runtime"[..]),
                },
            );
        let mut actor = test_actor();
        actor.machine_id = Some(machine.id().to_string());
        let mut headers = HeaderMap::new();
        headers.insert(header::RANGE, HeaderValue::from_static("bytes=2-5"));
        let response = super::machine_update_artifact_handler(
            State(state.clone()),
            Extension(actor.clone()),
            Path((
                machine.id().to_string(),
                transfer_id.to_string(),
                "binary".to_string(),
            )),
            headers.clone(),
        )
        .await
        .expect("target reads range");
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_RANGE)
                .and_then(|value| value.to_str().ok()),
            Some("bytes 2-5/10")
        );
        assert_eq!(
            to_bytes(response.into_body(), 16)
                .await
                .expect("range body"),
            &b"2345"[..]
        );

        actor.machine_id = Some("mc-other".to_string());
        assert!(
            super::machine_update_artifact_handler(
                State(state),
                Extension(actor),
                Path((
                    machine.id().to_string(),
                    transfer_id.to_string(),
                    "binary".to_string(),
                )),
                headers,
            )
            .await
            .is_err(),
            "a different machine must not read the artifact"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn daemon_send_requires_current_delivery_and_human_input_safety() {
    {
        let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
        let machine = Arc::new(crate::machine::Machine::load_or_init().unwrap());
        let state = test_app_state(machine, false);
        let item = crate::inbox::post(crate::inbox::NewInboxItem {
            kind: Some(crate::inbox::InboxKind::Question),
            title: "synthetic blocking question".into(),
            payload: crate::inbox::InboxPayload {
                awaiting_answer: Some(true),
                ..Default::default()
            },
            ..Default::default()
        })
        .unwrap();
        let limits = super::FederatedReadLimits {
            bulk: Arc::new(tokio::sync::Semaphore::new(super::FED_DATA_CONCURRENCY)),
            metadata: Arc::new(tokio::sync::Semaphore::new(super::FED_METADATA_CONCURRENCY)),
            command_output: Arc::new(tokio::sync::Semaphore::new(
                super::FED_COMMAND_OUTPUT_CONCURRENCY,
            )),
            session_view: Arc::new(tokio::sync::Semaphore::new(
                super::FED_SESSION_VIEW_CONCURRENCY,
            )),
            inflight: Arc::new(std::sync::Mutex::new(HashMap::new())),
        };
        for (item_id, should_ack) in [(item.item_id, true), ("i-missing-record".into(), false)] {
            let (control_tx, mut control_rx) = tokio::sync::mpsc::channel(1);
            let (bulk_tx, _bulk_rx) = tokio::sync::mpsc::channel(1);
            let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::channel(1);
            super::dispatch_fed_server_frame(
                &state,
                &control_tx,
                &bulk_tx,
                &cmd_tx,
                &limits,
                crate::federation::FEDERATION_PROTOCOL_CURRENT,
                FedServerMsg::InboxAnswer {
                    item_id: item_id.clone(),
                    answer: "synthetic answer".into(),
                    answer_data: None,
                    answered_at_ms: 123,
                    session_id: None,
                    title: None,
                },
            )
            .await;
            drop(control_tx);
            let ack = control_rx.recv().await;
            if should_ack {
                let ack: crate::federation::FedClientMsg =
                    serde_json::from_str(ack.unwrap().to_text().unwrap()).unwrap();
                assert!(
                    matches!(ack, crate::federation::FedClientMsg::InboxAnswerAck { item_id: id } if id == item_id)
                );
                assert_eq!(
                    crate::inbox::load(&item_id).unwrap().answer.as_deref(),
                    Some("synthetic answer")
                );
            } else {
                assert!(
                    ack.is_none(),
                    "failed recording must retain coordinator delivery responsibility"
                );
            }
        }
    }

    {
        use crate::authorization::ActorKind;
        use crate::delivery::SendDelivery;

        let (_env, home) = crate::test_env::EnvGuard::temp_state_home();
        std::fs::create_dir_all(home.join("config/rules")).unwrap();
        std::fs::write(
            home.join("config/rules/mail-delivery.ts"),
            "import { defineRule } from 'team-machine'\nexport default defineRule<'mail-delivery'>((ctx) => {\n  const { recipient } = ctx.state as { recipient: { chat_throttle_ms: number | null, throttle_interval_ms: number | null } }\n  const interval = recipient.chat_throttle_ms ?? recipient.throttle_interval_ms\n  return interval ? { action: 'throttle', interval_ms: interval, reason: 'throttled' } : { action: 'immediate', reason: 'open' }\n})\n",
        )
        .unwrap();
        let machine = Arc::new(crate::machine::Machine::load_or_init().unwrap());
        let state = test_app_state(machine.clone(), false);
        let id = "ab-chat-throttle";
        let mut record = session_record();
        record.id = id.into();
        record.machine_id = Some(machine.id().into());
        record.parent_id = Some("ab-throttle-parent".into());
        record.harness = Harness::Claude;
        record.wrapper_protocol_version = Some(crate::session::WRAPPER_PROTOCOL_CURRENT);
        record.state = crate::state::State::Idle;
        record.socket_path = crate::paths::socket_path(id).unwrap();
        record.events_path = crate::paths::events_path(&record.scope, id).unwrap();
        crate::events::EventLog::create(record.events_path.clone()).unwrap();
        crate::session::write_record(&record).unwrap();
        let listener = std::os::unix::net::UnixListener::bind(&record.socket_path).unwrap();
        let wrapper = std::thread::spawn(move || {
            loop {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut request)
                    .unwrap();
                if request.is_empty() {
                    continue;
                }
                let request: serde_json::Value = serde_json::from_str(&request).unwrap();
                if request["kind"] == "term_input" {
                    stream.write_all(b"ok\n").unwrap();
                } else if request["kind"] == "delivery_capability" {
                    stream.write_all(b"codex_app_server_v2\n").unwrap();
                } else {
                    assert_eq!(request["kind"], "send");
                    assert_eq!(request["enter"], true);
                    let text = request["text"].as_str().unwrap();
                    let from_terminal = text.starts_with("A verified CLI question");
                    if text.starts_with("An urgent question") {
                        assert_eq!(request["urgent"], true);
                    }
                    if text.starts_with("A priority question") {
                        assert_eq!(request["urgent"], false);
                        stream.write_all(b"queued_mid_turn: turn active\n").unwrap();
                        continue;
                    }
                    if from_terminal {
                        assert!(text.contains("Another landing finished"));
                    } else {
                        assert!(
                            text.starts_with("Check the patch")
                                || text.starts_with("An urgent question")
                                || text.starts_with("A large sender question")
                                || text.starts_with("A scheduled wake")
                                || text == "A human question",
                            "{text}"
                        );
                    }
                    if text.starts_with("Check the patch")
                        || text.starts_with("An urgent question")
                        || text.starts_with("A large sender question")
                        || text.starts_with("A scheduled wake")
                    {
                        stream.write_all(b"ok\n").unwrap();
                    } else {
                        stream.write_all(b"inserted\n").unwrap();
                    }
                    if from_terminal {
                        break;
                    }
                }
            }
        });

        crate::commands::throttle::apply(id, Some(1_200_000), false, false, false).unwrap();
        record.throttle_interval_ms = Some(1_200_000);
        crate::session::write_record(&record).unwrap();
        let mut parent = test_actor();
        parent.id = "ab-throttle-parent".into();
        parent.kind = ActorKind::AgentSession;
        let mut human = test_actor();
        human.kind = ActorKind::HumanDevice;
        let send = |text, message_id: &str, actor| super::SafeSendRequest {
            id,
            text,
            enter: true,
            source_session: None,
            client_message_id: Some(message_id.into()),
            bypass_attached_human: false,
            priority: SendPriority::Regular,
            hold: None,
            actor,
        };
        let parent = super::safe_send(&state, send("Check the patch", "agent-check", parent))
            .await
            .unwrap();
        let service = super::safe_send(
            &state,
            send("The build finished", "wait-wake:build:1", test_actor()),
        )
        .await
        .unwrap();
        let mut cli = test_actor();
        cli.kind = ActorKind::LocalCli;
        let landing = super::safe_send(
            &state,
            super::SafeSendRequest {
                source_session: Some("cli@builder".into()),
                ..send("A landing finished", "local:cli:builder:1:1", cli.clone())
            },
        )
        .await
        .unwrap();
        // leading-edge debounce: the first automated send after a quiet
        // window lands immediately, and subsequent automated sends (service
        // wakes and unverified shell sends) coalesce into one window.
        assert_eq!(parent, SendDelivery::Delivered);
        let SendDelivery::Throttled {
            deliver_at_ms,
            window_size: 1,
            ..
        } = service
        else {
            panic!("service wake did not open the leading-edge window: {service:?}");
        };
        assert!(matches!(
            landing,
            SendDelivery::Throttled { deliver_at_ms: at, window_size: 2, .. }
            if at == deliver_at_ms
        ));
        let unread = crate::mailbox::read_unread(&record.scope, id).unwrap();
        assert_eq!(unread.len(), 2);
        assert!(
            unread
                .iter()
                .all(|message| message.deliver_after_ms == deliver_at_ms)
        );

        let delivered = super::safe_send(
            &state,
            send("A scheduled wake", "wake:w-explicit:1", test_actor()),
        )
        .await
        .unwrap();
        assert_eq!(delivered, SendDelivery::Delivered);

        let mut agent = test_actor();
        agent.kind = ActorKind::AgentSession;
        record.state = crate::state::State::Running;
        record.input_ready_at_ms = Some(crate::events::now_ms());
        crate::session::write_record(&record).unwrap();
        for (source, sender) in [(None, agent.clone()), (Some("cli@builder"), cli.clone())] {
            let queued = super::safe_send(
                &state,
                super::SafeSendRequest {
                    priority: SendPriority::Urgent,
                    source_session: source.map(str::to_owned),
                    ..send(
                        "Urgent automated notice",
                        source.unwrap_or("urgent-agent"),
                        sender,
                    )
                },
            )
            .await
            .unwrap();
            assert!(matches!(queued, SendDelivery::Throttled { .. }));
        }
        let unread = crate::mailbox::read_unread(&record.scope, id).unwrap();
        assert_eq!(unread.len(), 2);
        assert!(
            unread
                .iter()
                .all(|message| message.body.starts_with("[team-machine] Urgent message"))
        );
        let delivered = super::safe_send(
            &state,
            super::SafeSendRequest {
                priority: SendPriority::Urgent,
                ..send("An urgent question", "urgent-human", human.clone())
            },
        )
        .await
        .unwrap();
        assert_eq!(delivered, SendDelivery::Delivered);
        let priority = super::safe_send(
            &state,
            super::SafeSendRequest {
                priority: SendPriority::Priority,
                ..send("A priority question", "priority-agent", agent.clone())
            },
        )
        .await
        .unwrap();
        assert!(matches!(priority, SendDelivery::QueuedMidTurn { .. }));
        record.state = crate::state::State::Idle;
        crate::session::write_record(&record).unwrap();

        agent.large_model = true;
        let delivered = super::safe_send(
            &state,
            send("A large sender question", "large-agent", agent),
        )
        .await
        .unwrap();
        assert!(matches!(delivered, SendDelivery::Throttled { .. }));
        assert_eq!(
            crate::mailbox::read_unread(&record.scope, id)
                .unwrap()
                .len(),
            1
        );

        super::safe_send(
            &state,
            super::SafeSendRequest {
                source_session: Some("cli@builder".into()),
                ..send(
                    "Another landing finished",
                    "local:cli:builder:1:3",
                    cli.clone(),
                )
            },
        )
        .await
        .unwrap();
        let delivered = super::safe_send(
            &state,
            send("A human question", "local:human-chat:1:1", human),
        )
        .await
        .unwrap();
        assert!(matches!(delivered, SendDelivery::Inserted { .. }));
        let delivered = super::safe_send(
            &state,
            send("A verified CLI question", "local:cli:builder:1:2", cli),
        )
        .await
        .unwrap();
        assert!(matches!(delivered, SendDelivery::Inserted { .. }));
        wrapper.join().unwrap();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn expired_owner_send_queues_on_the_fleet_command_and_delivers_on_reconnect() {
    let (_env, home) = crate::test_env::EnvGuard::temp_state_home();
    let machine = Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
    let state = test_app_state(machine, false);
    let id = "m30348";
    let owner = "mc-offline-owner";
    state.fleet_session_authorization.write().await.insert(
        id.to_string(),
        super::FleetSessionAuthorizationContext::owner(owner),
    );
    std::fs::write(home.join("cloud-writer.json"), b"{}").expect("cloud marker");
    let mut writer = tokio::process::Command::new("python3")
        .args([
            "-c",
            "import time; print(\"ready\", flush=True); time.sleep(120)",
            "team-machine-cloud-writer",
        ])
        .arg(&home)
        .arg("fixture-owner-token")
        .stdout(std::process::Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .expect("fixture writer");
    let mut ready = String::new();
    tokio::io::AsyncBufReadExt::read_line(
        &mut tokio::io::BufReader::new(writer.stdout.take().expect("writer stdout")),
        &mut ready,
    )
    .await
    .expect("writer startup handshake");
    assert_eq!(ready.trim(), "ready");
    std::fs::write(
        home.join("cloud-writer.pid"),
        serde_json::to_vec(&json!({
            "version": 1, "pid": writer.id().expect("writer pid"),
            "ownerToken": "fixture-owner-token"
        }))
        .expect("writer receipt"),
    )
    .expect("write writer receipt");

    let instance = "offline-queue-sidecar";
    let liveness = Arc::new(std::sync::Mutex::new("expired".to_string()));
    let held = Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
    let owner_back = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let snapshot_liveness = Arc::clone(&liveness);
    let router = axum::Router::new()
            .route(
                "/v1/fleet.resolve",
                axum::routing::post(move || async move {
                    axum::Json(json!({
                        "version": 1, "instance_id": instance, "matches": [],
                        "projection": {"complete": true, "missing_machine_ids": []}
                    }))
                }),
            )
            .route(
                "/v1/fleet.snapshot",
                axum::routing::post(move || {
                    let liveness = snapshot_liveness.lock().expect("liveness").clone();
                    async move {
                        axum::Json(json!({
                            "version": 1, "instance_id": instance, "complete": true,
                            "membership_source": "fixture", "truncated": false,
                            "next_cursor": null, "continuation": null,
                            "machines": [{
                                "completeness": {
                                    "machine_id": owner, "expected": true, "state": "complete",
                                    "cursor": {"present": true, "acked_seq": 1, "observed_at_ms": null},
                                    "route": {"present": true, "observed_at_ms": null, "age_ms": 360000, "interval_ms": 15000}
                                },
                                "machine": null, "projects": [], "worktrees": [],
                                "sessions": [{
                                    "row": {"id": id, "live": true, "state": "running"},
                                    "messages": [],
                                    "liveness": {"source": "cloud_lease", "state": liveness,
                                        "observed_at_ms": 1, "age_ms": 360000,
                                        "interval_ms": 15000, "projection_complete": true}
                                }]
                            }]
                        }))
                    }
                }),
            )
            .route(
                "/v1/command.enqueue",
                axum::routing::post({
                    let held = Arc::clone(&held);
                    move |axum::Json(request): axum::Json<serde_json::Value>| {
                        let held = Arc::clone(&held);
                        async move {
                            let mut held = held.lock().expect("held");
                            if !held
                                .iter()
                                .any(|prior| prior["command_id"] == request["command_id"])
                            {
                                held.push(request.clone());
                            }
                            axum::Json(json!({
                                "version": 1, "instance_id": instance,
                                "command_id": request["command_id"], "state": "pending",
                            }))
                        }
                    }
                }),
            )
            .route(
                "/v1/command.wait",
                axum::routing::post({
                    let owner_back = Arc::clone(&owner_back);
                    move |axum::Json(request): axum::Json<serde_json::Value>| {
                        let owner_back = Arc::clone(&owner_back);
                        async move {
                            if owner_back.load(std::sync::atomic::Ordering::SeqCst) {
                                axum::Json(json!({
                                    "version": 1, "instance_id": instance,
                                    "command_id": request["command_id"],
                                    "state": "acked-applied",
                                    "result": {"status": "delivered"},
                                }))
                            } else {
                                axum::Json(json!({
                                    "version": 1, "instance_id": instance,
                                    "command_id": request["command_id"], "state": "pending",
                                }))
                            }
                        }
                    }
                }),
            );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    state
        .fleet_registry
        .register(crate::fleet::Registration {
            version: 1,
            instance_id: instance.into(),
            pid: writer.id().unwrap(),
            port: listener.local_addr().unwrap().port(),
            phase: crate::fleet::SidecarPhase::Serving,
            started_at_ms: crate::session::now_ms(),
        })
        .await;
    let sidecar = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let send = |text: &str, client_message_id: Option<&str>, actor: crate::authorization::Actor| {
        let state = state.clone();
        let text = text.to_string();
        let client_message_id = client_message_id.map(str::to_string);
        async move {
            super::safe_send(
                &state,
                super::SafeSendRequest {
                    id,
                    text: &text,
                    enter: true,
                    source_session: None,
                    client_message_id,
                    bypass_attached_human: false,
                    priority: SendPriority::Regular,
                    hold: None,
                    actor,
                },
            )
            .await
        }
    };

    let first = send(
        "the flag answer",
        Some("local:offline-queue:1"),
        test_actor(),
    )
    .await
    .expect("expired-owner send is accepted");
    assert!(
        matches!(first, crate::delivery::SendDelivery::PendingOffline { .. }),
        "expired lease queues, never refuses: {first:?}"
    );
    assert_eq!(first.exit_code(), 0);
    assert_eq!(first.row_status(), "queued");
    let line = first.human_line(id);
    assert!(
        line.contains("last seen 6m ago"),
        "ack keeps lease evidence: {line}"
    );
    assert!(
        line.contains("local:offline-queue:1"),
        "ack names the durable handle: {line}"
    );
    let held_now = held.lock().expect("held").clone();
    assert_eq!(held_now.len(), 1, "the edge holds one durable command");
    assert_eq!(held_now[0]["kind"], "send");
    assert_eq!(held_now[0]["session_id"], id);
    assert_eq!(held_now[0]["machine_id"], owner);
    assert_eq!(held_now[0]["command_id"], "local:offline-queue:1");
    assert_eq!(held_now[0]["payload"]["text"], "the flag answer");

    owner_back.store(true, std::sync::atomic::Ordering::SeqCst);
    let second = send(
        "the flag answer",
        Some("local:offline-queue:1"),
        test_actor(),
    )
    .await
    .expect("reconnect send applies");
    assert_eq!(second, crate::delivery::SendDelivery::Delivered);
    assert_eq!(
        held.lock().expect("held").len(),
        1,
        "the retry reuses the durable handle; the edge still holds one command"
    );

    *liveness.lock().expect("liveness") = "dead".to_string();
    owner_back.store(false, std::sync::atomic::Ordering::SeqCst);
    let dead = send("late words", Some("local:offline-queue:2"), test_actor())
        .await
        .expect("dead-owner send answers");
    assert!(
        matches!(dead, crate::delivery::SendDelivery::Offline { .. }),
        "dead owner refuses: {dead:?}"
    );
    assert_eq!(dead.exit_code(), 1);
    assert_eq!(
        held.lock().expect("held").len(),
        1,
        "a dead owner is refused before any enqueue"
    );

    let unknown = super::safe_send(
        &state,
        super::SafeSendRequest {
            id: "m99999",
            text: "words for nobody",
            enter: true,
            source_session: None,
            client_message_id: Some("local:offline-queue:3".to_string()),
            bypass_attached_human: false,
            priority: SendPriority::Regular,
            hold: None,
            actor: test_actor(),
        },
    )
    .await
    .expect("unknown send answers");
    assert!(
        matches!(
            unknown,
            crate::delivery::SendDelivery::Offline { ref reason }
            if reason == "session not found"
        ),
        "unknown session refuses as not found: {unknown:?}"
    );
    assert_eq!(
        held.lock().expect("held").len(),
        1,
        "an unknown session never reaches the queue"
    );

    let mut denied = test_actor();
    denied.grants.clear();
    let forbidden = send("the flag answer", Some("local:offline-queue:4"), denied).await;
    assert!(forbidden.is_err(), "an ungranted send is forbidden");
    assert_eq!(
        held.lock().expect("held").len(),
        1,
        "a forbidden send never reaches the queue"
    );

    sidecar.abort();
    writer.kill().await.unwrap();
}

// points `TM_HOME` and `HOME` at a throwaway directory, restoring both on drop; exact configured project paths may use `~`, so a hermetic inventory test owns both.
struct IsolatedHome {
    _env: crate::test_env::EnvGuard,
    _dir: tempfile::TempDir,
}

impl IsolatedHome {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("home");
        std::fs::create_dir(dir.path().join("config")).unwrap();
        let mut env = crate::test_env::EnvGuard::new();
        env.set_var("TM_HOME", dir.path());
        env.set_var("HOME", dir.path());
        Self {
            _env: env,
            _dir: dir,
        }
    }

    fn path(&self) -> &std::path::Path {
        self._dir.path()
    }
}

/// `@rocicorp/zero`'s WS upgrade ships its auth as `Sec-WebSocket-Protocol: urlencoded(base64(JSON({initConnectionMessage, authToken})))`; auth_middleware must decode it because Zero forbids `?token=` and the JS WebSocket API forbids custom headers.
#[test]
fn token_from_sync_subprotocol_decodes_zero_and_orez_bearers() {
    use base64::{
        Engine as _,
        engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    };
    let payload = json!({
        "initConnectionMessage": ["initConnection", {"desiredQueriesPatch": []}],
        "authToken": "zeRo-test-bearer-Aa1"
    });
    let encoded = crate::url_encoding::encode(&STANDARD.encode(payload.to_string()), true);
    assert_eq!(
        token_from_sync_subprotocol(&encoded).as_deref(),
        Some("zeRo-test-bearer-Aa1")
    );

    let wake = URL_SAFE_NO_PAD.encode("orez-wake-bearer-Aa1");
    assert_eq!(
        token_from_sync_subprotocol(&format!("other, orez-auth.{wake}")).as_deref(),
        Some("orez-wake-bearer-Aa1")
    );
    for invalid in ["", "not-base64-at-all!!!", "orez-auth.", "orez-auth.!!"] {
        assert_eq!(token_from_sync_subprotocol(invalid), None);
    }
}

#[tokio::test]
async fn a_download_over_the_single_request_limit_arrives_whole() {
    // slack files over 10 MB were dropped, so a partner's app never reached an agent.
    let _home = IsolatedHome::new();
    let machine = Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
    let state = test_app_state(machine, false);
    let mut record = session_record();
    record.machine_id = Some(state.machine_id.to_string());
    record.socket_path = crate::paths::socket_path(&record.id).expect("socket path");
    crate::session::write_record(&record).expect("session record");

    let file: Vec<u8> = (0..MAX_IMAGE_ATTACHMENT_BYTES + 12_345)
        .map(|index| (index % 251) as u8)
        .collect();
    let body = |bytes: &[u8]| {
        let parts: Vec<_> = bytes
            .chunks(700_001)
            .map(|part| Ok::<_, std::io::Error>(axum::body::Bytes::copy_from_slice(part)))
            .collect();
        futures::stream::iter(parts)
    };
    let stage = |bytes: &[u8]| {
        let (body, state, id) = (body(bytes), state.clone(), record.id.clone());
        let total = file.len() as u64;
        async move {
            super::session_control::stage_attachment_stream(
                &state,
                &test_actor(),
                &id,
                "app.ipa",
                total,
                body,
            )
            .await
        }
    };
    let staged = stage(&file).await.expect("staged file");
    assert!(std::fs::read(staged.path).expect("stored file") == file);
    assert!(stage(&file[..file.len() - 1]).await.is_err());
}

#[tokio::test(flavor = "current_thread")]
async fn persisted_content_and_attachments_keep_owner_and_redaction() {
    // session-content responses are redacted by this daemon, and the export carries its own content type; the envelope around items and the remote export lanes were once left unredacted.
    {
        use axum::body::Body;
        use tower::ServiceExt as _;

        let home = IsolatedHome::new();
        let machine = Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
        let state = test_app_state(machine, false);
        let secret = "token=abc123def456ghi789";
        let mut record = session_record();
        record.id = "export-owner".to_string();
        record.machine_id = Some(state.machine_id.to_string());
        record.title = Some(format!("deploy {secret}"));
        record.socket_path = crate::paths::socket_path(&record.id).expect("socket path");
        record.pty_log_path =
            crate::paths::pty_log_path(&record.scope, &record.id).expect("pty log path");
        record.events_path =
            crate::paths::events_path(&record.scope, &record.id).expect("events path");
        record.summary_path =
            crate::paths::summary_path(&record.scope, &record.id).expect("summary path");
        std::fs::create_dir_all(record.events_path.parent().expect("events parent"))
            .expect("create events directory");
        std::fs::write(
            &record.events_path,
            format!(
                concat!(
                    "{{\"kind\":\"send\",\"ts_ms\":1,\"text\":\"hello\",\"enter\":true,\"message_id\":null}}\n",
                    "{{\"kind\":\"activity\",\"ts_ms\":2,\"source\":\"native {secret}\",\"confidence\":\"high\",",
                    "\"type\":\"assistant_message\",\"text\":\"done\"}}\n"
                ),
                secret = secret
            ),
        )
        .expect("write owner events");
        crate::session::write_record(&record).expect("owner session record");

        let permission_path = home._dir.path().join("config/permissions/export.yaml");
        std::fs::create_dir_all(permission_path.parent().expect("permissions parent"))
            .expect("create permissions directory");
        std::fs::write(
            &permission_path,
            "schema: 1\ngrants:\n  - action: session.content.read\n    scope:\n      kind: session\n      resource: export-owner\n",
        )
        .expect("write export permissions");
        let principal_path = home._dir.path().join("config/principals/phone.yaml");
        std::fs::create_dir_all(principal_path.parent().expect("principals parent"))
            .expect("create principals directory");
        std::fs::write(
            principal_path,
            "schema: 1\nkind: human_device\nsubject: phone\npermissions: global:export\n",
        )
        .expect("write phone principal");
        let actor = super::configured_principal_actor(
            crate::config_engine::PrincipalKind::HumanDevice,
            "phone",
            crate::session::now_ms(),
        )
        .expect("configured phone actor");

        let route = || {
            axum::Router::new()
                .route(
                    "/api/sessions/{id}/export",
                    axum::routing::get(super::conversation_export_handler),
                )
                .layer(axum::Extension(actor.clone()))
                .with_state(state.clone())
        };
        let response = route()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/api/sessions/export-owner/export?format=json")
                    .body(Body::empty())
                    .expect("export request"),
            )
            .await
            .expect("export response");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("application/json; charset=utf-8")
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("export body");
        let body = String::from_utf8(body.to_vec()).expect("utf-8 export");
        assert!(
            !body.contains(secret),
            "the export envelope must not carry a secret verbatim: {body}"
        );
        assert!(
            body.contains("[REDACTED"),
            "the secret must be replaced by a redaction marker: {body}"
        );

        let detail = axum::Router::new()
            .route(
                "/api/sessions/{id}/transcript/detail",
                axum::routing::get(super::transcript_detail_handler),
            )
            .layer(axum::Extension(actor.clone()))
            .with_state(state.clone())
            .oneshot(
                axum::http::Request::builder()
                    .uri("/api/sessions/export-owner/transcript/detail?source_first_seq=1&source_last_seq=2")
                    .body(Body::empty())
                    .expect("detail request"),
            )
            .await
            .expect("detail response");
        assert_eq!(detail.status(), StatusCode::OK);
        let detail_body = axum::body::to_bytes(detail.into_body(), usize::MAX)
            .await
            .expect("detail body");
        let detail_body = String::from_utf8(detail_body.to_vec()).expect("utf-8 detail");
        assert!(
            !detail_body.contains(secret),
            "transcript detail must not return a secret verbatim: {detail_body}"
        );
        assert!(
            detail_body.contains("[REDACTED"),
            "the secret must be replaced by a redaction marker: {detail_body}"
        );

        let markdown = route()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/api/sessions/export-owner/export?format=markdown")
                    .body(Body::empty())
                    .expect("markdown export request"),
            )
            .await
            .expect("markdown export response");
        assert_eq!(
            markdown
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("text/markdown; charset=utf-8")
        );
    }

    {
        use axum::body::Body;
        use tower::ServiceExt as _;

        async fn answer_one_machine_request(
            peer: &Arc<crate::federation::PeerFanout>,
            control: &mut tokio::sync::mpsc::Receiver<crate::federation::FedServerMsg>,
            expected_actor: &str,
        ) -> bool {
            let (actor, request_id, action) =
                match control.recv().await.expect("federated attachment request") {
                    crate::federation::FedServerMsg::MachineRequest {
                        actor,
                        request_id,
                        action,
                    } => (actor, request_id, action),
                    other => panic!("unexpected federation request: {other:?}"),
                };
            assert_eq!(actor.id, expected_actor, "request actor must reach owner");
            assert!(matches!(
                action,
                crate::federation::MachineAction::AttachmentRead { .. }
            ));
            let result = super::apply_rebound_local_machine_action(&actor, action);
            let allowed = result.is_ok();
            let ack = match result {
                Ok(outcome) => crate::federation::FedServerMsg::DataAck {
                    request_id: request_id.clone(),
                    ok: true,
                    error: None,
                    error_code: None,
                    payload: Some(outcome.payload),
                },
                Err(error) => crate::federation::FedServerMsg::DataAck {
                    request_id: request_id.clone(),
                    ok: false,
                    error: Some(format!("{error:#}")),
                    error_code: None,
                    payload: None,
                },
            };
            peer.pending
                .lock()
                .await
                .remove(&request_id)
                .expect("pending machine request")
                .send(ack)
                .expect("deliver machine response");
            allowed
        }

        let home = IsolatedHome::new();
        let machine = Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
        let state = test_app_state(machine, false);
        let mut record = session_record();
        record.id = "attachment-owner".to_string();
        record.machine_id = Some(state.machine_id.to_string());
        record.socket_path = crate::paths::socket_path(&record.id).expect("socket path");
        record.pty_log_path =
            crate::paths::pty_log_path(&record.scope, &record.id).expect("pty log path");
        record.events_path =
            crate::paths::events_path(&record.scope, &record.id).expect("events path");
        record.summary_path =
            crate::paths::summary_path(&record.scope, &record.id).expect("summary path");
        crate::session::write_record(&record).expect("owner session record");
        let bytes = b"\x89PNG\r\n\x1a\nattachment";
        let image_type = detect_image_attachment_type(bytes).expect("png type");
        let stored =
            store_attachment(&record.id, None, bytes, image_type).expect("store attachment");
        let permission_path = home._dir.path().join("config/permissions/attachment.yaml");
        std::fs::create_dir_all(permission_path.parent().expect("permissions parent"))
            .expect("create permissions directory");
        std::fs::write(
            &permission_path,
            "schema: 1\ngrants:\n  - action: session.content.read\n    scope:\n      kind: session\n      resource: attachment-owner\n",
        )
        .expect("write attachment permissions");
        let principal_path = home._dir.path().join("config/principals/phone.yaml");
        std::fs::create_dir_all(principal_path.parent().expect("principals parent"))
            .expect("create principals directory");
        std::fs::write(
            principal_path,
            "schema: 1\nkind: human_device\nsubject: phone\npermissions: global:attachment\n",
        )
        .expect("write phone principal");
        let owner_actor = super::configured_principal_actor(
            crate::config_engine::PrincipalKind::HumanDevice,
            "phone",
            crate::session::now_ms(),
        )
        .expect("configured phone actor");
        let mut unrelated_actor = owner_actor.clone();
        unrelated_actor.grants[0].scope = crate::config_engine::PermissionScope::Resource {
            kind: crate::config_engine::ExplicitResourceKind::Session,
            resource: "different-session".to_string(),
        };
        let request = || {
            axum::http::Request::builder()
                .uri(format!("/api/attachments/{}", stored.id))
                .body(Body::empty())
                .expect("attachment request")
        };
        let route = |actor| {
            axum::Router::new()
                .route(
                    "/api/attachments/{id}",
                    axum::routing::get(super::attachment_handler),
                )
                .layer(axum::Extension(actor))
                .with_state(state.clone())
        };
        let forwarded_owner = route(owner_actor.clone())
            .oneshot(request())
            .await
            .expect("forwarded owner response");
        assert_eq!(forwarded_owner.status(), StatusCode::OK);
        let forwarded_other_session = route(unrelated_actor)
            .oneshot(request())
            .await
            .expect("forwarded unrelated response");
        assert_eq!(forwarded_other_session.status(), StatusCode::FORBIDDEN);

        let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::channel(2);
        let (control_tx, mut control_rx) = tokio::sync::mpsc::channel(2);
        let peer = Arc::new(crate::federation::PeerFanout::with_lanes(
            "mc-peer".to_string(),
            "p".to_string(),
            "peer".to_string(),
            Some("0.1.0".to_string()),
            crate::federation::PeerHealth::default(),
            crate::federation::FedEventSeqMode::RawEventLine,
            outbound_tx,
            control_tx,
        ));
        state
            .peers
            .write()
            .await
            .insert("mc-peer".to_string(), Arc::clone(&peer));
        let remote_request = |actor| {
            axum::Router::new()
                .route(
                    "/api/attachments/{id}",
                    axum::routing::get(super::attachment_handler),
                )
                .layer(axum::Extension(actor))
                .with_state(state.clone())
                .oneshot(
                    axum::http::Request::builder()
                        .uri(format!("/api/attachments/{}?machine_id=mc-peer", stored.id))
                        .body(Body::empty())
                        .expect("remote attachment request"),
                )
        };

        let owner_read = remote_request(owner_actor.clone());
        let owner_answer = answer_one_machine_request(&peer, &mut control_rx, "phone");
        let (owner_response, owner_allowed) = tokio::join!(owner_read, owner_answer);
        let owner_response = owner_response.expect("remote owner response");
        assert!(owner_allowed);
        assert_eq!(owner_response.status(), StatusCode::OK);
        assert_eq!(
            axum::body::to_bytes(owner_response.into_body(), MAX_IMAGE_ATTACHMENT_BYTES)
                .await
                .expect("remote attachment body")
                .as_ref(),
            bytes
        );

        std::fs::write(
            home._dir.path().join("config/fleet/permissions/attachment.yaml"),
            "grants:\n  - action: session.content.read\n    scope:\n      kind: session\n      resource: different-session\n",
        )
        .expect("narrow phone permissions away from attachment owner");
        crate::config_engine::refresh_runtime_global_snapshot().expect("narrowed permissions load");
        let unrelated_read = remote_request(owner_actor.clone());
        let unrelated_answer = answer_one_machine_request(&peer, &mut control_rx, "phone");
        let (unrelated_response, unrelated_allowed) =
            tokio::join!(unrelated_read, unrelated_answer);
        assert!(!unrelated_allowed);
        assert_eq!(
            unrelated_response
                .expect("remote unrelated response")
                .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );

        let metadata = super::attachment_metadata_path(
            &crate::paths::attachments_dir().expect("attachments dir"),
            &stored.id,
        );
        let original_metadata = std::fs::read(&metadata).expect("read owner metadata");
        let mut changed_metadata: AttachmentMetadata =
            serde_json::from_slice(&original_metadata).expect("decode owner metadata");
        changed_metadata.size_bytes = Some(bytes.len() as u64 + 1);
        std::fs::write(
            &metadata,
            serde_json::to_vec_pretty(&changed_metadata).expect("encode changed metadata"),
        )
        .expect("tamper owner metadata");
        let mismatched = route(owner_actor.clone())
            .oneshot(request())
            .await
            .expect("mismatched metadata response");
        assert_eq!(mismatched.status(), StatusCode::INTERNAL_SERVER_ERROR);

        // dropping an integrity field is the same tamper as changing it: a read that finds one absent must refuse rather than skip the check.
        let mut stripped_metadata: AttachmentMetadata =
            serde_json::from_slice(&original_metadata).expect("decode owner metadata");
        assert_eq!(stripped_metadata.schema, 2);
        stripped_metadata.sha256 = None;
        std::fs::write(
            &metadata,
            serde_json::to_vec_pretty(&stripped_metadata).expect("encode stripped metadata"),
        )
        .expect("strip owner checksum");
        let stripped = route(owner_actor.clone())
            .oneshot(request())
            .await
            .expect("stripped metadata response");
        assert_eq!(stripped.status(), StatusCode::INTERNAL_SERVER_ERROR);

        std::fs::write(&metadata, original_metadata).expect("restore owner metadata");
        std::fs::remove_file(metadata).expect("remove owner metadata");
        let missing_owner = route(owner_actor)
            .oneshot(request())
            .await
            .expect("missing owner response");
        assert_eq!(missing_owner.status(), StatusCode::NOT_FOUND);
    }
}

#[test]
fn retirement_backstop_preserves_unfinished_user_state() {
    {
        let config = ReapConfig::new();
        let now = 10 * 60 * 60_000;
        let backstop = 60 * 60_000;
        let children: HashSet<String> = HashSet::new();
        let mut record = session_record();
        config.bind(&mut record, "reap");
        record.kind = crate::session::SessionKind::Worker;
        record.parent_id = Some("ab-parent".to_string());
        record.state = State::Idle;
        record.last_state_change_ms = now - backstop - 1;
        assert!(is_finish_backstop_candidate(
            &record, now, backstop, &children
        ));

        assert!(super::finish_backstop_consented(&record));
        let mut persistent = record.clone();
        config.bind(&mut persistent, "persistent");
        assert!(!super::finish_backstop_consented(&persistent));
        let mut inline = record.clone();
        inline.agent = None;
        assert!(!super::finish_backstop_consented(&inline));

        let mut errored = record.clone();
        errored.state = State::Errored;
        assert!(is_finish_backstop_candidate(
            &errored, now, backstop, &children
        ));

        let mut top = record.clone();
        top.parent_id = None;
        assert!(!is_finish_backstop_candidate(
            &top, now, backstop, &children
        ));

        let parents = HashSet::from([record.id.clone()]);
        assert!(!is_finish_backstop_candidate(
            &record, now, backstop, &parents
        ));

        let mut running = record.clone();
        running.state = State::Running;
        assert!(!is_finish_backstop_candidate(
            &running, now, backstop, &children
        ));
        let mut asked = record.clone();
        asked.awaiting_answer = true;
        assert!(!is_finish_backstop_candidate(
            &asked, now, backstop, &children
        ));
        let mut fresh = record.clone();
        fresh.last_state_change_ms = now - backstop + 1;
        assert!(!is_finish_backstop_candidate(
            &fresh, now, backstop, &children
        ));
        let mut marked = record.clone();
        marked.finished_at_ms = Some(now - 1);
        assert!(!is_finish_backstop_candidate(
            &marked, now, backstop, &children
        ));
    }

    {
        let config = ReapConfig::new();
        let now = 10_000_000;
        let reap_after = 60_000;
        let mut orphan = session_record();
        config.bind(&mut orphan, "reap");
        orphan.headless = false;
        orphan.state = State::Running; // a defunct agent can have died mid-work
        orphan.last_state_change_ms = 1;
        assert_eq!(
            daemon_reap_reason(&orphan, now, reap_after, AgentPidState::Defunct, None),
            Some(ReapReason::DefunctAgent)
        );

        assert_eq!(
            daemon_reap_reason(
                &orphan,
                DEFUNCT_ORPHAN_GRACE_MS - 1,
                reap_after,
                AgentPidState::Defunct,
                None
            ),
            None
        );

        assert_eq!(
            daemon_reap_reason(&orphan, now, 0, AgentPidState::Defunct, None),
            Some(ReapReason::DefunctAgent)
        );

        let mut persistent = orphan.clone();
        config.bind(&mut persistent, "persistent");
        assert_eq!(
            daemon_reap_reason(&persistent, now, reap_after, AgentPidState::Defunct, None),
            None
        );
    }

    {
        let dir =
            std::env::temp_dir().join(format!("team-machine-preserve-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .unwrap()
        };
        assert!(git(&["init", "-q"]).status.success());
        git(&["config", "user.email", "test@team-machine.local"]);
        git(&["config", "user.name", "Team Machine Test"]);
        git(&["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("tracked.txt"), "original\n").unwrap();
        git(&["add", "tracked.txt"]);
        assert!(git(&["commit", "-qm", "base"]).status.success());

        std::fs::write(dir.join("tracked.txt"), "WORK IN PROGRESS\n").unwrap();
        std::fs::write(dir.join("untracked.txt"), "new file\n").unwrap();

        let mut record = session_record();
        record.id = "ab-preserve-test".into();
        record.cwd = dir.to_string_lossy().into_owned();

        let outcome =
            crate::recovery::preserve_worktree(&record.cwd, &record.id, "daemon auto-reap", false);
        let crate::recovery::PreserveOutcome::Preserved { refname, .. } = outcome else {
            panic!("should snapshot WIP: {outcome:?}");
        };
        assert_eq!(refname, "refs/recovery/ab-preserve-test");

        let tracked_in_ref = git(&[
            "cat-file",
            "-p",
            "refs/recovery/ab-preserve-test:tracked.txt",
        ])
        .stdout;
        assert_eq!(
            String::from_utf8_lossy(&tracked_in_ref),
            "WORK IN PROGRESS\n"
        );
        let untracked_in_ref = git(&[
            "cat-file",
            "-p",
            "refs/recovery/ab-preserve-test:untracked.txt",
        ])
        .stdout;
        assert_eq!(String::from_utf8_lossy(&untracked_in_ref), "new file\n");

        let status = String::from_utf8_lossy(&git(&["status", "--porcelain"]).stdout).into_owned();
        assert!(
            status.contains(" M tracked.txt"),
            "tracked still unstaged: {status:?}"
        );
        assert!(
            status.contains("?? untracked.txt"),
            "untracked still untracked: {status:?}"
        );
        assert!(
            git(&["diff", "--cached", "--quiet"]).status.success(),
            "real index must be untouched"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn cloud_spawn_resends_once_under_the_same_token_when_the_first_command_goes_unacknowledged()
{
    {
        // the queue ate the first spawn command: the caller resends once under the same launch token, and the target's begin() refuses a second launch on one token, so the resend reconciles instead of duplicating.
        let (_env, home) = crate::test_env::EnvGuard::isolated_home();
        let (source, target) = cloud_proof_test_machines();
        let mut actor = test_actor();
        actor.machine_id = Some(source.id().into());
        let state = test_app_state(Arc::new(source), false);
        let owner = target.id();
        std::fs::write(home.join("cloud-writer.json"), b"{}").unwrap();
        // isolated HOME hides the mise trust state, so the PATH shim refuses to run.
        let mut writer = tokio::process::Command::new("/usr/bin/python3")
            .args([
                "-c",
                "import time; print('ready', flush=True); time.sleep(120)",
                "team-machine-cloud-writer",
            ])
            .arg(&home)
            .arg("fixture-owner-token")
            .stdout(std::process::Stdio::piped())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut ready = String::new();
        tokio::io::AsyncBufReadExt::read_line(
            &mut tokio::io::BufReader::new(writer.stdout.take().unwrap()),
            &mut ready,
        )
        .await
        .unwrap();
        assert_eq!(ready.trim(), "ready");
        std::fs::write(
            home.join("cloud-writer.pid"),
            serde_json::to_vec(&json!({
                "version": 1, "pid": writer.id().unwrap(), "ownerToken": "fixture-owner-token"
            }))
            .unwrap(),
        )
        .unwrap();
        let instance = "spawn-resend-sidecar";
        let enqueued = Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
        let seen_waits = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let router = axum::Router::new()
            .route(
                "/v1/command.enqueue",
                axum::routing::post({
                    let enqueued = Arc::clone(&enqueued);
                    move |axum::Json(request): axum::Json<serde_json::Value>| {
                        let enqueued = Arc::clone(&enqueued);
                        async move {
                            enqueued.lock().unwrap().push(request.clone());
                            axum::Json(json!({
                                "version": 1, "instance_id": instance,
                                "command_id": request["command_id"], "state": "pending",
                            }))
                        }
                    }
                }),
            )
            .route(
                "/v1/command.wait",
                axum::routing::post({
                    let seen_waits = Arc::clone(&seen_waits);
                    move |axum::Json(request): axum::Json<serde_json::Value>| {
                        let seen_waits = Arc::clone(&seen_waits);
                        async move {
                            let command_id = request["command_id"].as_str().unwrap().to_string();
                            let mut seen = seen_waits.lock().unwrap();
                            seen.push(command_id.clone());
                            if seen.len() == 1 {
                                axum::Json(json!({
                                    "version": 1, "instance_id": instance,
                                    "command_id": command_id, "state": "pending",
                                }))
                            } else {
                                axum::Json(json!({
                                    "version": 1, "instance_id": instance,
                                    "command_id": command_id, "state": "acked-applied",
                                    "result": {"session_id": "r4242"},
                                }))
                            }
                        }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        state
            .fleet_registry
            .register(crate::fleet::Registration {
                version: 1,
                instance_id: instance.into(),
                pid: writer.id().unwrap(),
                port: listener.local_addr().unwrap().port(),
                phase: crate::fleet::SidecarPhase::Serving,
                started_at_ms: crate::session::now_ms(),
            })
            .await;
        let sidecar = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let spec = crate::federation::SpawnSpec {
            early_receipt: false,
            actor,
            cwd: Some("/tmp".to_string()),
            launch_token: Some("lt-resend-probe".to_string()),
            ..origin_probe_spec(None, false)
        };
        let outcome = match super::route_remote_spawn_any(&state, owner, spec).await {
            Ok(outcome) => outcome,
            Err(error) => panic!("the resend delivers the eaten spawn: {error}"),
        };
        match outcome {
            super::RemoteSpawnOutcome::Started {
                session_id,
                reply_lost,
            } => {
                assert_eq!(session_id, "r4242");
                assert!(reply_lost, "the first attempt's reply was lost");
            }
            super::RemoteSpawnOutcome::Pending(_) => {
                panic!("the resend resolves the session, not a receipt")
            }
        }
        let enqueued = enqueued.lock().unwrap();
        assert_eq!(enqueued.len(), 2, "exactly one resend, never a retry loop");
        for request in enqueued.iter() {
            assert_eq!(request["kind"], "spawn");
            assert_eq!(request["machine_id"], owner);
            assert_eq!(request["payload"]["launch_token"], "lt-resend-probe");
        }
        assert_eq!(enqueued[0]["payload"], enqueued[1]["payload"]);
        let body: super::LocalSpawnBody =
            serde_json::from_value(enqueued[0]["payload"].clone()).unwrap();
        let caller = crate::cloud_launch_authority::CloudLaunchAuthority::decode(
            body.cloud_origin.as_deref().unwrap(),
        )
        .unwrap()
        .verify_body(
            &target,
            state.machine.id(),
            "lt-resend-probe",
            crate::cloud_launch_authority::LaunchOperation::Spawn,
            &body.privilege_digest().unwrap(),
            crate::session::now_ms(),
        )
        .unwrap();
        assert_eq!(caller.machine_id.as_deref(), Some(state.machine.id()));
        assert_ne!(
            enqueued[0]["command_id"], enqueued[1]["command_id"],
            "the resend mints a fresh command id and lifetime"
        );
        sidecar.abort();
        writer.kill().await.unwrap();
    }

    {
        let (_env, home) = crate::test_env::EnvGuard::isolated_home();
        std::fs::write(
            home.join("config/fleet.json"),
            r#"{"machines":{"mc-writer-off":{"cloud_writer":false}}}"#,
        )
        .unwrap();
        let machine = Arc::new(crate::machine::Machine::load_or_init().unwrap());
        let state = test_app_state(machine, false);
        let refused = super::cloud_command(
            &state,
            "mc-writer-off".to_string(),
            None,
            crate::fleet::CommandKind::SessionView,
            serde_json::json!({}),
            None,
        )
        .await
        .expect_err("a cloud command to a writer-off target must be refused");
        assert_eq!(refused.code, crate::fleet::FleetErrorCode::RouteUnavailable);
        assert!(
            refused.message.contains("cloud writer"),
            "the refusal names the writer policy: {}",
            refused.message
        );
        let local = super::cloud_command(
            &state,
            "mc-writer-on".to_string(),
            None,
            crate::fleet::CommandKind::SessionView,
            serde_json::json!({}),
            None,
        )
        .await
        .expect_err("this isolated home has no writer to enqueue through");
        assert_eq!(local.code, crate::fleet::FleetErrorCode::CloudUnconfigured);
        std::fs::write(home.join("config/fleet.json"), "{\"machines\": [").unwrap();
        assert_eq!(
            crate::config_engine::runtime_global_engine()
                .unwrap()
                .machines["mc-writer-off"]
                .cloud_writer,
            Some(false)
        );
        let warm_unreadable = super::cloud_command(
            &state,
            "mc-writer-on".to_string(),
            None,
            crate::fleet::CommandKind::SessionView,
            serde_json::json!({}),
            None,
        )
        .await
        .expect_err("malformed warm policy must refuse before registration");
        assert_eq!(
            warm_unreadable.code,
            crate::fleet::FleetErrorCode::RouteUnavailable
        );
        assert!(warm_unreadable.message.contains("policy could not be read"));
        assert_eq!(
            warm_unreadable.data.as_ref().unwrap()["machine_id"],
            "mc-writer-on"
        );
        std::fs::write(
            home.join("config/fleet.json"),
            r#"{"machines":{"mc-writer-off":{"cloud_writer":false}}}"#,
        )
        .unwrap();
        let warm_corrected = super::cloud_command(
            &state,
            "mc-writer-on".to_string(),
            None,
            crate::fleet::CommandKind::SessionView,
            serde_json::json!({}),
            None,
        )
        .await
        .expect_err("corrected warm policy reaches the unconfigured writer again");
        assert_eq!(
            warm_corrected.code,
            crate::fleet::FleetErrorCode::CloudUnconfigured,
            "{}",
            warm_corrected.message
        );
        std::fs::write(home.join("config/fleet.json"), "{\"machines\": [").unwrap();
        crate::config_engine::forget_runtime_global_snapshot_for_test().unwrap();
        let unreadable = super::cloud_command(
            &state,
            "mc-writer-off".to_string(),
            None,
            crate::fleet::CommandKind::SessionView,
            serde_json::json!({}),
            None,
        )
        .await
        .expect_err("unreadable policy must refuse before local registration");
        assert_eq!(
            unreadable.code,
            crate::fleet::FleetErrorCode::RouteUnavailable
        );
        assert!(unreadable.message.contains("policy could not be read"));
        assert_eq!(
            unreadable.data.as_ref().unwrap()["machine_id"],
            "mc-writer-off"
        );
        std::fs::write(home.join("config/fleet.json"), "{}").unwrap();
        crate::config_engine::forget_runtime_global_snapshot_for_test().unwrap();
        let recovered = super::cloud_command(
            &state,
            "mc-writer-on".to_string(),
            None,
            crate::fleet::CommandKind::SessionView,
            serde_json::json!({}),
            None,
        )
        .await
        .expect_err("readable policy must reach the unconfigured writer boundary again");
        assert_eq!(
            recovered.code,
            crate::fleet::FleetErrorCode::CloudUnconfigured
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn local_sessions_bypass_cloud_and_cannot_be_shadowed() {
    let (mut _env, home) = crate::test_env::EnvGuard::temp_state_home();
    let machine = Arc::new(crate::machine::Machine::load_or_init().expect("machine"));
    let state = test_app_state(Arc::clone(&machine), true);
    let session_id = "ab-shadow";
    let cwd = tempfile::tempdir().expect("cwd");
    let (_record, _record_guard) = crate::session::create_record_full(
        session_id.to_string(),
        std::process::id(),
        &[OsString::from("codex")],
        cwd.path().to_path_buf(),
        "repo".to_string(),
        Harness::Codex,
        SessionKind::Worker,
        crate::session::SessionBinding {
            permissions: Some("global:test".to_string()),
            ..Default::default()
        },
        None,
    )
    .expect("local record");

    let (outbound, _rx) = tokio::sync::mpsc::channel(1);
    let peer = Arc::new(crate::federation::PeerFanout::new(
        "mc-peer".to_string(),
        "p".to_string(),
        "peer".to_string(),
        None,
        crate::federation::PeerHealth::default(),
        crate::federation::FedEventSeqMode::RawEventLine,
        outbound,
    ));
    let mut remote_record = session_record();
    remote_record.id = session_id.to_string();
    peer.sessions
        .write()
        .await
        .insert(session_id.to_string(), remote_record);
    state
        .peers
        .write()
        .await
        .insert("mc-peer".to_string(), Arc::clone(&peer));
    state
        .remote_fanouts
        .write()
        .await
        .insert(session_id.to_string(), Arc::new(RemoteFanout::new()));

    let cloud_config = home.join("cloud-writer.json");
    std::fs::write(&cloud_config, b"{}").expect("dummy configured cloud marker");
    _env.set_var("TM_CLOUD_CONFIG", &cloud_config);
    assert!(!is_remote_session(&state, session_id).await);
    assert!(
        state.fleet_registry.current().await.is_none(),
        "a local target must not need a registered cloud sidecar"
    );
    assert!(!remote_session_id_available_for_peer(&state, &peer, session_id).await);

    let mut wrong_namespace = session_record();
    wrong_namespace.id = "a000".to_string();
    assert!(
        !mirror_remote_session(&state, &peer, wrong_namespace).await,
        "a peer assigned `p` must not mint inside machine `a`"
    );
    let mut own_namespace = session_record();
    own_namespace.id = "p000".to_string();
    assert!(mirror_remote_session(&state, &peer, own_namespace).await);

    // a compact id names its owner's namespace: a non-live local copy of one must yield to that machine, or the coordinator's stale copy shadows a session running on the peer.
    let mut namespaced = session_record();
    namespaced.id = "p111".to_string();
    let namespaced_path = crate::paths::record_path("p111").expect("live record path");
    crate::session::write_record_at(&namespaced_path, &namespaced)
        .expect("write non-live local copy");
    assert!(!crate::session::is_record_live(&namespaced));
    assert!(is_remote_session(&state, "p111").await);
}

fn term_with_log(bytes: &[u8]) -> (TermState, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("pty.log");
    std::fs::write(&path, bytes).expect("write pty.log");
    let (tx, _) = broadcast::channel(1);
    let term = TermState::new(tx);
    term.prime_from(&path);
    (term, dir)
}

#[test]
fn term_history_pages_older_by_until_offset_and_reconstructs() {
    let log = b"aaaa\nbbbb\ncccc\ndddd\n";
    let (term, _dir) = term_with_log(log);

    let mut until = term.head_offset();
    let mut assembled: Vec<u8> = Vec::new();
    let mut prev_start = until;
    for _ in 0..10 {
        let (s, e, bytes, at_start) = term.history_page(until, 7).expect("page");
        assert_eq!(e, prev_start, "page end must abut the previous page start");
        let mut head = bytes.clone();
        head.extend_from_slice(&assembled);
        assembled = head;
        prev_start = s;
        until = s;
        if at_start {
            assert_eq!(s, 0);
            break;
        }
    }
    assert_eq!(assembled, log, "reverse paging reconstructs the full log");
}

/// redelivering a command must not inject a second time, so the coordinator's retry is safe.
#[tokio::test]
async fn redelivered_command_applies_once_and_replays_the_first_result() {
    let cache = Arc::new(tokio::sync::Mutex::new(AppliedCommands::default()));
    let applications = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let mut results = Vec::new();
    for _ in 0..3 {
        let (slot, _) = cache.lock().await.slot("cmd-abc");
        let applications = Arc::clone(&applications);
        let result = slot
            .get_or_init(|| async move {
                applications.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(RequestAck {
                    session_id: Some("first-outcome".to_string()),
                    payload: None,
                })
            })
            .await
            .clone();
        results.push(result);
    }

    assert_eq!(
        applications.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "a redelivered command must be applied exactly once"
    );
    for result in &results {
        assert_eq!(
            result,
            &Ok(RequestAck {
                session_id: Some("first-outcome".to_string()),
                payload: None,
            }),
            "every delivery must report the first application's real outcome, \
                 so a late ack surfaces as the success it was"
        );
    }

    let (slot, is_first) = cache.lock().await.slot("cmd-xyz");
    assert!(
        is_first,
        "an unseen command must be claimed by its first caller"
    );
    let applications2 = Arc::clone(&applications);
    let _ = slot
        .get_or_init(|| async move {
            applications2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(RequestAck::default())
        })
        .await;
    assert_eq!(
        applications.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "deduplication must be per command, not a blanket suppression"
    );
}

#[test]
fn spawn_retry_reuses_one_operation_and_rejects_payload_changes() {
    use crate::launch_attempt::{self, Attempt};
    let _home = crate::machine::TempStateHome::new();
    let actor = crate::authorization::Actor::unprivileged(
        crate::authorization::ActorKind::HumanDevice,
        "phone",
        crate::session::now_ms(),
    );
    let key = super::worktree_spawn_request_key(&actor, "request-1").unwrap();
    let bind =
        |key: &str, payload: &str| launch_attempt::bind_request(key, payload, "local", "local");
    let lookup = |token: &str| {
        super::worktree_spawn_lookup_result(
            super::answer_spawn_lookup(token)
                .map_err(|error| super::ApiError::internal(format!("{error:#}")))?,
            token,
        )
    };
    let (first, pending, fresh) = bind(&key, "tree-1:payload-a").unwrap();
    assert!(fresh);
    let pending = pending.unwrap();
    let (retry, second, fresh) = bind(&key, "tree-1:payload-a").unwrap();
    assert!(!fresh);
    assert!(second.is_none());
    assert_eq!(first.token, retry.token);
    assert_eq!(
        lookup(&first.token).unwrap_err().status,
        StatusCode::GATEWAY_TIMEOUT
    );
    let conflict = bind(&key, "tree-1:payload-b").err().unwrap();
    assert!(conflict.is::<launch_attempt::RequestPayloadConflict>());
    assert!(bind(&key, "tree-2:payload-a").is_err());

    std::mem::forget(pending);
    let receipts = crate::paths::state_dir().unwrap().join("launch-attempts");
    let receipt = receipts.join(format!("{}.json", first.token));
    std::fs::write(
        &receipt,
        serde_json::to_vec(&Attempt::Pending {
            owner: Some(launch_attempt::LaunchOwner {
                pid: u32::MAX,
                started: 1,
            }),
            wrapper: None,
        })
        .unwrap(),
    )
    .unwrap();
    let mut record: crate::session::SessionRecord = serde_json::from_value(serde_json::json!({
        "id":"ab-request-restart", "pid":1, "command":["sh"],
        "cwd":"/tmp", "scope":"test", "harness":"other", "started_at_ms":1,
        "socket_path":"/tmp/unused.sock", "pty_log_path":"/tmp/unused.pty",
        "events_path":"/tmp/unused.events", "summary_path":"/tmp/unused.md"
    }))
    .unwrap();
    record.launch_token = Some(first.token.clone());
    crate::session::write_record_at(&crate::paths::record_path(&record.id).unwrap(), &record)
        .unwrap();
    let (restarted, attempt, fresh) = bind(&key, "tree-1:payload-a").unwrap();
    assert!(!fresh);
    assert!(attempt.is_none());
    assert_eq!(lookup(&restarted.token).unwrap(), record.id);
    assert_eq!(lookup(&restarted.token).unwrap(), record.id);
    assert!(bind(&key, "tree-1:payload-b").is_err());

    let fresh_receipt = receipts.join("lt-fresh-control.json");
    let expired_receipt = receipts.join("lt-expired-control.json");
    let pinned_lock = receipt.with_extension("lock");
    std::fs::write(&fresh_receipt, b"{}").unwrap();
    std::fs::write(&expired_receipt, b"{}").unwrap();
    for path in [&expired_receipt, &pinned_lock] {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(
                std::time::SystemTime::now()
                    - launch_attempt::RECEIPT_RETENTION
                    - Duration::from_secs(1),
            )
            .unwrap();
    }
    std::fs::File::options()
        .write(true)
        .open(&receipt)
        .unwrap()
        .set_modified(
            std::time::SystemTime::now()
                - launch_attempt::RECEIPT_RETENTION
                - Duration::from_secs(1),
        )
        .unwrap();
    drop(launch_attempt::begin("lt-prune-control").unwrap());
    assert!(receipt.exists());
    assert!(pinned_lock.exists());
    assert!(fresh_receipt.exists());
    assert!(!expired_receipt.exists());
    assert!(!bind(&key, "tree-1:payload-a").unwrap().2);
    assert_eq!(lookup(&first.token).unwrap(), record.id);

    let mut other = actor.clone();
    other.id = "other-phone".to_string();
    let other_key = super::worktree_spawn_request_key(&other, "request-1").unwrap();
    let (other_binding, other_attempt, fresh) = bind(&other_key, "tree-1:payload-a").unwrap();
    assert!(fresh);
    assert_ne!(other_binding.token, first.token);
    drop(other_attempt);
    other = actor.clone();
    other.machine_id = Some("other-origin".to_string());
    assert_ne!(
        super::worktree_spawn_request_key(&other, "request-1").unwrap(),
        key
    );

    let barrier = Arc::new(std::sync::Barrier::new(8));
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let barrier = barrier.clone();
            let calls = calls.clone();
            std::thread::spawn(move || {
                barrier.wait();
                let (binding, pending, first) =
                    launch_attempt::bind_request("concurrent-request", "payload", "local", "local")
                        .unwrap();
                if first {
                    calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    pending.unwrap().finish(&Ok("ab-inert-launch".to_string()));
                }
                binding.token
            })
        })
        .collect();
    let tokens: Vec<_> = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    assert!(tokens.iter().all(|token| token == &tokens[0]));
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    let (rejected, pending, _) = bind("rejected", "payload").unwrap();
    pending
        .unwrap()
        .finish(&Err(anyhow::anyhow!("inert launch refused")));
    let error = lookup(&rejected.token).unwrap_err();
    assert_eq!(error.status, StatusCode::BAD_REQUEST);
    assert_eq!(error.message, "inert launch refused");
    assert!(!bind("rejected", "payload").unwrap().2);
    let (unknown, pending, _) = bind("unknown", "payload").unwrap();
    std::mem::forget(pending);
    let unknown_receipt = receipts.join(format!("{}.json", unknown.token));
    std::fs::write(&unknown_receipt, b"{").unwrap();
    assert!(!bind("unknown", "payload").unwrap().2);
    assert_eq!(
        lookup(&unknown.token).unwrap_err().status,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    std::fs::remove_file(&unknown_receipt).unwrap();
    assert!(lookup(&unknown.token).is_err());
    assert!(!bind("unknown", "payload").unwrap().2);
    std::fs::write(unknown_receipt.with_extension("request"), b"{").unwrap();
    assert!(bind("unknown", "payload").is_err());

    let (remote, pending, first) =
        launch_attempt::bind_request("remote", "payload", "peer-a", "local").unwrap();
    assert!(first);
    assert!(pending.is_none());
    let (rerouted, _, first) =
        launch_attempt::bind_request("remote", "payload", "peer-b", "local").unwrap();
    assert!(!first);
    assert_eq!(rerouted.machine_id, "peer-a");
    assert_eq!(rerouted.token, remote.token);
}

#[cfg(unix)]
fn degraded_projection(machine_id: &str) -> crate::fleet::ProjectedMachine {
    crate::fleet::ProjectedMachine {
        completeness: crate::fleet::MachineCompleteness {
            machine_id: machine_id.to_string(),
            expected: true,
            state: crate::fleet::ProjectionState::Missing,
            cursor: crate::fleet::ProjectionCursor {
                present: false,
                acked_seq: None,
                observed_at_ms: None,
            },
            route: crate::fleet::ProjectionRoute {
                present: false,
                observed_at_ms: None,
                age_ms: None,
                interval_ms: None,
            },
        },
        machine: None,
        sessions: Vec::new(),
        projects: Vec::new(),
        worktrees: Vec::new(),
    }
}

fn direct_machine(machine_id: &str, label: &str, role: &'static str) -> MachineInfo {
    MachineInfo {
        machine_id: machine_id.to_string(),
        label: label.to_string(),
        shown_name: None,
        team_machine_version: Some("0.1.0".to_string()),
        restarting: false,
        online: true,
        last_seen_ms: 1_700_000_000_000,
        load: None,
        retention: None,
        role,
        placement: None,
        projection_state: None,
        context_status: None,
        launch_admission: None,
    }
}

/// a stopped cloud writer degrades every projected machine to `Missing`; a coordinator with live federation connections must still report those peers online.
#[test]
fn a_degraded_projection_never_marks_a_live_peer_offline() {
    let merged = merge_projected_machines(
        vec![
            degraded_projection("mc-self"),
            degraded_projection("mc-connected"),
            degraded_projection("mc-elsewhere"),
        ],
        vec![
            direct_machine("mc-self", "pro", "self"),
            direct_machine("mc-connected", "air", "peer"),
        ],
        "mc-self",
    );

    let by_id = |id: &str| {
        merged
            .iter()
            .find(|machine| machine.machine_id == id)
            .unwrap_or_else(|| panic!("{id} missing from the merged fleet view"))
    };
    assert!(by_id("mc-connected").online);
    assert_eq!(by_id("mc-connected").last_seen_ms, 1_700_000_000_000);
    assert_eq!(by_id("mc-connected").label, "air");
    assert!(by_id("mc-self").online);
    assert!(!by_id("mc-elsewhere").online);
    assert_eq!(by_id("mc-elsewhere").last_seen_ms, 0);
    assert!(merged.iter().all(
            |machine| machine.projection_state == Some(crate::fleet::ProjectionState::Missing)
        ));
}

#[test]
fn parse_range_header_contract() {
    for (header, size, expected) in [
        ("bytes=0-", 1000, Some((0, 999))),
        ("bytes=500-", 1000, Some((500, 999))),
        ("bytes=0-1023", 1000, Some((0, 999))),
        ("bytes=0-1023", 2000, Some((0, 1023))),
        ("bytes=100-199", 1000, Some((100, 199))),
        ("bytes=-500", 1000, Some((500, 999))),
        ("bytes=-1000", 1000, Some((0, 999))),
        ("bytes=1000-", 1000, None),
        ("bytes=500-200", 1000, None),
        ("bytes=-0", 1000, None),
        ("bytes=-2000", 1000, None),
        ("bytes=", 1000, None),
    ] {
        assert_eq!(
            super::parse_range_header(header, size),
            expected,
            "{header}"
        );
    }
}

#[test]
fn rewritten_history_moves_cached_session_identity_to_the_new_project() {
    if crate::test_env::run_in_isolated_process() {
        return;
    }
    let (_env, home) = crate::test_env::EnvGuard::isolated_home();
    let repo = home.path().join("rewritten");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["commit", "--allow-empty", "-qm", "rewritten root"]);
    let state = coordinator_state();
    let cwd = repo.to_string_lossy().into_owned();
    // a long-lived daemon cached this checkout's identity before its history was rewritten
    state.local_record_identity_cache.lock().unwrap().insert(
        cwd.clone(),
        super::CachedLocalRecordIdentity {
            cached_at: Instant::now(),
            stable: true,
            project_id: "proj-before-rewrite".into(),
            worktree_id: "primary:proj-before-rewrite".into(),
        },
    );
    *state.local_project_ids.lock().unwrap() = vec!["proj-before-rewrite".into()];
    let project = crate::projects::ProjectRecord::derive(&repo, Some(state.machine_id.as_ref()));

    super::session_list::forget_identities_on_project_change(
        &state,
        std::slice::from_ref(&project),
    );
    let mut record = session_record();
    record.cwd = cwd;
    super::session_list::normalize_local_record_identity(&mut record, &state);

    assert_eq!(
        record.project_id.as_deref(),
        Some(project.project_id.as_str())
    );
}
