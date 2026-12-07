// every test here rebuilds a real SQLite store from real durable state: a temp
// `TM_HOME` holding session records and event logs, and real Git
// checkouts holding canonical task refs plus `git worktree list`. Nothing
// inspects source text, and nothing stubs the durable read path — what slice 4
// can get wrong is *which* durable state it enumerates, so a test that handed
// the enumeration in would prove nothing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use serde_json::{Value, json};
use sync_core::SqlValue;
use tempfile::TempDir;

use super::bootstrap::{Rebuild, rebuild};
use super::writer::SyncWriter;
use super::{NAMESPACE, SyncEngine};
use crate::activity::{Activity, ToolStatus};
use crate::events::{Confidence, Event, TurnStatus, TurnTrigger};
use crate::harness::Harness;
use crate::session::{SessionKind, SessionRecord};
use crate::state::State;

const SCOPE: &str = "demo";

/// A temp `TM_HOME`, a temp directory of Git checkouts, and an empty
/// SQLite store — the three things a cutover has: durable state, Git, and a
/// store with nothing in it.
///
/// The store lives outside `TM_HOME` deliberately, so [`durable_snapshot`]
/// can assert over the durable tree without the derived store's own files in
/// the way.
struct Durable {
    home: TempDir,
    checkouts: TempDir,
    _store: TempDir,
    engine: Arc<SyncEngine>,
    writer: SyncWriter,
    outbox: Option<Arc<tokio::sync::Mutex<crate::cloud_outbox::CloudOutbox>>>,
    machine_id: String,
    _guard: crate::test_env::EnvGuard,
}

impl Durable {
    /// `machine_id` must be unique per test: `projects::configured_projects`
    /// caches its scan process-wide for five minutes keyed by machine id, so a
    /// shared id would serve one test another's checkouts.
    fn open(machine_id: &str) -> Self {
        Self::open_inner(machine_id, false)
    }

    /// The same durable fixture with a real cloud outbox behind the writer, so
    /// a test can measure exactly which rows a boot ships to the cloud rather
    /// than only what the local store ends up holding.
    fn open_with_cloud(machine_id: &str) -> Self {
        Self::open_inner(machine_id, true)
    }

    fn open_inner(machine_id: &str, cloud: bool) -> Self {
        let mut guard = crate::test_env::EnvGuard::new();
        let home = TempDir::new().unwrap();
        guard.set_var("TM_HOME", home.path());
        std::fs::create_dir(home.path().join("config")).unwrap();
        let checkouts = TempDir::new().unwrap();
        // list only this test's checkouts. production inventory is explicit,
        // and the fixture must remain independent of developer configuration.
        std::fs::write(
            home.path().join("config/engine.yaml"),
            serde_yaml::to_string(&crate::config_engine::EngineFile::default()).unwrap(),
        )
        .unwrap();

        let store = TempDir::new().unwrap();
        let engine = Arc::new(SyncEngine::open(store.path().to_path_buf()).expect("engine opens"));
        let (writer, outbox) = if cloud {
            let network_id = format!("bootstrap-{machine_id}-{}", std::process::id());
            let config = crate::cloud_outbox::test_config(home.path(), &network_id);
            let outbox = Arc::new(tokio::sync::Mutex::new(
                crate::cloud_outbox::CloudOutbox::open(home.path(), config, machine_id).unwrap(),
            ));
            let writer = SyncWriter::new_with_cloud(
                Arc::clone(&engine),
                Arc::clone(&outbox),
                machine_id.to_string(),
                true,
            );
            (writer, Some(outbox))
        } else {
            (SyncWriter::new(Arc::clone(&engine)), None)
        };
        Self {
            home,
            checkouts,
            _store: store,
            engine,
            writer,
            outbox,
            machine_id: machine_id.to_string(),
            _guard: guard,
        }
    }

    /// Every row enqueued since the last drain, in the order the writer would
    /// ship them.
    ///
    /// It acknowledges as it pages because that is the only way to read past
    /// the first batch: a batch must start at the cursor the daemon has already
    /// acked. Draining per phase is what the test wants anyway — "what did the
    /// boot enqueue" and "what did the first reconcile enqueue" are the two
    /// numbers, and they must not be summed together.
    async fn drain_cloud_rows(&self) -> Vec<crate::cloud_outbox::CloudBatchRow> {
        let mut outbox = self
            .outbox
            .as_ref()
            .expect("fixture opened with a cloud")
            .lock()
            .await;
        let mut rows: Vec<crate::cloud_outbox::CloudBatchRow> = Vec::new();
        loop {
            let batch = outbox.batch(outbox.acked_seq(), 1_000).unwrap();
            if batch.rows.is_empty() {
                return rows;
            }
            rows.extend(batch.rows);
            outbox
                .acknowledge(&self.machine_id, batch.through_seq, batch.sequence_epoch)
                .unwrap();
        }
    }

