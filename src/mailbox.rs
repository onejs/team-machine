//! Agent-to-agent mailbox (roles.md §3).
//!
//! A file-drop transport modeled on ClawTeam's `Transport` file fallback:
//! one JSON message per file under
//! `~/.team-machine/scopes/<scope>/mailbox/<agent-id>/<seq>.json`, written
//! atomically (write-then-rename). Once submitted, the file moves atomically
//! to `consumed/<seq>.json`: delivery is durable across daemon/session restarts
//! while the original message remains available as evidence.
//!
//! This is the internal durable store behind a few paths — a `send` held back
//! because the target is offline or has unsubmitted human input, a `handoff` record,
//! and policy `message` actions. It is not a public CLI surface (`mail` was
//! retired); delivery writes only the durable file, and a non-polling recipient
//! is surfaced its mail by the idle nudge (`pty.rs`), never by surprise.
//!
//! A message can also carry a delivery deadline (`deliver_after_ms`). That is
//! how `tm session inbox throttle` works: an agent's send to a throttled inbox is stamped
//! with the close of the current coalescing window, every send arriving inside
//! that window is stamped with the same deadline, and the idle nudge delivers
//! everything due in one submitted prompt. Throttling therefore adds no
//! delivery path of its own — it is a timestamp on the queue that already
//! existed, read by the nudge that already coalesced.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::paths;

// an inbox released by a wake has no clock deadline. keeping it at the end
// of the existing deadline order lets release and ride-along use one queue,
// including wrappers that were launched before next-wake policy was installed.
pub(crate) const NEXT_WAKE: u64 = u64::MAX;

/// How close to its deadline a held row may be and still count as held when
/// [`claim_ride_along`] decides whether a prompt may carry the queue; a row
/// inside this margin belongs to the idle nudge about to submit it.
pub(crate) const RIDE_ALONG_MARGIN_MS: u64 = 5_000;

/// One delivered message.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Message {
    /// Monotonic per-recipient sequence (1-based).
    pub seq: u64,
    /// Sender — a session id, or `cli` / `user` for human-sent mail.
    pub from: String,
    /// sender slug captured from the canonical record at acceptance, for display only.
    /// old durable mail may have no surviving verified slug.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_slug: Option<String>,
    /// Recipient agent id (a session id).
    pub to: String,
    pub ts_ms: u64,
    pub body: String,
    /// The optimistic-row identity the sending client minted, for mail that is
    /// a held send. A send the daemon could not inject is durable mail, and the
    /// idle nudge submits it minutes later; without carrying the identity here
    /// there is nothing left to tell that client its message finally landed.
    /// Absent for ordinary agent-to-agent mail and handoffs, which draw no such
    /// row, and for messages written before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_message_id: Option<String>,
    /// Earliest wall-clock ms at which this message may be submitted. `None`
    /// (the default, and every message written before throttling existed)
    /// means "as soon as the recipient is ready".
    ///
    /// Deadlines are non-decreasing across seq: a new message either joins the
    /// open window (same deadline as the pending messages ahead of it) or opens
    /// a later one, and [`release_pending`] only ever clears earlier deadlines.
    /// So the due messages are always a prefix of the queue, which is what lets
    /// the nudge deliver a contiguous batch and consume it with one seq.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver_after_ms: Option<u64>,
}

impl Message {
    pub(crate) fn is_human(&self) -> bool {
        self.from == "user"
    }

    /// Whether this message may be submitted now.
    pub fn is_due(&self, now_ms: u64) -> bool {
        self.deliver_after_ms.is_none_or(|at| now_ms >= at)
    }
}

/// Default cap on how many chars of a mail body we inline into a live
/// recipient's nudge. The durable file always holds the full message, so only
/// unusually large messages are capped here when injected into the prompt.
pub const INLINE_PREVIEW_LIMIT: usize = 8000;

/// Truncate `body` to `limit` chars for inlining into a recipient's input,
/// preserving its newlines (the nudge rides a bracketed-paste payload, so
/// multi-line content lands as one prompt without submitting early). Returns
/// the (possibly truncated) text and whether it was truncated.
pub fn truncate_preview(body: &str, limit: usize) -> (String, bool) {
    if body.chars().count() > limit {
        let head: String = body.chars().take(limit).collect();
        (format!("{}…", head.trim_end()), true)
    } else {
        (body.to_string(), false)
    }
}

pub(crate) fn recipient_dirs(scope: &str) -> Result<Vec<String>> {
    let root = paths::scope_dir(scope)?.join("mailbox");
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("read {}", root.display())),
    };
    let mut recipients = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && let Ok(name) = entry.file_name().into_string()
            && sanitize(&name) == name
        {
            recipients.push(name);
        }
    }
    Ok(recipients)
}

fn mailbox_dir(scope: &str, agent_id: &str) -> Result<PathBuf> {
    Ok(paths::scope_dir(scope)?
        .join("mailbox")
        .join(sanitize(agent_id)))
}

fn paused_dir(scope: &str, agent_id: &str) -> Result<PathBuf> {
    Ok(mailbox_dir(scope, agent_id)?.join("paused"))
}

fn consumed_dir(scope: &str, agent_id: &str) -> Result<PathBuf> {
    Ok(mailbox_dir(scope, agent_id)?.join("consumed"))
}

/// Serialize sequence allocation for one recipient's mailbox.
///
/// `deliver` writes `pending/{seq}.json` and `deliver_consumed` writes
/// `consumed/{seq}.json`, but both pick `seq` from the same `last_seq` over
/// both directories: the read-then-claim is not atomic, so a live injection
/// racing a held/offline delivery could both claim the same number in the two
/// different directories. A shared number must name one message: a duplicate
/// wedges seq consumption ("mail consume collision"), leaving the held
/// message pending and re-injected on every idle nudge. One advisory lock per
/// recipient closes the window across threads and processes.
fn seq_lock(scope: &str, agent_id: &str) -> Result<crate::session_id::FileLock> {
    crate::session_id::FileLock::acquire(&mailbox_dir(scope, agent_id)?.join(".seq.lock"))
}

/// Sanitize an agent id for use as a path segment (defensive — session
/// ids are already `[A-Za-z0-9-]`, but mail can be addressed by alias).
fn sanitize(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The highest message seq currently in the recipient's mailbox.
fn last_seq(scope: &str, agent_id: &str) -> Result<u64> {
    let dir = mailbox_dir(scope, agent_id)?;
    let mut max = 0;
    // a withdrawn row keeps its number, or an idle nudge's older snapshot
    // could claim a different message under it.
    for scan_dir in [
        &dir,
        &dir.join("consumed"),
        &dir.join("paused"),
        &dir.join("withdrawn"),
    ] {
        let entries = match fs::read_dir(scan_dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(err).with_context(|| format!("read {}", scan_dir.display()));
            }
        };
        for entry in entries.flatten() {
            if let Some(seq) = message_seq(&entry.path()) {
                max = max.max(seq);
            }
        }
    }
    Ok(max)
}

fn message_seq(path: &std::path::Path) -> Option<u64> {
    if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
        return None;
    }
    path.file_stem()?.to_str()?.parse::<u64>().ok()
}

/// Terminal control sequences carry no meaning in a mail body and do not
/// survive a paste: Claude drops them from its record of the prompt, so a body
/// that kept them (a scheduled command's colored build output) never matched
/// its own delivery. The nudge re-pasted it, parked every later row, including
/// a human's inbox answer, behind it until the retries ran out, and then left
/// the row undeliverable (s189842, rows 1, 3, 4 and 35). The stored body is
/// stripped when it is written so a long-lived wrapper that predates the nudge's
/// own stripping still pastes text that matches what Claude records; the nudge
/// strips again for rows stored before this.
pub(crate) fn strip_terminal_controls(text: &str) -> std::borrow::Cow<'_, str> {
    static CONTROL_SEQUENCE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b")
            .expect("terminal control sequence regex")
    });
    CONTROL_SEQUENCE.replace_all(text, "")
}

