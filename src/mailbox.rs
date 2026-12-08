//! durable per-recipient file-drop mailbox under scopes/<scope>/mailbox/<agent-id>/.
//! throttled sends stamp deliver_after_ms and drain in seq order via the idle nudge.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::paths;

// sentinel keeps wake-released mail at the end of the deadline queue.
pub(crate) const NEXT_WAKE: u64 = u64::MAX;

/// margin inside which a row belongs to the idle nudge instead of ride-along.
pub(crate) const RIDE_ALONG_MARGIN_MS: u64 = 5_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Message {
    pub seq: u64,
    pub from: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_slug: Option<String>,
    pub to: String,
    pub ts_ms: u64,
    pub body: String,
    /// optimistic row id for held sends so the idle nudge can ack the client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_message_id: Option<String>,
    /// earliest submit ms (`None` = immediately); deadlines stay non-decreasing across seq so due mail is a prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver_after_ms: Option<u64>,
}

impl Message {
    pub(crate) fn is_human(&self) -> bool {
        self.from == "user"
    }

    pub fn is_due(&self, now_ms: u64) -> bool {
        self.deliver_after_ms.is_none_or(|at| now_ms >= at)
    }
}

/// max body chars inlined into a nudge; the durable file keeps the full body.
pub const INLINE_PREVIEW_LIMIT: usize = 8000;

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

/// serializes seq allocation across pending/ and consumed/ so racing deliveries never collide.
fn seq_lock(scope: &str, agent_id: &str) -> Result<crate::session_id::FileLock> {
    crate::session_id::FileLock::acquire(&mailbox_dir(scope, agent_id)?.join(".seq.lock"))
}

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

fn last_seq(scope: &str, agent_id: &str) -> Result<u64> {
    let dir = mailbox_dir(scope, agent_id)?;
    let mut max = 0;
    // keep withdrawn seqs retired so a stale nudge snapshot cannot claim a reused seq.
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

/// claude strips terminal control sequences from recorded prompts, so stored mail strips them to match.
pub(crate) fn strip_terminal_controls(text: &str) -> std::borrow::Cow<'_, str> {
    static CONTROL_SEQUENCE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b")
            .expect("terminal control sequence regex")
    });
    CONTROL_SEQUENCE.replace_all(text, "")
}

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
        if let Some(decision) = policy_decision.as_ref()
            && decision.action == crate::delivery_policy::MailDeliveryAction::Immediate
        {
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

/// write a message atomically (create-exclusive seq claim, then temp+rename).
/// pass `deliver_after_ms` from [`window_deadline`] only for a throttled inbox.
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

/// queue a person's held send under lock to preserve deadline order and idempotency.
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
    // idempotent retry key for sends whose ack status was lost.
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

/// record a live-injected message directly in consumed/ so the idle nudge never replays it.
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
        // consume any held row with the same client key unless an in-flight nudge claimed it.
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
                // stamp receipt mtime directly so the debounce edge is independent of serialization time.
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

pub fn read_all(scope: &str, agent_id: &str) -> Result<Vec<Message>> {
    let pending = mailbox_dir(scope, agent_id)?;
    let consumed = consumed_dir(scope, agent_id)?;
    let mut messages = read_dir_messages(&pending)?;
    messages.extend(read_dir_messages(&consumed)?);
    messages.sort_by_key(|(_, message)| message.seq);
    Ok(messages.into_iter().map(|(_, message)| message).collect())
}

pub fn read_paused(scope: &str, agent_id: &str) -> Result<Vec<Message>> {
    Ok(read_dir_messages(&paused_dir(scope, agent_id)?)?
        .into_iter()
        .map(|(_, message)| message)
        .collect())
}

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

pub fn read_unread(scope: &str, agent_id: &str) -> Result<Vec<Message>> {
    let pending = mailbox_dir(scope, agent_id)?;
    Ok(read_dir_messages(&pending)?
        .into_iter()
        .map(|(_, message)| message)
        .collect())
}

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
            // rename preserves mtime, so touch first to stamp the consume time for debounce.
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

/// leading-edge debounce deadline over already-read pending mail; joins the open window if within interval_ms.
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
        // join an expired-but-unconsumed earlier deadline so messages drain in seq order.
        .or_else(|| scheduled().max())
        .or_else(|| {
            last_delivery_ms
                .map(|last| last.saturating_add(interval_ms))
                .filter(|deadline| *deadline > now_ms)
        })
}

/// consume mtime of the newest agent row within horizon_ms (stats first, json read only inside horizon).
pub fn last_agent_delivery_ms(
    scope: &str,
    agent_id: &str,
    now_ms: u64,
    horizon_ms: u64,
) -> Result<Option<u64>> {
    last_matching_delivery_ms(
        scope,
        agent_id,
        now_ms,
        horizon_ms,
        crate::delivery::is_agent_mail_sender,
    )
}

/// Like [`last_agent_delivery_ms`], but also includes non-agent automated
/// senders (`cli@`, `team-machine`, service wakes) for explicit chat throttles.
pub fn last_automated_delivery_ms(
    scope: &str,
    agent_id: &str,
    now_ms: u64,
    horizon_ms: u64,
) -> Result<Option<u64>> {
    last_matching_delivery_ms(
        scope,
        agent_id,
        now_ms,
        horizon_ms,
        crate::delivery::is_automated_mail_sender,
    )
}

