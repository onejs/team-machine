//! a new chat that carries on from just before an earlier message, leaving the original as it was.
//! claude resumes any transcript by its id, so the fork is a copy of the transcript cut at that message.

use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;

use anyhow::{Context, Result, ensure};

use crate::activity::Activity;
use crate::events::Event;
use crate::harness::Harness;
use crate::session::{self, SessionRecord};

/// the message a fork stops before, as this session recorded it.
struct Cut {
    text: String,
    ts_ms: u64,
    /// events that come before the turn it opened.
    events: u64,
    /// the claude conversation it was sent to.
    conversation: Option<String>,
}

/// `event_seq` is the message's own event. `request_id` names one fork: repeating it returns the chat the first call made.
pub(crate) fn fork_before(
    source: &SessionRecord,
    event_seq: u64,
    request_id: &str,
) -> Result<SessionRecord> {
    ensure!(
        source.harness == Harness::Claude,
        "only a Claude chat can go back to an earlier message"
    );
    let native = native_id(&source.id, request_id);
    let _lock = crate::session_id::FileLock::acquire(
        &crate::paths::state_dir()?
            .join("fork-locks")
            .join(format!("{native}.lock")),
    )?;
    if let Some(made) = session::resolve_harness_session_id(&native)? {
        return session::load_record_readonly(&made);
    }
    let cut = find_cut(&source.events_path, event_seq)?;
    let mut owner = source.clone();
    if cut.conversation.is_some() {
        owner.harness_session_id.clone_from(&cut.conversation);
    }
    let conversation = owner.harness_session_id.clone();
    let transcript = crate::session_move::native_files(&owner)?
        .into_iter()
        .find(|path| path.file_stem().and_then(|stem| stem.to_str()) == conversation.as_deref())
        .context("Claude's saved conversation is missing")?;
    copy_transcript(
        &transcript,
        &transcript.with_file_name(format!("{native}.jsonl")),
        &native,
        &cut,
    )?;
    let (mut fork, _) = crate::checkpoint::copy_session(source, cut.events)?;
    fork.harness_session_id = Some(native.clone());
    fork.claude_session_uuids = vec![native];
    let path = crate::paths::archived_record_path(&fork.scope, &fork.id)?;
    session::write_record_at(&path, &fork).with_context(|| format!("write {}", path.display()))?;
    Ok(fork)
}

fn native_id(source: &str, request_id: &str) -> String {
    let hash = crate::federation::sha256_hex(format!("fork:{source}:{request_id}").as_bytes());
    format!(
        "{}-{}-4{}-8{}-{}",
        &hash[..8],
        &hash[8..12],
        &hash[13..16],
        &hash[17..20],
        &hash[20..32]
    )
}

fn open(path: &Path) -> Result<BufReader<std::fs::File>> {
    let file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    Ok(BufReader::new(file))
}

fn find_cut(events: &Path, event_seq: u64) -> Result<Cut> {
    let mut before = 0;
    let mut cut: Option<Cut> = None;
    for (seq, line) in (1..).zip(open(events)?.lines()) {
        let line = line?;
        if seq < event_seq {
            if !matches!(serde_json::from_str(&line), Ok(Event::TurnStart { .. })) {
                before = seq;
            }
            continue;
        }
        let message = match serde_json::from_str(&line) {
            Ok(Event::Send { ts_ms, text, .. }) => Some((ts_ms, text, None)),
            Ok(Event::Activity {
                ts_ms,
                activity:
                    Activity::UserMessage {
                        text, session_id, ..
                    },
                ..
            }) => Some((ts_ms, text, session_id)),
            _ => None,
        };
        match (&mut cut, message) {
            (None, Some((ts_ms, text, conversation))) if seq == event_seq => {
                cut = Some(Cut {
                    text: text.trim().to_string(),
                    ts_ms,
                    events: before,
                    conversation,
                });
            }
            (None, _) => break,
            (Some(cut), Some((_, _, conversation))) => cut.conversation = conversation,
            (Some(_), None) => {}
        }
        if cut.as_ref().is_some_and(|cut| cut.conversation.is_some()) {
            break;
        }
    }
    cut.context("that is not a message in this chat")
}

/// the same text can be sent twice, so the one saved closest to our own record of it is the message.
fn message_row(transcript: &Path, cut: &Cut) -> Result<usize> {
    let mut best: Option<(u64, usize)> = None;
    for (index, line) in open(transcript)?.lines().enumerate() {
        let line = line?;
        if !line.contains(r#""type":"user""#) && !line.contains(r#""type":"attachment""#) {
            continue;
        }
        let row: serde_json::Value = serde_json::from_str(&line)?;
        if crate::activity::claude_user_message(&row).as_deref() != Some(cut.text.as_str()) {
            continue;
        }
        let at = row["timestamp"]
            .as_str()
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
            .map_or(0, |at| at.timestamp_millis().max(0) as u64);
        let distance = at.abs_diff(cut.ts_ms);
        if best.is_none_or(|(closest, _)| distance < closest) {
            best = Some((distance, index));
        }
    }
    best.map(|(_, index)| index)
        .context("Claude no longer has that message in its saved conversation")
}

fn copy_transcript(source: &Path, target: &Path, native: &str, cut: &Cut) -> Result<()> {
    let end = message_row(source, cut)?;
    let partial = target.with_extension("partial");
    let mut output = BufWriter::new(
        std::fs::File::create(&partial).with_context(|| format!("create {}", partial.display()))?,
    );
    let mut answered = false;
    for line in open(source)?.lines().take(end) {
        let mut row: serde_json::Value =
            serde_json::from_str(&line?).context("read Claude's saved conversation")?;
        answered |= row["type"] == "assistant";
        if row.get("sessionId").is_some() {
            row["sessionId"] = native.into();
        }
        serde_json::to_writer(&mut output, &row)?;
        output.write_all(b"\n")?;
    }
    output.flush()?;
    drop(output);
    if !answered {
        let _ = std::fs::remove_file(&partial);
    }
    ensure!(
        answered,
        "nothing comes before that message; start a new chat instead"
    );
    std::fs::rename(&partial, target).with_context(|| format!("write {}", target.display()))
}