    /// Session routing rows in first-enqueued order.
    fn cloud_session_ids(rows: &[crate::cloud_outbox::CloudBatchRow]) -> Vec<String> {
        let mut sessions = Vec::new();
        for row in rows {
            if row.op.table() != "session" || row.op.value().is_none() {
                continue;
            }
            let Some(session_id) = row
                .op
                .value()
                .and_then(|value| value.get("id"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            sessions.push(session_id.to_string());
        }
        sessions
    }

    /// Bytes the outbox occupies on disk. The 159MB production failure was a
    /// byte problem before it was a row problem: the live session everyone was
    /// waiting on sat behind history nobody had open.
    fn cloud_bytes(&self) -> u64 {
        fn walk(dir: &Path) -> u64 {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return 0;
            };
            entries
                .flatten()
                .map(|entry| match entry.file_type() {
                    Ok(kind) if kind.is_dir() => walk(&entry.path()),
                    _ => entry.metadata().map(|meta| meta.len()).unwrap_or(0),
                })
                .sum()
        }
        walk(&self.home.path().join("cloud-outbox"))
    }

    async fn rebuild(&self) -> Rebuild {
        crate::config_engine::forget_runtime_global_snapshot_for_test()
            .expect("cold boot starts without an in-process config snapshot");
        rebuild(&self.writer, &self.machine_id).await
    }

    /// Write an exited session's durable record and event log, the way an
    /// archived session sits on disk after its agent has gone.
    fn exited_session(&self, id: &str, exchanges: usize, exited_at_ms: u64) {
        self.exited_session_in(id, exchanges, exited_at_ms, "/Users/alex/team-machine");
    }

    fn exited_session_in(&self, id: &str, exchanges: usize, exited_at_ms: u64, cwd: &str) {
        let events_path = crate::paths::events_path(SCOPE, id).unwrap();
        write_event_log(&events_path, exchanges, 1_000);
        let mut record = session_record(id, &self.machine_id, events_path);
        record.cwd = cwd.to_string();
        record.state = State::Exited;
        record.exited_at_ms = Some(exited_at_ms);
        let path = crate::paths::archived_record_path(SCOPE, id).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
    }

    /// A record in the LIVE directory, the shape a session whose agent is still
    /// running sits on disk as. Returns it so a test can drive the reconcile
    /// pass over the same record the daemon's tick would.
    fn live_session(&self, id: &str, exchanges: usize) -> SessionRecord {
        let events_path = crate::paths::events_path(SCOPE, id).unwrap();
        write_event_log(&events_path, exchanges, 1_000);
        let record = session_record(id, &self.machine_id, events_path);
        let path = crate::paths::record_path(id).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
        record
    }

    /// A record in the LIVE directory whose control socket does not exist and
    /// whose pid cannot be running — the exact shape `list_records` reacts to
    /// by archiving the file. Returns the path it must still be at afterwards.
    fn unreachable_live_session(&self, id: &str, exchanges: usize) -> PathBuf {
        let events_path = crate::paths::events_path(SCOPE, id).unwrap();
        write_event_log(&events_path, exchanges, 1_000);
        let mut record = session_record(id, &self.machine_id, events_path);
        // beyond any pid the kernel can hand out, so the liveness probe cannot
        // accidentally find a real process and make this fixture inert.
        record.pid = 4_000_000;
        record.socket_path = self.home.path().join("no-such.sock");
        let path = crate::paths::record_path(id).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
        path
    }

    /// Write a summarizer chunk, the durable source behind a session row's
    /// `latest_summary_*` columns.
    fn summary_chunk(&self, id: &str, headline: &str, body: &str) {
        let path = crate::chunks::chunks_path_read_only(SCOPE, id).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            format!(
                "{}\n",
                json!({
                    "seq": 1,
                    "ts_ms": 5_000,
                    "since_pty_offset": 0,
                    "until_pty_offset": 0,
                    "headline": headline,
                    "body": body,
                })
            ),
        )
        .unwrap();
    }

