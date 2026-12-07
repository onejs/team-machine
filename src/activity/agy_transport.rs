//! Antigravity CLI conversation transport.
//!
//! Interactive `agy` keeps the TUI. Team Machine tails the on-disk
//! conversation sqlite the same way Grok tails `updates.jsonl`, and feeds
//! the same activity sink.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use anyhow::Result;
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};

use super::ActivitySink;
use super::agy_hook;
use super::agy_native::{
    AgyNativeState, AgyStep, MODEL_STREAMING, STATUS_ERROR, STEP_MODEL, STEP_TOOL, STEP_USER,
    extract_assistant_text, process_step, step_is_settled,
};
use super::streaming_text;

use super::native_log_claim;
use super::session_log_tail::{TAIL_INTERVAL, TailThread, bind_native_session, harness_home};

const CLAIM_DIRECTORY: &str = "agy-session-log-claims";

pub struct AgySessionLogTransport(TailThread);

struct AgySessionLogStart {
    session_id: String,
    home: PathBuf,
    conversation_path: PathBuf,
    model: Option<String>,
    draft_path: PathBuf,
}

impl AgySessionLogTransport {
    pub fn start(
        session_id: &str,
        scope: &str,
        provider_env: &std::collections::BTreeMap<String, String>,
        command: &[std::ffi::OsString],
        sink: ActivitySink,
    ) -> Result<Self> {
        let conversation_path = conversation_start_path(session_id)?;
        crate::paths::atomic_write_private(&conversation_path, b"")?;
        let start = AgySessionLogStart {
            session_id: session_id.to_string(),
            home: agy_home(provider_env),
            conversation_path,
            model: agy_model(command),
            draft_path: crate::paths::streaming_text_path(scope, session_id)?,
        };
        TailThread::spawn("agy-session-log", move |stop| {
            tail_agy_session_log(start, stop, sink)
        })
        .map(Self)
    }

    pub fn shutdown(self) {
        self.0.shutdown();
    }
}

#[derive(Deserialize, Serialize)]
struct ConversationStart {
    id: String,
    cursor: i64,
}

fn conversation_start_path(session_id: &str) -> Result<PathBuf> {
    crate::paths::validate_session_id(session_id)?;
    Ok(crate::paths::transport_dir()?
        .join("agy-conversations")
        .join(session_id))
}

fn read_conversation_start(path: &Path) -> Option<ConversationStart> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

pub(super) fn publish_conversation(
    session_id: &str,
    native_id: &str,
    home: &Path,
    new_conversation: bool,
) -> Result<()> {
    let path = conversation_start_path(session_id)?;
    // an older wrapper has no start file and still owns its original reader.
    if !path.is_file() {
        return Ok(());
    }
    let _guard = crate::session_id::FileLock::acquire(&path.with_extension("lock"))?;
    // a native resume has no SessionStart. its first invocation can initialize
    // the launch's conversation, while only SessionStart can replace it.
    if read_conversation_start(&path)
        .is_some_and(|start| !new_conversation || start.id == native_id)
    {
        return Ok(());
    }
    let cursor = open_readonly(&conversation_db_path(home, native_id))?.query_row(
        "SELECT MAX(idx) FROM steps WHERE step_type = ?1",
        params![STEP_USER],
        |row| row.get(0),
    )?;
    let start = ConversationStart {
        id: native_id.to_string(),
        cursor,
    };
    crate::paths::atomic_write_private(&path, &serde_json::to_vec(&start)?)
}

struct ConversationReader {
    id: String,
    path: PathBuf,
    conn: Connection,
    cursor: i64,
}

impl ConversationReader {
    fn open(home: &Path, start: ConversationStart, session_id: &str) -> Option<Self> {
        let path = conversation_db_path(home, &start.id);
        let conn = open_readonly(&path).ok()?;
        native_log_claim::claim(CLAIM_DIRECTORY, &path, session_id).then_some(Self {
            id: start.id,
            path,
            conn,
            cursor: start.cursor,
        })
    }

    fn drain(&mut self, state: &mut AgyNativeState, draft: &mut AgyDraft, sink: &ActivitySink) {
        read_new_steps(&self.conn, &mut self.cursor, state, draft, sink);
    }
}

