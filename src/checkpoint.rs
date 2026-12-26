//! local checkpoint records: a frozen, durable bundle of attribution for a commit, its linked sessions' turns and file changes.
//! written as JSON under `~/.team-machine/scopes/<scope>/checkpoints/<id>/checkpoint.json`; no git writes.
//! only strong links (exact trailer or at least half the commit's files) have events frozen, so a mass rename cannot freeze every session it touched.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::attribution::{self, WhyResult};
use crate::chunks::{self, ChunkLog, SummaryChunk};
use crate::events::{self, read_all};
use crate::session;
use crate::state::State;
use crate::turns::{Change, Turn, build_turns, collect_changes};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    /// `chk-<short sha>`.
    pub id: String,
    pub created_at_ms: u64,
    pub repo_root: String,
    pub commit_sha: String,
    pub commit_subject: String,
    pub attribution: WhyResult,
    pub sessions: Vec<SessionBundle>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionBundle {
    pub session_id: String,
    #[serde(default)]
    pub event_seq: u64,
    pub confidence: f64,
    pub turns: Vec<Turn>,
    pub changes: Vec<Change>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForkedSession {
    pub id: String,
    pub source_session_id: String,
    pub checkpoint_id: String,
    pub event_seq: u64,
    pub record_path: PathBuf,
    pub events_path: PathBuf,
    pub summaries_path: PathBuf,
    pub pty_log_path: PathBuf,
}

pub fn create(repo_root: &Path, rev: &str) -> Result<Checkpoint> {
    let attribution = attribution::why(repo_root, rev)?;
    let mut sessions = Vec::new();
    for link in &attribution.links {
        // freeze only sessions with real, strong evidence; a weak link stays
        // a compact candidate in `attribution.links` without its events.
        if !link.strong || link.confidence < 0.1 {
            continue;
        }
        let Ok(record) = session::load_record(&link.session_id) else {
            continue;
        };
        let events = read_all(&record.events_path)
            .with_context(|| format!("read events for linked session {}", record.id))?;
        let event_seq = events::last_seq(&record.events_path)
            .with_context(|| format!("read event cursor for linked session {}", record.id))?;
        sessions.push(SessionBundle {
            session_id: link.session_id.clone(),
            event_seq,
            confidence: link.confidence,
            turns: build_turns(&events),
            changes: collect_changes(&events),
        });
    }

    let id = format!(
        "chk-{}",
        attribution.sha.chars().take(12).collect::<String>()
    );
    Ok(Checkpoint {
        id,
        created_at_ms: crate::events::now_ms(),
        repo_root: attribution.repo_root.clone(),
        commit_sha: attribution.sha.clone(),
        commit_subject: attribution.subject.clone(),
        attribution,
        sessions,
    })
}

pub fn write(checkpoint: &Checkpoint) -> Result<std::path::PathBuf> {
    let scope = crate::scope::resolve(Path::new(&checkpoint.repo_root));
    let dir = crate::paths::checkpoint_dir(&scope, &checkpoint.id)?;
    let path = dir.join("checkpoint.json");
    let json = serde_json::to_vec_pretty(checkpoint).context("serialize checkpoint")?;
    std::fs::write(&path, json).with_context(|| format!("write {}", path.display()))?;
    Ok(path)
}

pub fn load(id: &str) -> Result<Checkpoint> {
    crate::paths::validate_checkpoint_id(id)?;
    let scopes_root = crate::paths::scopes_dir()?;
    if scopes_root.exists() {
        for entry in std::fs::read_dir(&scopes_root)?.flatten() {
            let path = entry
                .path()
                .join("checkpoints")
                .join(id)
                .join("checkpoint.json");
            if let Ok(bytes) = std::fs::read(&path) {
                return serde_json::from_slice(&bytes)
                    .with_context(|| format!("parse {}", path.display()));
            }
        }
    }
    anyhow::bail!("no checkpoint {id}")
}

pub fn fork(checkpoint_id: &str, session_id: Option<&str>) -> Result<ForkedSession> {
    let checkpoint = load(checkpoint_id)?;
    let bundle = select_bundle(&checkpoint, session_id)?;
    let checkpoint_id = checkpoint.id.clone();
    let event_seq = bundle.event_seq;
    let source_session_id = bundle.session_id.clone();
    if event_seq == 0 {
        bail!(
            "checkpoint {} does not record an event_seq for session {}; recreate it before forking",
            checkpoint_id,
            source_session_id
        );
    }
    let source = session::load_record(&source_session_id)?;
    let (mut fork, summaries_path) = copy_session(&source, event_seq)?;
    fork.parent_id = Some(source.id.clone());
    let record_path = crate::paths::archived_record_path(&fork.scope, &fork.id)?;
    crate::session::write_record_at(&record_path, &fork)
        .with_context(|| format!("write {}", record_path.display()))?;

    Ok(ForkedSession {
        id: fork.id,
        source_session_id: source.id,
        checkpoint_id,
        event_seq,
        record_path,
        events_path: fork.events_path,
        summaries_path,
        pty_log_path: fork.pty_log_path,
    })
}

/// an ended copy of `source` with a new id and only its first `event_seq` events. it takes over nothing the
/// original still holds: no name, role, parent or tree. the caller writes the record.
pub(crate) fn copy_session(
    source: &session::SessionRecord,
    event_seq: u64,
) -> Result<(session::SessionRecord, PathBuf)> {
    let fork_id = session::new_session_id()?;
    let mut fork = source.clone();
    let now = session::now_ms();
    fork.id = fork_id.clone();
    fork.pid = 0;
    fork.wrapper_pid = None;
    fork.agent = None;
    fork.slug = None;
    fork.slug_pinned = false;
    fork.parent_id = None;
    fork.spawner_id = None;
    fork.team_run_id = None;
    fork.workflow = None;
    fork.lifecycle_managed = false;
    fork.has_launched_worker = false;
    fork.pause = None;
    fork.provider_limit_wedge = None;
    fork.started_at_ms = now;
    fork.finished_at_ms = None;
    fork.finish_notified_at_ms = None;
    fork.finish_result = None;
    fork.finish_refusal = None;
    fork.launch_token = None;
    fork.successor_id = None;
    fork.successor_request_id = None;
    fork.successor_committed_at_ms = None;
    fork.provider_threads.clear();
    fork.authorization_token_hash = None;
    fork.state = State::Exited;
    fork.awaiting_answer = false;
    fork.pending_question = None;
    fork.last_state_change_ms = now;
    fork.exited_at_ms = Some(now);
    fork.exit_code = Some(0);
    fork.socket_path = crate::paths::socket_path(&fork_id)?;
    fork.pty_log_path = crate::paths::pty_log_path(&fork.scope, &fork_id)?;
    fork.pty_attempt_start_offset = 0;
    fork.pty_retained_start_offset = 0;
    fork.pty_history_truncated = false;
    fork.events_path = crate::paths::events_path(&fork.scope, &fork_id)?;
    fork.summary_path = crate::paths::summary_path(&fork.scope, &fork_id)?;

    let copied_events =
        copy_event_prefix(&source.events_path, &fork.events_path, event_seq, &fork_id)?;
    if copied_events < event_seq {
        bail!(
            "source session {} only has {copied_events} event row(s), below checkpoint event_seq {}",
            source.id,
            event_seq
        );
    }
    let summaries_path = chunks::chunks_path(&fork.scope, &fork.id)?;
    let copied_chunks = copy_summary_prefix(source, &summaries_path, event_seq)?;
    let pty_until = copied_chunks
        .iter()
        .map(|chunk| chunk.until_pty_offset)
        .max()
        .unwrap_or_default();
    copy_pty_prefix(&source.pty_log_path, &fork.pty_log_path, pty_until)?;
    write_markdown_mirror(&fork, &copied_chunks)?;
    Ok((fork, summaries_path))
}

fn select_bundle<'a>(
    checkpoint: &'a Checkpoint,
    session_id: Option<&str>,
) -> Result<&'a SessionBundle> {
    if let Some(session_id) = session_id {
        return checkpoint
            .sessions
            .iter()
            .find(|bundle| bundle.session_id == session_id)
            .with_context(|| {
                format!(
                    "checkpoint {} has no linked session {}",
                    checkpoint.id, session_id
                )
            });
    }
    match checkpoint.sessions.as_slice() {
        [bundle] => Ok(bundle),
        [] => bail!(
            "checkpoint {} has no linked sessions to fork",
            checkpoint.id
        ),
        _ => bail!(
            "checkpoint {} has multiple linked sessions; pass --session <id>",
            checkpoint.id
        ),
    }
}

