// every test here stands the real engine up on a temp directory and asserts on
// the rows it actually holds. nothing inspects source text.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use sync_core::SqlValue;
use tempfile::TempDir;

use super::writer::*;
use super::{NAMESPACE, SyncEngine};
use crate::activity::{Activity, ToolStatus};
use crate::chunks::SummaryPreview;
use crate::config_engine::LaunchReceipt;
use crate::events::{Confidence, Event, TurnStatus, TurnTrigger};
use crate::harness::Harness;
use crate::projection::MESSAGE_MIRROR_WINDOW;
use crate::session::{SessionActivityStatus, SessionKind, SessionRecord};
use crate::state::State;
use crate::tasks::{TaskRecord, TaskStatus};

struct Store {
    _dir: TempDir,
    engine: Arc<SyncEngine>,
    writer: SyncWriter,
}

impl Store {
    fn open() -> Self {
        let dir = TempDir::new().unwrap();
        let engine = Arc::new(SyncEngine::open(dir.path().to_path_buf()).expect("engine opens"));
        let writer = SyncWriter::new(Arc::clone(&engine));
        Self {
            _dir: dir,
            engine,
            writer,
        }
    }

    async fn rows(&self, statement: &str, params: &[SqlValue]) -> Vec<Value> {
        self.engine
            .sql(NAMESPACE, statement, params)
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"))
    }

    async fn ids(&self, statement: &str) -> Vec<String> {
        self.rows(statement, &[])
            .await
            .iter()
            .filter_map(|row| {
                row.as_object()
                    .and_then(|row| row.values().next())
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect()
    }

    async fn count(&self, statement: &str, params: &[SqlValue]) -> u64 {
        self.rows(statement, params).await[0]["n"]
            .as_u64()
            .expect("count is a number")
    }

    /// The engine wakes clients exactly when a statement changed rows, so this
    /// is the observable that says whether an upsert was a real write.
    async fn total_changes(&self) -> u64 {
        self.rows("SELECT total_changes() AS n", &[]).await[0]["n"]
            .as_u64()
            .expect("total_changes is a number")
    }
}

fn session_record(id: &str, events_path: PathBuf) -> SessionRecord {
    SessionRecord {
        execution_target: None,
        successor_id: None,
        successor_request_id: None,
        successor_committed_at_ms: None,
        provider_threads: Default::default(),
        tier_authority: None,
        compact_at_override: None,
        compact_at: None,
        id: id.to_string(),
        machine_id: Some("machine-self".into()),
        project_id: Some("project-1".into()),
        worktree_id: None,
        wrapper_pid: None,
        pid: 4242,
        command: vec!["claude".into(), "--resume".into()],
        cwd: "/Users/alex/team-machine".into(),
        scope: "team-machine".into(),
        harness: Harness::Claude,
        kind: SessionKind::Worker,
        headless: true,
        wrapper_protocol_version: None,
        build_sha_short: None,
        build_dirty: false,
        agent: None,
        permissions: Some("global:test".to_string()),
        permission_override: None,
        authorization_token_hash: None,
        runner: Some("claude".to_string()),
        runner_mode: Some(crate::config_engine::RunnerMode::Control),
        runner_options: std::collections::BTreeMap::from([
            (
                "model".to_string(),
                crate::config_engine::OptionValue::String("opus".to_string()),
            ),
            (
                "fast".to_string(),
                crate::config_engine::OptionValue::Boolean(true),
            ),
        ]),
        runner_schema: Some(crate::config_engine::ResolvedRunnerSchema {
            presentation: crate::config_engine::RunnerPresentation {
                provider: None,
                label: "Arbitrary adapter".to_string(),
                description: None,
                icon: None,
                create_session: true,
            },
            options: std::collections::BTreeMap::from([(
                "model".to_string(),
                crate::config_engine::RunnerOptionSchema {
                    kind: crate::config_engine::RunnerOptionKind::Enum,
                    label: "Model".to_string(),
                    values: vec![crate::config_engine::RunnerOptionChoice {
                        contributor: false,
                        tags: Vec::new(),
                        prefer: None,
                        good_for: Vec::new(),
                        compact_at: None,
                        value: crate::config_engine::OptionValue::String("opus".to_string()),
                        label: "Opus".to_string(),
                        description: None,
                        starts_at: None,
                        new_chat: false,
                        compatible_with: std::collections::BTreeMap::new(),
                    }],
                },
            )]),
        }),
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
        activity_status: None,
        last_action: None,
        last_action_ts_ms: None,
        last_agent_message_ts_ms: None,
        title: Some("slice two".into()),
        slug: None,
        slug_pinned: false,
        harness_session_id: None,
        claude_session_uuids: Vec::new(),
        model: None,
        effort: None,
        privilege_origin: None,
        launch_actor_kind: None,
        started_at_ms: 1_000,
        last_state_change_ms: 1_000,
        socket_path: PathBuf::from("unused.sock"),
        pty_log_path: PathBuf::from("unused.pty.log"),
        pty_attempt_start_offset: 0,
        pty_retained_start_offset: 0,
        pty_history_truncated: false,
        pty_history_reaped: None,
        pause: None,
        pty_raw_output: false,
        command_streams: false,
        command_exit_observed_at_ms: None,
        events_path,
        summary_path: PathBuf::from("unused.md"),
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
        finish_notice_muted: false,
        finish_result: None,
        finish_refusal: None,
        launch_token: None,
    }
}

#[tokio::test]
async fn sync_writer_replays_ordered_local_mutations_and_refuses_invalid_claims() {
    {
        let store = Store::open();
        let mut record = session_record("target-session", PathBuf::new());
        record.execution_target = Some(crate::execution_target::Binding {
            id: "remote-builder".into(),
            adapter: "/private/adapter".into(),
            config: json!({"secret": "private"}),
            state: json!({}),
        });
        assert!(store.writer.write_session_upsert(&record).await);
        let session = store
            .rows(
                "SELECT execution_target FROM session WHERE id = 'target-session'",
                &[],
            )
            .await;
        let roster = store
            .rows(
                "SELECT metadata FROM session_roster WHERE id = 'target-session'",
                &[],
            )
            .await;
        assert_eq!(session[0]["execution_target"], json!("remote-builder"));
        assert_eq!(
            roster_metadata(&roster[0])["execution_target"],
            json!("remote-builder")
        );
        record.execution_target = None;
        assert!(store.writer.write_session_upsert(&record).await);
        let session = store
            .rows(
                "SELECT execution_target FROM session WHERE id = 'target-session'",
                &[],
            )
            .await;
        let roster = store
            .rows(
                "SELECT metadata FROM session_roster WHERE id = 'target-session'",
                &[],
            )
            .await;
        assert!(session[0]["execution_target"].is_null());
        assert!(roster_metadata(&roster[0])["execution_target"].is_null());
    }

    {
        let store = Store::open();
        let logs = TempDir::new().unwrap();
        let mut record = session_record("s-1", logs.path().join("unused.jsonl"));
        record.pending_question = Some(crate::session::PendingQuestion {
            request_id: Some("request-1".into()),
            prompt: "which target?".into(),
            options: Some(vec![crate::activity::QuestionOption::new("prod", None)]),
            approval: true,
            accepts_text: false,
        });

        assert!(store.writer.write_session_upsert(&record).await);

        let rows = store
            .rows(
                "SELECT * FROM \"session\" WHERE \"id\" = ?",
                &[SqlValue::Text("s-1".into())],
            )
            .await;
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row["machine_id"], json!("machine-self"));
        assert_eq!(row["pid"], json!(4242));
        assert_eq!(row["cwd"], json!("/Users/alex/team-machine"));
        assert_eq!(row["harness"], json!("claude"));
        assert_eq!(row["runner"], json!("claude"));
        assert_eq!(row["runner_mode"], json!("control"));
        assert_eq!(row["title"], json!("slice two"));
        // booleans ride as 0/1 integers, which is what the engine reads back as a
        // Zero boolean.
        assert_eq!(row["headless"], json!(1));
        assert_eq!(row["awaiting_answer"], json!(0));
        assert_eq!(row["awaiting_answer_has_options"], json!(1));
        assert!(row["pending_question"].is_null());
        assert_eq!(row["summarize_available"], json!(0));
        assert_eq!(row["summarizer_status"], Value::Null);
        // json columns ride as encoded text, so a scalar string stays
        // distinguishable from a number or object-looking text.
        assert_eq!(
            serde_json::from_str::<Value>(row["command"].as_str().unwrap()).unwrap(),
            json!(["claude", "--resume"])
        );
        assert_eq!(
            serde_json::from_str::<Value>(row["runner_options"].as_str().unwrap()).unwrap(),
            json!({"fast": true, "model": "opus"})
        );
        assert_eq!(
            serde_json::from_str::<Value>(row["runner_schema"].as_str().unwrap()).unwrap(),
            json!({
                "presentation": {
                    "label": "Arbitrary adapter",
                    "description": null,
                    "icon": null,
                    "create_session": true
                },
                "options": {
                    "model": {
                        "type": "enum",
                        "label": "Model",
                        "values": [{
                            "value": "opus",
                            "label": "Opus",
                            "description": null,
                            "compatible_with": {}
                        }]
                    }
                }
            })
        );
        assert_eq!(row["launch_account"], Value::Null);
        assert_eq!(row["exited_at_ms"], Value::Null);
        assert_eq!(row["latest_summary_headline"], Value::Null);

        for awaiting_answer in [true, false] {
            record.awaiting_answer = awaiting_answer;
            assert!(store.writer.write_session_upsert(&record).await);
            let roster = store
                .rows("SELECT metadata FROM session_roster WHERE id = 's-1'", &[])
                .await;
            let question = &roster_metadata(&roster[0])["pending_question"];
            if awaiting_answer {
                assert_eq!(question["request_id"], json!("request-1"));
                assert_eq!(question["approval"], json!(true));
                assert_eq!(question["options"][0]["label"], json!("prod"));
            } else {
                assert!(question.is_null());
            }
        }
    }
}

fn task_record(id: &str) -> TaskRecord {
    TaskRecord {
        id: id.to_string(),
        title: "slice two".into(),
        status: TaskStatus::Open,
        body: "write the sync writer".into(),
        active_form: None,
        owner_status: None,
        placement: None,
        assignees: Vec::new(),
        labels: Vec::new(),
        priority: None,
        parent_id: None,
        project: Some("team-machine".into()),
        origin_project: Some("team-machine".into()),
        backend: "file".into(),
        claimed_by: None,
        claimed_at: None,
        claimed_by_machine: None,
        sessions: Vec::new(),
        commits: Vec::new(),
        recovery_ref: None,
        evidence: Default::default(),
        created_at: 1,
        updated_at: 2,
        links: Vec::new(),
        extra: Default::default(),
        field_marks: Default::default(),
    }
}

struct CloudStore {
    _home: TempDir,
    store: Store,
    outbox: Arc<tokio::sync::Mutex<crate::cloud_outbox::CloudOutbox>>,
    machine_id: String,
}

fn task_projection_policy(policy: &str) -> crate::test_env::EnvGuard {
    let (guard, home) = crate::test_env::EnvGuard::temp_state_home();
    std::fs::create_dir_all(home.join("config")).unwrap();
    std::fs::write(
        home.join("config/engine.yaml"),
        format!("schema: 1\n{policy}"),
    )
    .expect("write isolated task projection policy");
    guard
}

impl CloudStore {
    fn open(test_name: &str) -> Self {
        let home = TempDir::new().unwrap();
        let network_id = format!("writer-{test_name}-{}", std::process::id());
        let config = crate::cloud_outbox::test_config(home.path(), &network_id);
        let machine_id = format!("machine-{test_name}");
        let outbox = Arc::new(tokio::sync::Mutex::new(
            crate::cloud_outbox::CloudOutbox::open(home.path(), config, &machine_id).unwrap(),
        ));
        let dir = TempDir::new().unwrap();
        let engine = Arc::new(SyncEngine::open(dir.path().to_path_buf()).expect("engine opens"));
        let writer = SyncWriter::new_with_cloud(
            Arc::clone(&engine),
            Arc::clone(&outbox),
            machine_id.clone(),
            true,
        );
        Self {
            _home: home,
            store: Store {
                _dir: dir,
                engine,
                writer,
            },
            outbox,
            machine_id,
        }
    }