fn last_matching_delivery_ms(
    scope: &str,
    agent_id: &str,
    now_ms: u64,
    horizon_ms: u64,
    matches_sender: impl Fn(&str) -> bool,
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
        if matches_sender(&message.from) {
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

/// checks mtime before reading json so retained history costs stats only.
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

/// clear all pending deadlines so due mail stays a prefix when an immediate send arrives.
pub fn release_pending(scope: &str, agent_id: &str) -> Result<usize> {
    reschedule_pending(scope, agent_id, None)
}

/// move a retired session's pending mail to its successor, deriving missing ids to prevent duplicate replay.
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
            // retire the matching held row too so a later resume cannot resend it.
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

// leave already-due rows untouched when applying a new schedule.
pub(crate) fn reschedule_pending(
    scope: &str,
    agent_id: &str,
    deadline: Option<u64>,
) -> Result<usize> {
    let _queue_guard = seq_lock(scope, agent_id)?;
    let dir = mailbox_dir(scope, agent_id)?;
    let messages = read_dir_messages(&dir)?;
    // never reschedule past a person's timed hold, keeping deadlines non-decreasing.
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

/// pull back out-of-order deadlines to restore the due-prefix invariant.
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
    InFlight,
    Absent,
}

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

pub(crate) fn wakes_with_the_person(message: &Message) -> bool {
    message.deliver_after_ms == Some(NEXT_WAKE) || is_person_hold(message)
}

fn is_person_hold(message: &Message) -> bool {
    message.deliver_after_ms.is_some_and(|at| at != NEXT_WAKE)
        && crate::delivery::is_app_composer_row(message.client_message_id.as_deref())
}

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

/// exact in-flight seqs claimed by an idle nudge until it exits or its pid dies (never lease-expired).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NudgeClaim {
    pub(crate) through_seq: u64,
    /// empty falls back to through_seq.
    #[serde(default)]
    pub(crate) seqs: Vec<u64>,
    pub(crate) pid: u32,
    /// kernel start time of pid to detect pid recycling.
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
    // pid > i32::MAX wraps negative in kill(pid_t) and would probe our own processes.
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    crate::windows::holder_alive(pid, started_ms)
}

#[cfg(not(unix))]
fn claim_pid_live(_pid: u32, _started_ms: u64) -> bool {
    true
}

/// claim still-pending snapshot_seqs under lock; empty return means a self-flush already consumed them.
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
    // ownership rather than age ends a claim because queued turns can outlast any lease.
    if !claim_pid_live(claim.pid, claim.pid_started_ms) {
        let _ = fs::remove_file(&path);
        return Ok(None);
    }
    Ok(Some(claim))
}

/// permanent record of unacknowledged nudge batches so restarts do not re-paste them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Undeliverable {
    pub(crate) through_seq: u64,
    /// empty falls back to through_seq.
    #[serde(default)]
    pub(crate) seqs: Vec<u64>,
    pub(crate) attempts: u32,
    pub(crate) exhausted_at_ms: u64,
    pub(crate) reason: String,
}

impl Undeliverable {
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
    // ignore torn markers so inspection keeps working and the next give-up rewrites it.
    Ok(serde_json::from_slice::<Undeliverable>(&bytes).ok())
}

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

/// callers filter to still-pending seqs in case a self-flush consumed them.
pub fn read_undeliverable(scope: &str, agent_id: &str) -> Result<Option<Undeliverable>> {
    let _queue_guard = seq_lock(scope, agent_id)?;
    read_undeliverable_locked(scope, agent_id)
}

/// consume exact pending seqs under lock, returning them for delivery receipts.
pub fn consume_seqs(scope: &str, agent_id: &str, seqs: &[u64]) -> Result<Vec<Message>> {
    let _queue_guard = seq_lock(scope, agent_id)?;
    consume_seqs_locked(scope, agent_id, seqs)
}

/// release the window and consume unclaimed pending rows atomically under lock.
pub fn release_and_consume_unclaimed(scope: &str, agent_id: &str) -> Result<(Vec<Message>, usize)> {
    let _queue_guard = seq_lock(scope, agent_id)?;
    let claimed: Vec<u64> = read_nudge_claim_locked(scope, agent_id)?
        .map(|claim| {
            if claim.seqs.is_empty() {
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
        if claimed.contains(&message.seq) {
            in_flight += 1;
        } else {
            take.push(message.seq);
        }
    }
    let consumed = consume_seqs_locked(scope, agent_id, &take)?;
    Ok((consumed, in_flight))
}

/// atomically claim all not-yet-due throttled mail to ride a turn already starting; caller restores on failed inject.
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
    // release person holds to the idle nudge instead so their own confirmation prompt lands after this turn.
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
    // restored riders ahead of a released person row must not keep later deadlines.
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
                assert!(read_unread("scope", "ab-lane").unwrap().is_empty());
                assert!(
                    claim_ride_along("scope", "ab-lane", now, 5_000)
                        .unwrap()
                        .is_empty()
                );
                assert_eq!(release_pending("scope", "ab-lane").unwrap(), 0);

                restore_claimed("scope", "ab-lane", &riders).unwrap();
                let back = read_unread("scope", "ab-lane").unwrap();
                assert_eq!(back.len(), 2);
                assert!(back.iter().all(|m| m.deliver_after_ms == Some(deadline)));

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
                reschedule_pending("scope", "ab-held", Some(NEXT_WAKE)).unwrap();
                let unread = read_unread("scope", "ab-held").unwrap();
                assert!(unread.iter().all(|m| m.deliver_after_ms == Some(deadline)));

                let riders = claim_ride_along("scope", "ab-held", now, 0).unwrap();
                assert_eq!(riders.len(), 1);
                assert_eq!(riders[0].body, "agent report");
                restore_claimed("scope", "ab-held", &riders).unwrap();
                let unread = read_unread("scope", "ab-held").unwrap();
                assert_eq!(unread.len(), 3);
                assert!(unread.iter().all(|m| m.is_due(now)));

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
