//! daemon idle maintenance. receipts share the existing session/scope action logs.
use crate::{
    activity::Activity,
    config::SessionConfig,
    events::{self, Event},
    harness::Harness,
    inbox::{InboxItem, InboxKind},
    session::{self, SessionRecord},
    state::State,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub(crate) const NUDGE: &str = "[team-machine] This turn is idle without a waiting exit. End with tm finish --handoff <result-path> when your assigned work is done, arm one tm wait on the exact condition, or use tm share --question for a decision only the human can make. If your brief makes you a standing owner of a lane, you stay: with nothing ready, end the turn without replying and do not finish. Do not poll.";

pub(crate) const STALLED: &str = "[team-machine] Your open turn has produced no activity since it started, so it likely never ran. Continue your assigned work from your last context. If the work is done, end with tm finish; if you are waiting on something, arm one tm wait on the exact condition and end the turn.";

const FINISH_REFUSED_PREFIX: &str =
    "[team-machine] Your tm finish was refused, so this session is still open.";

/// told once to a session that ended its turn after its own finish was refused.
pub(crate) fn finish_refused_text(record: &SessionRecord) -> String {
    let reason = record
        .finish_refusal
        .as_ref()
        .map_or("", |refusal| refusal.reason.as_str());
    format!(
        "{FINISH_REFUSED_PREFIX} It said: {reason}\nFix what it names and run tm finish again, and read its exit before ending the turn (in Codex, give the exec call the default yield; a 1s yield backgrounds it)."
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdleAction {
    Compact,
    Nudge,
    FinishRefused,
    StalledTurn,
}

pub(crate) fn supports_nudge(harness: Harness) -> bool {
    harness.requires_submit_confirmation()
}

pub(crate) fn supports_compact(harness: Harness) -> bool {
    matches!(harness, Harness::Claude | Harness::Codex)
}

pub(crate) fn eligible(record: &SessionRecord) -> bool {
    record.headless
        && matches!(record.kind, session::SessionKind::Worker)
        && session::runner_accepts_commands(record)
        && record
            .wrapper_protocol_version
            .is_some_and(|version| version >= session::WRAPPER_PROTOCOL_IDLE_MAINTENANCE)
        && (supports_nudge(record.harness) || supports_compact(record.harness))
}

pub(crate) fn idle_since(record: &SessionRecord) -> u64 {
    record
        .started_at_ms
        .max(record.last_state_change_ms)
        .max(record.last_action_ts_ms.unwrap_or(0))
        .max(record.last_agent_message_ts_ms.unwrap_or(0))
}

// compaction is maintenance; input, work, or a new launch opens another stretch.
pub(crate) fn input_epoch(record: &SessionRecord, rows: &[Event]) -> u64 {
    rows.iter()
        .filter_map(|row| {
            let (ts, text) = match row {
                Event::Send {
                    ts_ms,
                    text,
                    enter: true,
                    ..
                }
                | Event::Answer {
                    ts_ms,
                    text,
                    enter: true,
                    ..
                } => (*ts_ms, text),
                Event::Activity {
                    ts_ms,
                    activity: Activity::UserMessage { text, .. },
                    ..
                } => (*ts_ms, text),
                Event::Activity {
                    ts_ms,
                    activity:
                        Activity::ToolCall { .. }
                        | Activity::FileChange { .. }
                        | Activity::SessionDiff { .. },
                    ..
                }
                | Event::Action {
                    ts_ms,
                    action: events::SessionActionKind::Spawn,
                    ..
                } => return Some(*ts_ms),
                _ => return None,
            };
            (!text.trim().starts_with("/compact")
                && !crate::title::is_compaction_or_continuation(text)
                && text.trim() != NUDGE
                && text.trim() != STALLED
                && !text.trim().starts_with(FINISH_REFUSED_PREFIX))
            .then_some(ts)
        })
        .max()
        .unwrap_or(record.started_at_ms)
}

// a quiet PTY can heuristically look idle while a native request is still open.
pub(crate) fn has_open_turn(rows: &[Event]) -> bool {
    let mut open = std::collections::HashSet::new();
    for row in rows {
        match row {
            Event::TurnStart { turn_id, .. } => {
                open.insert(turn_id);
            }
            Event::TurnEnd { turn_id, .. } => {
                open.remove(turn_id);
            }
            _ => {}
        }
    }
    !open.is_empty()
}

fn already_attempted(rows: &[Event], action: IdleAction, epoch: u64, cfg: &SessionConfig) -> bool {
    let (mut attempts, mut refusals) = (0usize, 0usize);
    for row in rows {
        let Event::Action {
            detail: Some(detail),
            ..
        } = row
        else {
            continue;
        };
        if detail.get("idle_maintenance") != Some(&serde_json::json!(action))
            || detail
                .get("input_epoch_ms")
                .and_then(serde_json::Value::as_u64)
                != Some(epoch)
        {
            continue;
        }
        if detail.get("refused").is_some() {
            refusals += 1;
        } else {
            attempts += 1;
        }
    }
    attempts > refusals || refusals >= cfg.idle_refusal_limit.map_or(1, |limit| limit.get())
}

pub(crate) fn waiting_on_owner(record: &SessionRecord, items: &[InboxItem]) -> bool {
    items.iter().any(|item| {
        item.session_id.as_deref() == Some(&record.id)
            && (item.is_blocking_question() || (item.kind == InboxKind::Share && item.is_unread()))
    })
}

pub(crate) fn choose(
    record: &SessionRecord,
    cfg: &SessionConfig,
    now: u64,
    rows: &[Event],
    continuing: bool,
    unread_mail: bool,
) -> Option<IdleAction> {
    if !eligible(record)
        || record.finished_at_ms.is_some()
        || record.state != State::Idle
        || has_open_turn(rows)
    {
        return None;
    }
    let epoch = input_epoch(record, rows);
    let idle = now.saturating_sub(idle_since(record));
    let action = if continuing
        && supports_compact(record.harness)
        && cfg.idle_compact_minutes > 0
        && idle >= cfg.idle_compact_minutes.saturating_mul(60_000)
    {
        IdleAction::Compact
    } else if !continuing
        && supports_nudge(record.harness)
        // the nudge is only for sessions agents start, never one the human
        // started directly. a detached launch has no parent but still names
        // the agent that spawned it.
        && (record.parent_id.is_some() || record.spawner_id.is_some())
        // always-on agents (routers) idle between requests by design and
        // restart when they exit; a nudge only drives them into sleep loops.
        && !record.lifecycle_managed
        // a role that opted out of reaping is a standing agent, including one
        // a scheduled wake runs (the brains): it has no finish to end with, so
        // the reminder only spends a turn. the same consent already keeps it
        // out of the ignored-nudge finish below.
        && session::agent_auto_reap_optin(record) != Some(false)
        && !unread_mail
        && !record.awaiting_answer
        && record.pending_question.is_none()
        && cfg.idle_nudge_minutes > 0
        && idle >= cfg.idle_nudge_minutes.saturating_mul(60_000)
    {
        IdleAction::Nudge
    } else {
        return None;
    };
    (!already_attempted(rows, action, epoch, cfg)).then_some(action)
}

// the start of the earliest still-open turn with nothing after it: no work
// activity and no fresh input. user-message rows alone do not count, because
// a context continuation writes exactly those and then the native request
// never runs, leaving the turn open forever with every other chooser locked
// out by has_open_turn (five fleet sessions, 2026-11-12).
fn stalled_since(rows: &[Event]) -> Option<u64> {
    let mut open: Vec<(u64, &str)> = Vec::new();
    for row in rows {
        match row {
            Event::TurnStart { ts_ms, turn_id, .. } => open.push((*ts_ms, turn_id)),
            Event::TurnEnd { turn_id, .. } => open.retain(|(_, id)| *id != turn_id.as_str()),
            _ => {}
        }
    }
    let since = open.iter().map(|(ts_ms, _)| *ts_ms).min()?;
    let quiet = rows.iter().all(|row| match row {
        Event::Activity {
            ts_ms,
            activity:
                Activity::ToolCall { .. }
                | Activity::AssistantMessage { .. }
                | Activity::ModelUsage { .. }
                | Activity::Question { .. }
                | Activity::FileChange { .. }
                | Activity::SessionDiff { .. }
                | Activity::AccountQuotaRefusal { .. },
            ..
        } => *ts_ms <= since,
        Event::Send {
            ts_ms, enter: true, ..
        }
        | Event::Answer {
            ts_ms, enter: true, ..
        } => *ts_ms <= since,
        _ => true,
    });
    quiet.then_some(since)
}

/// a turn open past the nudge window with no activity since it started never
/// ran, so a plain continue restarts it. one per input epoch: a turn that
/// stalls again after fresh input earns another.
fn choose_stalled_turn(
    record: &SessionRecord,
    cfg: &SessionConfig,
    now: u64,
    rows: &[Event],
    unread_mail: bool,
) -> Option<IdleAction> {
    if !eligible(record)
        || !supports_nudge(record.harness)
        || record.finished_at_ms.is_some()
        || record.state != State::Idle
        // same population as the nudge: sessions agents start, never one the
        // human started directly.
        || (record.parent_id.is_none() && record.spawner_id.is_none())
        || record.lifecycle_managed
        || unread_mail
        || record.awaiting_answer
        || record.pending_question.is_some()
        || cfg.idle_nudge_minutes == 0
    {
        return None;
    }
    let since = stalled_since(rows)?;
    if now.saturating_sub(since) < cfg.idle_nudge_minutes.saturating_mul(60_000) {
        return None;
    }
    (!already_attempted(
        rows,
        IdleAction::StalledTurn,
        input_epoch(record, rows),
        cfg,
    ))
    .then_some(IdleAction::StalledTurn)
}

/// a session whose own finish was refused and that has done nothing since.
/// the refusal may have printed after a short exec yield returned, so the
/// agent ended its turn as if it had finished (m78007, a59718 on 2026-10-31).
fn choose_finish_refused(
    record: &SessionRecord,
    cfg: &SessionConfig,
    now: u64,
    rows: &[Event],
    unread_mail: bool,
) -> Option<IdleAction> {
    let refusal = record.finish_refusal.as_ref()?;
    let idle_ms = cfg.finish_refused_idle_ms?;
    if !eligible(record)
        || !supports_nudge(record.harness)
        || record.finished_at_ms.is_some()
        || record.state != State::Idle
        || has_open_turn(rows)
        || unread_mail
        || record.awaiting_answer
        || record.pending_question.is_some()
        || now.saturating_sub(idle_since(record)) < idle_ms
    {
        return None;
    }
    // any work after the refusal shows the agent read it.
    let epoch = input_epoch(record, rows);
    if refusal.at_ms < epoch {
        return None;
    }
    (!already_attempted(rows, IdleAction::FinishRefused, epoch, cfg))
        .then_some(IdleAction::FinishRefused)
}

// every idle threshold is a minute or more, and each pass decodes the whole
// event log of every idle session (a twentieth of the busiest daemon at 20s),
// so the 2s reconcile tick runs it at most this often.
const PASS_INTERVAL: Duration = Duration::from_secs(60);
static LAST_PASS: Mutex<Option<Instant>> = Mutex::new(None);

pub(crate) fn run(records: Vec<SessionRecord>, cfg: SessionConfig) {
    let Ok(mut last_pass) = LAST_PASS.try_lock() else {
        return;
    };
    if last_pass.is_some_and(|at| at.elapsed() < PASS_INTERVAL) {
        return;
    }
    *last_pass = Some(Instant::now());
    let threshold_ms = [cfg.idle_nudge_minutes, cfg.idle_compact_minutes]
        .into_iter()
        .filter(|minutes| *minutes > 0)
        .min()
        .map(|minutes| minutes.saturating_mul(60_000));
    if threshold_ms.is_none() && cfg.finish_refused_idle_ms.is_none() {
        return;
    }
    let items = crate::inbox::snapshot();
    for snapshot in records {
        let Some(threshold_ms) = [
            threshold_ms,
            snapshot
                .finish_refusal
                .as_ref()
                .and(cfg.finish_refused_idle_ms),
        ]
        .into_iter()
        .flatten()
        .min() else {
            continue;
        };
        if !eligible(&snapshot)
            || snapshot.finished_at_ms.is_some()
            || snapshot.state != State::Idle
            || session::now_ms().saturating_sub(idle_since(&snapshot)) < threshold_ms
        {
            continue;
        }
        if let Err(error) = step(&snapshot.id, &cfg, &items) {
            tracing::warn!(session_id = snapshot.id, %error, "idle maintenance refused");
        }
    }
}

pub(crate) fn step(
    id: &str,
    cfg: &SessionConfig,
    items: &[InboxItem],
) -> Result<Option<IdleAction>> {
    let mut record = session::load_record(id)?;
    if record
        .wrapper_protocol_version
        .is_none_or(|v| v < session::WRAPPER_PROTOCOL_IDLE_MAINTENANCE)
    {
        return Ok(None);
    }
    // the pass polls every idle session; its reads must not keep their logs resident.
    let rows = events::with_peek_reads(|| events::read_all_shared(&record.events_path))?;
    session::enrich_delivery_state_from_rows(&mut record, &rows);
    session::enrich_live_activity(&mut record, &rows);
    let now = session::now_ms();
    let continuing =
        crate::commands::wait::has_open_wait(id, now) || waiting_on_owner(&record, items);
    let unread = !crate::mailbox::read_unread(&record.scope, id)?.is_empty();
    let Some(action) = choose_stalled_turn(&record, cfg, now, &rows, unread)
        .or_else(|| choose_finish_refused(&record, cfg, now, &rows, unread))
        .or_else(|| choose(&record, cfg, now, &rows, continuing, unread))
    else {
        return Ok(None);
    };
    let epoch = input_epoch(&record, &rows);
    let idle_duration_ms = now.saturating_sub(idle_since(&record));
    // the attempt is recorded before the write so a crash cannot duplicate
    // the command. delivery is recorded only after the wrapper accepts it.
    // finish treats only that delivery as proof the worker saw the nudge.
    record_maintenance(&record, action, epoch, idle_duration_ms, false, None)?;
    let cold = crate::delivery::cold_idle_ms(&record, now, now);
    // an ambiguous transport failure spends the epoch; only a proven
    // refusal permits another attempt without risking a duplicate command.
    let refusal = crate::control::inject_idle_action(&record, action, epoch)?;
    if let Some(reply) = refusal {
        record_maintenance(
            &record,
            action,
            epoch,
            idle_duration_ms,
            false,
            Some(&reply),
        )?;
        anyhow::bail!("idle maintenance: {reply}");
    }
    record_maintenance(&record, action, epoch, idle_duration_ms, true, None)?;
    if (action == IdleAction::Nudge || action == IdleAction::StalledTurn)
        && let Some(idle_ms) = cold
    {
        crate::delivery::record_cold_wake(&record, idle_ms)?;
    }
    Ok(Some(action))
}

fn record_maintenance(
    record: &SessionRecord,
    action: IdleAction,
    epoch: u64,
    idle_duration_ms: u64,
    delivered: bool,
    refused: Option<&str>,
) -> Result<()> {
    let mut detail = serde_json::json!({
        "idle_maintenance": action,
        "input_epoch_ms": epoch,
        "delivered": delivered,
    });
    if let Some(reply) = refused {
        detail["refused"] = serde_json::json!(reply);
    }
    events::record_action(
        &record.id,
        &record.scope,
        &record.events_path,
        match action {
            IdleAction::Compact => events::SessionActionKind::Command,
            IdleAction::Nudge | IdleAction::FinishRefused | IdleAction::StalledTurn => {
                events::SessionActionKind::Send
            }
        },
        events::ActionActor::system("idle_maintenance"),
        events::ActionCause::IdleTimeout { idle_duration_ms },
        Some(detail),
    )
}

/// standing agents and human-started sessions stay out of
/// the ignored-nudge finish. a bare worker has no agent key and still qualifies.
pub(crate) fn nudge_finish_guards_hold(record: &SessionRecord) -> bool {
    eligible(record)
        && session::agent_auto_reap_optin(record) != Some(false)
        && (record.parent_id.is_some() || record.spawner_id.is_some())
}

/// An ignored delivered nudge is ready for the existing finish lifecycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IgnoredNudgeFinish {
    pub handoff: Option<String>,
    pub quiet_window_ms: u64,
}

/// Record-only guards, checked before reading a worker's event history.
pub(crate) fn ignored_nudge_candidate(
    record: &SessionRecord,
    cfg: &SessionConfig,
    has_live_worker_child: bool,
) -> bool {
    record.finished_at_ms.is_none()
        && record.state == State::Idle
        && !record.awaiting_answer
        && record.pending_question.is_none()
        && !has_live_worker_child
        && cfg.idle_nudge_minutes != 0
        && nudge_finish_guards_hold(record)
}

pub(crate) fn ignored_nudge_finish(
    record: &SessionRecord,
    cfg: &SessionConfig,
    now: u64,
    rows: &[Event],
    continuing: bool,
    unread_mail: bool,
    has_live_worker_child: bool,
) -> Option<IgnoredNudgeFinish> {
    if !ignored_nudge_candidate(record, cfg, has_live_worker_child)
        || continuing
        || unread_mail
        || has_open_turn(rows)
        || human_held(rows, now)
    {
        return None;
    }
    let turns = crate::turns::build_turns(rows);
    if crate::turns::has_open_tool_call(&turns) {
        return None;
    }
    let epoch = input_epoch(record, rows);
    let delivered = delivered_nudge_at(rows, epoch)?;
    let mut enriched = record.clone();
    session::enrich_live_activity(&mut enriched, rows);
    let anchor = delivered.max(idle_since(record)).max(idle_since(&enriched));
    let quiet_window_ms = cfg.idle_nudge_minutes.saturating_mul(60_000);
    if now.saturating_sub(anchor) < quiet_window_ms {
        return None;
    }
    Some(IgnoredNudgeFinish {
        handoff: last_substantive_reply(rows),
        quiet_window_ms,
    })
}

/// what an ignored-nudge finish mark means on a later grace tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdleNudgeGrace {
    /// this finish mark is the ordinary backstop.
    Ordinary,
    /// the ignored nudge still holds: skip ordinary auto-reap consent.
    Hold,
    /// the worker left idle or opened a turn or tool after the mark.
    Resumed,
    /// the mark was an ignored nudge, and the session is no longer one.
    Abandoned,
}

/// `Some(true)` when an ignored-nudge finish must be withdrawn because the
/// worker started working again. `Some(false)` for every other readable log.
/// `None` when the log cannot be read.
pub(crate) fn idle_nudge_finish_resumed(record: &SessionRecord) -> Option<bool> {
    match idle_nudge_grace(record)? {
        IdleNudgeGrace::Resumed => Some(true),
        IdleNudgeGrace::Ordinary | IdleNudgeGrace::Hold | IdleNudgeGrace::Abandoned => Some(false),
    }
}

pub(crate) fn idle_nudge_grace(record: &SessionRecord) -> Option<IdleNudgeGrace> {
    if !record.finish_backstop {
        return Some(IdleNudgeGrace::Ordinary);
    }
    let rows = events::read_all(&record.events_path).ok()?;
    if !newest_finish_is_idle_nudge(&rows) {
        return Some(IdleNudgeGrace::Ordinary);
    }
    let turns = crate::turns::build_turns(&rows);
    if record.state != State::Idle
        || has_open_turn(&rows)
        || crate::turns::has_open_tool_call(&turns)
    {
        return Some(IdleNudgeGrace::Resumed);
    }
    if nudge_finish_guards_hold(record) {
        Some(IdleNudgeGrace::Hold)
    } else {
        Some(IdleNudgeGrace::Abandoned)
    }
}

pub(crate) fn human_held(rows: &[Event], now: u64) -> bool {
    let since = now.saturating_sub(events::HUMAN_CONVERSATION_MS);
    rows.iter()
        .any(|row| row.is_human_send() && row.ts_ms() > since)
}

fn delivered_nudge_at(rows: &[Event], epoch: u64) -> Option<u64> {
    rows.iter().rev().find_map(|row| {
        let Event::Action {
            ts_ms,
            detail: Some(detail),
            ..
        } = row
        else {
            return None;
        };
        let nudge = detail
            .get("idle_maintenance")
            .and_then(|value| value.as_str())
            == Some("nudge");
        let same_epoch = detail
            .get("input_epoch_ms")
            .and_then(serde_json::Value::as_u64)
            == Some(epoch);
        let delivered = detail.get("delivered").and_then(serde_json::Value::as_bool) == Some(true);
        (nudge && same_epoch && delivered).then_some(*ts_ms)
    })
}

fn last_substantive_reply(rows: &[Event]) -> Option<String> {
    let mut messages: Vec<(u64, &str)> = rows
        .iter()
        .filter_map(|row| match row {
            Event::Activity {
                ts_ms,
                activity: Activity::AssistantMessage { text, .. },
                ..
            } => Some((*ts_ms, text.as_str())),
            _ => None,
        })
        .collect();
    messages.sort_by_key(|(ts_ms, _)| *ts_ms);
    messages.into_iter().rev().find_map(|(_, text)| {
        let text = text.trim();
        if text.is_empty() || text == NUDGE || crate::title::is_injected_system_text(text) {
            None
        } else {
            Some(text.to_string())
        }
    })
}

fn newest_finish_is_idle_nudge(rows: &[Event]) -> bool {
    let Some(detail) = rows.iter().rev().find_map(|row| match row {
        Event::Action {
            action: events::SessionActionKind::Finish,
            detail,
            ..
        } => Some(detail),
        _ => None,
    }) else {
        return false;
    };
    detail
        .as_ref()
        .and_then(|detail| detail.get("idle_nudge_finish"))
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::Activity;
    use crate::events::{ActionActor, ActionCause, Confidence, Event, SessionActionKind};

    fn worker(harness: &str) -> SessionRecord {
        serde_json::from_value(serde_json::json!({
            "id": format!("idle-{harness}"),
            "pid": 1,
            "command": [harness],
            "cwd": "/tmp/idle-finish",
            "scope": "test",
            "harness": harness,
            "kind": "worker",
            "headless": true,
            "state": "idle",
            "started_at_ms": 1_000_000,
            "last_state_change_ms": 1_000_000,
            "wrapper_protocol_version": 7,
            "runner_mode": "control",
            "parent_id": "parent-1"
        }))
        .unwrap_or_else(|error| panic!("worker {harness}: {error}"))
    }

    fn assistant(ts_ms: u64, text: &str) -> Event {
        Event::Activity {
            ts_ms,
            turn_id: None,
            source: "test".into(),
            confidence: Confidence::Exact,
            activity: Activity::AssistantMessage {
                text: text.into(),
                model: None,
                effort: None,
            },
        }
    }

    fn nudge_receipt(ts_ms: u64, epoch: u64, delivered: bool) -> Event {
        Event::Action {
            ts_ms,
            action: SessionActionKind::Send,
            actor: ActionActor::system("idle_maintenance"),
            cause: ActionCause::IdleTimeout {
                idle_duration_ms: 30 * 60_000,
            },
            detail: Some(serde_json::json!({
                "idle_maintenance": "nudge",
                "input_epoch_ms": epoch,
                "delivered": delivered,
            })),
        }
    }

    // the fleet's session defaults (config/defaults.yaml):
    // tests opt in explicitly because fresh defaults leave everything off.
    fn fleet_cfg() -> SessionConfig {
        SessionConfig {
            idle_reap_minutes: 360,
            idle_compact_minutes: 50,
            idle_nudge_minutes: 30,
            ..SessionConfig::default()
        }
    }

    fn due(record: &SessionRecord, now: u64, rows: &[Event]) -> Option<IgnoredNudgeFinish> {
        ignored_nudge_finish(record, &fleet_cfg(), now, rows, false, false, false)
    }

    #[test]
    fn idle_cleanup_requires_a_current_delivered_nudge() {
        {
            let record = worker("claude");
            let cfg = SessionConfig::default();
            assert_eq!(cfg.idle_reap_minutes, 0);
            assert_eq!(cfg.idle_compact_minutes, 0);
            assert_eq!(cfg.idle_nudge_minutes, 0);
            // far past any fleet window, neither branch fires.
            let now = 1_000_000 + 24 * 60 * 60_000;
            assert_eq!(choose(&record, &cfg, now, &[], false, false), None);
            assert_eq!(choose(&record, &cfg, now, &[], true, false), None);
        }

        {
            let record = worker("claude");
            let epoch = record.started_at_ms;
            let delivered = epoch + 30 * 60_000;
            let now = delivered + 30 * 60_000;
            let rows = vec![
                assistant(epoch, "parser edge is fixed and the suite is green"),
                nudge_receipt(delivered, epoch, true),
            ];
            let finish = due(&record, now, &rows).expect("an ignored delivered nudge finishes");
            assert_eq!(
                finish.handoff.as_deref(),
                Some("parser edge is fixed and the suite is green")
            );
            assert_eq!(finish.quiet_window_ms, 30 * 60_000);
            assert!(due(&record, now - 1, &rows).is_none());
        }

        {
            let mut record = worker("muse");
            let epoch = record.started_at_ms;
            let delivered = epoch + 30 * 60_000;
            let resumed = delivered + 31 * 60_000;
            record.last_state_change_ms = resumed;
            let mut rows = vec![
                assistant(epoch, "waiting for the parent's next assignment"),
                nudge_receipt(delivered, epoch, true),
                Event::Action {
                    ts_ms: resumed,
                    action: SessionActionKind::Spawn,
                    actor: ActionActor::system("test"),
                    cause: ActionCause::Direct { reason: None },
                    detail: None,
                },
            ];
            let next_nudge = resumed + 30 * 60_000;
            assert_eq!(input_epoch(&record, &rows), resumed);
            assert!(due(&record, next_nudge, &rows).is_none());
            assert_eq!(
                choose(&record, &fleet_cfg(), next_nudge, &rows, false, false),
                Some(IdleAction::Nudge)
            );
            rows.push(nudge_receipt(next_nudge, resumed, false));
            assert!(due(&record, next_nudge + 30 * 60_000, &rows).is_none());
            rows.push(nudge_receipt(next_nudge, resumed, true));
            assert!(due(&record, next_nudge + 30 * 60_000 - 1, &rows).is_none());
            assert!(due(&record, next_nudge + 30 * 60_000, &rows).is_some());
        }

        {
            let epoch = 1_000_000u64;
            let delivered = epoch + 30 * 60_000;
            let now = delivered + 30 * 60_000;
            let rows = vec![
                assistant(epoch, "parser edge is fixed and the suite is green"),
                nudge_receipt(delivered, epoch, true),
            ];
            let cfg = fleet_cfg();
            let finish = |record: &SessionRecord, continuing, unread, child| {
                ignored_nudge_finish(record, &cfg, now, &rows, continuing, unread, child)
            };

            let mut human = worker("claude");
            human.parent_id = None;
            human.spawner_id = None;
            assert!(finish(&human, false, false, false).is_none());

            let mut detached = worker("claude");
            detached.parent_id = None;
            detached.spawner_id = Some("spawner-1".into());
            assert!(finish(&detached, false, false, false).is_some());

            let mut asked = worker("claude");
            asked.pending_question = Some(crate::session::PendingQuestion {
                prompt: "which file?".into(),
                options: None,
                ..Default::default()
            });
            assert!(finish(&asked, false, false, false).is_none());
            asked.pending_question = None;
            asked.awaiting_answer = true;
            assert!(finish(&asked, false, false, false).is_none());

            let record = worker("claude");
            assert!(finish(&record, true, false, false).is_none());
            assert!(finish(&record, false, true, false).is_none());
            assert!(finish(&record, false, false, true).is_none());

            let mut running = worker("claude");
            running.state = crate::state::State::Running;
            assert!(finish(&running, false, false, false).is_none());

            let mut attached = worker("claude");
            attached.headless = false;
            assert!(finish(&attached, false, false, false).is_none());

            let open_turn = vec![
                rows[0].clone(),
                Event::TurnStart {
                    ts_ms: now,
                    turn_id: "turn-1".into(),
                    native_turn_id: None,
                    trigger: crate::events::TurnTrigger::UserPrompt,
                    source: "test".into(),
                },
                rows[1].clone(),
            ];
            assert!(
                ignored_nudge_finish(&record, &cfg, now, &open_turn, false, false, false).is_none()
            );

            let mut open_tool = rows.clone();
            open_tool.push(Event::Activity {
                ts_ms: delivered + 1,
                turn_id: None,
                source: "test".into(),
                confidence: Confidence::Exact,
                activity: Activity::ToolCall {
                    call_id: None,
                    tool: "bash".into(),
                    args_preview: "sleep 100".into(),
                    status: crate::activity::ToolStatus::Running,
                    result: None,
                },
            });
            assert!(
                ignored_nudge_finish(&record, &cfg, now, &open_tool, false, false, false).is_none()
            );

            let mut human_held = rows.clone();
            human_held.push(Event::Send {
                ts_ms: now - 1_000,
                text: "are you still on this?".into(),
                enter: true,
                attachment_ids: Vec::new(),
                message_id: Some("app-msg-1".into()),
                actor: Some(ActionActor::Principal {
                    actor_kind: crate::authorization::ActorKind::HumanDevice,
                    id: "alex".into(),
                    machine_id: None,
                    label: None,
                }),
            });
            assert!(
                ignored_nudge_finish(&record, &cfg, now, &human_held, false, false, false)
                    .is_none()
            );

            let mut standing = worker("claude");
            standing.agent = Some("missing-standing-role".into());
            assert!(finish(&standing, false, false, false).is_none());

            let mut coordinator = worker("claude");
            coordinator.agent = Some("global:coordinator".into());
            assert!(finish(&coordinator, false, false, false).is_none());

            let mut disabled = cfg.clone();
            disabled.idle_nudge_minutes = 0;
            assert!(
                ignored_nudge_finish(&record, &disabled, now, &rows, false, false, false).is_none()
            );
        }
    }

    #[test]
    fn standing_agents_are_never_nudged() {
        {
            let cfg = fleet_cfg();
            let nudge_at = 1_000_000 + 30 * 60_000;
            let mut router = worker("claude");
            assert_eq!(
                choose(&router, &cfg, nudge_at, &[], false, false),
                Some(IdleAction::Nudge)
            );
            router.lifecycle_managed = true;
            assert_eq!(choose(&router, &cfg, nudge_at, &[], false, false), None);
            // a named role we cannot resolve is not a role we may assume
            // consented, so it is a standing agent and never nudged.
            let mut standing = worker("claude");
            standing.agent = Some("global:opted-out-role".into());
            assert_eq!(choose(&standing, &cfg, nudge_at, &[], false, false), None);
            let compact_at = 1_000_000 + 50 * 60_000;
            assert_eq!(
                choose(&router, &cfg, compact_at, &[], true, false),
                Some(IdleAction::Compact)
            );
        }

        {
            let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();
            let mut record = worker("claude");
            record.id = "idle-resume".into();
            record.pid = std::process::id();
            record.finish_backstop = true;
            record.finished_at_ms = Some(9_000_000);
            record.events_path = home.join("resume.events.jsonl");
            let log = crate::events::EventLog::create(record.events_path.clone()).unwrap();
            assert_eq!(idle_nudge_finish_resumed(&record), Some(false));
            assert_eq!(idle_nudge_grace(&record), Some(IdleNudgeGrace::Ordinary));
            log.write(&Event::Action {
                ts_ms: 8_000_000,
                action: SessionActionKind::Finish,
                actor: ActionActor::system("finish_backstop"),
                cause: ActionCause::Direct {
                    reason: Some("ordinary".into()),
                },
                detail: Some(serde_json::json!({ "auto": true })),
            })
            .unwrap();
            assert_eq!(idle_nudge_grace(&record), Some(IdleNudgeGrace::Ordinary));
            log.write(&Event::Action {
                ts_ms: 9_000_000,
                action: SessionActionKind::Finish,
                actor: ActionActor::system("finish_backstop"),
                cause: ActionCause::Direct {
                    reason: Some("nudge".into()),
                },
                detail: Some(serde_json::json!({
                    "auto": true,
                    "idle_nudge_finish": true,
                })),
            })
            .unwrap();
            assert_eq!(idle_nudge_finish_resumed(&record), Some(false));
            assert_eq!(idle_nudge_grace(&record), Some(IdleNudgeGrace::Hold));
            record.state = crate::state::State::Running;
            assert_eq!(idle_nudge_finish_resumed(&record), Some(true));
            assert_eq!(idle_nudge_grace(&record), Some(IdleNudgeGrace::Resumed));
            record.state = crate::state::State::Idle;
            log.write(&Event::Activity {
                ts_ms: 9_100_000,
                turn_id: None,
                source: "test".into(),
                confidence: Confidence::Exact,
                activity: Activity::ToolCall {
                    call_id: None,
                    tool: "bash".into(),
                    args_preview: "sleep 100".into(),
                    status: crate::activity::ToolStatus::Running,
                    result: None,
                },
            })
            .unwrap();
            assert_eq!(idle_nudge_grace(&record), Some(IdleNudgeGrace::Resumed));
            record.agent = Some("missing-standing-role".into());
            log.write(&Event::Activity {
                ts_ms: 9_200_000,
                turn_id: None,
                source: "test".into(),
                confidence: Confidence::Exact,
                activity: Activity::ToolCall {
                    call_id: None,
                    tool: "bash".into(),
                    args_preview: "sleep 100".into(),
                    status: crate::activity::ToolStatus::Done,
                    result: None,
                },
            })
            .unwrap();
            assert_eq!(idle_nudge_grace(&record), Some(IdleNudgeGrace::Abandoned));
            record.events_path = home.join("resume-dir");
            std::fs::create_dir(&record.events_path).unwrap();
            assert_eq!(idle_nudge_finish_resumed(&record), None);
            assert_eq!(idle_nudge_grace(&record), None);
        }
    }

    #[test]
    fn idle_recovery_retries_only_once_until_new_input() {
        {
            let cfg = SessionConfig {
                finish_refused_idle_ms: Some(60_000),
                ..SessionConfig::default()
            };
            let mut record = worker("codex");
            let call = |ts_ms| Event::Activity {
                ts_ms,
                turn_id: None,
                source: "test".into(),
                confidence: Confidence::Exact,
                activity: Activity::ToolCall {
                    call_id: None,
                    tool: "exec".into(),
                    args_preview: "tm finish --handoff h.md".into(),
                    status: crate::activity::ToolStatus::Done,
                    result: None,
                },
            };
            let rows = vec![call(1_000_500)];
            let now = 1_000_600 + 60_000;
            assert_eq!(
                choose_finish_refused(&record, &cfg, now, &rows, false),
                None
            );
            record.finish_refusal = Some(session::FinishRefusal {
                at_ms: 1_000_600,
                reason: "session idle-codex still owns open tasks".into(),
            });
            assert_eq!(
                choose_finish_refused(&record, &cfg, now, &rows, false),
                Some(IdleAction::FinishRefused)
            );
            assert!(finish_refused_text(&record).contains("still owns open tasks"));
            assert_eq!(choose_finish_refused(&record, &cfg, now, &rows, true), None);
            let mut told = rows.clone();
            told.push(Event::Action {
                ts_ms: now,
                action: SessionActionKind::Send,
                actor: ActionActor::system("idle_maintenance"),
                cause: ActionCause::IdleTimeout {
                    idle_duration_ms: 0,
                },
                detail: Some(serde_json::json!({
                    "idle_maintenance": "finish_refused",
                    "input_epoch_ms": 1_000_500,
                    "delivered": true,
                })),
            });
            assert_eq!(
                choose_finish_refused(&record, &cfg, now, &told, false),
                None
            );
            let mut worked = rows.clone();
            worked.push(call(1_000_700));
            assert_eq!(
                choose_finish_refused(&record, &cfg, now + 100, &worked, false),
                None
            );
        }

        {
            let record = worker("claude");
            let cfg = fleet_cfg();
            let epoch = record.started_at_ms + 60_000;
            let started = epoch + 1_000;
            // a context continuation opens a turn whose only rows are the
            // continuation prompts themselves; the native request never runs.
            let rows = vec![
                Event::Send {
                    ts_ms: epoch,
                    text: "continue your work".into(),
                    enter: true,
                    attachment_ids: Vec::new(),
                    message_id: None,
                    actor: None,
                },
                Event::TurnStart {
                    ts_ms: started,
                    turn_id: "turn-stalled".into(),
                    native_turn_id: None,
                    trigger: crate::events::TurnTrigger::Resume,
                    source: "test".into(),
                },
                Event::Activity {
                    ts_ms: started + 1_000,
                    turn_id: None,
                    source: "test".into(),
                    confidence: Confidence::Exact,
                    activity: Activity::UserMessage {
                        text: "This session is being continued from a previous conversation".into(),
                        session_id: None,
                        message_id: None,
                    },
                },
            ];
            // below the nudge window the turn may still be starting.
            assert_eq!(
                choose_stalled_turn(&record, &cfg, started + 29 * 60_000, &rows, false),
                None
            );
            let due = started + 31 * 60_000;
            assert_eq!(
                choose_stalled_turn(&record, &cfg, due, &rows, false),
                Some(IdleAction::StalledTurn)
            );
            // unread mail pokes through its own path, and the default config
            // keeps idle maintenance off.
            assert_eq!(choose_stalled_turn(&record, &cfg, due, &rows, true), None);
            assert_eq!(
                choose_stalled_turn(&record, &SessionConfig::default(), due, &rows, false),
                None
            );
            // any real activity after the turn opened means it is running.
            let mut worked = rows.clone();
            worked.push(assistant(started + 5_000, "on it"));
            assert_eq!(
                choose_stalled_turn(&record, &cfg, due, &worked, false),
                None
            );
            // a poke after the turn opened restarts the clock.
            let mut poked = rows.clone();
            poked.push(Event::Send {
                ts_ms: due - 60_000,
                text: "still there?".into(),
                enter: true,
                attachment_ids: Vec::new(),
                message_id: None,
                actor: None,
            });
            assert_eq!(choose_stalled_turn(&record, &cfg, due, &poked, false), None);
            // a closed turn is the other choosers' business.
            let mut closed = rows.clone();
            closed.push(Event::TurnEnd {
                ts_ms: started + 5_000,
                turn_id: "turn-stalled".into(),
                status: crate::events::TurnStatus::Completed,
                source: "test".into(),
                error: None,
            });
            assert_eq!(
                choose_stalled_turn(&record, &cfg, due, &closed, false),
                None
            );
            // one delivered continue spends the epoch.
            let real_epoch = input_epoch(&record, &rows);
            let mut told = rows.clone();
            told.push(Event::Action {
                ts_ms: due,
                action: SessionActionKind::Send,
                actor: ActionActor::system("idle_maintenance"),
                cause: ActionCause::IdleTimeout {
                    idle_duration_ms: 31 * 60_000,
                },
                detail: Some(serde_json::json!({
                    "idle_maintenance": "stalled_turn",
                    "input_epoch_ms": real_epoch,
                    "delivered": true,
                })),
            });
            assert_eq!(
                choose_stalled_turn(&record, &cfg, due + 60 * 60_000, &told, false),
                None
            );
        }
    }
}