    async fn cloud_rows(&self) -> Vec<crate::cloud_outbox::CloudBatchRow> {
        self.outbox.lock().await.batch(0, 1_000).unwrap().rows
    }

    async fn cloud_projection(&self) -> BTreeMap<String, crate::cloud_row::CloudValue> {
        let mut projection = BTreeMap::new();
        let mut outbox = self.outbox.lock().await;
        loop {
            let batch = outbox.batch(outbox.acked_seq(), 1_000).unwrap();
            if batch.rows.is_empty() {
                break;
            }
            for row in &batch.rows {
                let identity = row.op.identity().unwrap();
                match row.op.value() {
                    Some(value) => {
                        projection.insert(identity, value.clone());
                    }
                    None => {
                        projection.remove(&identity);
                    }
                }
            }
            outbox
                .acknowledge(&self.machine_id, batch.through_seq, batch.sequence_epoch)
                .unwrap();
        }
        projection
    }
}

fn activity(ts_ms: u64, turn: &str, activity: Activity) -> Event {
    Event::Activity {
        ts_ms,
        turn_id: Some(turn.to_string()),
        source: "test".into(),
        confidence: Confidence::Exact,
        activity,
    }
}

/// `exchanges` complete chat exchanges (turn, prompt, tool call, reply) written to a real event log,
/// so the fold has activity bursts to collapse and turn boundaries to refold across.
fn write_event_log(dir: &TempDir, name: &str, exchanges: usize, body_bytes: usize) -> PathBuf {
    let mut lines = Vec::new();
    for index in 0..exchanges {
        lines.extend(
            exchange_events(index, body_bytes)
                .into_iter()
                .map(|event| serde_json::to_string(&event).expect("event serializes")),
        );
    }
    let path = dir.path().join(format!("{name}.events.jsonl"));
    std::fs::write(&path, format!("{}\n", lines.join("\n"))).expect("event log writes");
    path
}

fn exchange_events(index: usize, body_bytes: usize) -> Vec<Event> {
    let ts = 1_000 + index as u64 * 1_000;
    let turn = format!("turn-{index}");
    vec![
        Event::TurnStart {
            ts_ms: ts,
            turn_id: turn.clone(),
            native_turn_id: None,
            trigger: TurnTrigger::UserPrompt,
            source: "test".into(),
        },
        // every text is unique: the user-message dedup drops a repeat of the
        // same text inside a 10 minute window, which would silently shrink the
        // durable set these assertions count against.
        activity(
            ts + 100,
            &turn,
            Activity::UserMessage {
                text: format!("user asks {index}"),
                session_id: None,
                message_id: None,
            },
        ),
        activity(
            ts + 200,
            &turn,
            Activity::ToolCall {
                call_id: None,
                tool: "Read".into(),
                args_preview: format!("file-{index}.rs"),
                status: ToolStatus::Running,
                result: None,
            },
        ),
        activity(
            ts + 300,
            &turn,
            Activity::ToolCall {
                call_id: None,
                tool: "Read".into(),
                args_preview: format!("file-{index}.rs"),
                status: ToolStatus::Done,
                result: None,
            },
        ),
        activity(
            ts + 400,
            &turn,
            Activity::AssistantMessage {
                text: format!(
                    "assistant answers {index}{}",
                    "x".repeat(body_bytes.saturating_sub(1))
                ),
                model: None,
                effort: None,
            },
        ),
        Event::TurnEnd {
            ts_ms: ts + 500,
            turn_id: turn,
            status: TurnStatus::Completed,
            source: "test".into(),
            error: None,
        },
    ]
}

fn append_exchange(path: &std::path::Path, index: usize) {
    let mut bytes = exchange_events(index, 0)
        .into_iter()
        .map(|event| serde_json::to_string(&event).expect("event serializes"))
        .collect::<Vec<_>>()
        .join("\n");
    bytes.push('\n');
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("event log opens for append");
    file.write_all(bytes.as_bytes())
        .expect("exchange appends atomically");
    file.sync_all().expect("exchange append is durable");
}

#[tokio::test]
async fn markdown_attachments_share_captured_bytes_between_chat_and_final_reply() {
    let (_env, home) = crate::test_env::EnvGuard::temp_state_home();
    let store = Store::open();
    let workspace = home.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let mut record = session_record("markdown-attachments", workspace.join("events.jsonl"));
    record.cwd = workspace.to_string_lossy().into_owned();
    let ts = crate::events::now_ms();
    let append = |event| crate::events::append(&record.events_path, &event).unwrap();
    let clip_url = reqwest::Url::from_file_path(workspace.join("clip.mp4")).unwrap();
    let body = format!(
        "**Proof**\n\n![Screenshot][image]\n\n[Clip]({clip_url})\n\n[**Report**](<report%20file.txt:12>)\n\n[Website](https://example.com)\n\n`[Example](report%20file.txt)`\n\n[image]: screenshot.png"
    );
    for (name, bytes) in [
        ("screenshot.png", "image"),
        ("clip.mp4", "video"),
        ("report file.txt", "report"),
    ] {
        std::fs::write(workspace.join(name), bytes).unwrap();
    }

    for (index, turn) in ["shared", "chat-only"].into_iter().enumerate() {
        let at = ts + index as u64 * 100;
        append(Event::TurnStart {
            ts_ms: at,
            turn_id: turn.into(),
            native_turn_id: None,
            trigger: TurnTrigger::UserPrompt,
            source: "test".into(),
        });
        if index == 0 {
            crate::inbox::request_final_share(&record).unwrap();
            crate::inbox::request_final_share(&record).unwrap();
        }
        append(activity(
            at + 1,
            turn,
            Activity::AssistantMessage {
                text: format!("{turn}\n\n{body}"),
                model: None,
                effort: None,
            },
        ));
        append(Event::TurnEnd {
            ts_ms: at + 2,
            turn_id: turn.into(),
            status: TurnStatus::Completed,
            source: "test".into(),
            error: None,
        });
        assert!(store.writer.mirror_session_timeline(&record, false).await);
    }

    assert_eq!(store.writer.mirror_decoded_events(&record.id).await, 3);
    let inbox = crate::inbox::list();
    assert_eq!(inbox.len(), 1);
    let captures = crate::share::list_explicit_for_session(&record.id);
    assert_eq!(captures.len(), 6);
    let rows = store
        .rows("SELECT kind, body FROM message ORDER BY seq", &[])
        .await;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row["kind"] == "message"));
    assert_eq!(rows[0]["body"], inbox[0].body);
    for (index, row) in rows.iter().enumerate() {
        let text = row["body"].as_str().unwrap();
        let expected = [
            ("![Screenshot]", "image/png", b"image".as_slice()),
            ("[Clip]", "video/mp4", b"video".as_slice()),
            ("[**Report**]", "text/plain", b"report".as_slice()),
        ];
        for (label, mime, bytes) in expected {
            let capture = captures
                .iter()
                .find(|share| {
                    share.created_at_ms == ts + index as u64 * 100 + 1
                        && share.mime_type.as_deref() == Some(mime)
                })
                .unwrap();
            assert!(
                text.contains(&format!("{label}(tm-share://{})", capture.share_id)),
                "{text}"
            );
            assert_eq!(
                crate::share::read_explicit_file(capture, None)
                    .unwrap()
                    .bytes,
                bytes
            );
        }
        assert!(text.contains("**Proof**"));
        assert!(text.contains("[Website](https://example.com)"));
        assert!(text.contains("`[Example](report%20file.txt)`"));
    }

    for (index, (turn, text)) in [("blank", "  "), ("tool-only", "Checking the result")]
        .into_iter()
        .enumerate()
    {
        let at = ts + 200 + index as u64 * 100;
        append(Event::TurnStart {
            ts_ms: at,
            turn_id: turn.into(),
            native_turn_id: None,
            trigger: TurnTrigger::UserPrompt,
            source: "test".into(),
        });
        crate::inbox::request_final_share(&record).unwrap();
        append(activity(
            at + 1,
            turn,
            Activity::AssistantMessage {
                text: text.into(),
                model: None,
                effort: None,
            },
        ));
        if turn == "tool-only" {
            append(activity(
                at + 2,
                turn,
                Activity::ToolCall {
                    call_id: None,
                    tool: "exec".into(),
                    args_preview: "pwd".into(),
                    status: crate::activity::ToolStatus::Running,
                    result: None,
                },
            ));
        }
        append(Event::TurnEnd {
            ts_ms: at + 3,
            turn_id: turn.into(),
            status: TurnStatus::Completed,
            source: "test".into(),
            error: None,
        });
        assert!(store.writer.mirror_session_timeline(&record, false).await);
        assert_eq!(crate::inbox::list().len(), 1);
    }
}

