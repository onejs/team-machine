//! Standing owner status notes injected into agents' context at launch and on
//! their next turn after edits.

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::fleet_policies::{Kind, PolicySummary, Update};
use crate::hooks::events::HookSession;
use crate::mailbox;
use crate::session::{self, ScopeFilter, SessionRecord};

pub const CLIENT_MESSAGE_PREFIX: &str = "owner-status:";
const SENDER_ID: &str = "owner-status";
const HEADER: &str = "[Team Machine — Owner standing status]";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct StatusNote {
    pub topic: String,
    pub kind: Kind,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerStatusSnapshot {
    pub notes: Vec<StatusNote>,
    pub digest: String,
}

pub fn snapshot_from_summary(summary: Option<&PolicySummary>) -> OwnerStatusSnapshot {
    let Some(summary) = summary else {
        return OwnerStatusSnapshot {
            notes: Vec::new(),
            digest: String::new(),
        };
    };
    let mut notes = Vec::with_capacity(summary.standing.len() + summary.temporary.len());
    for entry in summary.standing.iter().chain(summary.temporary.iter()) {
        append_note(&mut notes, entry);
    }
    let digest = if notes.is_empty() {
        String::new()
    } else {
        let canonical = serde_json::to_vec(&notes).unwrap_or_default();
        let mut hasher = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
        hasher.update(&canonical);
        crate::crypto::hex(hasher.finish().as_ref())
    };
    OwnerStatusSnapshot { notes, digest }
}

fn append_note(notes: &mut Vec<StatusNote>, entry: &Update) {
    let text = entry.draft.text.trim();
    if text.is_empty() {
        return;
    }
    notes.push(StatusNote {
        topic: entry.draft.topic.trim().to_string(),
        kind: entry.draft.kind,
        text: text.to_string(),
    });
}

pub fn current_snapshot(participant: bool) -> Result<OwnerStatusSnapshot> {
    let summary = crate::fleet_policies::active_summary(participant)?;
    Ok(snapshot_from_summary(summary.as_ref()))
}

pub fn current_snapshot_auto() -> Result<OwnerStatusSnapshot> {
    let participant = crate::federation::Network::load()?.is_some();
    current_snapshot(participant)
}

pub fn render_context(
    snapshot: &OwnerStatusSnapshot,
    previously_had_notes: bool,
) -> Option<String> {
    if snapshot.notes.is_empty() {
        return previously_had_notes
            .then(|| format!("{HEADER}\nAll previous standing status notes were cleared."));
    }
    let mut lines = Vec::with_capacity(snapshot.notes.len() + 1);
    lines.push(HEADER.to_string());
    for note in &snapshot.notes {
        let suffix = match note.kind {
            Kind::Standing => "",
            Kind::Temporary => " (temporary)",
        };
        if note.topic.is_empty() {
            lines.push(format!("- {}{}", note.text, suffix));
        } else {
            lines.push(format!("- {}{}: {}", note.topic, suffix, note.text));
        }
    }
    Some(lines.join("\n"))
}

pub fn read_delivered_digest(session_id: &str) -> Option<String> {
    let path = crate::paths::owner_status_digest_path(session_id).ok()?;
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
}

pub fn record_delivered_digest(session_id: &str, digest: &str) -> Result<()> {
    let path = crate::paths::owner_status_digest_path(session_id)?;
    crate::paths::atomic_write_private(&path, digest.as_bytes())
        .with_context(|| format!("record owner status digest {}", path.display()))
}

pub fn remove_delivered_digest(session_id: &str) {
    if let Ok(path) = crate::paths::owner_status_digest_path(session_id) {
        let _ = std::fs::remove_file(path);
    }
}

#[derive(Serialize)]
struct OwnerStatusState<'a> {
    sessions: &'a [HookSession],
}

#[derive(Serialize)]
struct OwnerStatusRequest {
    operation: &'static str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerStatusDecision {
    recipients: Vec<String>,
}

/// ask `rules/owner-status.ts` which of `sessions` receive the notes. a launch
/// asks about the launching session alone, as a candidate with an empty id.
pub(crate) fn recipients(sessions: &[HookSession]) -> Result<BTreeSet<String>> {
    let decision: OwnerStatusDecision = crate::policy_command::decide(
        "owner-status",
        &OwnerStatusState { sessions },
        &OwnerStatusRequest {
            operation: "owner_status",
        },
    )?;
    Ok(decision.recipients.into_iter().collect())
}

fn sync_one_session(record: &SessionRecord, snapshot: &OwnerStatusSnapshot) -> Result<bool> {
    let prior = read_delivered_digest(&record.id);
    if prior.as_deref() == Some(snapshot.digest.as_str()) {
        return Ok(false);
    }
    let previously_had_notes = prior.as_deref().is_some_and(|value| !value.is_empty());
    let Some(body) = render_context(snapshot, previously_had_notes) else {
        if prior.is_some() {
            record_delivered_digest(&record.id, &snapshot.digest)?;
        }
        return Ok(false);
    };
    let _ = mailbox::withdraw_prefix(&record.scope, &record.id, CLIENT_MESSAGE_PREFIX);
    let key = format!("{CLIENT_MESSAGE_PREFIX}{}", snapshot.digest);
    mailbox::deliver_with_sender_slug(
        &record.scope,
        SENDER_ID,
        &record.id,
        &body,
        Some(&key),
        Some(mailbox::NEXT_WAKE),
        Some(SENDER_ID),
    )?;
    record_delivered_digest(&record.id, &snapshot.digest)?;
    Ok(true)
}

