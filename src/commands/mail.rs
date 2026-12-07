//! `tm show mail`, read the durable pending-message queue.
//!
//! Every held `send` (busy turn, pending question, unsubmitted human input,
//! still-starting harness) becomes a durable file under
//! `<scope>/mailbox/<session>/`, and the recipient's wrapper consumes it into
//! `consumed/` only once submission is proven. Until this command existed the
//! queue had no reader: a message could sit undelivered for a session's entire
//! life while its sender was told it was "stored durably and will be delivered
//! after the current turn", and nothing anywhere would say otherwise. On
//! 2026-07-24 that hid 4011 stranded messages.
//!
//! Default view is what is actually actionable — pending mail for live
//! sessions. `--all` includes exited recipients, whose mail will never be
//! delivered by anything.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::{mailbox, paths, session};

#[derive(Debug, Clone)]
pub struct MailRequest {
    /// Inspect one recipient instead of summarizing every mailbox.
    pub session: Option<String>,
    /// Include recipients that are no longer live.
    pub all: bool,
    pub json: bool,
    /// Single-recipient view only: include messages already submitted to the
    /// recipient (kept under `consumed/` as evidence) alongside the pending
    /// queue, so a watcher can tell a reply the parent already received from
    /// one it has not.
    pub history: bool,
}

#[derive(Serialize)]
struct QueuedMessage {
    seq: u64,
    from: String,
    ts_ms: u64,
    age_ms: u64,
    /// True once the message was submitted to the recipient's input. The
    /// durable file is kept as evidence, so delivered mail is visible here
    /// rather than vanishing the moment it lands.
    consumed: bool,
    /// True when this read was the delivery: the recipient ran it on its own
    /// queue, so the message was consumed here and will not be injected again.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pulled: bool,
    /// Set when the recipient throttles and this message is waiting out its
    /// coalescing window rather than the recipient's readiness.
    #[serde(skip_serializing_if = "Option::is_none")]
    deliver_after_ms: Option<u64>,
    /// Set when the idle nudge exhausted its delivery attempts for this
    /// message without an acknowledgement. The mail stays pending
    /// (`consumed: false`) but will not be retried — this names that instead
    /// of leaving it silent.
    #[serde(skip_serializing_if = "Option::is_none")]
    delivery_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivery_attempts: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivery_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    client_message_id: Option<String>,
    body: String,
}

#[derive(Serialize)]
struct Mailbox {
    session: String,
    scope: String,
    live: bool,
    /// `None` when no session record survives for the recipient.
    state: Option<String>,
    pending: usize,
    delivered: usize,
    /// Pending messages the nudge gave up on after its delivery attempts.
    /// They stay in the mailbox for inspection but will not be retried.
    undeliverable: usize,
    oldest_age_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    messages: Option<Vec<QueuedMessage>>,
}