#[tokio::test]
async fn sync_writer_rebuilds_bounded_timeline_and_summary_projections() {
    {
        let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
        let store = Store::open();
        let logs = TempDir::new().unwrap();
        let events = write_event_log(&logs, "s-1", 40, 0);
        let record = session_record("s-1", events);
        assert!(store.writer.write_session_upsert(&record).await);

        store.writer.mirror_session_timeline(&record, false).await;

        // every durable chat message is present, in order, with its text.
        let bodies: Vec<String> = store
            .rows(
                "SELECT \"body\" FROM \"message\" WHERE \"session_id\" = 's-1' \
             AND \"kind\" = 'message' ORDER BY \"seq\"",
                &[],
            )
            .await
            .iter()
            .map(|row| row["body"].as_str().unwrap_or_default().to_string())
            .collect();
        let expected: Vec<String> = (0..40)
            .flat_map(|index| {
                [
                    format!("user asks {index}"),
                    format!("assistant answers {index}"),
                ]
            })
            .collect();
        assert_eq!(bodies, expected);

        assert_eq!(
            store
                .count(
                    "SELECT count(*) AS n FROM \"message\" WHERE \"kind\" = 'activity_group'",
                    &[]
                )
                .await,
            40
        );
        let before = store.total_changes().await;
        store.writer.mirror_session_timeline(&record, false).await;
        assert_eq!(store.total_changes().await, before);
        assert!(
            store
                .writer
                .session_mirror_is_current(
                    &record,
                    crate::projection::event_file_fingerprint(&record.events_path),
                    crate::projection::event_file_fingerprint(
                        &crate::chunks::chunks_path_from_summary_path(&record.summary_path),
                    ),
                )
                .await
        );

        append_exchange(&record.events_path, 40);
        assert!(
            !store
                .writer
                .session_mirror_is_current(
                    &record,
                    crate::projection::event_file_fingerprint(&record.events_path),
                    crate::projection::event_file_fingerprint(
                        &crate::chunks::chunks_path_from_summary_path(&record.summary_path),
                    ),
                )
                .await
        );
    }

    {
        let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
        let store = Store::open();
        store.rows("DROP TABLE \"turn\"", &[]).await;
        let logs = TempDir::new().unwrap();
        let events = write_event_log(&logs, "summary-zero", 1, 0);
        let mut record = session_record("summary-zero", events);
        record.summary_path = logs.path().join("summary-zero.md");
        std::fs::write(&record.summary_path, "# rendered summary\n").unwrap();
        let chunks_path = crate::chunks::chunks_path_from_summary_path(&record.summary_path);
        std::fs::write(
        &chunks_path,
        concat!(
            "{\"seq\":1,\"ts_ms\":10,\"since_pty_offset\":0,\"until_pty_offset\":1,\"body\":\"first\"}\n",
            "{\"seq\":2,\"ts_ms\":20,\"since_pty_offset\":1,\"until_pty_offset\":2,\"body\":\"second\"}\n"
        ),
    )
    .unwrap();

        assert!(store.writer.mirror_session_timeline(&record, false).await);
        let rows = store
            .rows(
                "SELECT \"seq\", json_extract(\"chunk\", '$.body') AS body \
             FROM \"summary_chunk\" WHERE \"session_id\" = 'summary-zero' ORDER BY \"seq\"",
                &[],
            )
            .await;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["body"], json!("first"));
        assert_eq!(rows[1]["body"], json!("second"));

        std::fs::write(
        &chunks_path,
        "{\"seq\":2,\"ts_ms\":30,\"since_pty_offset\":1,\"until_pty_offset\":3,\"body\":\"updated\"}\n",
    )
    .unwrap();
        assert!(
            !store
                .writer
                .session_mirror_is_current(
                    &record,
                    crate::projection::event_file_fingerprint(&record.events_path),
                    crate::projection::event_file_fingerprint(&chunks_path),
                )
                .await
        );
        assert!(store.writer.mirror_session_timeline(&record, false).await);
        let rows = store
            .rows(
                "SELECT \"seq\", json_extract(\"chunk\", '$.body') AS body \
             FROM \"summary_chunk\" WHERE \"session_id\" = 'summary-zero'",
                &[],
            )
            .await;
        assert_eq!(rows, vec![json!({ "seq": 2, "body": "updated" })]);
    }
}