/// live sessions that can receive notes at all: hidden rows and agent-holder helpers never do.
fn candidates(live: Vec<SessionRecord>) -> Vec<SessionRecord> {
    let mut seen_ids = BTreeSet::new();
    live.into_iter()
        .filter(|record| {
            record.roster_hidden != Some(true)
                && !crate::agent_holder::is_helper(&record.id)
                && seen_ids.insert(record.id.clone())
        })
        .collect()
}

fn live_records() -> Result<Vec<SessionRecord>> {
    let records = session::list_records_where(
        ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        },
        |record| record.state != crate::state::State::Exited,
    )?;
    Ok(candidates(
        records
            .into_iter()
            .filter(session::is_record_live)
            .collect(),
    ))
}

fn sync_candidates(
    live: &[SessionRecord],
    snapshot: &OwnerStatusSnapshot,
    only: Option<&str>,
) -> Result<usize> {
    let sessions: Vec<HookSession> = live.iter().map(HookSession::from).collect();
    let recipients = recipients(&sessions)?;
    let mut queued = 0;
    for record in live
        .iter()
        .filter(|record| recipients.contains(&record.id) && only.is_none_or(|id| id == record.id))
    {
        match sync_one_session(record, snapshot) {
            Ok(true) => queued += 1,
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(session_id = %record.id, %error, "failed to queue owner status update");
            }
        }
    }
    Ok(queued)
}

pub fn sync_live_sessions(participant: bool) -> Result<usize> {
    let snapshot = current_snapshot(participant)?;
    let live = live_records()?;
    if live.is_empty() {
        return Ok(0);
    }
    sync_candidates(&live, &snapshot, None)
}

pub fn sync_session_best_effort(session_id: &str) {
    let Ok(snapshot) = current_snapshot_auto() else {
        return;
    };
    let Ok(live) = live_records() else {
        return;
    };
    let _ = sync_candidates(&live, &snapshot, Some(session_id));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn base_record(id: &str, dir: &Path) -> SessionRecord {
        SessionRecord {
            execution_target: None,
            tier_authority: None,
            compact_at: None,
            compact_at_override: None,
            id: id.into(),
            machine_id: None,
            project_id: None,
            worktree_id: None,
            wrapper_pid: None,
            pid: std::process::id(),
            command: vec!["claude".into()],
            cwd: dir.to_string_lossy().into_owned(),
            scope: "test-scope".into(),
            harness: crate::harness::Harness::Claude,
            kind: crate::session::SessionKind::Worker,
            headless: true,
            wrapper_protocol_version: None,
            build_sha_short: None,
            build_dirty: false,
            agent: None,
            permissions: Some("global:worker".into()),
            permission_override: None,
            authorization_token_hash: None,
            runner: None,
            runner_mode: None,
            runner_options: Default::default(),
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
            successor_id: None,
            successor_request_id: None,
            successor_committed_at_ms: None,
            provider_threads: Default::default(),
            workflow: None,
            sidecars_off: false,
            throttle_interval_ms: None,
            chat_controls: Default::default(),
            state: crate::state::State::Idle,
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
            started_at_ms: 1,
            last_state_change_ms: 1,
            socket_path: dir.join(format!("{id}.sock")),
            pty_log_path: dir.join(format!("{id}.pty.log")),
            pty_attempt_start_offset: 0,
            pty_retained_start_offset: 0,
            pty_history_truncated: false,
            pty_history_reaped: None,
            pause: None,
            pty_raw_output: false,
            command_streams: false,
            command_exit_observed_at_ms: None,
            events_path: dir.join(format!("{id}.events.jsonl")),
            summary_path: dir.join(format!("{id}.md")),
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

    #[test]
    fn sync_queues_supersedes_and_clears_next_turn_notes() {
        let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        let dir = tempfile::tempdir().unwrap();

        let mut coordinator = base_record("coord-1", dir.path());
        coordinator.agent = Some("global:coordinator".into());
        coordinator.permissions = Some("global:admin".into());

        crate::fleet_policies::append(
            crate::fleet_policies::Draft {
                id: "note-1".into(),
                topic: "Quota".into(),
                kind: Kind::Standing,
                text: "quota is fine, keep staffing".into(),
                replaces: None,
                removed: false,
            },
            "owner",
        )
        .unwrap();

        let snap1 = current_snapshot(false).unwrap();
        assert!(sync_one_session(&coordinator, &snap1).unwrap());
        assert!(!sync_one_session(&coordinator, &snap1).unwrap());

        crate::fleet_policies::append(
            crate::fleet_policies::Draft {
                id: "note-2".into(),
                topic: "Quota".into(),
                kind: Kind::Standing,
                text: "use resets on secondary account".into(),
                replaces: Some("note-1".into()),
                removed: false,
            },
            "owner",
        )
        .unwrap();

        let snap2 = current_snapshot(false).unwrap();
        assert!(sync_one_session(&coordinator, &snap2).unwrap());

        let claimed = mailbox::claim_ride_along(&coordinator.scope, &coordinator.id, 1, 0).unwrap();
        assert_eq!(claimed.len(), 1);
        assert!(claimed[0].body.contains("use resets on secondary account"));
        assert!(!claimed[0].body.contains("quota is fine, keep staffing"));

        crate::fleet_policies::append(
            crate::fleet_policies::Draft {
                id: "note-3".into(),
                topic: "Quota".into(),
                kind: Kind::Standing,
                text: String::new(),
                replaces: Some("note-2".into()),
                removed: true,
            },
            "owner",
        )
        .unwrap();

        let snap3 = current_snapshot(false).unwrap();
        assert!(sync_one_session(&coordinator, &snap3).unwrap());
        let cleared = mailbox::claim_ride_along(&coordinator.scope, &coordinator.id, 1, 0).unwrap();
        assert_eq!(cleared.len(), 1);
        assert!(cleared[0].body.contains("cleared"));
    }
}