/// durable session-origin mail uses the same coalescing rule as a live send.
#[derive(Deserialize, Serialize)]
#[serde(untagged)]
pub(crate) enum SessionMailDelivery {
    Note { task: String },
    Mail(Message),
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NoticeDelivery {
    #[default]
    Normal,
    Routine,
    NextWake,
}

pub(crate) fn hold_notice(
    record: &crate::session::SessionRecord,
    from: &str,
    body: &str,
    client_message_id: Option<&str>,
    notice: NoticeDelivery,
) -> Result<Option<Message>> {
    if !crate::tasks::board::is_blocker(body, None)
        && match notice {
            NoticeDelivery::Normal => false,
            NoticeDelivery::Routine => crate::delivery::holds_routine_notices(record)?,
            NoticeDelivery::NextWake => true,
        }
    {
        return deliver_session_inbox(
            record,
            from,
            body,
            client_message_id,
            false,
            Some(NEXT_WAKE),
        )
        .map(Some);
    }
    Ok(None)
}

pub(crate) fn queue_chat_automation(
    id: &str,
    from: &str,
    from_slug: Option<&str>,
    body: &str,
    client_message_id: Option<&str>,
    interval_override: Option<u64>,
) -> Result<Option<crate::delivery::SendDelivery>> {
    use crate::delivery::SendDelivery;
    crate::session::with_record_lock(id, || {
        let record = crate::session::load_record_readonly(id)?;
        if record.state == crate::state::State::Exited || !crate::session::is_record_live(&record) {
            return Ok(None);
        }
        let Some(interval) = interval_override
            .or(record.chat_controls.throttle_ms)
            .filter(|ms| *ms > 0)
        else {
            return Ok(None);
        };
        if crate::pause::is_paused(&record)? {
            hold_paused(&record.scope, from, id, body, client_message_id, from_slug)?;
            return Ok(Some(SendDelivery::Paused {
                reason: "the session is paused".to_string(),
            }));
        }
        let (message, window_size) =
            write_chat_automation(&record, interval, from, from_slug, body, client_message_id)?;
        Ok(Some(SendDelivery::Throttled {
            reason: format!(
                "it collects automated messages for {}",
                crate::commands::format_age(interval)
            ),
            deliver_at_ms: message.deliver_after_ms,
            window_size,
        }))
    })?
}

fn write_chat_automation(
    record: &crate::session::SessionRecord,
    interval: u64,
    from: &str,
    from_slug: Option<&str>,
    body: &str,
    client_message_id: Option<&str>,
) -> Result<(Message, usize)> {
    let _guard = seq_lock(&record.scope, &record.id)?;
    let pending = read_unread(&record.scope, &record.id)?;
    let now = crate::events::now_ms();
    let deadline = window_deadline(&pending, now, interval, None)
        .unwrap_or_else(|| now.saturating_add(interval).min(NEXT_WAKE - 1));
    let message = write_pending_locked(
        &record.scope,
        from,
        &record.id,
        body,
        client_message_id,
        Some(deadline),
        from_slug,
        false,
    )?;
    let count = pending
        .iter()
        .filter(|row| row.deliver_after_ms == message.deliver_after_ms && row.seq != message.seq)
        .count();
    Ok((message, count + 1))
}

pub(crate) fn deliver_session_mail(
    record: &crate::session::SessionRecord,
    from: &str,
    body: &str,
    client_message_id: Option<&str>,
    notice: NoticeDelivery,
) -> Result<SessionMailDelivery> {
    if let Some(message) = hold_notice(record, from, body, client_message_id, notice)? {
        return Ok(SessionMailDelivery::Mail(message));
    }
    let bypass_window = crate::tasks::board::is_blocker(body, client_message_id);
    if crate::tasks::board::is_finish_notice(client_message_id) {
        let slug = crate::control::team_machine_source_slug(from);
        if let Some(task) = crate::tasks::board::route_finish_notice(
            record,
            from,
            slug.as_deref(),
            body,
            client_message_id,
        )? {
            return Ok(SessionMailDelivery::Note { task });
        }
    }
    deliver_session_inbox(record, from, body, client_message_id, bypass_window, None)
        .map(SessionMailDelivery::Mail)
}

fn deliver_session_inbox(
    record: &crate::session::SessionRecord,
    from: &str,
    body: &str,
    client_message_id: Option<&str>,
    bypass_window: bool,
    hold_until: Option<u64>,
) -> Result<Message> {
    crate::session::with_record_lock(&record.id, || {
        let record = crate::session::load_record_readonly(&record.id)?;
        if crate::pause::is_paused(&record)? {
            let slug = crate::control::team_machine_source_slug(from);
            return hold_paused(
                &record.scope,
                from,
                &record.id,
                body,
                client_message_id,
                slug.as_deref(),
            );
        }
        let policy_decision = if hold_until.is_none() {
            crate::delivery_policy::evaluate(
                &record,
                crate::delivery::SendOrigin::Agent,
                Some(from),
                if bypass_window {
                    crate::delivery::SendPriority::Priority
                } else {
                    crate::delivery::SendPriority::Regular
                },
                true,
                body,
            )?
        } else {
            None
        };
        if let Some(decision) = policy_decision.as_ref() {
            match decision.action {
                crate::delivery_policy::MailDeliveryAction::Immediate => {
                    release_pending(&record.scope, &record.id)?;
                    return deliver(
                        &record.scope,
                        from,
                        &record.id,
                        body,
                        client_message_id,
                        None,
                    );
                }
                crate::delivery_policy::MailDeliveryAction::Throttle
                    if record.chat_controls.throttle_ms.is_some_and(|ms| ms > 0) =>
                {
                    let interval = decision
                        .interval_ms
                        .or(record.chat_controls.throttle_ms)
                        .unwrap_or(0);
                    if interval > 0 {
                        let slug = crate::control::team_machine_source_slug(from);
                        return write_chat_automation(
                            &record,
                            interval,
                            from,
                            slug.as_deref(),
                            body,
                            client_message_id,
                        )
                        .map(|(message, _)| message);
                    }
                }
                _ => {}
            }
        } else if hold_until.is_none()
            && let Some(interval) = record.chat_controls.throttle_ms.filter(|ms| *ms > 0)
        {
            let slug = crate::control::team_machine_source_slug(from);
            return write_chat_automation(
                &record,
                interval,
                from,
                slug.as_deref(),
                body,
                client_message_id,
            )
            .map(|(message, _)| message);
        }
        let deadline = match hold_until {
            Some(at) => Some(at),
            None if policy_decision.is_some() => crate::delivery::throttle_window_for_decision(
                &record,
                policy_decision.as_ref().unwrap(),
            )?
            .map(|window| window.deliver_at_ms),
            None if bypass_window => None,
            None => crate::delivery::throttle_window(
                &record,
                crate::delivery::SendOrigin::Agent,
                Some(from),
            )?
            .map(|window| window.deliver_at_ms),
        };
        if deadline.is_none() {
            release_pending(&record.scope, &record.id)?;
        }
        deliver(
            &record.scope,
            from,
            &record.id,
            body,
            client_message_id,
            deadline,
        )
    })?
}

/// Write a message into the recipient's mailbox (atomic, append-only).
/// Returns the stored message with its assigned seq.
///
/// Concurrency-safe: the final `{seq}.json` path is claimed create-exclusive,
/// so two senders racing `last_seq + 1` can never overwrite each other — the
/// loser advances to the next free seq. Content still lands via temp+rename
/// (over the claimed placeholder) so readers never see a torn message. A
/// caller that reports "queued" must only do so when this returns `Ok`.
///
/// `deliver_after_ms` is the scheduled-delivery deadline described on
/// [`Message::deliver_after_ms`]. Pass `None` for anything that should reach
/// the recipient as soon as it is ready; only a throttled inbox stamps one, and
/// only [`window_deadline`] should compute it.
pub fn deliver(
    scope: &str,
    from: &str,
    to: &str,
    body: &str,
    client_message_id: Option<&str>,
    deliver_after_ms: Option<u64>,
) -> Result<Message> {
    let slug = crate::control::team_machine_source_slug(from);
    deliver_with_sender_slug(
        scope,
        from,
        to,
        body,
        client_message_id,
        deliver_after_ms,
        slug.as_deref(),
    )
}

pub(crate) fn deliver_with_sender_slug(
    scope: &str,
    from: &str,
    to: &str,
    body: &str,
    client_message_id: Option<&str>,
    deliver_after_ms: Option<u64>,
    from_slug: Option<&str>,
) -> Result<Message> {
    write_pending(
        scope,
        from,
        to,
        body,
        client_message_id,
        deliver_after_ms,
        from_slug,
        false,
    )
}

/// Store mail for a paused recipient in its held directory, where nothing
/// submits it until the recipient resumes.
pub(crate) fn hold_paused(
    scope: &str,
    from: &str,
    to: &str,
    body: &str,
    client_message_id: Option<&str>,
    from_slug: Option<&str>,
) -> Result<Message> {
    write_pending(
        scope,
        from,
        to,
        body,
        client_message_id,
        None,
        from_slug,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn write_pending(
    scope: &str,
    from: &str,
    to: &str,
    body: &str,
    client_message_id: Option<&str>,
    deliver_after_ms: Option<u64>,
    from_slug: Option<&str>,
    held: bool,
) -> Result<Message> {
    let _seq_guard = seq_lock(scope, to)?;
    write_pending_locked(
        scope,
        from,
        to,
        body,
        client_message_id,
        deliver_after_ms,
        from_slug,
        held,
    )
}

/// Queue a person's held send, returning how many rows now wait. One
/// recipient-lock transition, so concurrent holds cannot leave deadlines out
/// of order and a retry of the same row finds it already queued.
pub(crate) fn deliver_held(
    scope: &str,
    from: &str,
    to: &str,
    body: &str,
    client_message_id: Option<&str>,
    deliver_after_ms: u64,
) -> Result<usize> {
    let _seq_guard = seq_lock(scope, to)?;
    let dir = mailbox_dir(scope, to)?;
    let pending = read_dir_messages(&dir)?;
    if client_message_id.is_some()
        && pending
            .iter()
            .any(|(_, message)| message.client_message_id.as_deref() == client_message_id)
    {
        return Ok(pending.len());
    }
    let slug = crate::control::team_machine_source_slug(from);
    write_pending_locked(
        scope,
        from,
        to,
        body,
        client_message_id,
        Some(deliver_after_ms),
        slug.as_deref(),
        false,
    )?;
    order_deadlines_locked(&dir)?;
    Ok(pending.len() + 1)
}

#[allow(clippy::too_many_arguments)]
fn write_pending_locked(
    scope: &str,
    from: &str,
    to: &str,
    body: &str,
    client_message_id: Option<&str>,
    deliver_after_ms: Option<u64>,
    from_slug: Option<&str>,
    held: bool,
) -> Result<Message> {
    // a keyed delivery is idempotent: a sender that could not tell whether
    // its first attempt landed (a federated ack timeout) retries with the same
    // key, and the recipient reads it once.
    if let Some(key) = client_message_id
        && let Some(existing) = read_all(scope, to)?
            .into_iter()
            .chain(read_paused(scope, to)?)
            .find(|message| message.client_message_id.as_deref() == Some(key))
    {
        return Ok(existing);
    }
    let dir = if held {
        paused_dir(scope, to)?
    } else {
        mailbox_dir(scope, to)?
    };
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let mut seq = last_seq(scope, to)? + 1;
    for _ in 0..10_000 {
        let path = dir.join(format!("{seq:06}.json"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_claim) => {
                let message = Message {
                    seq,
                    from: from.to_string(),
                    from_slug: from_slug.map(str::to_string),
                    to: to.to_string(),
                    ts_ms: crate::events::now_ms(),
                    body: strip_terminal_controls(body).into_owned(),
                    client_message_id: client_message_id.map(str::to_string),
                    deliver_after_ms,
                };
                let tmp = dir.join(format!(".{seq:06}.json.tmp-{}", std::process::id()));
                let json = serde_json::to_vec_pretty(&message).context("serialize message")?;
                fs::write(&tmp, json).with_context(|| format!("write {}", tmp.display()))?;
                fs::rename(&tmp, &path)
                    .with_context(|| format!("rename into {}", path.display()))?;
                if !held && deliver_after_ms.is_some() {
                    order_deadlines_locked(&dir)?;
                }
                return Ok(message);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                seq += 1;
            }
            Err(err) => {
                return Err(err).with_context(|| format!("claim {}", path.display()));
            }
        }
    }
    anyhow::bail!("could not claim a mailbox seq for {to} after 10000 attempts")
}

/// Write an already-delivered (live-injected) message into the recipient's
/// consumed mailbox directory (atomic, append-only).
///
/// Because the message reached the recipient's input directly (mid-turn or idle
/// injection), it lands directly in `consumed/` as durable evidence without
/// ever appearing in `pending/`. This ensures:
/// 1. The idle nudge never double-delivers it.
/// 2. `read_unread` never sees it.
/// 3. `read_all` and `tm show mail --history` see it as `consumed: true`.
/// 4. `watch-agent-reply.sh` sees the new monotonic seq and recognizes the reply.
pub fn deliver_consumed(
    scope: &str,
    from: &str,
    to: &str,
    body: &str,
    client_message_id: Option<&str>,
) -> Result<Message> {
    let slug = crate::control::team_machine_source_slug(from);
    deliver_consumed_with_sender_slug(scope, from, to, body, client_message_id, slug.as_deref())
}

pub(crate) fn deliver_consumed_with_sender_slug(
    scope: &str,
    from: &str,
    to: &str,
    body: &str,
    client_message_id: Option<&str>,
    from_slug: Option<&str>,
) -> Result<Message> {
    let _seq_guard = seq_lock(scope, to)?;
    if let Some(key) = client_message_id
        && let Some(existing) = read_all(scope, to)?
            .into_iter()
            .find(|message| message.client_message_id.as_deref() == Some(key))
    {
        // the same identity held earlier and delivered live now: the held row
        // would be written to the recipient a second time by the idle nudge or
        // printed by a self-flush, so it is consumed with this delivery. a
        // row a live nudge has claimed is the nudge's to consume when the
        // harness acknowledges it.
        let claimed = read_nudge_claim_locked(scope, to)?
            .map(|claim| {
                if claim.seqs.is_empty() {
                    existing.seq <= claim.through_seq
                } else {
                    claim.seqs.contains(&existing.seq)
                }
            })
            .unwrap_or(false);
        if !claimed {
            consume_seqs_locked(scope, to, &[existing.seq])?;
        }
        return Ok(existing);
    }
    let pending_dir = mailbox_dir(scope, to)?;
    let dir = consumed_dir(scope, to)?;
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let mut seq = last_seq(scope, to)? + 1;
    for _ in 0..10_000 {
        let path = dir.join(format!("{seq:06}.json"));
        let pending_path = pending_dir.join(format!("{seq:06}.json"));
        if pending_path.exists() {
            seq += 1;
            continue;
        }
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_claim) => {
                let message = Message {
                    seq,
                    from: from.to_string(),
                    from_slug: from_slug.map(str::to_string),
                    to: to.to_string(),
                    ts_ms: crate::events::now_ms(),
                    body: body.to_string(),
                    client_message_id: client_message_id.map(str::to_string),
                    deliver_after_ms: None,
                };
                let tmp = dir.join(format!(".{seq:06}.json.tmp-{}", std::process::id()));
                let json = serde_json::to_vec_pretty(&message).context("serialize message")?;
                fs::write(&tmp, json).with_context(|| format!("write {}", tmp.display()))?;
                // direct mail has already landed: its receipt and debounce
                // edge share one instant, independent of serialization time.
                fs::OpenOptions::new()
                    .write(true)
                    .open(&tmp)
                    .and_then(|file| {
                        file.set_modified(
                            std::time::UNIX_EPOCH + std::time::Duration::from_millis(message.ts_ms),
                        )
                    })
                    .with_context(|| format!("stamp delivery time on {}", tmp.display()))?;
                fs::rename(&tmp, &path)
                    .with_context(|| format!("rename into {}", path.display()))?;
                return Ok(message);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                seq += 1;
            }
            Err(err) => {
                return Err(err).with_context(|| format!("claim {}", path.display()));
            }
        }
    }
    anyhow::bail!("could not claim a consumed mailbox seq for {to} after 10000 attempts")
}

fn read_dir_messages(dir: &std::path::Path) -> Result<Vec<(PathBuf, Message)>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err).with_context(|| format!("read {}", dir.display())),
    };
    let mut messages = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if message_seq(&path).is_none() {
            continue;
        }
        let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        if let Ok(message) = serde_json::from_slice::<Message>(&bytes) {
            messages.push((path, message));
        }
    }
    messages.sort_by_key(|(_, message)| message.seq);
    Ok(messages)
}