#[tokio::test]
async fn exited_replay_survives_restart_and_checks_both_stores() {
    {
        let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
        let store = Store::open();
        let logs = TempDir::new().unwrap();
        let events = write_event_log(&logs, "exited-replay", 2, 0);
        let mut record = session_record("exited-replay", events);
        let exited_at_ms = crate::events::now_ms();
        record.state = State::Exited;
        record.exited_at_ms = Some(exited_at_ms);
        let search = logs.path().join("search.sqlite");
        let writer = |path: &std::path::Path| {
            SyncWriter::new_with_search_index(
                Arc::clone(&store.engine),
                crate::search_index::SearchIndex::open(path).unwrap(),
            )
        };
        {
            let writer = writer(&search);
            assert!(writer.write_session_upsert(&record).await);
            assert!(writer.mirror_exited_session_timeline(&record).await);
            assert!(writer.mirror_decoded_events(&record.id).await > 0);
        }
        let rows = "SELECT seq, body FROM message WHERE session_id = 'exited-replay' ORDER BY seq";
        let original = store.rows(rows, &[]).await;
        assert!(!original.is_empty());
        {
            let writer = writer(&search);
            assert!(writer.mirror_exited_session_timeline(&record).await);
            assert_eq!(writer.mirror_decoded_events(&record.id).await, 0);
            assert_eq!(store.rows(rows, &[]).await, original);
        }
        let replacement = logs.path().join("replacement.sqlite");
        {
            let writer = writer(&replacement);
            assert!(writer.mirror_exited_session_timeline(&record).await);
            assert!(writer.mirror_decoded_events(&record.id).await > 0);
        }
        append_exchange(&record.events_path, 2);
        let writer = writer(&replacement);
        assert!(writer.mirror_exited_session_timeline(&record).await);
        assert!(store.rows(rows, &[]).await.len() > original.len());
        assert!(
            writer
                .prune_exited_session_history(
                    "machine-self",
                    exited_at_ms + EXITED_HISTORY_RETENTION_MS + 1
                )
                .await
        );
        assert_eq!(
            store
                .count("SELECT count(*) AS n FROM _tm_exited_timeline", &[])
                .await,
            0
        );
    }

    {
        let store = Store::open();
        for project_id in ["project-live", "project-stale"] {
            assert!(
                store
                    .writer
                    .write_project_upsert(ProjectUpsert {
                        project_id,
                        color_slot: 3,
                        machine_id: "machine-a",
                        name: project_id,
                        cwd: "/Users/alex/team-machine",
                        git_root: Some("/Users/alex/team-machine"),
                        root_commit: None,
                        branch: Some("main"),
                        head: None,
                        scope: "team-machine",
                    })
                    .await
            );
        }

        // "this class is genuinely empty" and "my scan failed" are indistinguishable here, and acting on
        // the second reading deletes everything.
        assert!(!store.writer.write_projects_prune(&[], &[]).await);
        assert_eq!(
            store
                .ids("SELECT \"project_id\" FROM \"project\" ORDER BY \"project_id\"")
                .await,
            vec!["project-live", "project-stale"],
            "an incomplete scan must leave every previously derived row intact"
        );

        // the skip is not permanent. A complete scan is authoritative and removes
        // the row that disappeared from the durable inventory.
        assert!(
            store
                .writer
                .write_projects_prune(&["project-live".to_string()], &[])
                .await
        );
        assert_eq!(
            store
                .ids("SELECT \"project_id\" FROM \"project\" ORDER BY \"project_id\"")
                .await,
            vec!["project-live"]
        );
    }
}

/// rows are not uniform, so a batch bounded only by how many rows it holds is
/// not bounded at all. one hundred large message bodies can still compile a
/// statement of several megabytes. byte batching keeps that remaining write
/// path bounded independently of row count.
#[tokio::test]
async fn a_session_whose_messages_are_large_still_lands_every_chat_row() {
    let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
    let store = Store::open();
    let logs = TempDir::new().unwrap();
    let exchanges = 120;
    let events = write_event_log(&logs, "wide", exchanges, 50 * 1024);
    let record = session_record("wide", events);
    store.writer.mirror_session_timeline(&record, false).await;

    assert_eq!(
        store
            .count(
                "SELECT count(*) AS n FROM \"message\" WHERE \"session_id\" = ?",
                &[SqlValue::Text("wide".into())]
            )
            .await,
        exchanges as u64 * 3,
        "every projected chat row lands, however wide the message bodies are"
    );
    let widest = store
        .rows(
            "SELECT max(length(\"body\")) AS n FROM \"message\" WHERE \"session_id\" = 'wide'",
            &[],
        )
        .await;
    assert!(
        widest[0]["n"].as_u64().expect("a measured message width")
            > UPSERT_BATCH_BYTES as u64 / 100,
        "the fixture has to produce messages wide enough for row-count batching to overshoot"
    );
}