/// a message id names one row in the synced store, so the copy's messages get ids of their own. the id keeps
/// its start, which says who sent it.
fn copy_event_prefix(source: &Path, target: &Path, event_seq: u64, fork_id: &str) -> Result<u64> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let input = File::open(source).with_context(|| format!("open {}", source.display()))?;
    let mut output =
        File::create(target).with_context(|| format!("create {}", target.display()))?;
    let mut copied = 0;
    for line in BufReader::new(input).lines() {
        if copied >= event_seq {
            break;
        }
        let mut line = line.with_context(|| format!("read {}", source.display()))?;
        if line.contains(r#""message_id":""#) {
            let mut event: serde_json::Value = serde_json::from_str(&line)
                .with_context(|| format!("read {}", source.display()))?;
            if let Some(serde_json::Value::String(id)) = event.get_mut("message_id") {
                id.push(':');
                id.push_str(fork_id);
            }
            line = event.to_string();
        }
        output.write_all(line.as_bytes())?;
        output.write_all(b"\n")?;
        copied += 1;
    }
    output.flush()?;
    Ok(copied)
}

fn copy_summary_prefix(
    source: &session::SessionRecord,
    target: &Path,
    event_seq: u64,
) -> Result<Vec<SummaryChunk>> {
    let source_path = chunks::chunks_path(&source.scope, &source.id)?;
    let chunks = if source_path.exists() {
        ChunkLog::open(source_path)?
            .read_all()?
            .into_iter()
            .filter(|chunk| {
                // a fork is the event-log prefix up to `event_seq`; legacy chunks (both seqs 0) carry no boundary and could copy summary and pty content from past the checkpoint, so they are excluded.
                let is_legacy = chunk.since_event_seq == 0 && chunk.until_event_seq == 0;
                !is_legacy && chunk.until_event_seq <= event_seq
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let target_log = ChunkLog::open(target.to_path_buf())?;
    for chunk in &chunks {
        target_log.append(chunk)?;
    }
    if chunks.is_empty() {
        let _ = File::create(target)?;
    }
    Ok(chunks)
}

fn copy_pty_prefix(source: &Path, target: &Path, until: u64) -> Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let mut output =
        File::create(target).with_context(|| format!("create {}", target.display()))?;
    crate::retention::register_pty_log(target)?;
    if until == 0 {
        return Ok(());
    }
    let range = crate::transcript::read_logical_range(source, 0, until)
        .with_context(|| format!("read logical PTY range from {}", source.display()))?;
    if range.truncated {
        bail!(
            "source pty {} was rotated before logical offset {}; checkpoint fork cannot silently copy a truncated prefix",
            source.display(),
            range.retained_start
        );
    }
    output.write_all(&range.bytes)?;
    output.flush()?;
    if range.end < until {
        bail!(
            "source pty {} only reaches logical offset {}, below fork offset {until}",
            source.display(),
            range.end
        );
    }
    Ok(())
}

fn write_markdown_mirror(record: &session::SessionRecord, chunks: &[SummaryChunk]) -> Result<()> {
    if chunks.is_empty() {
        return Ok(());
    }
    let latest = chunks.last().expect("non-empty chunks");
    let mut md = String::new();
    md.push_str(&format!("# Team Machine summary: {}\n\n", record.id));
    md.push_str(&latest.render_markdown());
    md.push_str("\n---\n## history\n");
    for chunk in chunks.iter().rev() {
        let headline = if chunk.headline.is_empty() {
            chunk
                .new_activity
                .first()
                .cloned()
                .unwrap_or_else(|| "(no change)".into())
        } else {
            chunk.headline.clone()
        };
        md.push_str(&format!("- [#{:04}] {}\n", chunk.seq, headline));
    }
    if let Some(parent) = record.summary_path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    fs::write(&record.summary_path, md)
        .with_context(|| format!("write {}", record.summary_path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::{Activity, FileChangeKind};
    use crate::events::{Confidence, Event, EventLog, TurnStatus, TurnTrigger};
    use crate::harness::Harness;
    use crate::session::SessionKind;
    use std::ffi::OsString;
    use std::process::Command;

    fn git_in(repo: &Path, args: &[&str]) {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .output()
                .expect("git")
                .status
                .success(),
            "git {args:?} failed"
        );
    }

    #[test]
    fn create_write_load_round_trips_a_checkpoint() {
        let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();

        let repo = home.path().join("work");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/a.js"), "old\n").unwrap();
        git_in(&repo, &["init", "-q"]);
        git_in(&repo, &["config", "user.email", "t@t.test"]);
        git_in(&repo, &["config", "user.name", "T"]);
        git_in(&repo, &["config", "commit.gpgsign", "false"]);
        git_in(&repo, &["add", "."]);
        git_in(&repo, &["commit", "-q", "-m", "seed"]);

        let scope = crate::scope::resolve(&repo);
        let id = "ab-chk-test".to_string();
        let (mut record, guard) = session::create_record_full(
            id.clone(),
            std::process::id(),
            &[OsString::from("claude")],
            repo.clone(),
            scope,
            Harness::Claude,
            SessionKind::Worker,
            session::SessionBinding {
                permissions: Some("global:test".to_string()),
                ..session::SessionBinding::default()
            },
            None,
        )
        .unwrap();
        record.started_at_ms = crate::session::now_ms().saturating_sub(600_000);
        session::write_record(&record).unwrap();
        guard.finalize(0).unwrap();

        let log = EventLog::create(record.events_path.clone()).unwrap();
        log.write(&Event::TurnStart {
            ts_ms: 1,
            turn_id: "turn-1".into(),
            native_turn_id: None,
            trigger: TurnTrigger::UserPrompt,
            source: "claude_hook".into(),
        })
        .unwrap();
        log.write(&Event::Activity {
            ts_ms: 2,
            turn_id: Some("turn-1".into()),
            source: "claude_hook".into(),
            confidence: Confidence::Exact,
            activity: Activity::UserMessage {
                text: "edit a.js".into(),
                session_id: None,
                message_id: None,
            },
        })
        .unwrap();
        log.write(&Event::Activity {
            ts_ms: 3,
            turn_id: Some("turn-1".into()),
            source: "claude_tool".into(),
            confidence: Confidence::Exact,
            activity: Activity::FileChange {
                path: repo.join("src/a.js").to_string_lossy().into_owned(),
                change: FileChangeKind::Modified,
                diff: None,
                additions: None,
                deletions: None,
                tool_call_id: None,
                session_id: None,
            },
        })
        .unwrap();
        log.write(&Event::TurnEnd {
            ts_ms: 4,
            turn_id: "turn-1".into(),
            status: TurnStatus::Completed,
            source: "claude_hook".into(),
            error: None,
        })
        .unwrap();
        std::fs::write(&record.pty_log_path, "abcdef").unwrap();
        let chunk_log =
            ChunkLog::open(chunks::chunks_path(&record.scope, &record.id).unwrap()).unwrap();
        chunk_log
            .append(&SummaryChunk {
                seq: 1,
                ts_ms: 5,
                since_pty_offset: 0,
                until_pty_offset: 3,
                since_event_seq: 1,
                until_event_seq: 4,
                body: "fork body".into(),
                segments: Vec::new(),
                source: "model".into(),
                current_state: vec![],
                new_activity: vec![],
                slug: "fork-chunk".into(),
                headline: "fork chunk".into(),
                delta_title: String::new(),
                repeat_count: 0,
                notes: None,
                suggested_replies: Vec::new(),
                status: String::new(),
                status_confidence: 0.0,
                tags: Vec::new(),
                waiting_on: String::new(),
            })
            .unwrap();
        // legacy chunk summarizing content past the fork cutoff: excluded so the fork copies neither its summary nor its pty range.
        chunk_log
            .append(&SummaryChunk {
                seq: 2,
                ts_ms: 6,
                since_pty_offset: 3,
                until_pty_offset: 6,
                since_event_seq: 0,
                until_event_seq: 0,
                body: "legacy tail".into(),
                segments: Vec::new(),
                source: "model".into(),
                current_state: vec![],
                new_activity: vec![],
                slug: "legacy-chunk".into(),
                headline: "legacy chunk".into(),
                delta_title: String::new(),
                repeat_count: 0,
                notes: None,
                suggested_replies: Vec::new(),
                status: String::new(),
                status_confidence: 0.0,
                tags: Vec::new(),
                waiting_on: String::new(),
            })
            .unwrap();

        std::fs::write(repo.join("src/a.js"), "new\n").unwrap();
        git_in(&repo, &["add", "."]);
        git_in(&repo, &["commit", "-q", "-m", "change a.js"]);

        let checkpoint = create(&repo, "HEAD").expect("create");
        assert_eq!(checkpoint.sessions.len(), 1, "expected one linked session");
        let bundle = &checkpoint.sessions[0];
        assert_eq!(bundle.session_id, id);
        assert_eq!(bundle.event_seq, 4);
        assert!(!bundle.turns.is_empty(), "turns frozen");
        assert_eq!(bundle.changes.len(), 1, "the a.js change is frozen");

        let path = write(&checkpoint).expect("write");
        assert!(path.exists());
        let loaded = load(&checkpoint.id).expect("load");
        assert_eq!(loaded.id, checkpoint.id);
        assert_eq!(loaded.commit_sha, checkpoint.commit_sha);
        assert_eq!(loaded.sessions.len(), 1);

        let retained_bytes = crate::retention::build_plan().unwrap().total_bytes;
        let forked = fork(&checkpoint.id, None).expect("fork");
        assert_eq!(forked.source_session_id, id);
        assert_eq!(forked.event_seq, 4);
        let fork_record = session::load_record(&forked.id).expect("fork record");
        assert_eq!(fork_record.parent_id.as_deref(), Some(id.as_str()));
        assert_eq!(fork_record.state, State::Exited);
        assert_eq!(
            std::fs::read_to_string(&forked.events_path)
                .unwrap()
                .lines()
                .count(),
            4
        );
        assert_eq!(std::fs::read(&forked.pty_log_path).unwrap(), b"abc");
        assert_eq!(
            crate::retention::build_plan().unwrap().total_bytes,
            retained_bytes + 3
        );
        let fork_chunks = ChunkLog::open(forked.summaries_path.clone())
            .unwrap()
            .read_all()
            .unwrap();
        assert_eq!(fork_chunks.len(), 1);
        assert_eq!(fork_chunks[0].until_event_seq, 4);
        assert_eq!(fork_chunks[0].until_pty_offset, 3);
    }
}