    /// Initialize a Git checkout and add its exact path to the project config.
    fn checkout(&self, name: &str) -> PathBuf {
        let path = self.checkouts.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        git(&path, &["init", "-q", "-b", "main"]);
        git(&path, &["config", "user.email", "bootstrap@test"]);
        git(&path, &["config", "user.name", "bootstrap"]);
        git(&path, &["config", "commit.gpgSign", "false"]);
        std::fs::write(path.join("README.md"), "durable\n").unwrap();
        git(&path, &["add", "README.md"]);
        git(&path, &["commit", "-q", "-m", "root"]);

        let config_path = self.home.path().join("config/engine.yaml");
        let mut config: crate::config_engine::EngineFile =
            serde_yaml::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
        config.projects.roots.push(path.clone());
        std::fs::write(config_path, serde_yaml::to_string(&config).unwrap()).unwrap();
        path
    }

    async fn rows(&self, statement: &str, params: &[SqlValue]) -> Vec<Value> {
        self.engine
            .sql(NAMESPACE, statement, params)
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"))
    }

    async fn count(&self, statement: &str) -> u64 {
        self.rows(statement, &[]).await[0]["n"]
            .as_u64()
            .expect("count is a number")
    }

    /// Every chat message body the store holds for a session, in durable order.
    async fn chat_bodies(&self, session_id: &str) -> Vec<String> {
        self.rows(
            "SELECT \"body\" FROM \"message\" WHERE \"session_id\" = ? \
             AND \"kind\" = 'message' ORDER BY \"seq\"",
            &[SqlValue::Text(session_id.to_string())],
        )
        .await
        .iter()
        .map(|row| row["body"].as_str().unwrap_or_default().to_string())
        .collect()
    }
}