pub fn run(mut request: MailRequest) -> Result<i32> {
    let now = crate::events::now_ms();
    if let Some(session) = request.session.as_mut() {
        *session = session::resolve_id(session).unwrap_or_else(|_| session.clone());
    }
    // a session reading its own queue is the delivery: the bodies print here,
    // so the idle nudge must not inject them again as queued user turns.
    // json and history are machine and debugging reads (reply watchers run
    // them inside the waiting session); they stay read-only.
    let pull = !request.json
        && !request.history
        && request.session.is_some()
        && request.session.as_deref() == crate::authorization::current_session().as_deref();
    let mut boxes = collect(&request, now, pull)?;
    boxes.sort_by_key(|one| std::cmp::Reverse(one.oldest_age_ms));

    if request.json {
        println!("{}", serde_json::to_string_pretty(&boxes)?);
        return Ok(0);
    }

    if boxes.is_empty() {
        if request.session.is_some() {
            println!("no pending mail");
        } else if request.all {
            println!("no pending mail in any mailbox");
        } else {
            println!("no pending mail for live sessions (use --all to include exited ones)");
        }
        return Ok(0);
    }

    if let Some(one) = boxes.first()
        && request.session.is_some()
    {
        let delivered = if one.delivered > 0 {
            format!(", {} already delivered", one.delivered)
        } else {
            String::new()
        };
        let undeliverable = if one.undeliverable > 0 {
            format!(", {} undeliverable", one.undeliverable)
        } else {
            String::new()
        };
        println!(
            "{} ({}) — {} pending{delivered}{undeliverable}, {} live",
            one.session,
            one.scope,
            one.pending,
            if one.live {
                "session is"
            } else {
                "SESSION NOT"
            }
        );
        for message in one.messages.iter().flatten() {
            let scheduled = match message.deliver_after_ms {
                Some(crate::mailbox::NEXT_WAKE) => {
                    " (held until the next human or service wake)".to_string()
                }
                Some(at) if at > now => format!(
                    " — held for this session's message throttle, delivered in {}",
                    crate::commands::format_age(at.saturating_sub(now))
                ),
                _ => String::new(),
            };
            let state = if message.pulled {
                " — consumed by this read, will not be delivered again"
            } else if message.consumed {
                " — delivered"
            } else {
                ""
            };
            let exhausted = match (&message.delivery_status, &message.delivery_reason) {
                (Some(status), reason) if status == "undeliverable" => {
                    let reason = reason.as_deref().unwrap_or("delivery attempts exhausted");
                    format!(" — UNDELIVERABLE: {reason}")
                }
                _ => String::new(),
            };
            let receipt = message
                .client_message_id
                .as_ref()
                .map_or(String::new(), |id| format!(" [{id}]"));
            println!(
                "\n  #{} from {} ({} ago){receipt}{state}{scheduled}{exhausted}\n    {}",
                message.seq,
                message.from,
                crate::commands::format_age(message.age_ms),
                message.body.replace('\n', "\n    ")
            );
        }
        return Ok(0);
    }

    println!(
        "{:<12}{:<26}{:<9}{:<9}OLDEST",
        "SESSION", "SCOPE", "PENDING", "LIVE"
    );
    let mut stranded = 0usize;
    let mut undeliverable = 0usize;
    for one in &boxes {
        if !one.live {
            stranded += one.pending;
        }
        undeliverable += one.undeliverable;
        println!(
            "{:<12}{:<26}{:<9}{:<9}{}",
            one.session,
            one.scope,
            one.pending,
            if one.live {
                "yes".to_string()
            } else {
                one.state.clone().unwrap_or_else(|| "gone".to_string())
            },
            crate::commands::format_age(one.oldest_age_ms)
        );
    }
    if stranded > 0 {
        println!(
            "\n{stranded} message(s) are queued for sessions that are no longer live — nothing will deliver them."
        );
    }
    if undeliverable > 0 {
        println!(
            "\n{undeliverable} message(s) exhausted delivery attempts and will not be retried — inspect with: tm show mail <session>"
        );
    }
    println!("\nread one mailbox: tm show mail <session>");
    Ok(0)
}

