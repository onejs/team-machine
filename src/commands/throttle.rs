//! `tm session inbox throttle` sets an explicit window for automated messages. The idle
//! mailbox nudge delivers messages sharing a deadline in a single turn.
//! Verified human messages arrive immediately. Unset sessions use the inbox
//! policy described in `docs/message-throttle.md`.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{mailbox, session};

#[derive(Debug, Clone)]
pub struct ThrottleRequest {
    /// Session id, slug, or alias whose inbox is being configured (defaults to `$TM_SESSION`).
    pub session: Option<String>,
    /// Turn coalescing on at this window (`5m`). `None` leaves it unchanged.
    pub interval: Option<String>,
    /// Turn coalescing off and release anything already queued.
    pub off: bool,
    /// Deliver the queued window now instead of waiting for it to close.
    pub flush: bool,
    pub json: bool,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ThrottleStatus {
    session: String,
    throttled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    interval_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    release: Option<crate::config_engine::InboxRelease>,
    #[serde(default)]
    waiting_for_wake: bool,
    /// Messages waiting in the open window.
    queued: usize,
    /// When the open window closes, if one is open.
    #[serde(skip_serializing_if = "Option::is_none")]
    deliver_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    flushed: Option<usize>,
    /// Rows an in-flight idle nudge already claimed: left pending for it to
    /// submit once, so they are neither printed here nor counted as flushed.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(default)]
    in_flight: Option<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[serde(default)]
    delivered: Vec<QueuedMessage>,
}

#[derive(Deserialize, Serialize)]
struct QueuedMessage {
    seq: u64,
    from: String,
    ts_ms: u64,
    body: String,
}

pub fn run(request: ThrottleRequest) -> Result<i32> {
    if request.off && request.interval.is_some() {
        anyhow::bail!("--off and --interval set opposite things; pass one");
    }
    let interval_ms = request
        .interval
        .as_deref()
        .map(|value| {
            crate::timeutil::parse_duration_ms(value)
                .with_context(|| format!("--interval `{value}`"))
        })
        .transpose()?;
    let target = match request
        .session
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(value) => value.to_string(),
        None => crate::authorization::current_session()
            .context("no session given and TM_SESSION is not set; pass a session id or slug")?,
    };
    let id = session::resolve_id(&target).unwrap_or(target);
    // an old id names the agent; the control lands on its current run.
    let id = crate::succession::current(&id)?;
    let self_flush =
        request.flush && crate::authorization::current_session().as_deref() == Some(id.as_str());
    // route through the daemon even for local sessions so Zero reprojects
    // `chat_controls.throttle_ms` and the GUI Throttle chip updates at once.
    let client = crate::commands::federated::DaemonClient::load_for_session(&id)?;
    let status: ThrottleStatus = client.post_json(
        &crate::commands::federated::session_path(&id, "throttle"),
        &serde_json::json!({ "interval_ms": interval_ms, "off": request.off, "flush": request.flush }),
    )?;
    print_status(
        &status,
        request.json,
        self_flush && !status.delivered.is_empty(),
    )
}

