//! M3a — local checkpoint records.
//!
//! A checkpoint is a finalized, durable bundle of attribution for a commit:
//! the commit, the sessions linked to it (with reasons + confidence), and
//! each linked session's turns and file changes. It is written as JSON
//! under `~/.team-machine/scopes/<scope>/checkpoints/<id>/checkpoint.json` — no
//! git writes (that is M3b, gated on redaction), so this is the
//! single-machine durability step.
//!
//! Where `tm git why` computes attribution on demand, a checkpoint
//! *freezes* it: the underlying sessions may be archived or pruned, but the
//! checkpoint keeps the prompt → tool → file → commit chain readable.
//!
//! Only strong links (exact trailer or at least half the commit's files) have
//! their events frozen. Weak overlap candidates stay compact in the recorded
//! attribution, so a mass rename cannot freeze every session it touched.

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

/// A frozen attribution bundle for one commit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    /// `chk-<short sha>`.
    pub id: String,
    pub created_at_ms: u64,
    pub repo_root: String,
    pub commit_sha: String,
    pub commit_subject: String,
    /// The attribution as computed at checkpoint time.
    pub attribution: WhyResult,
    /// Each linked session's full turn + change evidence, frozen.
    pub sessions: Vec<SessionBundle>,
}

/// One linked session's frozen evidence.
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

/// Build a checkpoint for `rev` in `repo_root` by attributing the commit
/// and freezing each linked session's evidence.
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

/// Persist a checkpoint under its repo's scope. Returns the file path.
pub fn write(checkpoint: &Checkpoint) -> Result<std::path::PathBuf> {
    let scope = crate::scope::resolve(Path::new(&checkpoint.repo_root));
    let dir = crate::paths::checkpoint_dir(&scope, &checkpoint.id)?;
    let path = dir.join("checkpoint.json");
    let json = serde_json::to_vec_pretty(checkpoint).context("serialize checkpoint")?;
    std::fs::write(&path, json).with_context(|| format!("write {}", path.display()))?;
    Ok(path)
}

/// Load a checkpoint by id, searching every scope.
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
    let fork_id = session::new_session_id()?;
    let mut fork = source.clone();
    let now = session::now_ms();
    fork.id = fork_id.clone();
    fork.pid = 0;
    fork.parent_id = Some(source.id.clone());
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

    let copied_events = copy_event_prefix(&source.events_path, &fork.events_path, event_seq)?;
    if copied_events < event_seq {
        bail!(
            "source session {} only has {copied_events} event row(s), below checkpoint event_seq {}",
            source.id,
            event_seq
        );
    }
    let summaries_path = chunks::chunks_path(&fork.scope, &fork.id)?;
    let copied_chunks = copy_summary_prefix(&source, &summaries_path, event_seq)?;
    let pty_until = copied_chunks
        .iter()
        .map(|chunk| chunk.until_pty_offset)
        .max()
        .unwrap_or_default();
    copy_pty_prefix(&source.pty_log_path, &fork.pty_log_path, pty_until)?;
    write_markdown_mirror(&fork, &copied_chunks)?;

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

fn copy_event_prefix(source: &Path, target: &Path, event_seq: u64) -> Result<u64> {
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
        let line = line.with_context(|| format!("read {}", source.display()))?;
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
                // a fork is the event-log prefix up to `event_seq`. legacy
                // chunks (written before event-seq tracking, both seqs 0)
                // carry no boundary, so they can't be proven in-prefix —
                // excluding them avoids copying summary *and* pty content
                // from past the checkpoint (pty_until is derived from the
                // copied chunks' `until_pty_offset`).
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

        // a repo with a seed, a registered session, and the agent's commit.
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
        // a legacy chunk (no event-seq boundary) summarizing content past
        // the fork cutoff: it must be excluded so the fork copies neither
        // its summary nor its pty range (until_pty_offset 6 > the cutoff 3).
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