/// Every message retained as evidence, consumed or pending, ordered by seq.
pub fn read_all(scope: &str, agent_id: &str) -> Result<Vec<Message>> {
    let pending = mailbox_dir(scope, agent_id)?;
    let consumed = consumed_dir(scope, agent_id)?;
    let mut messages = read_dir_messages(&pending)?;
    messages.extend(read_dir_messages(&consumed)?);
    messages.sort_by_key(|(_, message)| message.seq);
    Ok(messages.into_iter().map(|(_, message)| message).collect())
}

/// Mail held for a paused recipient, ordered by seq.
pub fn read_paused(scope: &str, agent_id: &str) -> Result<Vec<Message>> {
    Ok(read_dir_messages(&paused_dir(scope, agent_id)?)?
        .into_iter()
        .map(|(_, message)| message)
        .collect())
}

/// Move a row between the pending and held directories, keeping its seq.
/// The caller holds the recipient's lock.
fn move_message(from: &std::path::Path, to_dir: &std::path::Path, message: Message) -> Result<()> {
    fs::create_dir_all(to_dir).with_context(|| format!("create {}", to_dir.display()))?;
    let name = format!("{:06}.json", message.seq);
    let tmp = to_dir.join(format!(".{name}.move-{}", std::process::id()));
    fs::write(
        &tmp,
        serde_json::to_vec_pretty(&message).context("serialize message")?,
    )
    .with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, to_dir.join(&name))
        .with_context(|| format!("rename into {}", to_dir.display()))?;
    fs::remove_file(from).with_context(|| format!("remove {}", from.display()))
}