/// Gather pending mail. Reads the mailbox tree directly rather than the daemon
/// so it still answers when the daemon is the thing under suspicion.
///
/// `pull` consumes the recipient's pending mail through the same step as
/// `tm session inbox throttle <self> --flush` before listing it; rows an in-flight idle nudge
/// already claimed stay pending for that nudge to deliver once.
fn collect(request: &MailRequest, now: u64, pull: bool) -> Result<Vec<Mailbox>> {
    // recipient -> record, for liveness and the scope a session actually ran in
    let mut records: BTreeMap<String, session::SessionRecord> = BTreeMap::new();
    if let Some(id) = request.session.as_deref() {
        if let Ok(record) = session::load_record(id) {
            records.insert(id.to_string(), record);
        }
    } else {
        let filter = session::ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: true,
        };
        for record in session::list_records(filter).unwrap_or_default() {
            records.insert(record.id.clone(), record);
        }
    }

    let scopes_dir = paths::scopes_dir()?;
    let mut out = Vec::new();
    let entries =
        std::fs::read_dir(&scopes_dir).with_context(|| format!("read {}", scopes_dir.display()))?;
    for scope_entry in entries.flatten() {
        let scope = scope_entry.file_name().to_string_lossy().to_string();
        let mailbox_root = scope_entry.path().join("mailbox");
        let recipients = match std::fs::read_dir(&mailbox_root) {
            Ok(recipients) => recipients,
            Err(_) => continue,
        };
        for recipient in recipients.flatten() {
            let id = recipient.file_name().to_string_lossy().to_string();
            if let Some(wanted) = request.session.as_deref()
                && wanted != id
            {
                continue;
            }
            let pulled = if pull {
                mailbox::release_and_consume_unclaimed(&scope, &id)?.0
            } else {
                Vec::new()
            };
            let pulled_seqs: std::collections::HashSet<u64> =
                pulled.iter().map(|message| message.seq).collect();
            let unread = mailbox::read_unread(&scope, &id).unwrap_or_default();
            // history is a single-recipient debugging view: the summary stays
            // pending-only so fleet-wide polling never pays for evidence.
            let visible = if request.history && request.session.is_some() {
                mailbox::read_all(&scope, &id).unwrap_or_default()
            } else {
                let mut rows = pulled;
                rows.extend(unread.iter().cloned());
                rows.sort_by_key(|message| message.seq);
                rows
            };
            if visible.is_empty() {
                continue;
            }
            let record = records.get(&id);
            let live = record.is_some_and(session::is_record_live);
            if !live && !request.all && request.session.is_none() {
                continue;
            }
            let pending_seqs: std::collections::HashSet<u64> =
                unread.iter().map(|message| message.seq).collect();
            // exhausted rows the nudge will not retry. filtered to still-pending:
            // a self-flush may have consumed exhausted mail through another
            // channel, and consumed rows read as delivered, never undeliverable.
            let marker = mailbox::read_undeliverable(&scope, &id).unwrap_or(None);
            let exhausted: std::collections::HashSet<u64> = marker
                .as_ref()
                .map(|marker| {
                    marker
                        .exhausted_seqs()
                        .into_iter()
                        .filter(|seq| pending_seqs.contains(seq))
                        .collect()
                })
                .unwrap_or_default();
            let oldest_age_ms = unread
                .iter()
                .map(|message| now.saturating_sub(message.ts_ms))
                .max()
                .unwrap_or(0);
            let messages = request.session.is_some().then(|| {
                visible
                    .iter()
                    .map(|message| {
                        let exhausted =
                            pending_seqs.contains(&message.seq) && exhausted.contains(&message.seq);
                        let (delivery_status, delivery_attempts, delivery_reason) = if exhausted {
                            (
                                Some("undeliverable".to_string()),
                                marker.as_ref().map(|marker| marker.attempts),
                                marker.as_ref().map(|marker| marker.reason.clone()),
                            )
                        } else {
                            (None, None, None)
                        };
                        QueuedMessage {
                            seq: message.seq,
                            from: message.from.clone(),
                            ts_ms: message.ts_ms,
                            age_ms: now.saturating_sub(message.ts_ms),
                            consumed: !pending_seqs.contains(&message.seq),
                            pulled: pulled_seqs.contains(&message.seq),
                            deliver_after_ms: message.deliver_after_ms,
                            delivery_status,
                            delivery_attempts,
                            delivery_reason,
                            client_message_id: message.client_message_id.clone(),
                            body: message.body.clone(),
                        }
                    })
                    .collect()
            });
            out.push(Mailbox {
                session: id,
                scope: scope.clone(),
                live,
                state: record.map(|record| record.state.as_str().to_string()),
                pending: unread.len(),
                delivered: visible.len().saturating_sub(unread.len()),
                undeliverable: exhausted.len(),
                oldest_age_ms,
                messages,
            });
        }
    }
    Ok(out)
}
