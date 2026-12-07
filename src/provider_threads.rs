//! Provider thread cursors: the native conversations one logical agent left
//! behind on other harnesses or accounts as it was respawned across models.
//!
//! Each run records its own native id; a respawn hands the successor the
//! predecessor's map plus the predecessor's own thread. When a later fresh
//! respawn lands back on a harness and account that already hold a thread on
//! this machine, the replacement resumes that thread and is sent only the
//! turns the runs after it produced, keeping its prompt cache and file-read
//! memory instead of starting cold from the brief.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::activity::Activity;
use crate::harness::Harness;
use crate::session::{self, SessionRecord};

/// Successor chains are short; this only bounds a corrupt one.
const MAX_HOPS: usize = 64;
/// The delta keeps the newest turns that fit; the whole history stays in
/// `tm show turns` for each run.
const DELTA_MAX_CHARS: usize = 16_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ProviderThread {
    pub native_session_id: String,
    /// The run whose turns the thread holds through its end; every run after
    /// it in the succession chain is the delta a resume must be sent.
    pub synced_through_run: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
}

pub(crate) fn key(harness: Harness, account: Option<&str>) -> String {
    format!("{}:{}", harness.as_str(), account.unwrap_or("default"))
}

fn record_key(record: &SessionRecord) -> String {
    key(
        record.harness,
        crate::commands::respawn::launch_account_name(record).as_deref(),
    )
}

/// The successor's map: the predecessor's inherited threads, then its own,
/// which supersedes an older run's entry for the same harness and account.
pub(crate) fn carried(predecessor: &SessionRecord) -> BTreeMap<String, ProviderThread> {
    let mut threads = predecessor.provider_threads.clone();
    let native = predecessor
        .harness_session_id
        .clone()
        .or_else(|| session::durable_harness_session_id(predecessor));
    if let Some(native) = native.as_deref().map(str::trim).filter(|id| !id.is_empty()) {
        threads.insert(
            record_key(predecessor),
            ProviderThread {
                native_session_id: native.to_string(),
                synced_through_run: predecessor.id.clone(),
                machine_id: predecessor.machine_id.clone(),
            },
        );
    }
    threads
}

/// A thread a fresh replacement on `harness`/`account` in `cwd` can resume:
/// one left by an earlier run on this machine, other than the predecessor's
/// own (a fresh respawn on the same harness and account asked to start
/// clean), whose native files are still present for that cwd.
pub(crate) fn resumable(
    predecessor: &SessionRecord,
    harness: Harness,
    account: Option<&str>,
    cwd: &std::path::Path,
) -> Option<ProviderThread> {
    let wanted = key(harness, account);
    if wanted == record_key(predecessor) {
        return None;
    }
    let thread = predecessor.provider_threads.get(&wanted)?;
    if thread.machine_id.is_some() && thread.machine_id != crate::machine::this_machine_id() {
        return None;
    }
    // embedded harnesses resume through their adopted record, not an argv id.
    let argv = crate::commands::resume::harness_resume_argv(harness, &thread.native_session_id)?;
    if harness.native_resume_id(&argv).as_deref() != Some(thread.native_session_id.as_str()) {
        return None;
    }
    let mut owner = session::load_record_readonly(&thread.synced_through_run).ok()?;
    if owner.harness != harness || std::path::Path::new(&owner.cwd) != cwd {
        return None;
    }
    owner.harness_session_id = Some(thread.native_session_id.clone());
    crate::session_move::native_files(&owner).ok()?;
    Some(thread.clone())
}