/// Pausing takes queued automated mail out of the nudge's reach. A person's
/// rows and rows an in-flight nudge has claimed stay where they are.
pub(crate) fn hold_pending_agent_mail(scope: &str, agent_id: &str) -> Result<usize> {
    let _queue_guard = seq_lock(scope, agent_id)?;
    let claimed = claimed_seqs_locked(scope, agent_id)?;
    let held = paused_dir(scope, agent_id)?;
    let mut moved = 0;
    for (path, mut message) in read_dir_messages(&mailbox_dir(scope, agent_id)?)? {
        if claimed.contains(&message.seq)
            || matches!(message.from.as_str(), "user" | "team-machine")
        {
            continue;
        }
        message.deliver_after_ms = None;
        move_message(&path, &held, message)?;
        moved += 1;
    }
    Ok(moved)
}

/// Resume: a backlog of `limit` or fewer rejoins the queue with a deadline of
/// now, so the idle nudge submits them together as one batch even when they
/// carry client ids. A larger backlog stays held for the person. Returns the
/// rows delivered and the rows still held, read under one lock.
pub(crate) fn release_paused(scope: &str, agent_id: &str, limit: usize) -> Result<(usize, usize)> {
    let _queue_guard = seq_lock(scope, agent_id)?;
    let pending = mailbox_dir(scope, agent_id)?;
    let held = read_dir_messages(&paused_dir(scope, agent_id)?)?;
    if held.len() > limit {
        return Ok((0, held.len()));
    }
    let now = crate::events::now_ms();
    let count = held.len();
    for (path, mut message) in held {
        message.deliver_after_ms = Some(now);
        move_message(&path, &pending, message)?;
    }
    Ok((count, 0))
}

/// Hand the held rows to the person: they are marked consumed (kept as
/// evidence) and returned for the app to offer as attachments.
pub(crate) fn take_paused(scope: &str, agent_id: &str) -> Result<Vec<Message>> {
    let _queue_guard = seq_lock(scope, agent_id)?;
    let consumed = consumed_dir(scope, agent_id)?;
    let mut taken = Vec::new();
    for (path, message) in read_dir_messages(&paused_dir(scope, agent_id)?)? {
        move_message(&path, &consumed, message.clone())?;
        taken.push(message);
    }
    Ok(taken)
}

fn claimed_seqs_locked(scope: &str, agent_id: &str) -> Result<Vec<u64>> {
    Ok(read_nudge_claim_locked(scope, agent_id)?
        .map(|claim| {
            if claim.seqs.is_empty() {
                (1..=claim.through_seq).collect()
            } else {
                claim.seqs
            }
        })
        .unwrap_or_default())
}

/// Messages not yet submitted to the recipient, ordered by seq.
pub fn read_unread(scope: &str, agent_id: &str) -> Result<Vec<Message>> {
    let pending = mailbox_dir(scope, agent_id)?;
    Ok(read_dir_messages(&pending)?
        .into_iter()
        .map(|(_, message)| message)
        .collect())
}

/// Atomically mark every pending message through `seq` consumed while keeping
/// the JSON under `consumed/` as durable evidence. A daemon/session restart
/// therefore cannot replay already-submitted mail as a fresh pending batch.
///
/// Returns the messages it consumed, in seq order. Consuming is the moment a
/// held send finally reached the recipient's input, so the caller needs the
/// messages themselves to acknowledge the client rows they came from.
fn consume_through_locked(scope: &str, agent_id: &str, seq: u64) -> Result<Vec<Message>> {
    let pending = mailbox_dir(scope, agent_id)?;
    let messages = read_dir_messages(&pending)?;
    let seqs: Vec<u64> = messages
        .iter()
        .map(|(_, message)| message.seq)
        .filter(|number| *number <= seq)
        .collect();
    consume_seqs_locked(scope, agent_id, &seqs)
}

/// Move exactly the named pending seqs to `consumed/`, keeping the collision
/// check of [`consume_through_locked`]: a seq already consumed with different
/// content bails instead of silently dropping either copy.
fn consume_seqs_locked(scope: &str, agent_id: &str, seqs: &[u64]) -> Result<Vec<Message>> {
    let pending = mailbox_dir(scope, agent_id)?;
    let consumed = consumed_dir(scope, agent_id)?;
    fs::create_dir_all(&consumed).with_context(|| format!("create {}", consumed.display()))?;
    let messages = read_dir_messages(&pending)?;
    let mut consumed_messages = Vec::new();
    for (path, message) in messages {
        if !seqs.contains(&message.seq) {
            continue;
        }
        let destination = consumed.join(
            path.file_name()
                .context("pending mail path has no filename")?,
        );
        if destination.exists() {
            let existing = fs::read(&destination)
                .with_context(|| format!("read {}", destination.display()))?;
            let existing: Message = serde_json::from_slice(&existing)
                .with_context(|| format!("decode {}", destination.display()))?;
            if existing != message {
                anyhow::bail!(
                    "mail consume collision for {} seq {}",
                    agent_id,
                    message.seq
                );
            }
            fs::remove_file(&path).with_context(|| format!("remove {}", path.display()))?;
        } else {
            // the rename keeps the file's mtime, so stamp the consume instant
            // first: a consumed row's mtime is when it reached the recipient,
            // which is what the leading-edge debounce measures from.
            fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .and_then(|file| file.set_modified(std::time::SystemTime::now()))
                .with_context(|| format!("stamp consume time on {}", path.display()))?;
            fs::rename(&path, &destination).with_context(|| {
                format!(
                    "consume mail {} -> {}",
                    path.display(),
                    destination.display()
                )
            })?;
        }
        consumed_messages.push(message);
    }
    Ok(consumed_messages)
}

/// True when the mailbox is empty, or when every unread message is old enough
/// that it should no longer keep an idle detached worker alive. Fresh mail gets
/// a grace window so the idle nudge can wake the recipient; stale mail is not a
/// permanent pin.
pub fn unread_empty_or_stale(
    scope: &str,
    agent_id: &str,
    now_ms: u64,
    stale_after_ms: u64,
) -> Result<bool> {
    Ok(read_unread(scope, agent_id)?
        .iter()
        .all(|message| now_ms.saturating_sub(message.ts_ms) >= stale_after_ms))
}

/// The deadline a message arriving now should carry for a recipient whose
/// inbox coalesces at `interval_ms`, given that recipient's `pending` mail.
///
/// A leading-edge debounce: a message arriving more than `interval_ms` after
/// the last agent delivery (`last_delivery_ms`) is not held at all (`None`).
/// One arriving sooner waits for `last_delivery_ms + interval_ms`, and every
/// message arriving while that window is open joins it and shares its
/// deadline, so the whole window lands in one submitted prompt and costs one
/// turn.
///
/// Pure, over mail the caller already read: resolving a window needs both the
/// deadline and how many messages carry it, and `read_unread` parses every
/// pending file, so deriving both from one read keeps a send to a throttled
/// recipient at one directory scan instead of one per fact.
pub fn window_deadline(
    pending: &[Message],
    now_ms: u64,
    interval_ms: u64,
    last_delivery_ms: Option<u64>,
) -> Option<u64> {
    let scheduled = || {
        pending
            .iter()
            .filter_map(|message| message.deliver_after_ms)
            .filter(|deadline| *deadline != NEXT_WAKE)
    };
    scheduled()
        .filter(|deadline| *deadline > now_ms)
        .max()
        // an earlier row whose deadline has passed but is not yet consumed
        // still holds its place in the queue: a later message shares that
        // (already due) deadline so it drains behind it in seq order instead
        // of being injected ahead of it.
        .or_else(|| scheduled().max())
        .or_else(|| {
            last_delivery_ms
                .map(|last| last.saturating_add(interval_ms))
                .filter(|deadline| *deadline > now_ms)
        })
}

