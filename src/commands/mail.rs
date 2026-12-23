//! `tm show mail`: the durable pending-message queue. every held `send` becomes a durable file under `<scope>/mailbox/<session>/`, and the recipient's wrapper consumes it into `consumed/` only once submission is proven. the default view is actionable mail for live sessions; `--all` includes exited recipients, whose mail nothing will deliver.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::{mailbox, paths, session};

#[derive(Debug, Clone)]
pub struct MailRequest {
    pub session: Option<String>,
    pub all: bool,
    pub json: bool,
    pub history: bool,
}

#[derive(Serialize)]
struct QueuedMessage {
    seq: u64,
    from: String,
    ts_ms: u64,
    age_ms: u64,
    consumed: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pulled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    deliver_after_ms: Option<u64>,
    /// the idle nudge exhausted its delivery attempts without an acknowledgement; the mail stays pending but will not be retried.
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
    state: Option<String>,
    pending: usize,
    delivered: usize,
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
    // a session reading its own queue is the delivery: bodies print here, so the idle nudge must not inject them again. json and history are machine and debugging reads and stay read-only.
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

/// reads the mailbox tree directly, not the daemon, so it still answers when the daemon is under suspicion. `pull` consumes the recipient's pending mail like `tm session inbox throttle <self> --flush` before listing; rows an in-flight idle nudge already claimed stay pending for it.
fn collect(request: &MailRequest, now: u64, pull: bool) -> Result<Vec<Mailbox>> {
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
        // one recipient is one lookup in each scope, never a listing of every mailbox there.
        let recipients: Vec<String> = match request.session.as_deref() {
            Some(wanted) => Some(wanted)
                .filter(|id| std::path::Path::new(id).file_name() == Some(id.as_ref()))
                .filter(|id| mailbox_root.join(id).is_dir())
                .map(str::to_string)
                .into_iter()
                .collect(),
            None => match std::fs::read_dir(&mailbox_root) {
                Ok(recipients) => recipients
                    .flatten()
                    .map(|recipient| recipient.file_name().to_string_lossy().to_string())
                    .collect(),
                Err(_) => continue,
            },
        };
        for id in recipients {
            let pulled = if pull {
                mailbox::release_and_consume_unclaimed(&scope, &id)?.0
            } else {
                Vec::new()
            };
            let pulled_seqs: std::collections::HashSet<u64> =
                pulled.iter().map(|message| message.seq).collect();
            let unread = mailbox::read_unread(&scope, &id).unwrap_or_default();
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
            // exhausted rows the nudge will not retry, filtered to still-pending: a self-flush may have consumed them through another channel, and consumed rows read as delivered.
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