fn tail_agy_session_log(start: AgySessionLogStart, stop: Arc<AtomicBool>, sink: ActivitySink) {
    let AgySessionLogStart {
        session_id,
        home,
        conversation_path,
        model,
        draft_path,
    } = start;
    let mut active: Option<ConversationReader> = None;
    let mut state = AgyNativeState::new(&session_id).with_model(model);
    let mut draft = AgyDraft::new(draft_path);

    loop {
        if let Some(start) = read_conversation_start(&conversation_path)
            && state.native_session_id() != Some(start.id.as_str())
            && let Some(next) = ConversationReader::open(&home, start, &session_id)
        {
            if let Some(mut previous) = active.take() {
                previous.drain(&mut state, &mut draft, &sink);
                native_log_claim::release(CLAIM_DIRECTORY, &previous.path, &session_id);
            }
            if let Some(end) = state.close_open_turn() {
                end.send_to(&sink);
            }
            draft.clear();
            state.set_native_session_id(next.id.clone());
            bind_native_session(&session_id, &next.id);
            let _ = crate::artifacts::register_provider_raw_file(&session_id, "agy", &next.path);
            active = Some(next);
        }
        if let Some(reader) = active.as_mut() {
            reader.drain(&mut state, &mut draft, &sink);
        }
        if stop.load(Ordering::SeqCst) {
            break;
        }
        thread::sleep(TAIL_INTERVAL);
    }

    if let Some(reader) = active {
        native_log_claim::release(CLAIM_DIRECTORY, &reader.path, &session_id);
    }
    let _ = std::fs::remove_file(conversation_path.with_extension("lock"));
    let _ = std::fs::remove_file(conversation_path);
    agy_hook::settle_session_ride(&session_id);
    if let Some(emit) = state.close_open_turn() {
        emit.send_to(&sink);
    }
}

/// Read every step the decoder has not settled yet.
///
/// The cursor parks on the LOWEST step that is still in flight rather than on
/// the last row read. Only the current model draft needs payload reads at the
/// same status. Older unsettled rows stay eligible for their durable updates.
fn read_new_steps(
    conn: &Connection,
    cursor: &mut i64,
    state: &mut AgyNativeState,
    draft: &mut AgyDraft,
    sink: &ActivitySink,
) {
    let Ok(mut scan) =
        conn.prepare("SELECT idx, step_type, status FROM steps WHERE idx >= ?1 ORDER BY idx")
    else {
        return;
    };
    let Ok(rows) = scan.query_map(params![*cursor], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
        ))
    }) else {
        return;
    };
    let heads: Vec<(i64, i64, i64)> = rows.flatten().collect();
    let draft_idx = heads
        .iter()
        .rev()
        .find(|(_, kind, _)| matches!(*kind, STEP_MODEL | STEP_USER | STEP_TOOL))
        .and_then(|&(idx, kind, status)| {
            (kind == STEP_MODEL && status == MODEL_STREAMING).then_some(idx)
        });
    if draft_idx != draft.published.as_ref().map(|(idx, _)| *idx) {
        draft.clear();
    }
    let mut unsettled = None;
    let mut highest = *cursor - 1;
    for (idx, step_type, status) in heads {
        highest = idx;
        if unsettled.is_none() && !step_is_settled(status) {
            unsettled = Some(idx);
        }
        let is_draft = Some(idx) == draft_idx;
        if state.seen_status(idx) == Some(status) && !is_draft {
            continue;
        }
        let query = if status == STATUS_ERROR {
            "SELECT * FROM steps WHERE idx = ?1 AND status = ?2"
        } else {
            "SELECT step_payload, metadata FROM steps WHERE idx = ?1 AND status = ?2"
        };
        let Ok((payload, metadata, error_details)) =
            conn.query_row(query, params![idx, status], |row| {
                let details = match row.as_ref().column_index("error_details") {
                    Ok(index) => row.get::<_, Option<Vec<u8>>>(index)?,
                    Err(_) => None,
                };
                Ok((
                    row.get::<_, Option<Vec<u8>>>("step_payload")?,
                    row.get::<_, Option<Vec<u8>>>("metadata")?,
                    details,
                ))
            })
        else {
            unsettled.get_or_insert(idx);
            continue;
        };
        let step = AgyStep {
            idx,
            step_type,
            status,
            payload: payload.unwrap_or_default(),
            metadata: metadata.unwrap_or_default(),
            error_details: error_details.unwrap_or_default(),
        };
        if is_draft && let Some(text) = extract_assistant_text(&step.payload) {
            draft.update(idx, text, &state.draft_turn_id());
        }
        for emit in process_step(state, &step) {
            emit.send_to(sink);
        }
    }
    *cursor = unsettled.unwrap_or(highest + 1);
}