/// When agent mail last reached `agent_id`: the consume time (file mtime) of
/// the newest consumed row from an agent. A live-injected row is stamped with
/// its receipt time, and a queued row is stamped as it moves to `consumed/`, so
/// neither a scheduled deadline nor a late or early consume skews it. This is
/// the leading edge [`window_deadline`] debounces from.
///
/// Consume order is not seq order (a live-injected row can land while an
/// older queued row still waits, and any number of human rows can be consumed
/// after it), so rows are ordered by their consume time itself. The consumed
/// directory is retained evidence and grows unbounded, so only stats are paid
/// for every row; a row's JSON is read only when it was consumed within
/// `horizon_ms` of `now_ms` (older consumes can no longer hold a window) and
/// only until the first agent row, which is the newest by construction.
pub fn last_agent_delivery_ms(
    scope: &str,
    agent_id: &str,
    now_ms: u64,
    horizon_ms: u64,
) -> Result<Option<u64>> {
    let mut recent = consumed_paths_since(scope, agent_id, now_ms.saturating_sub(horizon_ms))?;
    recent.sort_by_key(|(consumed_at, _)| std::cmp::Reverse(*consumed_at));
    for (consumed_at, path) in recent {
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let Ok(message) = serde_json::from_slice::<Message>(&bytes) else {
            continue;
        };
        if crate::delivery::is_agent_mail_sender(&message.from) {
            return Ok(Some(consumed_at));
        }
    }
    Ok(None)
}

fn consumed_paths_since(scope: &str, agent_id: &str, floor: u64) -> Result<Vec<(u64, PathBuf)>> {
    let dir = consumed_dir(scope, agent_id)?;
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err).with_context(|| format!("read {}", dir.display())),
    };
    let mut recent: Vec<(u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if message_seq(&path).is_none() {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) else {
            continue;
        };
        let consumed_at = modified
            .duration_since(std::time::UNIX_EPOCH)
            .context("consumed mail predates the epoch")?
            .as_millis() as u64;
        if consumed_at >= floor {
            recent.push((consumed_at, path));
        }
    }
    Ok(recent)
}

pub(crate) fn read_consumed_since(
    scope: &str,
    agent_id: &str,
    floor: u64,
) -> Result<Vec<(u64, Message)>> {
    let mut messages = Vec::new();
    for (consumed_at, path) in consumed_paths_since(scope, agent_id, floor)? {
        let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        let message =
            serde_json::from_slice(&bytes).with_context(|| format!("decode {}", path.display()))?;
        messages.push((consumed_at, message));
    }
    messages.sort_by_key(|(consumed_at, message): &(u64, Message)| (*consumed_at, message.seq));
    Ok(messages)
}

/// Whether `from` put a message in `to`'s mailbox, pending or consumed,
/// within `window_ms` of `now_ms`. Only rows whose file changed inside the
/// window are read, so the retained history is paid for in stats alone.
pub fn sent_within(scope: &str, to: &str, from: &str, now_ms: u64, window_ms: u64) -> Result<bool> {
    let floor = now_ms.saturating_sub(window_ms);
    let root = mailbox_dir(scope, to)?;
    for dir in [root.clone(), root.join("consumed")] {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err).with_context(|| format!("read {}", dir.display())),
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if message_seq(&path).is_none() {
                continue;
            }
            let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) else {
                continue;
            };
            let modified_ms = modified
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_millis() as u64);
            if modified_ms < floor {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            if serde_json::from_slice::<Message>(&bytes).is_ok_and(|message| {
                message.from == from && message.ts_ms >= floor && message.ts_ms <= now_ms
            }) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Drop the delivery deadline from every pending message, making the whole
/// queue due now. Returns how many messages were released.
///
/// This is the one way a coalescing window is cut short, and it has three
/// callers: `tm session inbox throttle --flush`, turning throttling off, and — most
/// importantly — recording any pending message that carries no deadline of its
/// own. That last one is what keeps a human's message from ever waiting behind
/// throttled mail: the recipient is about to be woken for the immediate
/// message anyway, so the backlog rides the same wake instead of holding it
/// back. It also preserves the "due messages are a prefix" invariant, since a
/// release only ever clears deadlines that are already the earliest ones.
pub fn release_pending(scope: &str, agent_id: &str) -> Result<usize> {
    reschedule_pending(scope, agent_id, None)
}

/// Hand a retired session's queued mail to the run that replaced it.
///
/// Called by the respawn receipt executor once custody settles: mail accepted
/// for the old id is the same agent's work, and the successor is the only run
/// that can still act on it. Each row moves with its body, sender, deadline and
/// message id intact; a row without a message id gets one derived from its
/// source so a replayed transition cannot inject it twice.
pub(crate) fn transfer_pending(
    from_scope: &str,
    from: &str,
    to_scope: &str,
    to: &str,
) -> Result<usize> {
    if from == to {
        return Ok(0);
    }
    let successor_paused = crate::session::load_record(to)
        .ok()
        .and_then(|record| crate::pause::is_paused(&record).ok())
        .unwrap_or(false);
    transfer_pending_with(from_scope, from, |message| {
        deliver_transferred(to_scope, to, successor_paused, message)
    })
}

pub(crate) fn deliver_transferred(
    scope: &str,
    id: &str,
    paused: bool,
    message: &Message,
) -> Result<()> {
    if paused {
        hold_paused(
            scope,
            &message.from,
            id,
            &message.body,
            message.client_message_id.as_deref(),
            message.from_slug.as_deref(),
        )?;
    } else {
        deliver_with_sender_slug(
            scope,
            &message.from,
            id,
            &message.body,
            message.client_message_id.as_deref(),
            message.deliver_after_ms,
            message.from_slug.as_deref(),
        )?;
    }
    Ok(())
}

pub(crate) fn transfer_pending_with(
    from_scope: &str,
    from: &str,
    mut deliver: impl FnMut(&Message) -> Result<()>,
) -> Result<usize> {
    let rows = read_unread(from_scope, from)?;
    let paused = read_paused(from_scope, from)?;
    if rows.is_empty() && paused.is_empty() {
        return Ok(0);
    }
    let marker = mailbox_dir(from_scope, from)?.join("succeeded-by.json");
    let mut moved: Vec<u64> = match std::fs::read(&marker) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            return Err(error).with_context(|| format!("read {}", marker.display()));
        }
    };
    let mut count = 0;
    let all_rows = rows
        .iter()
        .map(|message| (message, false))
        .chain(paused.iter().map(|message| (message, true)));
    for (message, was_paused) in all_rows {
        if moved.contains(&message.seq) {
            continue;
        }
        let mut outgoing = message.clone();
        outgoing
            .client_message_id
            .get_or_insert_with(|| format!("succession:{from}:{}", message.seq));
        deliver(&outgoing)?;
        consume_seqs(from_scope, from, &[message.seq])?;
        if was_paused {
            // consume_seqs only retires the pending directory; retire the
            // held row it just delivered so a later resume cannot resend it.
            let held_path = paused_dir(from_scope, from)?.join(format!("{:06}.json", message.seq));
            if held_path.try_exists()? {
                move_message(
                    &held_path,
                    &consumed_dir(from_scope, from)?,
                    message.clone(),
                )?;
            }
        }
        moved.push(message.seq);
        crate::paths::atomic_write_private(&marker, &serde_json::to_vec(&moved)?)?;
        count += 1;
    }
    Ok(count)
}

// change only scheduled rows; a human or service wake may already have
// released other rows for delivery, and applying policy must leave them due.
pub(crate) fn reschedule_pending(
    scope: &str,
    agent_id: &str,
    deadline: Option<u64>,
) -> Result<usize> {
    // under the recipient's lock, so a release can never rewrite a row back
    // into pending after a ride-along claim or a nudge consumed it.
    let _queue_guard = seq_lock(scope, agent_id)?;
    let dir = mailbox_dir(scope, agent_id)?;
    let messages = read_dir_messages(&dir)?;
    // a person's timed hold is a promise to wake by then; rescheduling the
    // queue never moves past it, which also keeps deadlines non-decreasing.
    let deadline = deadline.map(|deadline| {
        messages
            .iter()
            .filter(|(_, message)| is_person_hold(message))
            .filter_map(|(_, message)| message.deliver_after_ms)
            .fold(deadline, u64::min)
    });
    rewrite_deadlines(&dir, messages, |current| {
        (current != deadline).then_some(deadline)
    })
}