#[tokio::test]
async fn session_liveness_reconcile_repairs_exited_rows_and_keeps_live_rows() {
    let cloud = CloudStore::open("reconcile-liveness");
    let logs = TempDir::new().unwrap();
    for id in ["already-ended", "still-live", "newly-ended"] {
        let mut record = session_record(id, logs.path().join("unused.jsonl"));
        record.machine_id = Some(cloud.machine_id.clone());
        if id == "already-ended" {
            record.state = State::Exited;
            record.exited_at_ms = Some(5_000);
            record.last_state_change_ms = 5_000;
        }
        assert!(cloud.store.writer.write_session_upsert(&record).await);
        cloud
            .outbox
            .lock()
            .await
            .patch_row(
                "session",
                BTreeMap::from([("id".into(), json!(id))]),
                BTreeMap::from([("live".into(), json!(true))]),
            )
            .unwrap();
    }
    cloud.store.rows("UPDATE session SET live = 1", &[]).await;
    assert_eq!(
        cloud
            .store
            .count("SELECT count(*) AS n FROM session WHERE live = 1", &[])
            .await,
        3
    );
    let mut cloud_rows = cloud.cloud_projection().await;
    // the projection carries the session row and its roster mirror; this selects the session rows,
    // whose `live` flag the reconcile below repairs.
    let original_cloud_change_ms: BTreeMap<_, _> = cloud_rows
        .values()
        .filter(|row| !row.contains_key("metadata"))
        .map(|row| {
            assert_eq!(row["live"], json!(true));
            (
                row["id"].as_str().unwrap().to_string(),
                row["last_state_change_ms"].clone(),
            )
        })
        .collect();
    assert_eq!(original_cloud_change_ms.len(), 3);
    assert!(
        original_cloud_change_ms
            .values()
            .all(|timestamp| timestamp == &json!(0))
    );
    assert!(
        cloud
            .store
            .writer
            .write_sessions_reconcile(
                &cloud.machine_id,
                std::slice::from_ref(&cloud.machine_id),
                &["still-live".into()],
                std::slice::from_ref(&cloud.machine_id),
                9_000,
            )
            .await
    );
    let rows = cloud
        .store
        .rows(
            "SELECT id, state, live, exited_at_ms, last_state_change_ms FROM session ORDER BY id",
            &[],
        )
        .await;
    assert_eq!(
        rows,
        vec![
            json!({"id": "already-ended", "state": "exited", "live": 0, "exited_at_ms": 5_000, "last_state_change_ms": 5_000}),
            json!({"id": "newly-ended", "state": "exited", "live": 0, "exited_at_ms": 9_000, "last_state_change_ms": 9_000}),
            json!({"id": "still-live", "state": "running", "live": 1, "exited_at_ms": null, "last_state_change_ms": 1_000}),
        ]
    );
    cloud_rows.extend(cloud.cloud_projection().await);
    for local in &rows {
        let row = cloud_rows
            .values()
            .find(|row| row.get("id") == Some(&local["id"]))
            .unwrap();
        assert_eq!(row["state"], local["state"]);
        assert_eq!(row["live"], json!(local["live"] == json!(1)));
        assert_eq!(
            row.get("exited_at_ms").unwrap_or(&Value::Null),
            &local["exited_at_ms"]
        );
        let expected_change_ms = if local["id"] == json!("newly-ended") {
            &local["last_state_change_ms"]
        } else {
            &original_cloud_change_ms[local["id"].as_str().unwrap()]
        };
        assert_eq!(&row["last_state_change_ms"], expected_change_ms);
    }

    assert!(
        cloud
            .store
            .writer
            .write_sessions_reconcile(
                &cloud.machine_id,
                std::slice::from_ref(&cloud.machine_id),
                &["still-live".into()],
                std::slice::from_ref(&cloud.machine_id),
                10_000,
            )
            .await
    );
    assert_eq!(
        cloud
            .store
            .rows(
                "SELECT id, state, live, exited_at_ms, last_state_change_ms FROM session ORDER BY id",
                &[],
            )
            .await,
        rows
    );
    assert!(
        cloud.cloud_projection().await.is_empty(),
        "corrected history must not be republished on every reconciliation"
    );
}

#[tokio::test]
async fn exited_history_retention_preserves_attribution_and_recent_sessions() {
    {
        let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
        let store = Store::open();
        let logs = TempDir::new().unwrap();
        let now = 100 * EXITED_HISTORY_RETENTION_MS;
        let mut durable_sources = BTreeMap::new();

        for (id, exited_at) in [
            ("old", now - 2 * EXITED_HISTORY_RETENTION_MS),
            ("recent", now - 60_000),
        ] {
            let events = write_event_log(&logs, id, 3, 0);
            durable_sources.insert(
                id,
                (
                    events.clone(),
                    std::fs::read(&events).expect("durable event log is readable"),
                ),
            );
            let mut record = session_record(id, events);
            record.parent_id = Some("root".into());
            record.state = State::Exited;
            record.exited_at_ms = Some(exited_at);
            assert!(store.writer.write_session_upsert(&record).await);
            store.writer.mirror_session_timeline(&record, false).await;
        }
        assert!(
            store
                .count(
                    "SELECT count(*) AS n FROM \"message\" WHERE \"session_id\" = 'old'",
                    &[]
                )
                .await
                > 0,
            "the fixture must have history to lose"
        );

        assert!(
            store
                .writer
                .prune_exited_session_history("machine-self", now)
                .await
        );

        assert_eq!(
            store
                .count(
                    "SELECT count(*) AS n FROM \"message\" WHERE \"session_id\" = 'old'",
                    &[]
                )
                .await,
            0
        );
        assert!(
            store
                .count(
                    "SELECT count(*) AS n FROM \"message\" WHERE \"session_id\" = 'recent'",
                    &[]
                )
                .await
                > 0,
            "a session inside the retention window keeps its timeline"
        );
        assert_eq!(
            store.ids("SELECT id FROM session ORDER BY id").await,
            vec!["recent"]
        );
        assert_eq!(
            store.ids("SELECT id FROM session_roster ORDER BY id").await,
            vec!["recent"]
        );
        assert_eq!(
            store
                .writer
                .session_descendant_depths("root", "machine-self")
                .await
                .unwrap(),
            vec![("old".into(), 1), ("recent".into(), 1)]
        );
        // pruning the SQLite read model must never rewrite or delete the durable
        // event source that can rebuild it.
        for (id, (path, before)) in durable_sources {
            assert_eq!(
                std::fs::read(&path).expect("durable event log remains readable"),
                before,
                "{id} durable history changed during derived retention"
            );
            assert_eq!(
                crate::events::read_all_indexed(&path)
                    .expect("durable event log still parses")
                    .len(),
                18
            );
        }
    }

    {
        let cloud = CloudStore::open("authority");
        let authoritative = task_record("task-authoritative");
        let mut mirrored = task_record("task-mirrored");
        mirrored.origin_project = Some("some-other-project".into());

        {
            let _policy = task_projection_policy(
                "tasks:\n  store: zero\nmachines:\n  defaults:\n    cloud_writer: false\n",
            );
            assert!(
                cloud
                    .store
                    .writer
                    .write_task_upsert(&authoritative, Some(&cloud.machine_id))
                    .await
            );
            assert_eq!(
                cloud.store.ids("SELECT id FROM task").await,
                vec![authoritative.id.clone()]
            );
            assert!(cloud.cloud_rows().await.is_empty());
        }

        let _policy = task_projection_policy("tasks:\n  store: cloud\n");
        assert!(
            cloud
                .store
                .writer
                .write_task_upsert(&authoritative, Some(&cloud.machine_id))
                .await
        );
        assert!(
            cloud
                .store
                .writer
                .write_task_upsert(&mirrored, Some(&cloud.machine_id))
                .await
        );

        let share = |id: &str| crate::share::ShareItem {
            share_id: id.into(),
            kind: crate::share::ShareKind::Url,
            title: id.into(),
            subtitle: None,
            path: None,
            url: Some("https://example.test".into()),
            mime_type: None,
            image_dimensions: None,
            project_id: None,
            session_id: None,
            machine_id: None,
            auto_open: false,
            created_at_ms: 1,
        };
        assert!(
            cloud
                .store
                .writer
                .write_share_items_upsert(&[
                    (share("share-owned"), Some(cloud.machine_id.clone())),
                    (share("share-peer"), Some("machine-peer".to_string())),
                ])
                .await
        );

        let rows = cloud.cloud_rows().await;
        let task_ids: Vec<&str> = rows
            .iter()
            .filter(|row| row.op.table() == "task" && row.op.value().is_some())
            .filter_map(|row| row.op.key().get("id").and_then(Value::as_str))
            .collect();
        assert_eq!(task_ids, vec!["task-authoritative"]);
        let assignment_ids: Vec<&str> = rows
            .iter()
            .filter(|row| row.op.table() == "task_assignment" && row.op.value().is_some())
            .filter_map(|row| row.op.key().get("id").and_then(Value::as_str))
            .collect();
        assert_eq!(assignment_ids, task_ids);
        let assignments = cloud
            .store
            .rows("SELECT * FROM task_assignment ORDER BY id", &[])
            .await;
        assert_eq!(assignments.len(), 2);
        assert_eq!(assignments[0]["title"], json!(authoritative.title));
        assert!(assignments.iter().all(|row| row.get("body").is_none()));

        let mut updated = authoritative.clone();
        updated.title = "updated assignment".into();
        updated.claimed_by = Some("session-claim".into());
        updated.updated_at += 1;
        assert!(
            cloud
                .store
                .writer
                .write_task_upsert(&updated, Some(&cloud.machine_id))
                .await
        );
        let changed = cloud
            .store
            .rows(
                "SELECT title, claimed_by FROM task_assignment WHERE id = 'task-authoritative'",
                &[],
            )
            .await;
        assert_eq!(changed[0]["title"], json!(updated.title));
        assert_eq!(changed[0]["claimed_by"], json!(updated.claimed_by));
        assert!(
            cloud
                .store
                .writer
                .write_tasks_prune(&[mirrored.id.clone()], &[])
                .await
        );
        assert_eq!(
            cloud.store.ids("SELECT id FROM task ORDER BY id").await,
            vec![mirrored.id.clone()]
        );
        assert_eq!(
            cloud
                .store
                .ids("SELECT id FROM task_assignment ORDER BY id")
                .await,
            vec![mirrored.id.clone()]
        );
        let share_ids: Vec<&str> = rows
            .iter()
            .filter(|row| row.op.table() == "share_item" && row.op.value().is_some())
            .filter_map(|row| row.op.key().get("share_id").and_then(Value::as_str))
            .collect();
        assert_eq!(share_ids, vec!["share-owned"]);

        let local = cloud
            .store
            .rows(
                "SELECT \"share_id\", \"machine_id\" FROM \"share_item\" ORDER BY \"share_id\"",
                &[],
            )
            .await;
        assert_eq!(local.len(), 2);
        assert_eq!(local[0]["machine_id"], json!(cloud.machine_id));
        assert_eq!(local[1]["machine_id"], json!("machine-peer"));
    }
}