/// Every file under `root`, keyed by its path relative to `root`, valued by a
/// digest of its contents so a failure names the file that moved instead of
/// dumping two byte arrays.
///
/// Files, not directories: a rebuild may touch a directory into existence
/// (`global_tasks_dir` does), which destroys nothing. Losing or rewriting a
/// file is what must never happen.
///
/// `startup.progress` is excluded because it is not a durable source. It holds
/// one booting process's phase and step counter, nothing reads it as truth
/// about a session, task, or project, and the next boot overwrites it whole
/// (`src/startup_progress.rs`). It lives beside `serve.info` and `serve.pid`,
/// which are process-lifetime state for the same reason. Nothing else belongs
/// on this list: every file that any read path treats as authoritative — the
/// session records, summaries, chunks, and task refs — must stay covered.
fn durable_snapshot(root: &Path) -> BTreeMap<PathBuf, String> {
    use std::hash::{Hash, Hasher};

    // the name and its `.tmp` sibling, which the atomic write renames away.
    let runtime_state = crate::paths::startup_progress_path()
        .ok()
        .and_then(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read durable dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().is_some_and(|name| {
                let name = name.to_string_lossy();
                name.starts_with(&runtime_state)
                    || name == "root-commits.json"
                    || name.starts_with("task-dir-listing-")
            }) {
                continue;
            } else if let Ok(bytes) = std::fs::read(&path) {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                bytes.hash(&mut hasher);
                out.insert(
                    path.strip_prefix(root).unwrap().to_path_buf(),
                    format!("{:016x}", hasher.finish()),
                );
            }
        }
    }
    out
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("git {args:?}: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn session_record(id: &str, machine_id: &str, events_path: PathBuf) -> SessionRecord {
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
        machine_id: Some(machine_id.to_string()),
        project_id: None,
        worktree_id: None,
        wrapper_pid: None,
        pid: 4242,
        command: vec!["claude".into()],
        cwd: "/Users/alex/team-machine".into(),
        scope: SCOPE.to_string(),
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
        runner: None,
        runner_mode: None,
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

/// A durable event log of `exchanges` complete chat exchanges: a turn opening,
/// a user message, a tool call opening and closing, an assistant reply, the
/// turn closing. Every text is unique, because the user-message dedup drops a
/// repeat of the same text inside a ten-minute window and would silently shrink
/// the durable set these assertions count against.
fn write_event_log(path: &Path, exchanges: usize, start_ms: u64) {
    let mut lines = Vec::new();
    let mut push = |event: Event| {
        lines.push(serde_json::to_string(&event).expect("event serializes"));
    };
    for index in 0..exchanges {
        let ts = start_ms + index as u64 * 1_000;
        let turn = format!("turn-{index}");
        push(Event::TurnStart {
            ts_ms: ts,
            turn_id: turn.clone(),
            native_turn_id: None,
            trigger: TurnTrigger::UserPrompt,
            source: "test".into(),
        });
        push(activity(
            ts + 100,
            &turn,
            Activity::UserMessage {
                text: format!("user asks {index}"),
                session_id: None,
                message_id: None,
            },
        ));
        push(activity(
            ts + 200,
            &turn,
            Activity::ToolCall {
                call_id: None,
                tool: "Read".into(),
                args_preview: format!("file-{index}.rs"),
                status: ToolStatus::Running,
                result: None,
            },
        ));
        push(activity(
            ts + 300,
            &turn,
            Activity::ToolCall {
                call_id: None,
                tool: "Read".into(),
                args_preview: format!("file-{index}.rs"),
                status: ToolStatus::Done,
                result: None,
            },
        ));
        push(activity(
            ts + 400,
            &turn,
            Activity::AssistantMessage {
                text: format!("assistant answers {index}"),
                model: Some("claude-opus-5".into()),
                effort: Some("high".into()),
            },
        ));
        push(Event::TurnEnd {
            ts_ms: ts + 500,
            turn_id: turn,
            status: TurnStatus::Completed,
            source: "test".into(),
            error: None,
        });
    }
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("{}\n", lines.join("\n"))).expect("event log writes");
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

fn expected_chat(exchanges: usize) -> Vec<String> {
    (0..exchanges)
        .flat_map(|index| {
            [
                format!("user asks {index}"),
                format!("assistant answers {index}"),
            ]
        })
        .collect()
}

// ── the rebuild ─────────────────────────────────────────────────────────────

#[tokio::test(flavor = "current_thread")]
async fn bootstrap_sync_validates_grants_and_preserves_authority() {
    // The acceptance the whole slice turns on: at cutover the store comes up empty
    // and this is the only path that fills it, so a rebuild that reproduces a
    // recent tail is indistinguishable from one that works until someone scrolls
    // up.
    //
    // The three sessions differ only in how long ago they exited. The 45-day-old
    // one is the control: the reconcile tick that runs today mirrors exited
    // sessions only back to `EXITED_HISTORY_RETENTION_MS`, and only when the cloud
    // outbox is configured, so a rebuild that reused that filter — or that
    // enumerated live sessions only — loses it while still looking healthy for
    // everything a test written against recent data would check.
    {
        const EXCHANGES: usize = 40;
        let durable = Durable::open("mc-bootstrap-complete");
        let now = crate::events::now_ms();
        let sessions = [
            ("ab-minutes-ago", now - 60_000),
            ("ab-thirty-hours-ago", now - 30 * 60 * 60 * 1000),
            ("ab-forty-five-days-ago", now - 45 * 24 * 60 * 60 * 1000),
        ];
        for (id, exited_at) in sessions {
            durable.exited_session(id, EXCHANGES, exited_at);
        }

        let report = durable.rebuild().await;

        assert!(
            report.complete,
            "the rebuild reported a gap it should not have"
        );
        assert_eq!(report.sessions, sessions.len());
        assert_eq!(report.timelines, sessions.len());

        let expected = expected_chat(EXCHANGES);
        for (id, _) in sessions {
            assert_eq!(
                durable
                    .count(&format!(
                        "SELECT count(*) AS n FROM \"session\" WHERE \"id\" = '{id}'"
                    ))
                    .await,
                1,
                "{id} lost its identity row"
            );
            // content and order over the WHOLE log. "some rows came back" is
            // exactly what the recent-tail failure also produces.
            assert_eq!(
                durable.chat_bodies(id).await,
                expected,
                "{id} did not rebuild its whole durable conversation"
            );
            // the tool activity between the messages survives as one bounded group
            // per burst, so the rebuild does not quietly drop the tool history.
            assert_eq!(
                durable
                    .count(&format!(
                        "SELECT count(*) AS n FROM \"message\" \
                     WHERE \"session_id\" = '{id}' AND \"kind\" = 'activity_group'"
                    ))
                    .await,
                EXCHANGES as u64,
                "{id} lost its activity history"
            );
        }
    }

    {
        let durable = Durable::open("mc-bootstrap-corrupt-session");
        durable.exited_session("ab-readable", 2, crate::events::now_ms());
        let bad = crate::paths::archived_record_path(SCOPE, "ab-corrupt").unwrap();
        std::fs::create_dir_all(bad.parent().unwrap()).unwrap();
        let bytes = b"{ definitely not a session record }\n";
        std::fs::write(&bad, bytes).unwrap();

        let report = durable.rebuild().await;

        // the hole is reported…
        assert!(!report.complete);
        // …the corrupt record is left exactly as found…
        assert_eq!(std::fs::read(&bad).unwrap(), bytes);
        // …and the readable session beside it is still rebuilt. One unparseable
        // file used to abort the whole enumeration, so a single 0-byte record cost
        // every session AND every timeline on the machine.
        assert_eq!(report.sessions, 1);
        assert_eq!(
            durable
                .count("SELECT count(*) AS n FROM \"session\" WHERE \"id\" = 'ab-readable'")
                .await,
            1,
            "a readable record must survive an unparseable neighbour"
        );
    }
}

/// What a cold boot hands the cloud, in both directions at once.
///
/// The local store still refolds the complete archive — that is the test above
/// and it does not change. What changes is the cloud lane: a boot enqueues
/// nothing, and the reconcile pass that follows seeds the cloud from the live
/// set alone.
///
/// Both halves are the acceptance and they fail in opposite directions, which
/// is why one test asserts both. Measured on alpha-24: 2929 durable sessions and
/// one live one produced a 159MB outbox in a single boot, and the live session
/// its owner was reading on their phone was queued behind history for 2928
/// sessions nobody had open.
///
/// The second half is the half that fails silently. The cursor is shared by the
/// local and cloud lanes, so a boot that folds every session with the cloud off
/// leaves each cursor saying "done" and every later tick runs incrementally
/// against a cloud that has nothing. The session is then locally complete and
/// remotely absent with no error anywhere: healthy daemon, running writer,
/// small quiet outbox, empty session on the phone. That is the state alpha-24 was
/// actually in, and an outbox that is small because nothing was projected would
/// pass a byte assertion while being the worse bug.
#[tokio::test(flavor = "current_thread")]
async fn a_cold_boot_seeds_the_cloud_from_live_sessions_and_still_seeds_them() {
    const EXCHANGES: usize = 20;
    const ARCHIVED: usize = 40;
    let durable = Durable::open_with_cloud("mc-bootstrap-cloud-seed");
    let now = crate::events::now_ms();
    for index in 0..ARCHIVED {
        durable.exited_session(&format!("ab-archived-{index:02}"), EXCHANGES, now - 60_000);
    }
    let live = durable.live_session("ab-live", EXCHANGES);

    let report = durable.rebuild().await;
    assert!(
        report.complete,
        "the rebuild reported a gap it should not have"
    );
    assert_eq!(report.sessions, ARCHIVED + 1);

    // the local store is untouched by any of this: complete history, both for
    // the archive and for the live session.
    assert_eq!(
        durable.chat_bodies("ab-archived-00").await,
        expected_chat(EXCHANGES),
        "the local rebuild lost archived history"
    );
    assert_eq!(
        durable.chat_bodies("ab-live").await,
        expected_chat(EXCHANGES),
        "the local rebuild lost the live session's history"
    );

    let boot_bytes = durable.cloud_bytes();
    let booted = durable.drain_cloud_rows().await;
    println!(
        "cloud after bootstrap: {} rows, {boot_bytes} bytes ({ARCHIVED} archived + 1 live session)",
        booted.len()
    );
    assert_eq!(
        booted.len(),
        0,
        "a boot enqueued {} cloud rows out of durable history",
        booted.len()
    );

    // the first reconcile tick's live pass, exactly as `reconcile_fanouts` runs
    // it — incremental, because the cursor the boot advanced already says this
    // session is folded.
    durable.writer.write_session_upsert(&live).await;
    assert!(durable.writer.mirror_session_timeline(&live, false).await);

    let reconcile_bytes = durable.cloud_bytes();
    let reconciled = durable.drain_cloud_rows().await;
    let seeded = Durable::cloud_session_ids(&reconciled);
    println!(
        "cloud after first reconcile: {} rows, {reconcile_bytes} bytes, sessions {seeded:?}",
        reconciled.len()
    );
    assert_eq!(
        seeded,
        vec!["ab-live"],
        "the cloud seed covered the wrong sessions"
    );
    assert!(
        reconciled.iter().all(|row| row.op.table() != "message"),
        "timeline bodies must stay on the owner machine"
    );
}

/// A rebuild has to be safe to run again over a store it has already filled.
/// The cutover starts one, and a crash, a failed transaction, or a store that
/// lost rows under a running daemon all leave it half-filled — which is a
/// harder case than an empty store, because "there are already rows here" is
/// exactly the reading that makes a rebuild skip the work that is owed.
///
/// The second rebuild must restore the amputated rows, duplicate nothing, and
/// land on byte-identical state, because a recovery that changed what the user
/// sees would itself be a data-loss event.
#[tokio::test(flavor = "current_thread")]
async fn a_rebuild_over_a_half_filled_store_converges_and_duplicates_nothing() {
    let durable = Durable::open("mc-bootstrap-resume");
    durable.exited_session("ab-resume", 12, crate::events::now_ms());

    assert!(durable.rebuild().await.complete);
    let complete: BTreeMap<String, Vec<Value>> = snapshot(&durable).await;
    for (table, rows) in &complete {
        assert!(!rows.is_empty(), "{table} rebuilt empty");
    }

    // the tail of the history disappears while the session row stays — the
    // shape of a store that lost rows under a daemon that thinks it is caught
    // up.
    durable
        .rows("DELETE FROM \"message\" WHERE \"seq\" > 30", &[])
        .await;
    assert!(
        durable.count("SELECT count(*) AS n FROM \"message\"").await
            < complete["message"].len() as u64,
        "the amputation must actually remove rows, or the rebuild proves nothing"
    );

    assert!(durable.rebuild().await.complete);

    assert_eq!(
        snapshot(&durable).await,
        complete,
        "a second rebuild did not converge on the state the first one produced"
    );
}

/// Every projected row of the classes a session's history lives in.
async fn snapshot(durable: &Durable) -> BTreeMap<String, Vec<Value>> {
    let mut out = BTreeMap::new();
    for table in ["session", "message"] {
        out.insert(
            table.to_string(),
            durable
                .rows(&format!("SELECT * FROM {table} ORDER BY \"id\""), &[])
                .await,
        );
    }
    out
}

/// The cutover must cost nothing durable. The derived store is disposable; the
/// session records, event logs and task refs it is rebuilt from are not.
///
/// Byte-identical, and no new files either — a rebuild that starts writing
/// durable state, however incidentally, is a rebuild that can damage the only
/// copy of the history it exists to restore.
#[tokio::test(flavor = "current_thread")]
async fn a_rebuild_never_writes_to_the_durable_sources() {
    let durable = Durable::open("mc-bootstrap-readonly");
    durable.exited_session("ab-untouched", 8, crate::events::now_ms());
    durable.summary_chunk("ab-untouched", "still here", "nothing moved");
    // the record `list_records` would archive, and the derived identity the
    // enrichments would have claimed a slug for.
    durable.unreachable_live_session("ab-also-untouched", 4);
    let mut live = durable.live_session("ab-owner-update", 0);
    live.set_chat_controls(crate::session::ChatControls {
        final_updates: Some(true),
        ..Default::default()
    })
    .unwrap();
    write_event_log(&live.events_path, 1, 1_800_000_000_000);
    let repo = durable.checkout("immutable");
    crate::tasks::git_task_fixture(&repo);
    let lane = crate::tasks::project_dir_for_cwd(&repo);
    crate::tasks::create(
        &lane,
        Some("project-immutable"),
        crate::tasks::TaskPatch {
            title: Some("stay exactly as you are".into()),
            ..Default::default()
        },
    )
    .expect("task created");
    // a machine that rebuilds already holds its identity; minting it here keeps
    // an identity lookup anywhere in the process from reading as a rebuild write.
    crate::machine::Machine::load_or_init().expect("fixture identity");

    let home_before = durable_snapshot(durable.home.path());
    let repo_before = durable_snapshot(&repo);
    let refs_before = git(
        &repo,
        &["for-each-ref", "refs/team-machine", "refs/team-machine"],
    );
    assert!(
        !refs_before.is_empty(),
        "the fixture must actually hold task refs, or this proves nothing"
    );

    assert!(durable.rebuild().await.complete);

    assert_eq!(
        durable_snapshot(durable.home.path()),
        home_before,
        "the rebuild wrote durable state under TM_HOME"
    );
    assert_eq!(
        durable_snapshot(&repo),
        repo_before,
        "the rebuild wrote durable state in the checkout"
    );
    assert_eq!(
        git(
            &repo,
            &["for-each-ref", "refs/team-machine", "refs/team-machine"],
        ),
        refs_before,
        "the rebuild moved a task ref"
    );

    let events = crate::projection::event_file_fingerprint(&live.events_path);
    assert!(events.is_some());
    assert!(
        !durable
            .writer
            .session_mirror_is_current(&live, events, None)
            .await,
        "the first reconcile still owes the final update"
    );
    durable.writer.mirror_live_session_if_due(&live).await;
    assert!(
        durable
            .writer
            .session_mirror_is_current(&live, events, None)
            .await
    );
    let items = crate::inbox::load_items_in(&durable.home.path().join("inbox/items"));
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].session_id.as_deref(), Some(live.id.as_str()));
    assert_eq!(items[0].body, "assistant answers 0");
}