/// Lower any deadline later than one queued behind it, restoring the
/// non-decreasing order the nudge's due prefix relies on. A row only ever
/// moves earlier, never past a promise. Callers hold the recipient's lock.
fn order_deadlines_locked(dir: &Path) -> Result<usize> {
    let messages = read_dir_messages(dir)?;
    let mut earliest_after = u64::MAX;
    let mut lowered = Vec::new();
    for (path, message) in messages.into_iter().rev() {
        let at = message.deliver_after_ms.unwrap_or(0);
        if at > earliest_after {
            lowered.push((path, message, earliest_after));
        } else {
            earliest_after = at;
        }
    }
    let count = lowered.len();
    for (path, message, at) in lowered {
        let target = (at != 0).then_some(at);
        rewrite_deadlines(dir, vec![(path, message)], |_| Some(target))?;
    }
    Ok(count)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Withdrawal {
    Withdrawn,
    /// an idle nudge already snapshotted it for submission.
    InFlight,
    Absent,
}

/// Take a still-waiting send back out of the recipient's queue by the
/// client's row id. Removing one row cannot break the due-prefix invariant.
pub(crate) fn withdraw(scope: &str, agent_id: &str, client_message_id: &str) -> Result<Withdrawal> {
    let _queue_guard = seq_lock(scope, agent_id)?;
    let claimed = claimed_seqs_locked(scope, agent_id)?;
    for dir in [mailbox_dir(scope, agent_id)?, paused_dir(scope, agent_id)?] {
        let found = read_dir_messages(&dir)?
            .into_iter()
            .find(|(_, message)| message.client_message_id.as_deref() == Some(client_message_id));
        let Some((path, message)) = found else {
            continue;
        };
        if claimed.contains(&message.seq) {
            return Ok(Withdrawal::InFlight);
        }
        move_message(
            &path,
            &mailbox_dir(scope, agent_id)?.join("withdrawn"),
            message,
        )?;
        return Ok(Withdrawal::Withdrawn);
    }
    Ok(Withdrawal::Absent)
}

/// Withdraw any non-in-flight pending messages whose `client_message_id`
/// starts with `prefix`. Used when replacing a standing-status ride-along
/// before the agent has taken its next turn.
pub(crate) fn withdraw_prefix(scope: &str, agent_id: &str, prefix: &str) -> Result<usize> {
    let _queue_guard = seq_lock(scope, agent_id)?;
    let claimed = claimed_seqs_locked(scope, agent_id)?;
    let mut count = 0;
    let withdrawn_dir = mailbox_dir(scope, agent_id)?.join("withdrawn");
    for dir in [mailbox_dir(scope, agent_id)?, paused_dir(scope, agent_id)?] {
        for (path, message) in read_dir_messages(&dir)? {
            if !claimed.contains(&message.seq)
                && message
                    .client_message_id
                    .as_deref()
                    .is_some_and(|id| id.starts_with(prefix))
            {
                move_message(&path, &withdrawn_dir, message)?;
                count += 1;
            }
        }
    }
    Ok(count)
}

/// Mail a person's own wake of the session releases: a next-wake backlog, or
/// a person's held send of either kind.
pub(crate) fn wakes_with_the_person(message: &Message) -> bool {
    message.deliver_after_ms == Some(NEXT_WAKE) || is_person_hold(message)
}

/// A send a person held from the app (`SendHold`), as opposed to agent mail.
fn is_person_hold(message: &Message) -> bool {
    message.deliver_after_ms.is_some_and(|at| at != NEXT_WAKE)
        && crate::delivery::is_app_composer_row(message.client_message_id.as_deref())
}

// callers hold the recipient's lock. `next` returns the new deadline for a held
// row, or None to leave it.
fn rewrite_deadlines(
    dir: &Path,
    messages: Vec<(PathBuf, Message)>,
    next: impl Fn(Option<u64>) -> Option<Option<u64>>,
) -> Result<usize> {
    let mut released = 0;
    for (path, mut message) in messages {
        if message.deliver_after_ms.is_none() {
            continue;
        }
        let Some(deadline) = next(message.deliver_after_ms) else {
            continue;
        };
        message.deliver_after_ms = deadline;
        let tmp = dir.join(format!(
            ".{:06}.json.release-{}",
            message.seq,
            std::process::id()
        ));
        let json = serde_json::to_vec_pretty(&message).context("serialize message")?;
        fs::write(&tmp, json).with_context(|| format!("write {}", tmp.display()))?;
        fs::rename(&tmp, &path).with_context(|| format!("rename into {}", path.display()))?;
        released += 1;
    }
    Ok(released)
}

/// An idle nudge's in-flight batch: exactly the seqs it snapshotted and is
/// about to submit (or just submitted, while it waits for the
/// acknowledgement). Rows stay pending until the acknowledgement consumes
/// them, so without this marker a self-flush racing the nudge consumes the
/// same rows and prints bodies the nudge is already delivering — every
/// message twice. The flush reads this under the same recipient lock and
/// leaves claimed rows for the nudge instead.
///
/// The claim names exact seqs, never a prefix: the snapshot already excludes
/// exhausted older rows and not-yet-due mail, and a prefix claim would
/// reintroduce both. `through_seq` remains as the batch's max for logging and
/// for reading claims written before exact seqs existed.
///
/// The claim lives exactly as long as its claimant: age never retires it. A
/// queued native-capture submission can keep its acknowledgement outstanding
/// while the turn runs long past any lease, and expiring the claim mid-flight
/// lets a self-flush consume already-submitted rows for a second delivery.
/// Only a dead claimant releases its rows, and every live exit path (delivery,
/// reopen for retry, undeliverable, unconfirmed, failed injection) clears the
/// claim explicitly.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NudgeClaim {
    pub(crate) through_seq: u64,
    /// Exactly the snapshot seqs the nudge owns. Empty on claims written
    /// before exact seqs existed; readers fall back to `through_seq` then.
    #[serde(default)]
    pub(crate) seqs: Vec<u64>,
    pub(crate) pid: u32,
    /// kernel start time of `pid`, so a recycled pid is a different claimant.
    /// claims written before it existed read as 0 and match no process.
    #[serde(default)]
    pub(crate) pid_started_ms: u64,
    pub(crate) claimed_at_ms: u64,
}

const NUDGE_CLAIM_FILENAME: &str = ".nudge-claim";

fn nudge_claim_path(scope: &str, agent_id: &str) -> Result<PathBuf> {
    Ok(mailbox_dir(scope, agent_id)?.join(NUDGE_CLAIM_FILENAME))
}

#[cfg(unix)]
fn claim_pid_live(pid: u32, started_ms: u64) -> bool {
    // a pid that cannot name a process is dead, not live: casting it to pid_t
    // wraps (u32::MAX becomes -1, which addresses every own process), so the
    // kill probe below succeeds and a dead claimant's rows stay claimed
    // forever. linux ci held a u32::MAX claim live exactly this way.
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    crate::windows::holder_alive(pid, started_ms)
}

#[cfg(not(unix))]
fn claim_pid_live(_pid: u32, _started_ms: u64) -> bool {
    true
}

/// Claim the snapshot the idle nudge is about to submit, so a racing
/// self-flush leaves exactly these rows alone.
///
/// `snapshot_seqs` are the seqs the nudge snapshotted (already filtered past
/// exhausted rows and not-due mail). Re-reads the queue under the recipient's
/// lock and claims only the snapshot rows still pending: an empty return
/// means a self-flush consumed the snapshot first and already printed its
/// bodies to the session, so the caller must submit nothing. Returns the
/// still-pending rows (fresh bodies) when the claim lands. Rows outside the
/// snapshot are never claimed, even when they sit below its max.
pub fn claim_nudge_batch(
    scope: &str,
    agent_id: &str,
    snapshot_seqs: &[u64],
) -> Result<Vec<Message>> {
    let _queue_guard = seq_lock(scope, agent_id)?;
    let dir = mailbox_dir(scope, agent_id)?;
    let fresh: Vec<Message> = read_dir_messages(&dir)?
        .into_iter()
        .filter(|(_, message)| snapshot_seqs.contains(&message.seq))
        .map(|(_, message)| message)
        .collect();
    if fresh.is_empty() {
        return Ok(Vec::new());
    }
    let claim = NudgeClaim {
        through_seq: fresh.iter().map(|message| message.seq).max().unwrap_or(0),
        seqs: fresh.iter().map(|message| message.seq).collect(),
        pid: std::process::id(),
        pid_started_ms: crate::windows::process_started_ms(std::process::id()).unwrap_or(0),
        claimed_at_ms: crate::events::now_ms(),
    };
    let path = nudge_claim_path(scope, agent_id)?;
    fs::create_dir_all(path.parent().with_context(|| "claim path has no parent")?)?;
    let tmp = dir.join(format!(".nudge-claim.tmp-{}", std::process::id()));
    let json = serde_json::to_vec_pretty(&claim).context("serialize nudge claim")?;
    fs::write(&tmp, json).with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, &path).with_context(|| format!("rename into {}", path.display()))?;
    Ok(fresh)
}

/// Drop this session's in-flight claim after its batch resolved — delivered,
/// reopened for retry, or given up on — so a later self-flush can pull the
/// rows again instead of skipping them for the nudge that already let go.
pub fn clear_nudge_claim(scope: &str, agent_id: &str) -> Result<()> {
    let path = nudge_claim_path(scope, agent_id)?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("remove {}", path.display())),
    }
}