struct AgyDraft {
    path: PathBuf,
    published: Option<(i64, String)>,
}

impl AgyDraft {
    fn new(path: PathBuf) -> Self {
        let _ = std::fs::remove_file(&path);
        Self {
            path,
            published: None,
        }
    }

    fn update(&mut self, idx: i64, text: &str, turn_id: &str) {
        let prefix = self
            .published
            .as_ref()
            .and_then(|(_, previous)| text.strip_prefix(previous.as_str()));
        let (offset, delta) = prefix.map_or((0, text), |delta| (text.len() - delta.len(), delta));
        if !delta.is_empty()
            && streaming_text::append(&self.path, offset, delta, Some(turn_id)).is_ok()
        {
            self.published = Some((idx, text.to_owned()));
        }
    }

    fn clear(&mut self) {
        if self.published.take().is_some() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Drop for AgyDraft {
    fn drop(&mut self) {
        self.clear();
    }
}

fn open_readonly(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let _ = conn.busy_timeout(Duration::from_millis(200));
    Ok(conn)
}

pub(crate) fn agy_home(provider_env: &std::collections::BTreeMap<String, String>) -> PathBuf {
    harness_home(
        provider_env,
        ["AGY_HOME", "TM_AGY_HOME"],
        ".gemini/antigravity-cli",
    )
}

fn conversations_dir(home: &Path) -> PathBuf {
    home.join("conversations")
}

fn conversation_db_path(home: &Path, native_id: &str) -> PathBuf {
    conversations_dir(home).join(format!("{native_id}.db"))
}

pub(crate) fn agy_model(command: &[std::ffi::OsString]) -> Option<String> {
    let args: Vec<String> = command
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    for (index, arg) in args.iter().enumerate() {
        if (arg == "--model" || arg == "-m")
            && let Some(value) = args.get(index + 1)
            && !value.is_empty()
            && !value.starts_with('-')
        {
            return Some(value.clone());
        }
        if let Some(value) = arg.strip_prefix("--model=")
            && !value.is_empty()
        {
            return Some(value.to_string());
        }
    }
    None
}

pub(crate) fn command_supports_agy_session_log(command: &[std::ffi::OsString]) -> bool {
    let args: Vec<String> = command
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    if args.iter().any(|arg| {
        matches!(
            arg.as_str(),
            "--print" | "-p" | "--prompt" | "--input-format" | "--output-format"
        ) || arg.starts_with("--print=")
            || arg.starts_with("--prompt=")
            || arg.starts_with("--input-format=")
            || arg.starts_with("--output-format=")
    }) {
        return false;
    }
    args.iter()
        .find(|arg| {
            !arg.starts_with('-')
                && Path::new(arg).file_name().and_then(|name| name.to_str()) != Some("agy")
        })
        .is_none_or(|arg| {
            !matches!(
                arg.as_str(),
                "agent"
                    | "agents"
                    | "changelog"
                    | "help"
                    | "install"
                    | "mcp"
                    | "mic-serve"
                    | "models"
                    | "plugin"
                    | "plugins"
                    | "update"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_conversation_db(path: &Path) -> Connection {
        let conn = Connection::open(path).expect("create db");
        conn.execute_batch(
            "CREATE TABLE steps (
                idx integer PRIMARY KEY,
                step_type integer NOT NULL DEFAULT 0,
                status integer NOT NULL DEFAULT 0,
                step_payload blob,
                metadata blob,
                error_details blob
            );",
        )
        .expect("schema");
        conn
    }

    #[test]
    fn agy_tail_reads_new_and_finalized_steps() {
        {
            let dir = tempfile::tempdir().expect("agy db dir");
            let path = dir.path().join("conv.db");
            let conn = create_conversation_db(&path);
            let mut payload = Vec::new();
            encode_str(&mut payload, 1, "please inspect the composer");
            conn.execute(
                "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (1, 14, 3, ?1)",
                params![payload],
            )
            .expect("insert");

            let events_dir = tempfile::tempdir().expect("events dir");
            let mut env = crate::test_env::EnvGuard::new();
            env.set_var("TM_HOME", events_dir.path());
            let events_path = events_dir.path().join("events.jsonl");
            let sink = ActivitySink::new(
                crate::events::EventLog::create(events_path.clone()).expect("event log"),
            );
            let mut state = AgyNativeState::new("p-test");
            let mut cursor = 0_i64;
            let mut draft = AgyDraft::new(events_dir.path().join("draft.jsonl"));
            // retained reader for the selected conversation: one read-only
            // handle across passes while a concurrent writer commits.
            let tail = open_readonly(&path).expect("retained tail reader");
            read_new_steps(&tail, &mut cursor, &mut state, &mut draft, &sink);
            let events = crate::events::read_all(&events_path).expect("events");
            let user = events.iter().find_map(|event| match event {
                crate::events::Event::Activity {
                    activity: crate::activity::Activity::UserMessage { text, .. },
                    ..
                } => Some(text.as_str()),
                _ => None,
            });
            assert_eq!(user, Some("please inspect the composer"));
            assert_eq!(cursor, 2);

            let mut model_f20 = Vec::new();
            encode_str(&mut model_f20, 1, "ACK TMQA-1234");
            let mut model_payload = Vec::new();
            encode_bytes(&mut model_payload, 20, &model_f20);
            conn.execute(
                "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (2, 15, 3, ?1)",
                params![model_payload],
            )
            .expect("insert model step");

            read_new_steps(&tail, &mut cursor, &mut state, &mut draft, &sink);
            let events = crate::events::read_all(&events_path).expect("events");
            let asst = events.iter().find_map(|event| match event {
                crate::events::Event::Activity {
                    activity: crate::activity::Activity::AssistantMessage { text, .. },
                    ..
                } => Some(text.as_str()),
                _ => None,
            });
            assert_eq!(asst, Some("ACK TMQA-1234"));
            assert_eq!(cursor, 3);

            // an idle pass on the same retained handle emits nothing new.
            let before = crate::events::read_all(&events_path).expect("events").len();
            read_new_steps(&tail, &mut cursor, &mut state, &mut draft, &sink);
            assert_eq!(cursor, 3);
            assert_eq!(
                crate::events::read_all(&events_path).expect("events").len(),
                before
            );
        }

        // The sequence a live tail sees against the real conversation store: a
        // model step streams through same-status rewrites before settling.
        {
            let dir = tempfile::tempdir().expect("agy db dir");
            let path = dir.path().join("conv.db");
            let conn = create_conversation_db(&path);

            // a tool call still running, with a later step already appended behind
            // it — the shape that made a last-row-wins cursor lose the tool.
            let mut tool_payload = Vec::new();
            encode_str(&mut tool_payload, 1, "call_9");
            encode_str(&mut tool_payload, 2, "run_command");
            encode_str(&mut tool_payload, 3, "{\"CommandLine\":\"git status\"}");
            conn.execute(
                "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (0, 132, 2, ?1)",
                params![tool_payload],
            )
            .expect("insert tool step");

            let mut streaming = Vec::new();
            encode_bytes(&mut streaming, 20, &{
                let mut f20 = Vec::new();
                encode_str(&mut f20, 6, "bot-dee8e27c-d655-4629-930c-3b33126e9890");
                f20
            });
            // native ModelUsageStats: fresh input, output, cache writes,
            // cache reads, message id, and thinking output.
            let usage_metadata = |message_id| {
                let mut stats = Vec::new();
                for (field, value) in [(2, 100), (3, 40), (4, 20), (5, 300), (9, 15)] {
                    encode_varint(&mut stats, field << 3);
                    encode_varint(&mut stats, value);
                }
                encode_str(&mut stats, 7, message_id);
                let mut metadata = Vec::new();
                encode_bytes(&mut metadata, 9, &stats);
                metadata
            };
            let metadata = usage_metadata("model-invocation-1");
            conn.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload, metadata) VALUES (1, 15, 8, ?1, ?2)",
            params![streaming, metadata],
        )
        .expect("insert streaming model step");

            let events_dir = tempfile::tempdir().expect("events dir");
            let mut env = crate::test_env::EnvGuard::new();
            env.set_var("TM_HOME", events_dir.path());
            let events_path = events_dir.path().join("events.jsonl");
            let sink = ActivitySink::new(
                crate::events::EventLog::create(events_path.clone()).expect("event log"),
            );
            let mut state = AgyNativeState::new("p-test");
            let mut cursor = 0_i64;
            let draft_path = events_dir.path().join("draft.jsonl");
            let mut draft = AgyDraft::new(draft_path.clone());
            let mut draft_tail = streaming_text::DraftTail::default();
            // one retained read-only handle while the writer rewrites status
            // and payload in place, exactly the production tailer shape.
            let tail = open_readonly(&path).expect("retained tail reader");
            read_new_steps(&tail, &mut cursor, &mut state, &mut draft, &sink);
            assert_eq!(cursor, 0, "an unsettled tool call holds the cursor");
            assert!(assistant_texts(&events_path).is_empty());
            let usage_rows = || {
                crate::events::read_all(&events_path)
                    .expect("events")
                    .into_iter()
                    .filter_map(|event| match event {
                        crate::events::Event::Activity {
                            activity:
                                crate::activity::Activity::ModelUsage {
                                    usage,
                                    provider_message_id,
                                },
                            ..
                        } => Some((usage, provider_message_id)),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            assert!(
                usage_rows().is_empty(),
                "streaming metadata is not billed yet"
            );
            assert!(draft_tail.read(&draft_path).unwrap().is_none());

            let model_payload = |text| {
                let mut f20 = Vec::new();
                encode_str(&mut f20, 1, text);
                let mut payload = Vec::new();
                encode_bytes(&mut payload, 20, &f20);
                payload
            };
            for text in ["The quick", "The quick 🦊", "A quick 🦊"] {
                conn.execute(
                    "UPDATE steps SET step_payload = ?1 WHERE idx = 1",
                    params![model_payload(text)],
                )
                .expect("rewrite streaming model step");
                read_new_steps(&tail, &mut cursor, &mut state, &mut draft, &sink);
                let visible = draft_tail.read(&draft_path).unwrap().unwrap();
                assert_eq!(visible.text, text);
                assert_eq!(visible.turn_id, Some(state.draft_turn_id()));
                assert!(assistant_texts(&events_path).is_empty());
            }

            // both rows settle in place, exactly as Antigravity rewrites them.
            conn.execute("UPDATE steps SET status = 3 WHERE idx = 0", [])
                .expect("settle tool step");
            conn.execute(
                "UPDATE steps SET status = 3, step_payload = ?1 WHERE idx = 1",
                params![model_payload(
                    "The quick brown fox jumps over the lazy dog."
                )],
            )
            .expect("settle model step");

            read_new_steps(&tail, &mut cursor, &mut state, &mut draft, &sink);
            assert!(!draft_path.exists());
            assert_eq!(
                assistant_texts(&events_path),
                ["The quick brown fox jumps over the lazy dog."]
            );
            assert_eq!(
                cursor, 2,
                "both rows settled, so the cursor moves past them"
            );

            // a settled row is never decoded twice.
            read_new_steps(&tail, &mut cursor, &mut state, &mut draft, &sink);
            assert_eq!(assistant_texts(&events_path).len(), 1);
            assert_eq!(
                usage_rows(),
                [(
                    crate::activity::ModelUsage {
                        input_tokens: 420,
                        cached_input_tokens: 300,
                        output_tokens: 40,
                        reasoning_output_tokens: 15,
                    },
                    Some("model-invocation-1".to_string())
                )]
            );

            // a tool-only model response has usage even without display text.
            conn.execute(
                "INSERT INTO steps (idx, step_type, status, metadata) VALUES (2, 15, 3, ?1)",
                params![usage_metadata("model-invocation-2")],
            )
            .expect("insert response without text");
            read_new_steps(&tail, &mut cursor, &mut state, &mut draft, &sink);
            assert_eq!(usage_rows().len(), 2);
            assert_eq!(assistant_texts(&events_path).len(), 1);
        }
    }

    fn assistant_texts(events_path: &std::path::Path) -> Vec<String> {
        crate::events::read_all(events_path)
            .expect("events")
            .into_iter()
            .filter_map(|event| match event {
                crate::events::Event::Activity {
                    activity: crate::activity::Activity::AssistantMessage { text, .. },
                    ..
                } => Some(text),
                _ => None,
            })
            .collect()
    }

    fn encode_varint(buf: &mut Vec<u8>, mut value: u64) {
        loop {
            let mut byte = (value & 0x7f) as u8;
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            buf.push(byte);
            if value == 0 {
                break;
            }
        }
    }

    fn encode_str(buf: &mut Vec<u8>, field: u64, value: &str) {
        encode_varint(buf, (field << 3) | 2);
        encode_varint(buf, value.len() as u64);
        buf.extend_from_slice(value.as_bytes());
    }

    fn encode_bytes(buf: &mut Vec<u8>, field: u64, bytes: &[u8]) {
        encode_varint(buf, (field << 3) | 2);
        encode_varint(buf, bytes.len() as u64);
        buf.extend_from_slice(bytes);
    }
}