/// The turns every run after `thread`'s cursor produced, through the
/// predecessor being replaced, as the resumed thread's first prompt.
pub(crate) fn delta_prompt(thread: &ProviderThread, predecessor: &SessionRecord) -> Result<String> {
    let mut runs = Vec::new();
    let mut current = session::load_record_readonly(&thread.synced_through_run)
        .with_context(|| format!("load thread owner `{}`", thread.synced_through_run))?;
    for _ in 0..MAX_HOPS {
        if current.id == predecessor.id {
            break;
        }
        let next = current
            .successor_id
            .clone()
            .with_context(|| format!("run `{}` has no committed successor", current.id))?;
        current = if next == predecessor.id {
            predecessor.clone()
        } else {
            session::load_record_readonly(&next)?
        };
        runs.push(current.clone());
    }
    anyhow::ensure!(
        current.id == predecessor.id,
        "succession from `{}` never reaches `{}`",
        thread.synced_through_run,
        predecessor.id
    );
    let mut lines = Vec::new();
    for run in &runs {
        let label = run.model.as_deref().unwrap_or(run.harness.as_str());
        let events = crate::events::read_all(&run.events_path)?;
        for turn in crate::turns::build_turns(&events) {
            for row in &turn.activities {
                match &row.activity {
                    Activity::UserMessage { text, .. } if !text.trim().is_empty() => {
                        lines.push(format!("user: {}", text.trim()));
                    }
                    _ => {}
                }
            }
            if let Some(output) = crate::turns::extract_final_output(&run.id, &[turn])
                && !output.text.trim().is_empty()
            {
                lines.push(format!("{label} ({}): {}", run.id, output.text.trim()));
            }
        }
    }
    let ids: Vec<&str> = runs.iter().map(|run| run.id.as_str()).collect();
    let mut kept = Vec::new();
    let mut size = 0;
    for line in lines.iter().rev() {
        if size + line.len() > DELTA_MAX_CHARS && !kept.is_empty() {
            kept.push(format!(
                "(earlier turns omitted; read them with `tm show turns {}`)",
                ids.first().copied().unwrap_or_default()
            ));
            break;
        }
        size += line.len();
        kept.push(line.clone());
    }
    kept.reverse();
    let body = if kept.is_empty() {
        "(they recorded no conversation turns)".to_string()
    } else {
        kept.join("\n\n")
    };
    Ok(crate::tm_message!(
        "you are back in this conversation after other runs of this same agent continued it ({}). what happened since you last worked here, oldest first; continue from the latest state:\n\n{body}",
        ids.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_run(id: &str, harness: &str, native: &str, said: &[(&str, &str)]) {
        let dir = std::env::temp_dir();
        let record: SessionRecord = serde_json::from_value(serde_json::json!({
            "id": id, "pid": 1, "command": [harness], "cwd": "/tmp/proj",
            "scope": "pt", "harness": harness, "state": "exited", "awaiting_answer": false,
            "started_at_ms": 1, "socket_path": dir.join(format!("{id}.sock")),
            "pty_log_path": dir.join(format!("{id}.pty.log")),
            "events_path": dir.join(format!("{id}.events.jsonl")),
            "summary_path": dir.join(format!("{id}.md")),
        }))
        .expect("test record");
        session::write_record(&record).expect("write record");
        let events = session::load_record_readonly(id)
            .expect("record")
            .events_path;
        for (ts, (user, reply)) in said.iter().enumerate() {
            for activity in [
                Activity::UserMessage {
                    text: user.to_string(),
                    session_id: Some(native.to_string()),
                    message_id: None,
                },
                Activity::AssistantMessage {
                    text: reply.to_string(),
                    model: None,
                    effort: None,
                },
            ] {
                crate::events::append(
                    &events,
                    &crate::events::Event::Activity {
                        ts_ms: ts as u64 + 1,
                        turn_id: None,
                        source: "test".into(),
                        confidence: Default::default(),
                        activity,
                    },
                )
                .expect("append event");
            }
        }
    }

    /// codex -> claude -> codex: the claude run inherits the codex thread,
    /// the return resumes it with only the claude turns, and the newer codex
    /// run then supersedes the original cursor.
    #[test]
    fn a_switch_back_carries_the_thread_and_only_the_turns_since() {
        let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        write_run("pt-codex", "codex", "T1", &[("the brief", "started")]);
        write_run(
            "pt-claude",
            "claude",
            "C1",
            &[("fix the parser", "parser fixed")],
        );
        write_run("pt-codex-2", "codex", "T1", &[("ship it", "shipped")]);
        write_run("pt-claude-2", "claude", "C2", &[]);
        session::commit_successor("pt-codex", "pt-claude", "r1").expect("commit");

        let claude = session::load_record_readonly("pt-claude").expect("claude run");
        let thread = claude
            .provider_threads
            .get("codex:default")
            .expect("codex thread")
            .clone();
        assert_eq!(thread.native_session_id, "T1");
        assert_eq!(thread.synced_through_run, "pt-codex");
        let delta = delta_prompt(&thread, &claude).expect("delta");
        assert!(
            delta.contains("fix the parser") && delta.contains("parser fixed"),
            "{delta}"
        );
        assert!(!delta.contains("the brief"), "{delta}");

        session::commit_successor("pt-claude", "pt-codex-2", "r2").expect("commit");
        session::commit_successor("pt-codex-2", "pt-claude-2", "r3").expect("commit");
        let latest = session::load_record_readonly("pt-claude-2").expect("latest run");
        assert_eq!(
            latest.provider_threads["codex:default"].synced_through_run,
            "pt-codex-2"
        );
        assert_eq!(
            latest.provider_threads["claude:default"].native_session_id,
            "C1"
        );
    }
}