fn read_nudge_claim_locked(scope: &str, agent_id: &str) -> Result<Option<NudgeClaim>> {
    let path = nudge_claim_path(scope, agent_id)?;
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("read {}", path.display())),
    };
    let claim: NudgeClaim =
        serde_json::from_slice(&bytes).with_context(|| format!("decode {}", path.display()))?;
    // ownership, not age, ends a claim: the claimant is the live wrapper whose
    // ticker clears every exit path, and a queued native-capture submission
    // can legitimately outlast any lease while its turn runs.
    if !claim_pid_live(claim.pid, claim.pid_started_ms) {
        let _ = fs::remove_file(&path);
        return Ok(None);
    }
    Ok(Some(claim))
}

/// A durable record that the idle nudge gave up on a batch after its delivery
/// attempts went unacknowledged (pty.rs). The mail stays pending — consumption
/// truth is untouched — but inspection (`tm show mail`) names which rows will
/// not be retried and why, instead of leaving them silent. Unlike a nudge
/// claim, exhaustion is permanent, not owned by a live process: a wrapper
/// restart must not re-paste an exhausted batch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Undeliverable {
    pub(crate) through_seq: u64,
    /// Exactly the seqs exhausted. Empty on markers written before exact seqs
    /// existed; readers fall back to `through_seq` then.
    #[serde(default)]
    pub(crate) seqs: Vec<u64>,
    pub(crate) attempts: u32,
    pub(crate) exhausted_at_ms: u64,
    pub(crate) reason: String,
}

impl Undeliverable {
    /// The exhausted seqs, expanding the pre-exact prefix form.
    pub(crate) fn exhausted_seqs(&self) -> Vec<u64> {
        if self.seqs.is_empty() {
            (1..=self.through_seq).collect()
        } else {
            self.seqs.clone()
        }
    }
}

const UNDELIVERABLE_FILENAME: &str = ".undeliverable";

fn undeliverable_path(scope: &str, agent_id: &str) -> Result<PathBuf> {
    Ok(mailbox_dir(scope, agent_id)?.join(UNDELIVERABLE_FILENAME))
}

fn read_undeliverable_locked(scope: &str, agent_id: &str) -> Result<Option<Undeliverable>> {
    let path = undeliverable_path(scope, agent_id)?;
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("read {}", path.display())),
    };
    // a torn marker reads as no marker, never fatal: inspection must not break
    // on it, and the ticker re-records on its next give-up.
    Ok(serde_json::from_slice::<Undeliverable>(&bytes).ok())
}

/// Record that `seqs` exhausted delivery after `attempts` submissions without
/// an acknowledgement. Merges with any existing marker: new batches always sit
/// past the old cutoff, since the ticker filters exhausted rows before
/// snapshotting, so the union only grows.
pub fn record_undeliverable(
    scope: &str,
    agent_id: &str,
    seqs: &[u64],
    attempts: u32,
    reason: &str,
) -> Result<Undeliverable> {
    let _queue_guard = seq_lock(scope, agent_id)?;
    let mut merged: Vec<u64> = read_undeliverable_locked(scope, agent_id)?
        .map(|marker| marker.exhausted_seqs())
        .unwrap_or_default();
    for seq in seqs {
        if !merged.contains(seq) {
            merged.push(*seq);
        }
    }
    merged.sort_unstable();
    let marker = Undeliverable {
        through_seq: merged.iter().max().copied().unwrap_or(0),
        seqs: merged,
        attempts,
        exhausted_at_ms: crate::events::now_ms(),
        reason: reason.to_string(),
    };
    let dir = mailbox_dir(scope, agent_id)?;
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let path = undeliverable_path(scope, agent_id)?;
    let tmp = dir.join(format!(".undeliverable.tmp-{}", std::process::id()));
    let json = serde_json::to_vec_pretty(&marker).context("serialize undeliverable marker")?;
    fs::write(&tmp, json).with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, &path).with_context(|| format!("rename into {}", path.display()))?;
    Ok(marker)
}

/// Read the durable exhaustion marker, if any. Callers filter to still-pending
/// rows: a self-flush may have consumed exhausted mail through another
/// channel, and consumed rows must read as delivered, never undeliverable.
pub fn read_undeliverable(scope: &str, agent_id: &str) -> Result<Option<Undeliverable>> {
    let _queue_guard = seq_lock(scope, agent_id)?;
    read_undeliverable_locked(scope, agent_id)
}

/// Consume exactly the named pending seqs, under the recipient's lock.
/// The acknowledgement counterpart to [`claim_nudge_batch`]: only the nudge's
/// own snapshot resolves, never older rows it excluded or newer rows that
/// arrived after it. Returns the consumed rows with their bodies and client
/// identities intact for delivery receipts.
pub fn consume_seqs(scope: &str, agent_id: &str, seqs: &[u64]) -> Result<Vec<Message>> {
    let _queue_guard = seq_lock(scope, agent_id)?;
    consume_seqs_locked(scope, agent_id, seqs)
}

/// A self-flush's atomic step: release the window and consume everything the
/// idle nudge has not claimed, under one recipient lock.
///
/// Returns the consumed rows (their bodies are what the flush prints) and how
/// many pending rows were left for an in-flight nudge. Claimed rows keep
/// their pending files untouched, so the nudge's acknowledgement still
/// consumes them exactly once; a dead claimant's rows are consumed like the
/// rest. Exclusion is by the claim's exact seqs, so exhausted or not-due rows
/// outside the snapshot stay consumable here instead of hiding behind it.
pub fn release_and_consume_unclaimed(scope: &str, agent_id: &str) -> Result<(Vec<Message>, usize)> {
    let _queue_guard = seq_lock(scope, agent_id)?;
    let claimed: Vec<u64> = read_nudge_claim_locked(scope, agent_id)?
        .map(|claim| {
            if claim.seqs.is_empty() {
                // a claim from before exact seqs existed: its prefix meaning.
                (1..=claim.through_seq).collect()
            } else {
                claim.seqs
            }
        })
        .unwrap_or_default();
    let dir = mailbox_dir(scope, agent_id)?;
    for (path, mut message) in read_dir_messages(&dir)? {
        if message.deliver_after_ms.take().is_none() {
            continue;
        }
        let tmp = dir.join(format!(
            ".{:06}.json.release-{}",
            message.seq,
            std::process::id()
        ));
        let json = serde_json::to_vec_pretty(&message).context("serialize message")?;
        fs::write(&tmp, json).with_context(|| format!("write {}", tmp.display()))?;
        fs::rename(&tmp, &path).with_context(|| format!("rename into {}", path.display()))?;
    }
    let pending = read_dir_messages(&dir)?;
    let mut in_flight = 0;
    let mut take = Vec::new();
    for (_, message) in &pending {
        if claimed.contains(&message.seq) || crate::inbox::answer_has_live_waiter(message) {
            in_flight += 1;
        } else {
            take.push(message.seq);
        }
    }
    let consumed = consume_seqs_locked(scope, agent_id, &take)?;
    Ok((consumed, in_flight))
}

/// Claim the throttled mail that can ride along with a message being
/// injected now, marking it consumed before the injection.
///
/// A session woken for any reason (a wait wake, a human, its parent) is about
/// to pay for a turn anyway, so the agent mail queued for it goes in the same
/// prompt instead of costing a second wake when its window closes. Only a
/// queue that is entirely throttled and not yet due qualifies: due mail
/// belongs to the wrapper's idle nudge, which may be submitting it right now.
/// `margin_ms` keeps that boundary clear of a window about to close.
///
/// The claim happens under the recipient's lock, the same one release and
/// consume take, so a concurrent send, a queue release, or the nudge can never
/// see a claimed row: each message rides exactly one prompt. If the injection
/// then fails, [`restore_claimed`] puts the rows back.
pub fn claim_ride_along(
    scope: &str,
    agent_id: &str,
    now_ms: u64,
    margin_ms: u64,
) -> Result<Vec<Message>> {
    let _queue_guard = seq_lock(scope, agent_id)?;
    let unread = read_unread(scope, agent_id)?;
    let Some(through) = unread.iter().map(|message| message.seq).max() else {
        return Ok(Vec::new());
    };
    let all_held = unread.iter().all(|message| {
        message
            .deliver_after_ms
            .is_some_and(|at| at > now_ms + margin_ms)
    });
    if !all_held {
        return Ok(Vec::new());
    }
    // a person's held send has its own row in the app, which only a delivery
    // of its own confirms. the wake releases it to the idle nudge instead, so
    // it lands as its own prompt once this turn ends.
    let person_rows: Vec<u64> = unread
        .iter()
        .filter(|message| {
            message.is_human()
                || crate::delivery::is_app_composer_row(message.client_message_id.as_deref())
        })
        .map(|message| message.seq)
        .collect();
    if person_rows.is_empty() {
        return consume_through_locked(scope, agent_id, through);
    }
    let dir = mailbox_dir(scope, agent_id)?;
    let messages = read_dir_messages(&dir)?
        .into_iter()
        .filter(|(_, message)| person_rows.contains(&message.seq))
        .collect();
    rewrite_deadlines(&dir, messages, |_| Some(None))?;
    let riders: Vec<u64> = unread
        .iter()
        .map(|message| message.seq)
        .filter(|seq| !person_rows.contains(seq))
        .collect();
    consume_seqs_locked(scope, agent_id, &riders)
}