#[tokio::test]
async fn share_item_rows_round_trip_through_the_local_store() {
    {
        let cloud = CloudStore::open("share-read");
        let dimensions = crate::share::ShareImageDimensions {
            width: 640,
            height: 320,
        };
        let item = |id: &str, machine: Option<&str>| crate::share::ShareItem {
            share_id: id.into(),
            kind: crate::share::ShareKind::File,
            title: id.into(),
            subtitle: Some("4 KB".into()),
            path: Some("proof.png".into()),
            url: None,
            mime_type: Some("image/png".into()),
            image_dimensions: machine.is_none().then_some(dimensions),
            project_id: Some("proj-1".into()),
            session_id: Some("s-1".into()),
            machine_id: machine.map(str::to_string),
            created_at_ms: 7,
            auto_open: true,
        };
        assert!(
            cloud
                .store
                .writer
                .write_share_items_upsert(&[
                    (item("share-owned", None), Some(cloud.machine_id.clone())),
                    (
                        item("share-peer", Some("machine-peer")),
                        Some("machine-peer".into())
                    ),
                ])
                .await
        );
        let read = cloud.store.writer.read_share_items().await;
        assert_eq!(read.len(), 2, "both filed rows read back: {read:?}");
        assert_eq!(read[0].share_id, "share-owned");
        assert_eq!(
            read[0].machine_id.as_deref(),
            Some(cloud.machine_id.as_str())
        );
        assert_eq!(read[0].subtitle.as_deref(), Some("4 KB"));
        assert_eq!(read[0].image_dimensions, Some(dimensions));
        assert_eq!(read[1].image_dimensions, None);
        assert_eq!(read[0].session_id.as_deref(), Some("s-1"));
        assert!(read[0].auto_open);
        assert_eq!(read[1].share_id, "share-peer");
        assert_eq!(read[1].machine_id.as_deref(), Some("machine-peer"));
    }

    {
        let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
        let cloud = CloudStore::open("timeline");
        let logs = TempDir::new().unwrap();
        let events = write_event_log(&logs, "cloud-window", 600, 0);
        let record = session_record("cloud-window", events);

        assert!(
            cloud
                .store
                .writer
                .mirror_session_timeline(&record, false)
                .await
        );
        assert_eq!(
            cloud
                .store
                .count("SELECT count(*) AS n FROM \"message\"", &[])
                .await,
            MESSAGE_MIRROR_WINDOW
        );
        // A complete refold with a shorter durable log must delete the old
        // partition in both stores, not merely append the new prefix again.
        write_event_log(&logs, "cloud-window", 2, 0);
        assert!(
            cloud
                .store
                .writer
                .mirror_session_timeline(&record, true)
                .await
        );
        append_exchange(&record.events_path, 2);
        assert!(
            cloud
                .store
                .writer
                .mirror_session_timeline(&record, false)
                .await
        );

        let peer_raw = vec![(
            1,
            activity(
                9_000,
                "peer-turn",
                Activity::UserMessage {
                    text: "peer-only".into(),
                    session_id: None,
                    message_id: None,
                },
            ),
        )];
        let peer_entries = crate::turns::build_timeline(&peer_raw, 0);
        assert!(
            cloud
                .store
                .writer
                .write_timeline_entries_for_session("peer-session", &peer_entries, None)
                .await
        );

        let projection = cloud.cloud_projection().await;
        let messages: Vec<_> = projection
            .values()
            .filter(|row| row.get("session_id").and_then(Value::as_str) == Some("cloud-window"))
            .filter(|row| row.contains_key("kind"))
            .collect();
        assert_eq!(
            messages.len(),
            0,
            "message rows must never reach the cloud lane"
        );
        assert_eq!(
            cloud
                .store
                .count(
                    "SELECT count(*) AS n FROM \"message\" WHERE \"session_id\" = ?",
                    &[SqlValue::Text("cloud-window".into())]
                )
                .await,
            9,
            "the local store still holds this session's bounded message window"
        );
        assert!(
            projection
                .values()
                .all(|row| row.get("session_id").and_then(Value::as_str) != Some("peer-session")),
            "federated timeline rows belong only to the originating daemon's cloud lane"
        );
    }
}