pub(crate) fn apply(
    id: &str,
    interval_ms: Option<u64>,
    off: bool,
    flush: bool,
    self_flush: bool,
) -> Result<ThrottleStatus> {
    if off && interval_ms.is_some() {
        anyhow::bail!("--off and --interval set opposite things; pass one");
    }
    if interval_ms == Some(0) {
        anyhow::bail!("--interval must be greater than zero; use --off to turn it off");
    }
    let record =
        session::load_record(id).with_context(|| format!("no session record for `{id}`"))?;
    let requested = interval_ms.or(off.then_some(0));
    let inbox = if requested.is_none() {
        crate::delivery::configured_inbox(&record)?
    } else {
        None
    };
    if let Some(ms) = requested {
        session::mutate_record(id, |record| -> Result<()> {
            if record.chat_controls.throttle_ms != Some(ms) && ms > 0 && !flush {
                mailbox::reschedule_pending(
                    &record.scope,
                    id,
                    Some(
                        crate::events::now_ms()
                            .saturating_add(ms)
                            .min(mailbox::NEXT_WAKE - 1),
                    ),
                )?;
            }
            record.set_chat_controls(session::ChatControls {
                throttle_ms: Some(ms),
                next_wake: false,
                ..record.chat_controls
            })?;
            record.throttle_interval_ms = (ms > 0).then_some(ms);
            Ok(())
        })
        .with_context(|| format!("update throttle for {id}"))??;
    }
    // releasing closes the window; only the recipient's local CLI may consume it.
    let release = flush || off;
    let self_flush = flush && self_flush;

    let mut flushed = None;
    let mut delivered = Vec::new();
    let mut in_flight = 0;
    if release {
        if self_flush {
            // Consuming here skips the client-row delivery receipt the wrapper
            // writes when the nudge submits a batch. That receipt only matters
            // to an app holding an optimistic row for the message, and no such
            // row can exist in a throttled queue: a message from the app or the
            // phone is a human's, so it is `SendOrigin::Direct` and was never
            // queued in the first place. The ids on the mail here belong to
            // agent `tm send` invocations, which mint one per run and have no
            // client listening for it.
            //
            // The release and the consume happen under one recipient lock, and
            // rows the idle nudge already claimed for its in-flight batch are
            // left for it: releasing then reading then consuming as separate
            // steps let a nudge snapshot slip between them, so the same bodies
            // were both injected as a prompt and printed here.
            let (consumed, skipped) = mailbox::release_and_consume_unclaimed(&record.scope, id)?;
            for message in consumed {
                delivered.push(QueuedMessage {
                    seq: message.seq,
                    from: message.from,
                    ts_ms: message.ts_ms,
                    body: message.body,
                });
            }
            in_flight = skipped;
            flushed = Some(delivered.len());
        } else {
            flushed = Some(mailbox::release_pending(&record.scope, id)?);
        }
    }

    let unread = mailbox::read_unread(&record.scope, id)?;
    let now = crate::events::now_ms();
    let deliver_at_ms = unread
        .iter()
        .filter_map(|message| message.deliver_after_ms)
        .filter(|deadline| *deadline > now && *deadline != crate::mailbox::NEXT_WAKE)
        .max();
    let interval = requested
        .or(record.chat_controls.throttle_ms)
        .or(inbox.as_ref().map(|inbox| inbox.interval))
        .or(record.throttle_interval_ms)
        .filter(|ms| *ms > 0);

    let status = ThrottleStatus {
        session: id.to_string(),
        throttled: interval.is_some(),
        interval_ms: interval,
        release: inbox.map(|inbox| inbox.release),
        waiting_for_wake: unread
            .iter()
            .any(|message| message.deliver_after_ms == Some(crate::mailbox::NEXT_WAKE)),
        queued: unread.len(),
        deliver_at_ms,
        flushed,
        in_flight: (in_flight > 0).then_some(in_flight),
        delivered,
    };

    Ok(status)
}

fn print_status(status: &ThrottleStatus, json: bool, self_flush: bool) -> Result<i32> {
    let id = &status.session;
    let now = crate::events::now_ms();
    if json {
        println!("{}", serde_json::to_string_pretty(&status)?);
        return Ok(0);
    }

    for message in &status.delivered {
        println!(
            "\n#{} from {} ({} ago)\n    {}",
            message.seq,
            crate::control::team_machine_source_ref(&message.from),
            crate::commands::format_age(now.saturating_sub(message.ts_ms)),
            message.body.replace('\n', "\n    ")
        );
    }
    if !status.delivered.is_empty() {
        println!();
    }
    match status.flushed {
        Some(0) | None => {}
        Some(count) if self_flush => println!(
            "{id}: pulled {count} queued message(s); they are consumed and will not be delivered again"
        ),
        Some(count) => println!(
            "{id}: released {count} queued message(s); its next idle or errored moment delivers them as one message"
        ),
    }
    if let Some(left) = status.in_flight {
        println!(
            "{id}: {left} message(s) already claimed by this session's live nudge; left for it to deliver once"
        );
    }
    match status.interval_ms {
        Some(ms) => {
            if status.release == Some(crate::config_engine::InboxRelease::NextWake) {
                println!(
                    "{id}: configured inbox holds all agent mail until its next human or service wake (interval {})",
                    crate::commands::format_age(ms)
                );
            } else {
                println!(
                    "{id}: inbound AGENT messages coalesce into one delivery per {}",
                    crate::commands::format_age(ms)
                );
            }
            println!("     human messages are immediate");
            match (status.queued, status.deliver_at_ms) {
                (0, _) => println!("     nothing queued"),
                (queued, _) if status.waiting_for_wake => {
                    println!("     {queued} queued until the next wake")
                }
                (queued, Some(at)) => println!(
                    "     {queued} queued, delivered in {} (at {})",
                    crate::commands::format_age(at.saturating_sub(now)),
                    crate::timeutil::format_timestamp_utc(at)
                ),
                // pending, but with no window left to wait out: either the
                // window was released, or these are messages held for one of
                // the ordinary safety reasons rather than for the throttle.
                (queued, None) => println!(
                    "     {queued} queued and due now, delivered at this session's next idle or errored moment"
                ),
            }
            println!("     pull it early with: tm session inbox throttle {id} --flush");
        }
        None => println!("{id}: not throttled — every message is delivered as it arrives"),
    }
    Ok(0)
}