/// Return claimed ride-along rows to pending after the injection they were
/// meant to ride did not land. A row someone else has since rewritten is left
/// alone.
pub fn restore_claimed(scope: &str, agent_id: &str, claimed: &[Message]) -> Result<()> {
    let _queue_guard = seq_lock(scope, agent_id)?;
    let pending = mailbox_dir(scope, agent_id)?;
    let consumed = consumed_dir(scope, agent_id)?;
    for message in claimed {
        let name = format!("{:06}.json", message.seq);
        let (from, to) = (consumed.join(&name), pending.join(&name));
        if from.exists() && !to.exists() {
            fs::rename(&from, &to)
                .with_context(|| format!("restore {} -> {}", from.display(), to.display()))?;
        }
    }
    // a person's row the claim released is due now; restored riders ahead
    // of it must not keep the later deadlines that would hide it.
    order_deadlines_locked(&pending)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_home<T>(f: impl FnOnce() -> T) -> T {
        crate::test_env::with_temp_team_machine_home(|_| f())
    }

    #[test]
    fn held_mail_is_claimed_and_delivered_once() {
        // colored scheduled-command output is stored without its escape sequences
        // so a wrapper that does not strip them at paste time still sees its own
        // delivery acknowledged (s189842).
        {
            with_home(|| {
                let stored = deliver(
                    "scope",
                    "ab-from",
                    "ab-color",
                    "\x1b[33mwarn\x1b[0m \x1b]0;title\x07done",
                    None,
                    None,
                )
                .unwrap();
                assert_eq!(stored.body, "warn done");
                assert_eq!(
                    read_unread("scope", "ab-color").unwrap()[0].body,
                    "warn done"
                );
            });
        }

        // a send held under a client identity and later delivered live under the
        // same identity must not stay pending: the idle nudge would write it to
        // the recipient a second time. a row a live nudge has claimed is left for
        // that nudge's acknowledgement, and a different identity is untouched.
        {
            with_home(|| {
                hold_paused(
                    "scope",
                    "ab-from",
                    "ab-old",
                    "held body",
                    Some("id-paused"),
                    None,
                )
                .unwrap();
                deliver(
                    "scope",
                    "ab-from",
                    "ab-old",
                    "pending body",
                    Some("id-pending"),
                    None,
                )
                .unwrap();
                let moved = transfer_pending("scope", "ab-old", "scope", "ab-new").unwrap();
                assert_eq!(moved, 2);
                let bodies: Vec<String> = read_unread("scope", "ab-new")
                    .unwrap()
                    .into_iter()
                    .map(|message| message.body)
                    .collect();
                assert!(
                    bodies.iter().any(|b| b == "held body"),
                    "paused mail moved: {bodies:?}"
                );
                assert!(
                    bodies.iter().any(|b| b == "pending body"),
                    "pending mail moved: {bodies:?}"
                );
                assert!(
                    read_paused("scope", "ab-old").unwrap().is_empty(),
                    "held row retired"
                );
                assert_eq!(
                    transfer_pending("scope", "ab-old", "scope", "ab-new").unwrap(),
                    0,
                    "replay moves nothing twice"
                );
            });
        }

        {
            with_home(|| {
                let first =
                    deliver("scope", "p1", "r1", "done", Some("finish:p1:7"), None).unwrap();
                let retry =
                    deliver("scope", "p1", "r1", "done", Some("finish:p1:7"), None).unwrap();
                assert_eq!(retry.seq, first.seq);
                assert_eq!(read_unread("scope", "r1").unwrap().len(), 1);

                consume_seqs("scope", "r1", &[first.seq]).unwrap();
                deliver("scope", "p1", "r1", "done", Some("finish:p1:7"), None).unwrap();
                assert!(read_unread("scope", "r1").unwrap().is_empty());

                // a new finish mark is a new notice.
                deliver("scope", "p1", "r1", "done again", Some("finish:p1:9"), None).unwrap();
                assert_eq!(read_unread("scope", "r1").unwrap().len(), 1);
            });
        }

        {
            with_home(|| {
                let now = crate::events::now_ms();
                let deadline = now + 15 * 60_000;
                assert!(
                    claim_ride_along("scope", "ab-lane", now, 5_000)
                        .unwrap()
                        .is_empty()
                );

                deliver("scope", "ab-w1", "ab-lane", "report", None, Some(deadline)).unwrap();
                deliver("scope", "ab-w2", "ab-lane", "ack", None, Some(deadline)).unwrap();

                // inside the margin before the window closes, the nudge owns it.
                assert!(
                    claim_ride_along("scope", "ab-lane", deadline - 1_000, 5_000)
                        .unwrap()
                        .is_empty()
                );

                let riders = claim_ride_along("scope", "ab-lane", now, 5_000).unwrap();
                assert_eq!(
                    riders.iter().map(|m| m.body.as_str()).collect::<Vec<_>>(),
                    ["report", "ack"]
                );
                // claimed rows are gone from the queue: a second send, a release,
                // or the nudge cannot deliver them again.
                assert!(read_unread("scope", "ab-lane").unwrap().is_empty());
                assert!(
                    claim_ride_along("scope", "ab-lane", now, 5_000)
                        .unwrap()
                        .is_empty()
                );
                assert_eq!(release_pending("scope", "ab-lane").unwrap(), 0);

                // an injection that did not land puts them back, still throttled.
                restore_claimed("scope", "ab-lane", &riders).unwrap();
                let back = read_unread("scope", "ab-lane").unwrap();
                assert_eq!(back.len(), 2);
                assert!(back.iter().all(|m| m.deliver_after_ms == Some(deadline)));

                // once anything in the queue is due now, none of it rides along.
                deliver(
                    "scope",
                    "ab-w3",
                    "ab-lane",
                    "held for a question",
                    None,
                    None,
                )
                .unwrap();
                assert!(
                    claim_ride_along("scope", "ab-lane", now, 5_000)
                        .unwrap()
                        .is_empty()
                );
            });
        }

        {
            with_home(|| {
                let person = "local:ab-held:1:1";
                deliver(
                    "scope",
                    "ab-peer",
                    "ab-held",
                    "agent report",
                    None,
                    Some(NEXT_WAKE),
                )
                .unwrap();
                let now = crate::events::now_ms();
                // a later hold queued first, then an earlier one: order holds.
                deliver_held("scope", "user", "ab-held", "later", None, now + 900_000).unwrap();
                let deadline = now + 600_000;
                deliver_held(
                    "scope",
                    "team-machine",
                    "ab-held",
                    "sooner",
                    Some(person),
                    deadline,
                )
                .unwrap();
                // a retry of the same row finds it queued.
                assert_eq!(
                    deliver_held(
                        "scope",
                        "team-machine",
                        "ab-held",
                        "sooner",
                        Some(person),
                        deadline
                    )
                    .unwrap(),
                    3
                );
                // a next-wake policy reapplied never pushes the queue past the hold.
                reschedule_pending("scope", "ab-held", Some(NEXT_WAKE)).unwrap();
                let unread = read_unread("scope", "ab-held").unwrap();
                assert!(unread.iter().all(|m| m.deliver_after_ms == Some(deadline)));

                // a wake carries the agent mail and hands the person's sends to
                // the idle nudge as due mail of their own; if the wake fails, the
                // restored rider is due too rather than hiding them.
                let riders = claim_ride_along("scope", "ab-held", now, 0).unwrap();
                assert_eq!(riders.len(), 1);
                assert_eq!(riders[0].body, "agent report");
                restore_claimed("scope", "ab-held", &riders).unwrap();
                let unread = read_unread("scope", "ab-held").unwrap();
                assert_eq!(unread.len(), 3);
                assert!(unread.iter().all(|m| m.is_due(now)));

                // the person takes one back; its number is never handed out again.
                assert_eq!(
                    withdraw("scope", "ab-held", person).unwrap(),
                    Withdrawal::Withdrawn
                );
                assert_eq!(
                    withdraw("scope", "ab-held", person).unwrap(),
                    Withdrawal::Absent
                );
                let next = deliver("scope", "ab-peer", "ab-held", "more", None, None).unwrap();
                assert_eq!(next.seq, 4);
            });
        }
    }
}