// ── the Git-sourced classes ─────────────────────────────────────────────────

/// `refs/team-machine/tasks/<id>` is the durable task store; the cache directory
/// under the Git common dir is derived, and a fresh clone does not have one. So
/// the rebuild is judged with that cache deleted: reading it instead would be
/// reading a cache of the thing we are supposed to be rebuilding from.
#[tokio::test(flavor = "current_thread")]
async fn a_cold_rebuild_projects_the_tasks_the_git_refs_hold_after_the_cache_is_gone() {
    let durable = Durable::open("mc-bootstrap-tasks");
    let repo = durable.checkout("tasked");
    crate::tasks::git_task_fixture(&repo);
    let lane = crate::tasks::project_dir_for_cwd(&repo);
    let titles = ["never from the cache", "rebuild from refs"];
    let mut ids = Vec::new();
    for title in titles {
        ids.push(
            crate::tasks::create(
                &lane,
                None,
                crate::tasks::TaskPatch {
                    title: Some(title.to_string()),
                    ..Default::default()
                },
            )
            .expect("task created")
            .id,
        );
    }

    // the refs really hold them, and the cache really is gone: a check that
    // cannot fail is not a check.
    let refs = git(
        &repo,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/team-machine/tasks",
        ],
    );
    for id in &ids {
        assert!(refs.contains(id.as_str()), "ref for {id} missing: {refs}");
    }
    std::fs::remove_dir_all(&lane).expect("cache removed");
    assert!(crate::tasks::scan(&lane, None).is_empty());
    let legacy = crate::paths::tasks_dir(&repo);
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("INDEX.md"), "# generated task glance\n").unwrap();

    let report = durable.rebuild().await;
    assert!(report.complete);
    assert_eq!(report.tasks, titles.len());

    let projected: Vec<String> = durable
        .rows("SELECT \"title\" FROM \"task\" ORDER BY \"title\"", &[])
        .await
        .iter()
        .map(|row| row["title"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(projected, titles);
}

/// Projects and worktrees come from Git, not from session history: the picker
/// reads the configured project paths, and each checkout `git worktree list`
/// reports with session activity behind it is a row.
///
/// The linked worktree carries a session, because a task worktree nobody has
/// worked in is deliberately excluded from `list_for_project` — a rebuild has
/// to reproduce that rule, not a more generous one, or the trees sidebar fills
/// with branches after every cutover.
#[tokio::test(flavor = "current_thread")]
async fn a_cold_rebuild_projects_the_checkout_and_every_worktree_git_reports() {
    let durable = Durable::open("mc-bootstrap-trees");
    let repo = durable.checkout("trees");
    let linked = durable.checkouts.path().join("trees-feature");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            linked.to_str().unwrap(),
        ],
    );
    let linked = std::fs::canonicalize(&linked).unwrap();
    durable.exited_session_in(
        "ab-in-the-feature-tree",
        3,
        crate::events::now_ms(),
        &linked.to_string_lossy(),
    );

    let report = durable.rebuild().await;
    assert!(report.complete);
    assert_eq!(report.projects, 1, "one checkout, one project row");

    let project = durable
        .rows("SELECT \"cwd\", \"machine_id\" FROM \"project\"", &[])
        .await;
    assert_eq!(project.len(), 1);
    assert_eq!(project[0]["machine_id"], json!(durable.machine_id));

    // both the primary checkout and the linked worktree, which is what
    // `git worktree list` reports and therefore what the trees sidebar shows.
    let paths: Vec<String> = durable
        .rows("SELECT \"path\" FROM \"worktree\" ORDER BY \"path\"", &[])
        .await
        .iter()
        .map(|row| row["path"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(
        paths.len(),
        2,
        "expected primary + linked worktree: {paths:?}"
    );
    assert!(
        paths.iter().any(|path| path.ends_with("trees-feature")),
        "the linked worktree is missing: {paths:?}"
    );
    assert_eq!(report.worktrees, 2);
}

#[tokio::test(flavor = "current_thread")]
async fn a_cold_rebuild_under_zero_store_uses_zero_authority_and_ignores_stale_git_refs() {
    let durable = Durable::open("mc-bootstrap-zero-tasks");
    let repo = durable.checkout("zeroed");
    git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/zeroed.git",
        ],
    );

    let staging = TempDir::new().unwrap();
    let stale_local = crate::tasks::create(
        staging.path(),
        None,
        crate::tasks::TaskPatch {
            title: Some("stale local ref".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let stale_remote = crate::tasks::create(
        staging.path(),
        None,
        crate::tasks::TaskPatch {
            title: Some("stale tracking ref".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let stale_cache = crate::tasks::create(
        staging.path(),
        None,
        crate::tasks::TaskPatch {
            title: Some("stale cache row".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let mut updated_git = crate::tasks::create(
        staging.path(),
        None,
        crate::tasks::TaskPatch {
            title: Some("updated in zero".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let zero_only = crate::tasks::create(
        staging.path(),
        None,
        crate::tasks::TaskPatch {
            title: Some("zero only task".into()),
            ..Default::default()
        },
    )
    .unwrap();

    for (refname, record) in [
        (
            format!("refs/team-machine/tasks/{}", stale_local.id),
            &stale_local,
        ),
        (
            format!("refs/remotes/origin/tasks/{}", stale_remote.id),
            &stale_remote,
        ),
        (
            format!("refs/team-machine/tasks/{}", updated_git.id),
            &updated_git,
        ),
    ] {
        let tmp = staging.path().join(format!("{}.blob", record.id));
        std::fs::write(&tmp, crate::tasks::to_file_string(record).unwrap()).unwrap();
        let blob = git(&repo, &["hash-object", "-w", tmp.to_str().unwrap()]);
        git(&repo, &["update-ref", &refname, &blob]);
    }
    let cache_dir = crate::tasks::project_cache_dir_for_root(&repo);
    std::fs::create_dir_all(&cache_dir).unwrap();
    std::fs::write(
        cache_dir.join(format!("{}.md", stale_cache.id)),
        crate::tasks::to_file_string(&stale_cache).unwrap(),
    )
    .unwrap();

    crate::config_engine::forget_runtime_global_snapshot_for_test().unwrap();
    assert_eq!(
        crate::task_store_local::import(None).unwrap(),
        0,
        "initialize empty local task store before enabling zero mode"
    );

    // the first load moved the old file aside; a rewritten one converts again
    let config_path = durable.home.path().join("config/engine.yaml");
    let mut config: crate::config_engine::EngineFile = serde_yaml::from_slice(
        &std::fs::read(durable.home.path().join("config/.pre-tree/engine.yaml")).unwrap(),
    )
    .unwrap();
    config.tasks.store = Some(crate::config_engine::TaskStoreKind::Zero);
    std::fs::write(&config_path, serde_yaml::to_string(&config).unwrap()).unwrap();

    updated_git.status = crate::tasks::TaskStatus::Done;
    updated_git.updated_at += 5_000;
    let store = crate::task_store_local::local_store().unwrap();
    for record in [&updated_git, &zero_only] {
        store
            .put(&crate::fleet::TaskPutRequest {
                id: record.id.clone(),
                project: "github.com/acme/zeroed".to_string(),
                base_version: 0,
                status: record.status.as_str().to_string(),
                claimed_by: record.claimed_by.clone(),
                updated_at: record.updated_at,
                record: crate::tasks::to_file_string(record).unwrap(),
            })
            .unwrap();
    }

    let refs_before = git(&repo, &["for-each-ref", "refs/team-machine"]);
    let report = durable.rebuild().await;
    assert!(report.complete);
    assert_eq!(report.tasks, 2);
    assert_eq!(
        git(&repo, &["for-each-ref", "refs/team-machine"]),
        refs_before
    );

    let projected: Vec<(String, String)> = durable
        .rows(
            "SELECT \"id\", \"status\" FROM \"task\" ORDER BY \"id\"",
            &[],
        )
        .await
        .iter()
        .map(|row| {
            (
                row["id"].as_str().unwrap_or_default().to_string(),
                row["status"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    let mut expected = vec![
        (updated_git.id.clone(), "done".to_string()),
        (zero_only.id.clone(), "open".to_string()),
    ];
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(projected, expected);
}