#[tokio::test]
async fn session_dismiss_removes_local_and_emits_cloud_deletion() {
    {
        let cloud = CloudStore::open("session-dismiss");
        let logs = TempDir::new().unwrap();
        let mut record = session_record("s-dismiss", logs.path().join("unused.jsonl"));
        record.machine_id = Some(cloud.machine_id.clone());
        assert!(cloud.store.writer.write_session_upsert(&record).await);

        let rows = cloud
            .store
            .rows(
                "SELECT \"id\" FROM \"session\" WHERE \"id\" = ?",
                &[SqlValue::Text("s-dismiss".to_string())],
            )
            .await;
        assert_eq!(rows.len(), 1);

        assert!(
            cloud
                .store
                .writer
                .write_session_dismiss("s-dismiss")
                .await
                .unwrap()
        );

        let rows = cloud
            .store
            .rows(
                "SELECT \"id\" FROM \"session\" WHERE \"id\" = ?",
                &[SqlValue::Text("s-dismiss".to_string())],
            )
            .await;
        assert_eq!(rows.len(), 0);

        let ops = cloud.cloud_rows().await;
        let del_op = ops.iter().find(|row| match &row.op {
            crate::cloud_row::CloudRowOp::Del { table, key, .. } => {
                table == "session" && key.get("id") == Some(&Value::String("s-dismiss".to_string()))
            }
            _ => false,
        });
        assert!(
            del_op.is_some(),
            "dismissing a session must emit a CloudRowOp::Del for the session row"
        );
    }

    {
        let store = Store::open();
        let logs = TempDir::new().unwrap();
        let mut record = roster_record("s-roster-1", logs.path().join("unused.jsonl"));
        record.chat_controls = crate::session::ChatControls {
            throttle_ms: Some(1_200_000),
            restart_policy: Some(crate::session::RestartPolicy::SameModel),
            final_updates: Some(true),
            ..Default::default()
        };
        assert!(store.writer.write_session_upsert(&record).await);

        let row = roster_row(&store, "s-roster-1").await;
        assert_eq!(row["id"], json!("s-roster-1"));
        assert_eq!(row["machine_id"], json!("machine-self"));
        assert_eq!(row["state"], json!("running"));
        assert_eq!(row["kind"], json!("worker"));
        assert_eq!(row["last_state_change_ms"], json!(0));

        let metadata = roster_metadata(&row);
        for omitted in [
            "activity_status",
            "agent_commands",
            "last_action",
            "runner_schema",
            "launch_receipt",
            "skills",
            "lifecycle_events",
        ] {
            assert_eq!(
                metadata[omitted],
                Value::Null,
                "{omitted} must be nulled in roster metadata"
            );
        }
        assert_eq!(metadata["id"], json!("s-roster-1"));
        assert_eq!(metadata["machine_id"], json!("machine-self"));
        assert_eq!(metadata["project_id"], json!("project-1"));
        assert_eq!(metadata["worktree_id"], Value::Null);
        assert_eq!(metadata["pid"], json!(4242));
        assert_eq!(metadata["command"], json!(["claude", "--resume"]));
        assert_eq!(
            metadata["launch_account"],
            serde_json::to_value(roster_launch_account()).unwrap()
        );
        assert_eq!(metadata["cwd"], json!("/Users/alex/team-machine"));
        assert_eq!(metadata["scope"], json!("team-machine"));
        assert_eq!(metadata["harness"], json!("claude"));
        assert_eq!(metadata["kind"], json!("worker"));
        assert_eq!(metadata["headless"], json!(true));
        assert_eq!(metadata["agent"], Value::Null);
        assert_eq!(metadata["permissions"], json!("global:test"));
        assert_eq!(metadata["runner"], json!("claude"));
        assert_eq!(metadata["runner_mode"], json!("control"));
        assert_eq!(
            metadata["runner_options"],
            json!({"fast": true, "model": "opus"})
        );
        assert_eq!(metadata["config_revision"], json!("rev-9"));
        assert_eq!(metadata["parent_id"], json!("parent-1"));
        assert_eq!(metadata["workflow"], Value::Null);
        assert_eq!(metadata["state"], json!("running"));
        // the fixture's socket path is absent, so the liveness probe reads false —
        // whatever it reads, the roster mirrors the session row exactly.
        assert_eq!(metadata["live"], json!(false));
        assert_eq!(metadata["awaiting_answer"], json!(false));
        assert_eq!(metadata["awaiting_answer_has_options"], json!(false));
        assert_eq!(
            metadata["chat_controls"],
            json!({"throttle_ms": 1_200_000, "next_wake": false, "restart_policy": "same_model", "final_updates": true, "attention_settled_ms": null, "attention_snooze_until_ms": null})
        );
        assert_eq!(metadata["summarize_available"], json!(false));
        assert_eq!(metadata["summarizer_status"], Value::Null);
        assert_eq!(metadata["title"], json!("slice two"));
        assert_eq!(metadata["slug"], Value::Null);
        assert_eq!(metadata["model"], json!("opus-4"));
        assert_eq!(metadata["effort"], json!("high"));
        // the phone cannot show these below a minute, so they ride the bucket.
        assert_eq!(metadata["last_action_ts_ms"], json!(0));
        assert_eq!(metadata["last_agent_message_ts_ms"], json!(950));
        assert_eq!(metadata["started_at_ms"], json!(1_000));
        assert_eq!(metadata["exited_at_ms"], Value::Null);
        assert_eq!(metadata["last_state_change_ms"], json!(0));
        assert_eq!(metadata["latest_summary_headline"], json!("did the thing"));
        assert_eq!(metadata["latest_summary_slug"], json!("did-the-thing"));
        assert_eq!(metadata["latest_summary_body"], json!("longer body"));
        assert_eq!(metadata["latest_summary_seq"], json!(3));
        assert_eq!(metadata["latest_summary_ts_ms"], json!(800));
        assert_eq!(metadata["latest_summary_delta_title"], json!("new delta"));
        assert_eq!(
            metadata["latest_summary_suggested_replies"],
            json!(["ship it"])
        );
        assert_eq!(metadata["latest_summary_status"], json!("working"));
        assert_eq!(metadata["latest_summary_status_confidence"], json!(0.5));
        assert_eq!(metadata["latest_summary_waiting_on"], json!(""));
        // the key set is the full session shape: nothing added, nothing dropped.
        // a new session column without a roster entry fails here on purpose.
        let mut keys: Vec<&str> = metadata
            .as_object()
            .expect("metadata is an object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "activity_status",
                "agent",
                "agent_commands",
                "awaiting_answer",
                "awaiting_answer_has_options",
                "chat_controls",
                "command",
                "config_revision",
                "cwd",
                "effort",
                "execution_target",
                "exited_at_ms",
                "harness",
                "headless",
                "id",
                "kind",
                "last_action",
                "last_action_ts_ms",
                "last_agent_message_ts_ms",
                "last_state_change_ms",
                "latest_summary_body",
                "latest_summary_delta_title",
                "latest_summary_headline",
                "latest_summary_seq",
                "latest_summary_slug",
                "latest_summary_status",
                "latest_summary_status_confidence",
                "latest_summary_suggested_replies",
                "latest_summary_ts_ms",
                "latest_summary_waiting_on",
                "launch_account",
                "launch_receipt",
                "lifecycle_cause",
                "lifecycle_events",
                "live",
                "machine_id",
                "model",
                "parent_id",
                "pending_question",
                "permissions",
                "pid",
                "project_id",
                "runner",
                "runner_mode",
                "runner_options",
                "runner_schema",
                "scope",
                "skills",
                "slug",
                "started_at_ms",
                "state",
                "successor_id",
                "summarize_available",
                "summarizer_status",
                "title",
                "workflow",
                "worktree_id",
            ]
        );
    }
}

// one canonical producer: every lifecycle path that writes the `session` row
// derives the `session_roster` row from the same values, so the roster reads
// filter and sort on scalars while the metadata blob mirrors the session.

fn roster_launch_receipt(route_id: &str) -> LaunchReceipt {
    LaunchReceipt {
        launch_parent: None,
        holder: None,
        lane_task: None,
        task_id: None,
        compact_at: None,
        schema: 1,
        route_id: route_id.to_string(),
        machine_id: "machine-self".to_string(),
        project_id: None,
        catalog_revision: "rev-1".to_string(),
        capability_revision: "rev-1".to_string(),
        harness_descriptor_revision: "rev-1".to_string(),
        provider_id: "muse".to_string(),
        runner_id: "muse-max".to_string(),
        harness: "muse".to_string(),
        transport_kind: "native_stdio".to_string(),
        account_ref: Some("personal".to_string()),
        permission_set: None,
        model_permission_floor: None,
        model: Some("muse-spark-1.3-contributor".to_string()),
        effort: Some("max".to_string()),
        reasoning: Some("max".to_string()),
        compaction: None,
        mode: "control".to_string(),
        sandbox: None,
        mcp_policy: None,
        attachment_policy: None,
        support_snapshot: std::collections::BTreeMap::new(),
        descriptor_hash: "desc-1".to_string(),
        resolved_at_ms: 100,
        usage: None,
        cost_usd: None,
        budget: None,
        runner_group: None,
        selection: None,
        contributor_repo: None,
        effort_is_explicit: None,
    }
}

fn roster_launch_account() -> crate::accounts::LaunchAccountMetadata {
    crate::accounts::LaunchAccountMetadata {
        provider: "muse".to_string(),
        requested: "personal".to_string(),
        strategy: crate::accounts::AccountRoutingStrategy::Fixed,
        pool: Vec::new(),
        name: Some("personal".to_string()),
        home: None,
        service_tier: None,
        fallback_reason: None,
        status_at_start: crate::accounts::AccountStatus::Active,
        project_id: Some("project-1".to_string()),
    }
}

fn roster_record(id: &str, events_path: PathBuf) -> SessionRecord {
    let mut record = session_record(id, events_path);
    record.activity_status = Some(SessionActivityStatus::Coding);
    record.last_action = Some("editing files".to_string());
    record.last_action_ts_ms = Some(900);
    record.last_agent_message_ts_ms = Some(950);
    record.launch_receipt = Some(roster_launch_receipt("route-roster"));
    record.launch_account = Some(roster_launch_account());
    record.parent_id = Some("parent-1".to_string());
    record.model = Some("opus-4".to_string());
    record.effort = Some("high".to_string());
    record.config_revision = Some("rev-9".to_string());
    record.latest_summary = Some(SummaryPreview {
        seq: 3,
        ts_ms: 800,
        headline: "did the thing".to_string(),
        slug: "did-the-thing".to_string(),
        delta_title: "new delta".to_string(),
        body: "longer body".to_string(),
        suggested_replies: vec!["ship it".to_string()],
        status: "working".to_string(),
        status_confidence: 0.5,
        tags: Vec::new(),
        waiting_on: String::new(),
    });
    record
}

