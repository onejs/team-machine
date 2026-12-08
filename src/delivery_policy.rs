use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config_engine::InboxRelease;
use crate::delivery::{SendOrigin, SendPriority};
use crate::session::SessionRecord;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MailDeliveryAction {
    Immediate,
    Throttle,
    NextWake,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MailDeliveryDecision {
    pub action: MailDeliveryAction,
    #[serde(default)]
    pub interval_ms: Option<u64>,
    #[serde(default)]
    #[allow(dead_code)]
    pub reason: Option<String>,
}

#[derive(Serialize)]
struct InboxSnapshot {
    interval_ms: u64,
    release: &'static str,
}

#[derive(Serialize)]
struct RecipientState<'a> {
    id: &'a str,
    slug: Option<&'a str>,
    agent: Option<&'a str>,
    model: Option<&'a str>,
    effort: Option<&'a str>,
    state: &'a str,
    parent_id: Option<&'a str>,
    human_launched: bool,
    chat_throttle_ms: Option<u64>,
    throttle_interval_ms: Option<u64>,
    configured_inbox: Option<InboxSnapshot>,
    any_turn_seen: bool,
    queued: usize,
    active_child_models: Vec<String>,
}

#[derive(Serialize)]
struct SenderState<'a> {
    origin: &'static str,
    source: Option<&'a str>,
    id: Option<String>,
    slug: Option<String>,
    agent: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    is_ancestor: bool,
    in_reply_window: bool,
}

#[derive(Serialize)]
struct MailDeliveryState<'a> {
    now_ms: u64,
    recipient: RecipientState<'a>,
    sender: SenderState<'a>,
}

#[derive(Serialize)]
struct MailDeliveryRequest<'a> {
    operation: &'static str,
    priority: SendPriority,
    automated: bool,
    body_prefix: &'a str,
}

fn body_prefix(body: &str) -> &str {
    let trimmed = body.trim_start();
    let end = trimmed
        .char_indices()
        .nth(64)
        .map(|(index, _)| index)
        .unwrap_or(trimmed.len());
    &trimmed[..end]
}

fn active_child_models(parent_id: &str) -> Vec<String> {
    let Ok(records) = crate::session::list_stored_live_records(crate::session::ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    }) else {
        return Vec::new();
    };
    records
        .into_iter()
        .filter(|child| {
            child.parent_id.as_deref() == Some(parent_id) && crate::session::is_record_live(child)
        })
        .filter_map(|child| child.model)
        .collect()
}

/// Ask `rules/mail-delivery.ts` how an automated message reaches `record`.
pub(crate) fn evaluate(
    record: &SessionRecord,
    origin: SendOrigin,
    source: Option<&str>,
    priority: SendPriority,
    automated: bool,
    body: &str,
) -> Result<Option<MailDeliveryDecision>> {
    if !automated {
        return Ok(None);
    }
    evaluate_rule(record, origin, source, priority, automated, body).map(Some)
}

#[allow(clippy::too_many_arguments)]
fn evaluate_rule(
    record: &SessionRecord,
    origin: SendOrigin,
    source: Option<&str>,
    priority: SendPriority,
    automated: bool,
    body: &str,
) -> Result<MailDeliveryDecision> {
    let configured_inbox = crate::delivery::agent_inbox(record)?
        .filter(|inbox| inbox.interval > 0)
        .map(|inbox| InboxSnapshot {
            interval_ms: inbox.interval,
            release: match inbox.release {
                InboxRelease::Interval => "interval",
                InboxRelease::NextWake => "next_wake",
            },
        });
    let queued = crate::mailbox::read_unread(&record.scope, &record.id)
        .map(|rows| rows.len())
        .unwrap_or(0);
    let source_id = source
        .map(|value| value.split('@').next().unwrap_or(value))
        .filter(|value| !value.is_empty());
    let sender_record = source_id.and_then(|id| crate::session::load_record(id).ok());
    let is_ancestor = source.is_some_and(|src| crate::delivery::is_downward_mail(record, src));
    let in_reply_window = source
        .and_then(|src| crate::delivery::is_reply_to_recent_send(record, src).ok())
        .unwrap_or(false);

    let state = MailDeliveryState {
        now_ms: crate::events::now_ms(),
        recipient: RecipientState {
            id: &record.id,
            slug: record.slug.as_deref(),
            agent: record.agent.as_deref(),
            model: record.model.as_deref(),
            effort: record.effort.as_deref(),
            state: record.state.as_str(),
            parent_id: record.parent_id.as_deref(),
            human_launched: crate::authorization::human_launched(record),
            chat_throttle_ms: record.chat_controls.throttle_ms,
            throttle_interval_ms: crate::delivery::policy_throttle_interval_ms(record)?,
            configured_inbox,
            any_turn_seen: crate::events::any_turn_seen(&record.events_path),
            queued,
            active_child_models: active_child_models(&record.id),
        },
        sender: SenderState {
            origin: match origin {
                SendOrigin::Agent => "agent",
                SendOrigin::Direct => "direct",
            },
            source,
            id: sender_record.as_ref().map(|row| row.id.clone()),
            slug: sender_record.as_ref().and_then(|row| row.slug.clone()),
            agent: sender_record.as_ref().and_then(|row| row.agent.clone()),
            model: sender_record.as_ref().and_then(|row| row.model.clone()),
            effort: sender_record.as_ref().and_then(|row| row.effort.clone()),
            is_ancestor,
            in_reply_window,
        },
    };
    let request = MailDeliveryRequest {
        operation: "mail_delivery",
        priority,
        automated,
        body_prefix: body_prefix(body),
    };
    crate::policy_command::decide("mail-delivery", &state, &request)
}