async fn roster_row(store: &Store, id: &str) -> Value {
    store
        .rows(
            "SELECT \"id\", \"machine_id\", \"state\", \"kind\", \"last_state_change_ms\", \
             \"metadata\" FROM \"session_roster\" WHERE \"id\" = ?",
            &[SqlValue::Text(id.to_string())],
        )
        .await
        .pop()
        .unwrap_or_else(|| panic!("roster row {id} exists"))
}

fn roster_metadata(row: &Value) -> Value {
    serde_json::from_str(
        row["metadata"]
            .as_str()
            .expect("metadata rides as encoded text"),
    )
    .expect("metadata parses as JSON")
}

// an answer is optimistic: the push seeds the stored option's label so the
// client's rebase keeps the question answered, and re-projecting the stored
// item (what a failed handler does) puts it back open.
#[tokio::test]
async fn an_inbox_answer_seeds_the_row_and_a_reprojection_restores_it() {
    use crate::inbox::{InboxItem, InboxKind};
    let dir = TempDir::new().unwrap();
    let (engine, _captured) = super::tests::open_with_capture(&dir);
    let engine = Arc::new(engine);
    let writer = SyncWriter::new(Arc::clone(&engine));
    let item = InboxItem {
        item_id: "ask-1".to_string(),
        kind: InboxKind::Question,
        thread_key: "t".to_string(),
        thread_title: "t".to_string(),
        session_id: Some("p1".to_string()),
        machine_id: None,
        project_id: None,
        title: "t".to_string(),
        body: String::new(),
        severity: None,
        payload: Some(
            serde_json::from_value(json!({"options":[{"label":"Leave it"},{"label":"Authorize"}]}))
                .unwrap(),
        ),
        created_at_ms: 1_000,
        read_at_ms: None,
        answered_at_ms: None,
        answer: None,
        answer_data: None,
        muted: false,
        repeat_count: 0,
        last_repeat_ms: 1_000,
        digest: "d".to_string(),
        escalated_at_ms: None,
        escalated_kind: None,
        escalated_ok: None,
        withdrawn: None,
    };
    assert!(writer.write_inbox_item_upsert(&item).await);
    let row = |engine: Arc<SyncEngine>| async move {
        engine
            .sql(
                NAMESPACE,
                "SELECT answer, answer_data, answered_at_ms, read_at_ms FROM inbox_item WHERE item_id = 'ask-1'",
                &[],
            )
            .await
            .unwrap()
            .pop()
            .expect("inbox row exists")
    };

    let (status, response) = super::tests::json_response(
        engine.router(),
        super::tests::push_request(
            1,
            "inbox_item|answer",
            json!({ "id": "ask-1", "optionIndex": 1, "answerData": { "version": 1, "answers": { "pick": "b" } } }),
        ),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{response}");
    let seeded = row(Arc::clone(&engine)).await;
    assert_eq!(seeded["answer"], json!("Authorize"));
    let answer_data = match &seeded["answer_data"] {
        serde_json::Value::String(text) => serde_json::from_str(text).unwrap(),
        value => value.clone(),
    };
    assert_eq!(answer_data["answers"]["pick"], json!("b"));
    assert!(seeded["answered_at_ms"].is_number());
    assert!(seeded["read_at_ms"].is_number());
    let bubble = engine
        .sql(
            NAMESPACE,
            "SELECT session_id, body, status FROM message WHERE id = 'inbox-answer:ask-1'",
            &[],
        )
        .await
        .unwrap()
        .pop()
        .expect("the answer draws a bubble in the asking chat");
    assert_eq!(bubble["session_id"], json!("p1"));
    assert_eq!(
        bubble["body"],
        json!("The user answered your question \"t\" (ask-1): Authorize")
    );
    assert_eq!(bubble["status"], json!("sending"));

    let read_back = writer.read_inbox_items().await;
    let found = read_back
        .iter()
        .find(|row| row.item_id == "ask-1")
        .expect("read_inbox_items returns the answered row");
    assert_eq!(found.answer.as_deref(), Some("Authorize"));
    assert_eq!(
        found
            .answer_data
            .as_ref()
            .and_then(|v| v["answers"]["pick"].as_str()),
        Some("b")
    );

    assert!(writer.write_inbox_item_upsert(&item).await);
    let restored = row(Arc::clone(&engine)).await;
    assert_eq!(restored["answer"], json!(null));
    assert_eq!(restored["answered_at_ms"], json!(null));
}

#[tokio::test]
async fn plugin_values_reach_every_machine_and_the_newest_publish_wins() {
    let (publisher, coordinator, viewer) = (Store::open(), Store::open(), Store::open());
    let values = |count: u64| {
        Ok(json!({"values": {"counts": [{"label": "Online", "value": count, "unit": "count"}]}}))
    };
    let shown = async |store: &Store| {
        let rows = store.writer.plugin_rows().await.unwrap();
        assert_eq!(rows.len(), 1);
        (
            rows[0].machine_id.clone(),
            rows[0].values["counts"][0]["value"].as_u64().unwrap(),
        )
    };
    assert!(
        publisher
            .writer
            .publish_plugin("mc-publisher", "global", "fleet", None, values(1))
            .await
    );

    // one link up to the coordinator and one down to the viewer, filtered as the daemon does
    let (up, mut from_publisher) = tokio::sync::mpsc::channel(8);
    let (down, mut from_coordinator) = tokio::sync::mpsc::channel(8);
    let feeds = async {
        tokio::join!(
            publisher
                .writer
                .feed_plugins(up, |row| row.machine_id == "mc-publisher", |row| row),
            coordinator
                .writer
                .feed_plugins(down, |row| row.machine_id != "mc-viewer", |row| row),
        )
    };
    let checks = async {
        let first = from_publisher.recv().await.unwrap();
        assert!(coordinator.writer.copy_plugin(first.clone()).await);
        let copied = from_coordinator.recv().await.unwrap();
        assert!(viewer.writer.copy_plugin(copied).await);
        assert_eq!(shown(&viewer).await, ("mc-publisher".to_owned(), 1));

        // the viewer's machine publishes later, so a replayed older row must not replace it
        assert!(
            viewer
                .writer
                .publish_plugin("mc-viewer", "global", "fleet", None, values(2))
                .await
        );
        assert!(viewer.writer.copy_plugin(first).await);
        assert_eq!(shown(&viewer).await, ("mc-viewer".to_owned(), 2));
    };
    tokio::select! {
        _ = feeds => panic!("a feed ended while its link was open"),
        _ = checks => {}
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_session_moved_away_shows_from_its_new_machine_only() {
    let mut env = crate::test_env::EnvGuard::new();
    let home = TempDir::new().unwrap();
    env.set_var("TM_HOME", home.path());
    let moves = home.path().join("moves");
    std::fs::create_dir(&moves).unwrap();
    std::fs::write(moves.join("p-moved.retired"), "mc-target").unwrap();

    let store = Store::open();
    let mut record = roster_record("p-moved", home.path().join("unused.jsonl"));
    record.machine_id = crate::machine::this_machine_id();
    store.writer.write_session_upsert(&record).await;
    assert!(store.ids("SELECT id FROM session").await.is_empty());

    record.machine_id = Some("mc-target".into());
    store.writer.write_session_upsert(&record).await;
    for table in ["session", "session_roster"] {
        let owners = store.ids(&format!("SELECT machine_id FROM {table}")).await;
        assert_eq!(owners, ["mc-target"], "{table}");
    }
}
