//! the inbox: everything an agent addresses to the user. shares, updates, questions and alerts land here as one durable, threaded, read-tracked row (design in `plans/inbox.md`). the body rides Zero so the inbox reads offline, which is affordable because an item is capped at one page ([`MAX_BODY_BYTES`]) and the store evicts oldest-first at `inbox.max_items`; unanswered questions and shares within their grace can exceed the cap until handled. the sender describes (kind, thread, a severity hint) and the reader decides in [`crate::config::InboxConfig`] what pushes, stays silent or escalates.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// one page of markdown (about 1200 words). over this [`post`] fails rather than truncating: a truncated body is a bad state created at the source, and a document is a `tm share` an update can link.
pub const MAX_BODY_BYTES: usize = 8 * 1024;

pub const MAX_IMAGES: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum InboxKind {
    Share,
    Update,
    Question,
    Alert,
}

impl InboxKind {
    pub fn as_str(self) -> &'static str {
        match self {
            InboxKind::Share => "share",
            InboxKind::Update => "update",
            InboxKind::Question => "question",
            InboxKind::Alert => "alert",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct InboxQuestionOption {
    pub label: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct InboxImageRef {
    pub share_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct InboxPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_kind: Option<crate::share::ShareKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_open: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<InboxQuestionOption>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<InboxImageRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace_key: Option<String>,
    /// whether a caller is still parked on this question: `tm session inbox ask --no-wait` posts `false`, a timed-out wait sets it `false`, absent means yes. it controls answer routing only; unanswered questions keep their priority and retention until an explicit answer settles them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub awaiting_answer: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_request: Option<SecretRequest>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SecretRequest {
    pub name: String,
    pub public_key: String,
}

impl InboxPayload {
    pub(crate) fn for_attachment(record: &crate::share::ExplicitShareRecord) -> Self {
        Self {
            share_id: Some(record.share_id.clone()),
            share_kind: Some(record.kind.clone()),
            auto_open: Some(record.auto_open),
            url: record.url.clone(),
            path: record.path.clone(),
            mime_type: record.mime_type.clone(),
            ..Self::default()
        }
    }

    fn is_empty(&self) -> bool {
        *self == InboxPayload::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct InboxItem {
    pub item_id: String,
    pub kind: InboxKind,
    pub thread_key: String,
    pub thread_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<InboxPayload>,
    pub created_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_data: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawn: Option<String>,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub repeat_count: u32,
    #[serde(default)]
    pub last_repeat_ms: u64,
    /// what makes two items the same for repeat collapse; stored so a change to the digest inputs cannot split an existing thread's collapsed run.
    #[serde(default)]
    pub digest: String,
    /// when something claimed this item to hand it to an agent. store-only: it exists so a rule fires once, since `after_repeats = 3` would otherwise re-send on every repeat past three. a claim, not a receipt: read it with `escalated_ok`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalated_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalated_kind: Option<EscalationKind>,
    /// whether the hand-off landed: `None` in flight, `Some(false)` failed. the claim survives a failure, since clearing it would let the reconcile loop and the alert handler both send on recovery, so "is somebody on the hook" must read this field too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalated_ok: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EscalationKind {
    ManagerSend,
}

impl InboxItem {
    pub fn is_unread(&self) -> bool {
        self.read_at_ms.is_none()
    }

    /// whether the human decision is still open, for retention and presentation; a no-wait ask, timeout or missing waiter never settles it, an explicit answer or withdrawal does.
    pub fn has_pending_decision(&self) -> bool {
        self.kind == InboxKind::Question && self.answered_at_ms.is_none()
    }

    pub fn is_blocking_question(&self) -> bool {
        self.has_pending_decision()
            && self
                .payload
                .as_ref()
                .and_then(|payload| payload.awaiting_answer)
                != Some(false)
    }
}

#[derive(Debug, Clone, Default)]
pub struct NewInboxItem {
    pub kind: Option<InboxKind>,
    pub title: String,
    pub body: String,
    pub thread: Option<String>,
    pub thread_title: Option<String>,
    pub session_id: Option<String>,
    pub project_id: Option<String>,
    pub severity: Option<String>,
    pub payload: InboxPayload,
    pub replace_key: Option<String>,
}

static ITEM_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub fn inbox_dir() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join("inbox"))
}

fn items_dir_in(root: &Path) -> PathBuf {
    root.join("items")
}

fn muted_threads_path_in(root: &Path) -> PathBuf {
    root.join("muted-threads.json")
}

#[derive(Clone, Copy, Default)]
struct InboxRetention {
    max_items: usize,
    auto_open_max_age_ms: Option<u64>,
    share_read_grace_ms: Option<u64>,
}

impl InboxRetention {
    fn load() -> Result<Self> {
        let inbox = crate::config::Config::load()?.inbox;
        Ok(Self {
            max_items: inbox.max_items,
            auto_open_max_age_ms: inbox.auto_open_max_age_ms,
            share_read_grace_ms: inbox.share_read_grace_ms,
        })
    }
}

pub fn post(mut new: NewInboxItem) -> Result<InboxItem> {
    let root = inbox_dir()?;
    post_identified_in(&root, &mut new, InboxRetention::load()?, None)
}

#[cfg(test)]
fn post_in(root: &Path, mut new: NewInboxItem, max_items: usize) -> Result<InboxItem> {
    post_identified_in(root, &mut new, test_retention(max_items), None)
}

pub(crate) fn request_final_share(record: &crate::session::SessionRecord) -> Result<()> {
    use crate::events::Event;

    if !record.harness.has_conversation_turns() {
        bail!("tm share without a target needs an active conversation turn");
    }
    let storage = FinalMessageStorage::new(&inbox_dir()?, &record.id);
    let _lock = crate::session_id::FileLock::acquire(&storage.lock)?;
    let events = crate::events::read_all(&record.events_path)?;
    let turn_id = events
        .iter()
        .rev()
        .find(|event| {
            matches!(
                event,
                Event::TurnStart { .. }
                    | Event::TurnEnd { .. }
                    | Event::SessionStart { .. }
                    | Event::SessionEnd { .. }
            )
        })
        .and_then(|event| match event {
            Event::TurnStart { turn_id, .. } => Some(turn_id),
            _ => None,
        })
        .context("tm share without a target needs an active conversation turn")?;
    let mut requests = storage.read_requests()?;
    if requests.insert(turn_id.clone()) {
        write_json_atomic(&storage.request, &requests)?;
    }
    Ok(())
}

struct FinalMessageStorage {
    lock: PathBuf,
    cursor: PathBuf,
    request: PathBuf,
}

impl FinalMessageStorage {
    fn new(root: &Path, session_id: &str) -> Self {
        let hash = crate::federation::sha256_hex(session_id.as_bytes());
        let receipts = root.join("for-you");
        Self {
            lock: receipts.join(format!("{hash}.lock")),
            cursor: receipts.join(format!("{hash}.json")),
            request: receipts.join(format!("{hash}.requests.json")),
        }
    }

    fn read_requests(&self) -> Result<HashSet<String>> {
        match fs::read(&self.request) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(HashSet::new()),
            Err(error) => Err(error.into()),
        }
    }
}

pub(crate) fn deliver_final_messages(
    record: &crate::session::SessionRecord,
    entries: &[crate::turns::TimelineEntry],
) -> Result<()> {
    let root = inbox_dir()?;
    let participant = crate::federation::Network::load()?.is_some();
    deliver_final_messages_in(
        &root,
        record,
        entries,
        record.sends_final_messages()?,
        participant,
        InboxRetention::load()?,
    )
}

fn deliver_final_messages_in(
    root: &Path,
    session: &crate::session::SessionRecord,
    entries: &[crate::turns::TimelineEntry],
    final_messages: bool,
    participant: bool,
    retention: InboxRetention,
) -> Result<()> {
    use crate::turns::{TimelineKind, TimelineRole};

    let session_id = &session.id;
    const FINAL_MESSAGES_INTRODUCED_AT_MS: u64 = 1_795_182_000_000;
    let storage = FinalMessageStorage::new(root, session_id);
    let _lock = crate::session_id::FileLock::acquire(&storage.lock)?;
    let mut last: u64 = match fs::read(&storage.cursor) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => return Err(error.into()),
    };
    let mut requests = storage.read_requests()?;
    let mut requests_changed = false;
    let mut closing = HashMap::new();
    for entry in entries {
        match (entry.kind, entry.status.as_deref()) {
            (TimelineKind::Message, _) if entry.role == TimelineRole::Assistant => {
                closing.insert(entry.turn_id.as_deref(), entry);
                continue;
            }
            (TimelineKind::Question, _) | (TimelineKind::ToolCall, Some("running")) => {
                closing.remove(&entry.turn_id.as_deref());
                continue;
            }
            (TimelineKind::TurnMarker, _)
                if matches!(
                    entry.marker.as_deref(),
                    Some("completed" | "interrupted" | "errored")
                ) => {}
            _ => continue,
        }
        let requested = entry
            .turn_id
            .as_deref()
            .is_some_and(|id| requests.remove(id));
        requests_changed |= requested;
        let message = closing.remove(&entry.turn_id.as_deref());
        let completed = entry.marker.as_deref() == Some("completed")
            && entry.ts_ms >= FINAL_MESSAGES_INTRODUCED_AT_MS;
        let Some(message) = message.filter(|message| completed && message.seq > last) else {
            continue;
        };
        let body = message.text.as_deref().unwrap_or_default().trim();
        if (final_messages || requested) && !body.is_empty() {
            let (body, shares) =
                crate::share::prepare_message_shares(session, message.seq, message.ts_ms, body);
            let identity = format!("{session_id}:{}", message.seq);
            let id = format!("fy-{}", crate::federation::sha256_hex(identity.as_bytes()));
            let oversized = body.len() > MAX_BODY_BYTES;
            if !oversized || !reoffer_legacy_final_share(root, &id, participant)? {
                let (kind, title, body, payload) = if oversized {
                    let attachment = crate::share::capture_reply_markdown(
                        session,
                        message.seq,
                        message.ts_ms,
                        body.into_owned(),
                    )?;
                    let payload = InboxPayload::for_attachment(&attachment);
                    (InboxKind::Share, attachment.title, String::new(), payload)
                } else {
                    let images = shares
                        .into_iter()
                        .filter(|share| {
                            share
                                .mime_type
                                .as_deref()
                                .is_some_and(|mime| mime.starts_with("image/"))
                        })
                        .take(MAX_IMAGES)
                        .map(|share| InboxImageRef {
                            share_id: share.share_id,
                            mime_type: share.mime_type,
                        })
                        .collect();
                    let payload = InboxPayload {
                        auto_open: Some(true),
                        images,
                        ..InboxPayload::default()
                    };
                    (
                        InboxKind::Update,
                        "Share".to_string(),
                        body.into_owned(),
                        payload,
                    )
                };
                let mut new = NewInboxItem {
                    kind: Some(kind),
                    title,
                    body,
                    session_id: Some(session_id.clone()),
                    project_id: session.project_id.clone(),
                    thread_title: session.slug.clone().or_else(|| session.title.clone()),
                    replace_key: Some(message.id.clone()),
                    payload,
                    ..NewInboxItem::default()
                };
                let item =
                    post_identified_in(root, &mut new, retention, Some((&id, message.ts_ms)))?;
                if participant {
                    queue_for_coordinator_in(root, &item)?;
                }
            }
        }
        write_json_atomic(&storage.cursor, &message.seq)?;
        last = message.seq;
    }
    if requests_changed {
        if requests.is_empty() {
            fs::remove_file(&storage.request)?;
        } else {
            write_json_atomic(&storage.request, &requests)?;
        }
    }
    Ok(())
}

fn reoffer_legacy_final_share(root: &Path, id: &str, participant: bool) -> Result<bool> {
    let items_dir = items_dir_in(root);
    let read_part = |index| -> Result<Option<InboxItem>> {
        let id = format!("{id}-part-{index}");
        for dir in [&items_dir, &root.join("evicted")] {
            let path = item_path_in(dir, &id)?;
            match fs::read(&path) {
                Ok(bytes) => return Ok(Some(serde_json::from_slice(&bytes)?)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("read {}", path.display()));
                }
            }
        }
        Ok(None)
    };
    let Some(first) = read_part(1)? else {
        return Ok(false);
    };
    let Some(total) = first
        .payload
        .as_ref()
        .and_then(|payload| payload.replace_key.as_deref())
        .and_then(|key| key.rsplit_once(":part:1/"))
        .and_then(|(_, total)| total.parse::<usize>().ok())
    else {
        return Ok(false);
    };
    let mut parts = vec![first];
    for index in 2..=total {
        let Some(part) = read_part(index)? else {
            return Ok(false);
        };
        parts.push(part);
    }
    if participant {
        for part in parts {
            queue_for_coordinator_in(root, &part)?;
        }
    }
    Ok(true)
}

fn post_identified_in(
    root: &Path,
    new: &mut NewInboxItem,
    retention: InboxRetention,
    identity: Option<(&str, u64)>,
) -> Result<InboxItem> {
    let title = new.title.trim().to_string();
    if title.is_empty() {
        bail!("inbox item title cannot be empty");
    }
    if new.body.len() > MAX_BODY_BYTES {
        bail!(
            "body is {} KB, the inbox limit is {} KB - share longer Markdown with `tm share <file>`",
            new.body.len().div_ceil(1024),
            MAX_BODY_BYTES / 1024
        );
    }
    if new.payload.images.len() > MAX_IMAGES {
        bail!(
            "{} images attached, the inbox limit is {MAX_IMAGES} per item",
            new.payload.images.len()
        );
    }

    stamp_origin(new);

    let kind = new.kind.unwrap_or(InboxKind::Update);
    let thread_key = new
        .thread
        .as_deref()
        .map(str::trim)
        .filter(|thread| !thread.is_empty())
        .map(str::to_string)
        .or_else(|| new.session_id.clone())
        .unwrap_or_else(|| "unattributed".to_string());
    let thread_title = new
        .thread_title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| thread_title_for(&thread_key, new.session_id.as_deref()));

    let digest = content_digest(kind, &thread_key, &title, &new.body);
    let items_dir = items_dir_in(root);
    let _lock = lock_inbox(root)?;
    let mut existing = load_items_in(&items_dir);
    if let Some((id, _)) = identity {
        if let Some(item) = existing.iter().find(|item| item.item_id == id) {
            return Ok(item.clone());
        }
        let archived = item_path_in(&root.join("evicted"), id)?;
        if archived.exists() {
            return Ok(serde_json::from_slice(&fs::read(archived)?)?);
        }
    }
    // back-to-back posts can share a millisecond stamp, leaving oldest-first eviction with no oldest: floor the stamp past the stored max so posting order is the age order.
    let now = crate::session::now_ms().max(
        existing
            .iter()
            .map(|item| item.created_at_ms)
            .max()
            .unwrap_or(0)
            .saturating_add(1),
    );

    // a replace key wins over repeat collapse: an explicit `--key` says the row changed, not that the alert repeated.
    if identity.is_none()
        && let Some(key) = new.replace_key.as_deref()
        && let Some(prior) = existing.iter().find(|item| {
            !item.item_id.starts_with("fy-")
                && item.thread_key == thread_key
                && item.payload.as_ref().and_then(|p| p.replace_key.as_deref()) == Some(key)
        })
    {
        let mut payload = std::mem::take(&mut new.payload);
        payload.replace_key = Some(key.to_string());
        let body = std::mem::take(&mut new.body);
        let severity = new.severity.take();
        let unchanged = prior.digest == digest;
        return mutate_in(&items_dir, &prior.item_id, |stored| {
            stored.title = title;
            stored.body = body;
            stored.severity = severity;
            stored.kind = kind;
            stored.digest = digest;
            stored.last_repeat_ms = now;
            stored.payload = Some(payload);
            if unchanged {
                // same key, same words: count a repeat and leave read state alone, or a watcher posting every tick re-marks itself unread forever.
                stored.repeat_count += 1;
            } else {
                // new content was posted once whatever the old content said; carrying the count forward would draw `x9` on a line nobody repeated and fire `after_repeats` rules wrongly.
                stored.repeat_count = 0;
                stored.read_at_ms = None;
            }
        });
    }

    // repeat collapse: identical content from one thread bumps a counter instead of inserting, so a watcher firing every 30 seconds is one row marked ×14. `repeat_count` is also what an escalation rule watches. explicit shares and questions are distinct deliveries.
    if identity.is_none()
        && !matches!(kind, InboxKind::Question | InboxKind::Share)
        && !(kind == InboxKind::Update && new.payload.auto_open == Some(true))
        && let Some(prior) = existing
            .iter()
            .find(|item| item.digest == digest && item.thread_key == thread_key)
    {
        return mutate_in(&items_dir, &prior.item_id, |stored| {
            stored.repeat_count += 1;
            stored.last_repeat_ms = now;
        });
    }

    let muted = load_muted_threads_in(root).contains(&thread_key);
    let item_id = identity.map(|(id, _)| id.to_string()).unwrap_or_else(|| {
        format!(
            "i-{now}-{}-{}",
            std::process::id(),
            ITEM_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        )
    });
    let now = identity.map_or(now, |(_, ts)| ts);
    let mut payload = std::mem::take(&mut new.payload);
    payload.replace_key = new.replace_key.clone();
    let item = InboxItem {
        item_id,
        kind,
        thread_key,
        thread_title,
        session_id: new.session_id.clone(),
        machine_id: new.machine_id(),
        project_id: new.project_id.clone(),
        title,
        body: std::mem::take(&mut new.body),
        severity: new.severity.take(),
        payload: (!payload.is_empty()).then_some(payload),
        created_at_ms: now,
        read_at_ms: None,
        answered_at_ms: None,
        answer: None,
        answer_data: None,
        muted,
        repeat_count: 0,
        last_repeat_ms: now,
        digest,
        escalated_at_ms: None,
        escalated_kind: None,
        escalated_ok: None,
        withdrawn: None,
    };

    write_item_in(&items_dir, &item)?;
    existing.push(item.clone());
    evict_to_cap_in(&items_dir, &mut existing, retention, Some(&item.item_id))?;
    Ok(item)
}

impl NewInboxItem {
    fn machine_id(&self) -> Option<String> {
        crate::machine::this_machine_id()
    }
}

/// fill in who is posting where knowable: the session record and machine identity live on the origin machine. only fills empty fields; mirrors `alert::stamp_origin` so an alert and its inbox item agree about origin.
fn stamp_origin(new: &mut NewInboxItem) {
    if new.session_id.is_none() {
        new.session_id = crate::authorization::current_session();
    }
    if new.project_id.is_none() {
        new.project_id = new
            .session_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .and_then(|id| crate::session::load_record(id).ok())
            .map(|record| {
                record.project_id.unwrap_or_else(|| {
                    crate::projects::ProjectRecord::derive(
                        Path::new(&record.cwd),
                        record.machine_id.as_deref(),
                    )
                    .project_id
                })
            })
            .or_else(|| {
                std::env::current_dir().ok().map(|cwd| {
                    crate::projects::ProjectRecord::derive(
                        &cwd,
                        crate::machine::this_machine_id().as_deref(),
                    )
                    .project_id
                })
            })
            .filter(|project_id| !project_id.is_empty());
    }
}

fn thread_title_for(thread_key: &str, session_id: Option<&str>) -> String {
    if Some(thread_key) == session_id {
        if let Ok(mut record) = crate::session::load_record(thread_key) {
            crate::session::enrich_derived_from_events(&mut record);
            if let Some(label) = record.title.or(record.slug) {
                if label != thread_key {
                    return format!("{label} ({thread_key})");
                }
                return label;
            }
        } else if let Ok(record) = crate::commands::federated::resolve_session_record(thread_key)
            && let Some(label) = record.title.or(record.slug)
        {
            if label != thread_key {
                return format!("{label} ({thread_key})");
            }
            return label;
        }
    }
    thread_key.to_string()
}

/// excludes severity (a repeat cannot escape collapse by getting louder) and timestamps.
fn content_digest(kind: InboxKind, thread_key: &str, title: &str, body: &str) -> String {
    let mut hasher = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
    for part in [kind.as_str(), thread_key, title.trim(), body.trim()] {
        hasher.update(part.as_bytes());
        hasher.update(&[0u8]);
    }
    crate::crypto::hex(hasher.finish().as_ref())
}

pub fn list() -> Vec<InboxItem> {
    let Ok(root) = inbox_dir() else {
        return Vec::new();
    };
    let items_dir = items_dir_in(&root);
    let project_id_migration = root.join(".project-id-v1");
    let mut items = load_items_in(&items_dir);
    if !project_id_migration.exists()
        && let Ok(_lock) = lock_inbox(&root)
    {
        items = load_items_in(&items_dir);
        let mut project_ids_by_session: HashMap<String, Option<String>> = HashMap::new();
        let mut migration_complete = true;
        for item in &mut items {
            let Some(session_id) = item.session_id.as_deref() else {
                continue;
            };
            let project_id = project_ids_by_session
                .entry(session_id.to_string())
                .or_insert_with(|| {
                    crate::session::load_record(session_id).ok().map(|record| {
                        record.project_id.unwrap_or_else(|| {
                            crate::projects::ProjectRecord::derive(
                                Path::new(&record.cwd),
                                record.machine_id.as_deref(),
                            )
                            .project_id
                        })
                    })
                })
                .clone();
            if project_id.is_some() && item.project_id != project_id {
                item.project_id = project_id;
                if let Err(error) = write_item_in(&items_dir, item) {
                    migration_complete = false;
                    tracing::warn!(item_id = %item.item_id, "migrate inbox project id: {error:#}");
                }
            }
        }
        if migration_complete && let Err(error) = write_json_atomic(&project_id_migration, &true) {
            tracing::warn!("finish inbox project id migration: {error:#}");
        }
    }
    items
}

/// the daemon's one shared inbox copy: the store holds thousands of items and several loops read it every few seconds, and parsing per read was a third of an idle daemon's CPU. every write renames into the items dir, so unchanged generations skip reading item files; keyed by dir so test homes never mix.
pub fn snapshot() -> std::sync::Arc<Vec<InboxItem>> {
    let Ok(root) = inbox_dir() else {
        return std::sync::Arc::default();
    };
    if !root.join(".project-id-v1").exists() {
        return std::sync::Arc::new(list());
    }
    load_items_snapshot_in(&items_dir_in(&root))
}

pub fn load_items_in(items_dir: &Path) -> Vec<InboxItem> {
    load_items_snapshot_in(items_dir).as_ref().clone()
}

type ItemStamp = (u64, u64, u64, i64, i64, i64, i64);

#[cfg(target_os = "macos")]
fn bulk_item_stamps(items_dir: &Path) -> Option<HashMap<std::ffi::OsString, ItemStamp>> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStringExt;

    let directory = File::open(items_dir).ok()?;
    let common = libc::ATTR_CMN_RETURNED_ATTRS
        | libc::ATTR_CMN_NAME
        | libc::ATTR_CMN_DEVID
        | libc::ATTR_CMN_OBJTYPE
        | libc::ATTR_CMN_MODTIME
        | libc::ATTR_CMN_CHGTIME
        | libc::ATTR_CMN_FILEID;
    let mut attrs = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: common,
        volattr: 0,
        dirattr: 0,
        fileattr: libc::ATTR_FILE_DATALENGTH,
        forkattr: 0,
    };
    let mut buffer = vec![0u64; 8192];
    let mut stamps = HashMap::new();
    loop {
        let count = unsafe {
            libc::getattrlistbulk(
                directory.as_raw_fd(),
                (&mut attrs as *mut libc::attrlist).cast(),
                buffer.as_mut_ptr().cast(),
                buffer.len() * size_of::<u64>(),
                libc::FSOPT_PACK_INVAL_ATTRS.into(),
            )
        };
        if count < 0 {
            return None;
        }
        if count == 0 {
            return Some(stamps);
        }
        let bytes =
            unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), buffer.len() * 8) };
        let mut offset = 0usize;
        for _ in 0..count {
            let length =
                u32::from_ne_bytes(bytes.get(offset..offset + 4)?.try_into().ok()?) as usize;
            let record = bytes.get(offset..offset.checked_add(length)?)?;
            if record.len() < 88 {
                return None;
            }
            let u32_at = |at| u32::from_ne_bytes(record[at..at + 4].try_into().unwrap());
            let u64_at = |at| u64::from_ne_bytes(record[at..at + 8].try_into().unwrap());
            if u32_at(4) & common != common || u32_at(16) & libc::ATTR_FILE_DATALENGTH == 0 {
                return None;
            }
            let name_offset = i32::from_ne_bytes(record[24..28].try_into().ok()?);
            let name_start = 24usize.checked_add(usize::try_from(name_offset).ok()?)?;
            let name_len = usize::try_from(u32_at(28)).ok()?;
            let name = record.get(name_start..name_start.checked_add(name_len)?)?;
            let name = name.strip_suffix(&[0])?;
            if u32_at(36) == 1 {
                stamps.insert(
                    std::ffi::OsString::from_vec(name.to_vec()),
                    (
                        u64::from(u32_at(32)),
                        u64_at(72),
                        u64_at(80),
                        u64_at(40) as i64,
                        u64_at(48) as i64,
                        u64_at(56) as i64,
                        u64_at(64) as i64,
                    ),
                );
            }
            offset = offset.checked_add(length)?;
        }
    }
}

fn load_items_snapshot_in(items_dir: &Path) -> std::sync::Arc<Vec<InboxItem>> {
    use std::os::unix::fs::MetadataExt;
    type Cached = (
        PathBuf,
        ItemStamp,
        HashMap<PathBuf, (ItemStamp, usize)>,
        std::sync::Arc<Vec<InboxItem>>,
    );
    static CACHE: std::sync::Mutex<Option<Cached>> = std::sync::Mutex::new(None);
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let stamp = |meta: &fs::Metadata| {
        (
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec(),
        )
    };
    let dir_stamp = fs::metadata(items_dir).ok().map(|meta| stamp(&meta));
    if let Some((dir, cached, _, items)) = cache.as_ref()
        && dir == items_dir
        && Some(*cached) == dir_stamp
    {
        return std::sync::Arc::clone(items);
    }
    let Ok(entries) = fs::read_dir(items_dir) else {
        return std::sync::Arc::default();
    };
    #[cfg(target_os = "macos")]
    let bulk_stamps = bulk_item_stamps(items_dir);
    let previous = cache.as_ref().filter(|(dir, _, _, _)| dir == items_dir);
    let mut complete = true;
    let mut loaded = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            complete = false;
            continue;
        };
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        #[cfg(target_os = "macos")]
        let file_stamp = bulk_stamps
            .as_ref()
            .and_then(|stamps| stamps.get(&entry.file_name()).copied())
            .or_else(|| fs::metadata(&path).ok().map(|meta| stamp(&meta)));
        #[cfg(not(target_os = "macos"))]
        let file_stamp = fs::metadata(&path).ok().map(|meta| stamp(&meta));
        let item = previous
            .and_then(|(_, _, files, items)| {
                files
                    .get(&path)
                    .filter(|(cached, _)| Some(*cached) == file_stamp)
                    .map(|(_, index)| items[*index].clone())
            })
            .or_else(|| {
                fs::read(&path)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<InboxItem>(&bytes).ok())
            });
        match (file_stamp, item) {
            (Some(stamp), Some(item)) => {
                loaded.push((path, stamp, item));
            }
            _ => complete = false,
        }
    }
    loaded.sort_by(|a, b| {
        a.2.created_at_ms
            .cmp(&b.2.created_at_ms)
            .then_with(|| a.2.item_id.cmp(&b.2.item_id))
    });
    let mut files = HashMap::with_capacity(loaded.len());
    let items = std::sync::Arc::new(
        loaded
            .into_iter()
            .enumerate()
            .map(|(index, (path, stamp, item))| {
                files.insert(path, (stamp, index));
                item
            })
            .collect(),
    );
    if complete && let Some(stamp) = dir_stamp {
        *cache = Some((
            items_dir.to_path_buf(),
            stamp,
            files,
            std::sync::Arc::clone(&items),
        ));
    }
    items
}

pub fn load(item_id: &str) -> Result<InboxItem> {
    let root = inbox_dir()?;
    let path = item_path_in(&items_dir_in(&root), item_id)?;
    let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("decode {}", path.display()))
}

pub fn set_read(item_id: &str, read: bool) -> Result<InboxItem> {
    mutate(item_id, |item| {
        item.read_at_ms = read.then(crate::session::now_ms);
    })
}

pub fn set_read_many(item_ids: &[String], read: bool) -> Result<()> {
    let root = inbox_dir()?;
    let _lock = lock_inbox(&root)?;
    let items_dir = items_dir_in(&root);
    let read_at_ms = read.then(crate::session::now_ms);
    for item_id in item_ids {
        mutate_in(&items_dir, item_id, |item| item.read_at_ms = read_at_ms)?;
    }
    Ok(())
}

/// mark every unread inbox delivery for one share read, returning the items this call marked. opening the share is reading its delivery. callers forward receipts only for these: re-listing the share's read rows re-queues deliveries an earlier view already reported.
pub fn mark_read_by_share_id(share_id: &str) -> Result<Vec<InboxItem>> {
    let root = inbox_dir()?;
    mark_read_by_share_id_in(&root, &snapshot(), share_id, crate::session::now_ms())
}

/// a pending question stays unread when its attached share is viewed: a preview load is not a person reading the ask. every share view lands here and after the first has nothing left to mark, so `items` is a recent copy that only names candidates; each is reread under the lock, since it may have been read or evicted.
fn mark_read_by_share_id_in(
    root: &Path,
    items: &[InboxItem],
    share_id: &str,
    now_ms: u64,
) -> Result<Vec<InboxItem>> {
    let unread: Vec<&str> = items
        .iter()
        .filter(|item| {
            item.read_at_ms.is_none()
                && !item.has_pending_decision()
                && item
                    .payload
                    .as_ref()
                    .and_then(|payload| payload.share_id.as_deref())
                    == Some(share_id)
        })
        .map(|item| item.item_id.as_str())
        .collect();
    if unread.is_empty() {
        return Ok(Vec::new());
    }
    let _lock = lock_inbox(root)?;
    let items_dir = items_dir_in(root);
    let mut marked = Vec::new();
    for item_id in unread {
        let path = item_path_in(&items_dir, item_id)?;
        let Some(mut item) = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<InboxItem>(&bytes).ok())
        else {
            continue;
        };
        if item.read_at_ms.is_some() {
            continue;
        }
        item.read_at_ms = Some(now_ms);
        write_item_in(&items_dir, &item)?;
        marked.push(item);
    }
    Ok(marked)
}

pub fn disarm_stale_auto_open(now_ms: u64) -> Result<usize> {
    let Some(max_age_ms) = InboxRetention::load()?.auto_open_max_age_ms else {
        return Ok(0);
    };
    disarm_stale_auto_open_in(&inbox_dir()?, now_ms, max_age_ms)
}

fn disarm_stale_auto_open_in(root: &Path, now_ms: u64, max_age_ms: u64) -> Result<usize> {
    let _lock = lock_inbox(root)?;
    let items_dir = items_dir_in(root);
    let mut disarmed = 0;
    for mut item in load_items_in(&items_dir) {
        if item.kind != InboxKind::Share {
            continue;
        }
        if now_ms.saturating_sub(item.created_at_ms) <= max_age_ms {
            continue;
        }
        let armed = item
            .payload
            .as_ref()
            .and_then(|payload| payload.auto_open)
            .unwrap_or(true);
        if !armed {
            continue;
        }
        item.payload
            .get_or_insert_with(InboxPayload::default)
            .auto_open = Some(false);
        write_item_in(&items_dir, &item)?;
        disarmed += 1;
    }
    Ok(disarmed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaiterState {
    None,
    Live,
    Dead,
}

/// exclusive lock held by a blocking CLI waiter for the lifetime of `wait_for_answer`. dropping it without [`Self::finish`] leaves the lock file with an unlocked flock, so `record_answer` and `stop_waiting_for_ended_askers` know the waiter died and fall back to mailbox delivery.
pub struct WaiterLock {
    path: PathBuf,
    lock: Option<crate::session_id::FileLock>,
}

impl WaiterLock {
    pub fn finish(mut self) {
        let _ = fs::remove_file(&self.path);
        self.lock.take();
    }
}

fn waiter_lock_path_in(root: &Path, item_id: &str) -> Result<PathBuf> {
    Ok(item_path_in(&root.join("waiters"), item_id)?.with_extension("lock"))
}

pub fn acquire_waiter_lock(item_id: &str) -> Result<WaiterLock> {
    acquire_waiter_lock_in(&inbox_dir()?, item_id)
}

fn acquire_waiter_lock_in(root: &Path, item_id: &str) -> Result<WaiterLock> {
    let path = waiter_lock_path_in(root, item_id)?;
    let lock = crate::session_id::FileLock::try_acquire(&path)?
        .with_context(|| format!("another waiter is already parked on {item_id}"))?;
    Ok(WaiterLock {
        path,
        lock: Some(lock),
    })
}

fn waiter_state_in(root: &Path, item_id: &str) -> WaiterState {
    let Ok(path) = waiter_lock_path_in(root, item_id) else {
        return WaiterState::None;
    };
    if !path.exists() {
        return WaiterState::None;
    }
    match crate::session_id::FileLock::try_acquire(&path) {
        Ok(None) => WaiterState::Live,
        Ok(Some(_)) => WaiterState::Dead,
        Err(_) => WaiterState::Live,
    }
}

fn remove_waiter_lock_in(root: &Path, item_id: &str) {
    if let Ok(path) = waiter_lock_path_in(root, item_id) {
        let _ = fs::remove_file(path);
    }
}

pub fn stop_waiting(item_id: &str) -> Result<InboxItem> {
    mutate(item_id, |item| {
        item.payload
            .get_or_insert_with(InboxPayload::default)
            .awaiting_answer = Some(false);
    })
}

/// release waiting state once the asking session ends or its waiter dies (a killed ask cannot clear its own flag). only local askers are judged because their records are authoritative here; the decision stays pending.
pub fn stop_waiting_for_ended_askers(asker_ended: impl Fn(&str) -> bool) -> Result<Vec<InboxItem>> {
    stop_waiting_for_ended_askers_in(&inbox_dir()?, asker_ended)
}

fn stop_waiting_for_ended_askers_in(
    root: &Path,
    asker_ended: impl Fn(&str) -> bool,
) -> Result<Vec<InboxItem>> {
    let _lock = lock_inbox(root)?;
    let items_dir = items_dir_in(root);
    let mut released = Vec::new();
    for item in load_items_in(&items_dir) {
        if !item.is_blocking_question() || origin_is_remote(&item) {
            continue;
        }
        let dead_waiter = waiter_state_in(root, &item.item_id) == WaiterState::Dead;
        let ended = item.session_id.as_deref().is_some_and(&asker_ended);
        if !dead_waiter && !ended {
            continue;
        }
        released.push(mutate_in(&items_dir, &item.item_id, |item| {
            item.payload
                .get_or_insert_with(InboxPayload::default)
                .awaiting_answer = Some(false);
        })?);
        if dead_waiter {
            remove_waiter_lock_in(root, &item.item_id);
        }
    }
    Ok(released)
}

/// record an answer to a question item. the settlement also lands in `settled-answers/`, one tiny identity-plus-answer record per question that never expires, so the decision survives row eviction: otherwise a stale origin retry recreates a pending question after the cap deletes the answered row.
pub fn record_answer(item_id: &str, answer: &str) -> Result<InboxItem> {
    record_answer_with_data_in(&inbox_dir()?, item_id, answer, None)
}

pub fn record_answer_with_data(
    item_id: &str,
    answer: &str,
    answer_data: Option<&serde_json::Value>,
) -> Result<InboxItem> {
    record_answer_with_data_in(&inbox_dir()?, item_id, answer, answer_data)
}

/// apply a federated human answer on a participant; when the item originated on another host and has no local row, deliver straight into the owning session's mailbox.
pub fn record_federated_answer(
    item_id: &str,
    answer: &str,
    answer_data: Option<&serde_json::Value>,
    session_id: Option<&str>,
    title: Option<&str>,
) -> Result<()> {
    match record_answer_with_data(item_id, answer, answer_data) {
        Ok(_) => Ok(()),
        Err(error)
            if session_id.is_some()
                && error.chain().any(|cause| {
                    cause
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
                }) =>
        {
            let sid = session_id.expect("checked is_some");
            if deliver_answer_to_local_session(
                item_id,
                title.unwrap_or(item_id),
                sid,
                answer,
                answer_data,
            )? {
                Ok(())
            } else {
                bail!("owning session {sid} not found locally for inbox answer {item_id}")
            }
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
fn record_answer_in(root: &Path, item_id: &str, answer: &str) -> Result<InboxItem> {
    record_answer_with_data_in(root, item_id, answer, None)
}

fn validate_answer_data(current: &InboxItem, data: &serde_json::Value) -> Result<()> {
    let Some(obj) = data.as_object() else {
        bail!("answerData must be a JSON object");
    };
    if obj.get("version").and_then(|v| v.as_u64()) != Some(1) {
        bail!("answerData.version must be 1");
    }
    let Some(digest) = obj.get("shareDigest").and_then(|v| v.as_str()) else {
        bail!("answerData.shareDigest must be a string");
    };
    if digest.trim().is_empty() {
        bail!("answerData.shareDigest must not be empty");
    }
    if !obj.get("answers").is_some_and(|v| v.is_object()) {
        bail!("answerData.answers must be a JSON object");
    }
    if let Some(expected) = current
        .payload
        .as_ref()
        .and_then(|payload| payload.share_digest.as_deref())
        && expected != digest
    {
        bail!(
            "share content digest mismatch for {}: expected {expected}, got {digest}",
            current.item_id
        );
    }
    Ok(())
}

fn record_answer_with_data_in(
    root: &Path,
    item_id: &str,
    answer: &str,
    answer_data: Option<&serde_json::Value>,
) -> Result<InboxItem> {
    let _lock = lock_inbox(root)?;
    let items_dir = items_dir_in(root);
    let path = item_path_in(&items_dir, item_id)?;
    let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
    let current: InboxItem =
        serde_json::from_slice(&bytes).with_context(|| format!("decode {}", path.display()))?;
    if let Some(data) = answer_data {
        validate_answer_data(&current, data)?;
    }
    // a duplicate press or federation replay is not a new decision: the keyed mailbox write dedupes (consumed mail included), so return the durable answer without queueing another. a different answer against a settled decision refuses, since the mailbox already carries the first answer's words. a withdrawn question has no open decision to take the answer; an error would leave the federated answer retrying forever.
    if current.withdrawn.is_some() {
        return Ok(current);
    }
    if current.answered_at_ms.is_some() {
        if current.answer.as_deref() == Some(answer) && current.answer_data.as_ref() == answer_data
        {
            if needs_session_answer_delivery(&current) {
                deliver_answer_to_session(&current, answer, answer_data)?;
            }
            if current.kind == InboxKind::Question {
                write_settlement_in(root, &current)?;
            }
            if waiter_state_in(root, item_id) == WaiterState::Dead {
                remove_waiter_lock_in(root, item_id);
            }
            return Ok(current);
        }
        bail!("inbox item {item_id} is already answered; refusing a different answer");
    }
    // mailbox first: durable success is the human answer plus keyed mailbox responsibility, so a delivery failure errors while the decision is still pending.
    if needs_session_answer_delivery(&current) {
        deliver_answer_to_session(&current, answer, answer_data)?;
    }
    let dead_waiter = waiter_state_in(root, item_id) == WaiterState::Dead;
    let owned_data = answer_data.cloned();
    let answered = mutate_in(&items_dir, item_id, |item| {
        item.answered_at_ms = Some(crate::session::now_ms());
        item.answer = Some(answer.to_string());
        item.answer_data = owned_data.clone();
        item.read_at_ms.get_or_insert(crate::session::now_ms());
        if dead_waiter {
            item.payload
                .get_or_insert_with(InboxPayload::default)
                .awaiting_answer = Some(false);
        }
    })?;
    if answered.kind == InboxKind::Question {
        write_settlement_in(root, &answered)?;
    }
    if dead_waiter {
        remove_waiter_lock_in(root, item_id);
    }
    crate::hooks::publish(crate::hooks::FleetEvent::Answer {
        id: item_id.to_owned(),
    });
    Ok(answered)
}

/// withdraw an open question its asker no longer needs answered. it settles the decision with no answer and records why. only the asking session or its committed successor may withdraw, and only on the machine where it asked: that row is the origin, and re-federating it settles the reader's replica.
pub fn withdraw(item_id: &str, reason: &str, by_session: Option<&str>) -> Result<InboxItem> {
    withdraw_in(&inbox_dir()?, item_id, reason, by_session, false)
}

pub(crate) fn withdraw_after_chat(
    item: &InboxItem,
    asker: &crate::session::SessionRecord,
) -> Result<Option<InboxItem>> {
    if crate::events::human_send_since(&asker.events_path, item.created_at_ms)?.is_none() {
        return Ok(None);
    }
    let item = withdraw_in(
        &inbox_dir()?,
        &item.item_id,
        "Superseded after a chat message",
        Some(&asker.id),
        true,
    )?;
    Ok((!item.has_pending_decision()).then_some(item))
}

fn withdraw_in(
    root: &Path,
    item_id: &str,
    reason: &str,
    by_session: Option<&str>,
    after_chat: bool,
) -> Result<InboxItem> {
    if reason.trim().is_empty() {
        bail!("a withdrawal needs a reason");
    }
    let _lock = lock_inbox(root)?;
    let items_dir = items_dir_in(root);
    let path = item_path_in(&items_dir, item_id)?;
    let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
    let current: InboxItem =
        serde_json::from_slice(&bytes).with_context(|| format!("decode {}", path.display()))?;
    if current.kind != InboxKind::Question {
        bail!("{item_id} is a {}, not a question", current.kind.as_str());
    }
    if after_chat {
        let waiter = waiter_state_in(root, item_id);
        if !current.has_pending_decision()
            || origin_is_remote(&current)
            || waiter == WaiterState::Live
            || (current.is_blocking_question() && waiter != WaiterState::Dead)
            || current
                .payload
                .as_ref()
                .is_some_and(|payload| payload.secret_request.is_some())
        {
            return Ok(current);
        }
    }
    if current.withdrawn.as_deref() == Some(reason) {
        return Ok(current);
    }
    if current.answered_at_ms.is_some() {
        bail!("{item_id} is already settled; there is nothing to withdraw");
    }
    if origin_is_remote(&current) {
        bail!(
            "{item_id} was asked on {}; withdraw it there so its replicas follow",
            current.machine_id.as_deref().unwrap_or("another machine")
        );
    }
    if let Some(session) = by_session
        && current
            .session_id
            .as_deref()
            .map(crate::succession::current_or_self)
            .as_deref()
            != Some(session)
    {
        bail!(
            "{item_id} belongs to {}; only the session that asked can withdraw it",
            current.session_id.as_deref().unwrap_or("no session")
        );
    }
    let withdrawn = mutate_in(&items_dir, item_id, |item| {
        let now = crate::session::now_ms();
        item.answered_at_ms = Some(now);
        item.withdrawn = Some(reason.to_string());
        item.read_at_ms.get_or_insert(now);
        item.payload
            .get_or_insert_with(InboxPayload::default)
            .awaiting_answer = Some(false);
    })?;
    write_settlement_in(root, &withdrawn)?;
    Ok(withdrawn)
}

pub(crate) fn wants_session_answer_delivery(item: &InboxItem) -> bool {
    matches!(item.kind, InboxKind::Question | InboxKind::Share)
        && item.session_id.as_deref().is_some_and(|id| !id.is_empty())
        && item
            .payload
            .as_ref()
            .and_then(|payload| payload.secret_request.as_ref())
            .is_none()
}

fn needs_session_answer_delivery(item: &InboxItem) -> bool {
    wants_session_answer_delivery(item) && !origin_is_remote(item)
}

fn answer_mail_key(item_id: &str) -> String {
    format!("inbox-answer:{item_id}")
}

/// the sentence that opens every delivery of a person's answer, in chat and on the waiting command's stdout, so a short reply such as "1" is never mistaken for an exit code or a cut-off line.
pub(crate) fn answer_prefix(item_id: &str, title: &str) -> String {
    format!("The user answered your question \"{title}\" ({item_id}): ")
}

fn answer_mail_body_fields(
    item_id: &str,
    title: &str,
    answer: &str,
    answer_data: Option<&serde_json::Value>,
) -> String {
    match answer_data.and_then(|value| serde_json::to_string(value).ok()) {
        Some(json) => format!(
            "{}{answer}\n\n```json\n{json}\n```",
            answer_prefix(item_id, title)
        ),
        None => format!("{}{answer}", answer_prefix(item_id, title)),
    }
}

pub(crate) fn deliver_answer_to_local_session(
    item_id: &str,
    title: &str,
    session_id: &str,
    answer: &str,
    answer_data: Option<&serde_json::Value>,
) -> Result<bool> {
    let session_id = crate::succession::current(session_id)?;
    crate::session::with_record_lock(&session_id, || -> Result<bool> {
        let record = match crate::session::load_record_readonly(&session_id) {
            Ok(record) => record,
            Err(error)
                if error
                    .downcast_ref::<crate::session::SessionNotFound>()
                    .is_some() =>
            {
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        let body = answer_mail_body_fields(item_id, title, answer, answer_data);
        let message = crate::mailbox::deliver(
            &record.scope,
            "user",
            &record.id,
            &body,
            Some(&answer_mail_key(item_id)),
            None,
        )?;
        if message.from != "user" || message.body != body {
            bail!(
                "inbox item {item_id} already has a different queued answer; refusing a conflicting retry"
            );
        }
        crate::mailbox::release_pending(&record.scope, &record.id)?;
        Ok(true)
    })?
}

fn deliver_answer_to_session(
    item: &InboxItem,
    answer: &str,
    answer_data: Option<&serde_json::Value>,
) -> Result<()> {
    let Some(session_id) = item.session_id.as_deref() else {
        return Ok(());
    };
    let _ = deliver_answer_to_local_session(
        &item.item_id,
        &item.title,
        session_id,
        answer,
        answer_data,
    )?;
    Ok(())
}

/// what a settled question leaves behind after its row ages out: enough to answer a stale origin retry with the recorded decision. options, thread titles and delivery state stay with the row's lifetime.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettledAnswer {
    pub item_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_id: Option<String>,
    pub answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_data: Option<serde_json::Value>,
    pub answered_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawn: Option<String>,
}

fn settled_dir_in(root: &Path) -> PathBuf {
    root.join("settled-answers")
}

fn write_settlement_in(root: &Path, item: &InboxItem) -> Result<()> {
    let Some(answered_at_ms) = item.answered_at_ms else {
        return Ok(());
    };
    let dir = settled_dir_in(root);
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    write_json_atomic(
        &item_path_in(&dir, &item.item_id)?,
        &SettledAnswer {
            item_id: item.item_id.clone(),
            title: (!item.title.is_empty()).then(|| item.title.clone()),
            share_id: item
                .payload
                .as_ref()
                .and_then(|payload| payload.share_id.clone()),
            answer: item.answer.clone(),
            answer_data: item.answer_data.clone(),
            answered_at_ms,
            withdrawn: item.withdrawn.clone(),
        },
    )
}

pub fn load_settlement(item_id: &str) -> Result<Option<SettledAnswer>> {
    load_settlement_in(&inbox_dir()?, item_id)
}

fn load_settlement_in(root: &Path, item_id: &str) -> Result<Option<SettledAnswer>> {
    let path = item_path_in(&settled_dir_in(root), item_id)?;
    crate::paths::read_json_opt(&path)
}

pub fn settled_as_item(settled: SettledAnswer) -> InboxItem {
    let payload = settled.share_id.map(|share_id| InboxPayload {
        share_id: Some(share_id),
        ..InboxPayload::default()
    });
    InboxItem {
        item_id: settled.item_id,
        kind: InboxKind::Question,
        thread_key: String::new(),
        thread_title: String::new(),
        session_id: None,
        machine_id: None,
        project_id: None,
        title: settled.title.unwrap_or_default(),
        body: String::new(),
        severity: None,
        payload,
        created_at_ms: settled.answered_at_ms,
        read_at_ms: Some(settled.answered_at_ms),
        answered_at_ms: Some(settled.answered_at_ms),
        answer: settled.answer,
        answer_data: settled.answer_data,
        withdrawn: settled.withdrawn,
        muted: false,
        repeat_count: 0,
        last_repeat_ms: settled.answered_at_ms,
        digest: String::new(),
        escalated_at_ms: None,
        escalated_kind: None,
        escalated_ok: None,
    }
}

fn find_by_share_id_in(root: &Path, share_id: &str) -> Option<InboxItem> {
    if let Some(item) = load_items_in(&items_dir_in(root)).into_iter().find(|item| {
        item.payload
            .as_ref()
            .and_then(|payload| payload.share_id.as_deref())
            == Some(share_id)
    }) {
        return Some(item);
    }
    let entries = fs::read_dir(settled_dir_in(root)).ok()?;
    let mut best: Option<SettledAnswer> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let Ok(settled) = serde_json::from_slice::<SettledAnswer>(&bytes) else {
            continue;
        };
        if settled.share_id.as_deref() == Some(share_id)
            && best
                .as_ref()
                .is_none_or(|prev| settled.answered_at_ms >= prev.answered_at_ms)
        {
            best = Some(settled);
        }
    }
    best.map(settled_as_item)
}

pub fn load_item_or_settled(id: &str) -> Result<Option<InboxItem>> {
    let root = inbox_dir()?;
    load_item_or_settled_in(&root, id)
}

fn load_item_or_settled_in(root: &Path, id: &str) -> Result<Option<InboxItem>> {
    if let Ok(path) = item_path_in(&items_dir_in(root), id) {
        match fs::read(&path) {
            Ok(bytes) => {
                let item = serde_json::from_slice(&bytes)
                    .with_context(|| format!("decode {}", path.display()))?;
                return Ok(Some(item));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
        }
        if let Some(settled) = load_settlement_in(root, id)? {
            return Ok(Some(settled_as_item(settled)));
        }
    }
    Ok(find_by_share_id_in(root, id))
}

/// whether an item of this kind travels the reader lane, the federation link into the inbox the app reads: questions, shares and updates do, since the user reads one inbox on one machine. alerts do not: they already reach the coordinator over `FedClientMsg::Alert`, which owns their dedupe and retry budget, and accepting them here would double the row.
pub fn federates_to_reader(kind: InboxKind) -> bool {
    matches!(
        kind,
        InboxKind::Question | InboxKind::Share | InboxKind::Update
    )
}

/// write a replica of a peer's item, keeping the origin `item_id` and `machine_id` so the reader's copy and the waiting asker stay the same row. an already-answered replica wins: an origin retry must not un-answer a handled question.
pub fn accept_federated(item: InboxItem) -> Result<InboxItem> {
    let root = inbox_dir()?;
    accept_federated_with_policy(&root, item, InboxRetention::load()?)
}

#[cfg(test)]
fn accept_federated_in(root: &Path, item: InboxItem, max_items: usize) -> Result<InboxItem> {
    accept_federated_with_policy(root, item, test_retention(max_items))
}

fn accept_federated_with_policy(
    root: &Path,
    mut item: InboxItem,
    retention: InboxRetention,
) -> Result<InboxItem> {
    if !federates_to_reader(item.kind) {
        bail!(
            "{} items do not federate to the reader inbox",
            item.kind.as_str()
        );
    }
    if item.title.trim().is_empty() {
        bail!("inbox item title cannot be empty");
    }
    if item.body.len() > MAX_BODY_BYTES {
        bail!(
            "body is {} KB, the inbox limit is {} KB",
            item.body.len().div_ceil(1024),
            MAX_BODY_BYTES / 1024
        );
    }
    let _lock = lock_inbox(root)?;
    let items_dir = items_dir_in(root);
    let path = item_path_in(&items_dir, &item.item_id)?;
    if path.exists() {
        let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        let existing: InboxItem =
            serde_json::from_slice(&bytes).with_context(|| format!("decode {}", path.display()))?;
        if existing.answered_at_ms.is_some() || item.item_id.starts_with("fy-") {
            return Ok(existing);
        }
        if item.read_at_ms.is_none() {
            item.read_at_ms = existing.read_at_ms;
        }
    }
    if item.item_id.starts_with("fy-") {
        let archived = item_path_in(&root.join("evicted"), &item.item_id)?;
        if archived.exists() {
            return Ok(serde_json::from_slice(&fs::read(archived)?)?);
        }
    }
    // the row is gone but the decision is not: a stale origin retry of a settled question returns the recorded settlement instead of recreating a pending decision. no row is written, so the cap and delivery state are untouched.
    if item.kind == InboxKind::Question
        && let Some(settled) = load_settlement_in(root, &item.item_id)?
    {
        let mut kept = item.clone();
        kept.answer = settled.answer;
        kept.answer_data = settled.answer_data;
        kept.answered_at_ms = Some(settled.answered_at_ms);
        kept.withdrawn = settled.withdrawn;
        if kept.read_at_ms.is_none() {
            kept.read_at_ms = Some(settled.answered_at_ms);
        }
        return Ok(kept);
    }
    write_item_in(&items_dir, &item)?;
    if item.kind == InboxKind::Question && item.answered_at_ms.is_some() {
        write_settlement_in(root, &item)?;
    }
    let mut items = load_items_in(&items_dir);
    evict_to_cap_in(&items_dir, &mut items, retention, Some(&item.item_id))?;
    if item.kind == InboxKind::Share && !items.iter().any(|kept| kept.item_id == item.item_id) {
        bail!(
            "reader inbox did not retain federated share {}",
            item.item_id
        );
    }
    // eviction refuses unanswered questions, so losing one here is a regression and the reader would never see it.
    if item.has_pending_decision() && !items.iter().any(|kept| kept.item_id == item.item_id) {
        bail!(
            "reader inbox did not retain federated question {}",
            item.item_id
        );
    }
    Ok(item)
}

pub fn origin_is_remote(item: &InboxItem) -> bool {
    match (
        item.machine_id.as_deref(),
        crate::machine::this_machine_id(),
    ) {
        (Some(origin), Some(this)) => origin != this,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

fn pending_dir() -> Result<PathBuf> {
    Ok(inbox_dir()?.join("pending"))
}

fn pending_answers_dir() -> Result<PathBuf> {
    Ok(inbox_dir()?.join("pending-answers"))
}

pub fn queue_for_coordinator(item: &InboxItem) -> Result<()> {
    queue_for_coordinator_in(&inbox_dir()?, item)
}

fn queue_for_coordinator_in(root: &Path, item: &InboxItem) -> Result<()> {
    if !federates_to_reader(item.kind) {
        bail!(
            "{} items do not federate to the reader inbox",
            item.kind.as_str()
        );
    }
    let dir = root.join("pending");
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    write_json_atomic(&item_path_in(&dir, &item.item_id)?, item)
}

pub fn pending_for_coordinator() -> Result<Vec<InboxItem>> {
    load_pending_items(&pending_dir()?)
}

pub fn acknowledge_coordinator_item(item_id: &str) -> Result<()> {
    remove_pending_file(&pending_dir()?, item_id)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPeerAnswer {
    pub item_id: String,
    pub machine_id: String,
    pub answer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_data: Option<serde_json::Value>,
    pub answered_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

pub fn queue_answer_for_origin(item: &InboxItem) -> Result<()> {
    if !origin_is_remote(item) {
        return Ok(());
    }
    let Some(machine_id) = item.machine_id.clone() else {
        return Ok(());
    };
    let Some(answer) = item.answer.clone() else {
        bail!("cannot queue an answer that has not been recorded");
    };
    let pending = PendingPeerAnswer {
        item_id: item.item_id.clone(),
        machine_id,
        answer,
        answer_data: item.answer_data.clone(),
        answered_at_ms: item.answered_at_ms.unwrap_or_else(crate::session::now_ms),
        session_id: None,
        title: None,
    };
    let dir = pending_answers_dir()?;
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    write_json_atomic(&item_path_in(&dir, &pending.item_id)?, &pending)
}

pub fn queue_answer_for_session_owner(item: &InboxItem, owner_machine_id: &str) -> Result<()> {
    if crate::machine::this_machine_id().as_deref() == Some(owner_machine_id)
        || item.machine_id.as_deref() == Some(owner_machine_id)
    {
        return Ok(());
    }
    let Some(session_id) = item.session_id.clone() else {
        return Ok(());
    };
    let Some(answer) = item.answer.clone() else {
        bail!("cannot queue an answer that has not been recorded");
    };
    let pending = PendingPeerAnswer {
        item_id: item.item_id.clone(),
        machine_id: owner_machine_id.to_string(),
        answer,
        answer_data: item.answer_data.clone(),
        answered_at_ms: item.answered_at_ms.unwrap_or_else(crate::session::now_ms),
        session_id: Some(session_id),
        title: Some(item.title.clone()),
    };
    let dir = pending_answers_dir()?;
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let key = format!("{}--{}", pending.item_id, owner_machine_id);
    write_json_atomic(&item_path_in(&dir, &key)?, &pending)
}

pub fn all_pending_answers() -> Result<Vec<PendingPeerAnswer>> {
    load_pending_answers()
}

pub fn acknowledge_origin_answer_for(item_id: &str, machine_id: &str) -> Result<()> {
    let dir = pending_answers_dir()?;
    let scoped_key = format!("{item_id}--{machine_id}");
    remove_pending_file(&dir, &scoped_key)?;
    let legacy_path = item_path_in(&dir, item_id)?;
    if let Ok(bytes) = fs::read(&legacy_path)
        && let Ok(pending) = serde_json::from_slice::<PendingPeerAnswer>(&bytes)
        && pending.machine_id == machine_id
    {
        remove_pending_file(&dir, item_id)?;
    }
    Ok(())
}

/// a read receipt that must reach the machine that posted the item; without it the origin's `tm session inbox list` shows a share unread forever.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPeerRead {
    pub item_id: String,
    pub machine_id: String,
    pub read_at_ms: u64,
}

fn pending_reads_dir() -> Result<PathBuf> {
    Ok(inbox_dir()?.join("pending-reads"))
}

pub fn queue_read_for_origin(item: &InboxItem) -> Result<()> {
    if !origin_is_remote(item) {
        return Ok(());
    }
    let Some(machine_id) = item.machine_id.clone() else {
        return Ok(());
    };
    let Some(read_at_ms) = item.read_at_ms else {
        return Ok(());
    };
    let pending = PendingPeerRead {
        item_id: item.item_id.clone(),
        machine_id,
        read_at_ms,
    };
    let dir = pending_reads_dir()?;
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    write_json_atomic(&item_path_in(&dir, &pending.item_id)?, &pending)
}

pub fn pending_reads_for(machine_id: &str) -> Result<Vec<PendingPeerRead>> {
    Ok(load_pending_reads()?
        .into_iter()
        .filter(|pending| pending.machine_id == machine_id)
        .collect())
}

pub fn acknowledge_origin_read(item_id: &str) -> Result<()> {
    remove_pending_file(&pending_reads_dir()?, item_id)
}

fn load_pending_reads() -> Result<Vec<PendingPeerRead>> {
    Ok(read_pending_json(&pending_reads_dir()?)?
        .into_iter()
        .filter_map(|bytes| serde_json::from_slice::<PendingPeerRead>(&bytes).ok())
        .collect())
}

pub fn apply_origin_read(item_id: &str, read_at_ms: u64) -> Result<InboxItem> {
    mutate(item_id, |stored| mark_origin_read(stored, read_at_ms))
}

fn mark_origin_read(stored: &mut InboxItem, read_at_ms: u64) {
    if stored.read_at_ms.is_none() {
        stored.read_at_ms = Some(read_at_ms);
    }
}

fn load_pending_items(dir: &Path) -> Result<Vec<InboxItem>> {
    Ok(read_pending_json(dir)?
        .into_iter()
        .filter_map(|bytes| serde_json::from_slice::<InboxItem>(&bytes).ok())
        .collect())
}

fn load_pending_answers() -> Result<Vec<PendingPeerAnswer>> {
    Ok(read_pending_json(&pending_answers_dir()?)?
        .into_iter()
        .filter_map(|bytes| serde_json::from_slice::<PendingPeerAnswer>(&bytes).ok())
        .collect())
}

fn read_pending_json(dir: &Path) -> Result<Vec<Vec<u8>>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("read {}", dir.display())),
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|path| fs::read(&path).with_context(|| format!("read {}", path.display())))
        .collect()
}

fn remove_pending_file(dir: &Path, item_id: &str) -> Result<()> {
    let path = item_path_in(dir, item_id)?;
    match fs::remove_file(&path) {
        Ok(()) => {
            if let Ok(parent) = File::open(dir) {
                let _ = parent.sync_all();
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("remove {}", path.display())),
    }
}

fn mutate(item_id: &str, apply: impl FnOnce(&mut InboxItem)) -> Result<InboxItem> {
    let root = inbox_dir()?;
    let _lock = lock_inbox(&root)?;
    mutate_in(&items_dir_in(&root), item_id, apply)
}

/// read-modify-write one item, re-reading it from disk first, so a caller holding a stale store cannot write back fields it never touched (a repeat bump landing on a just-recorded answer would un-answer a question somebody is parked on). the inbox lock must already be held; see [`lock_inbox`].
fn mutate_in(
    items_dir: &Path,
    item_id: &str,
    apply: impl FnOnce(&mut InboxItem),
) -> Result<InboxItem> {
    let path = item_path_in(items_dir, item_id)?;
    let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
    let mut item: InboxItem =
        serde_json::from_slice(&bytes).with_context(|| format!("decode {}", path.display()))?;
    apply(&mut item);
    write_item_in(items_dir, &item)?;
    Ok(item)
}

/// one exclusive lock for the whole store, since collapse scans the whole thread and eviction ranks the whole store; a per-item lock would race both. writes are a few hundred bytes, so contention costs nothing.
fn lock_inbox(root: &Path) -> Result<crate::session_id::FileLock> {
    crate::session_id::FileLock::acquire(&root.join(".lock"))
}

pub fn set_thread_muted(thread_key: &str, muted: bool) -> Result<usize> {
    let root = inbox_dir()?;
    let _lock = lock_inbox(&root)?;
    let mut threads = load_muted_threads_in(&root);
    if muted {
        if !threads.iter().any(|thread| thread == thread_key) {
            threads.push(thread_key.to_string());
        }
    } else {
        threads.retain(|thread| thread != thread_key);
    }
    threads.sort();
    write_json_atomic(&muted_threads_path_in(&root), &threads)?;

    let items_dir = items_dir_in(&root);
    let mut touched = 0;
    for mut item in load_items_in(&items_dir) {
        if item.thread_key == thread_key && item.muted != muted {
            item.muted = muted;
            write_item_in(&items_dir, &item)?;
            touched += 1;
        }
    }
    Ok(touched)
}

fn load_muted_threads_in(root: &Path) -> Vec<String> {
    fs::read(muted_threads_path_in(root))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<String>>(&bytes).ok())
        .unwrap_or_default()
}

/// trim evictable rows to `max_items`, oldest first within a strict order: read items, unread shares and updates, alerts already handed to an owner, then the oldest unowned alerts. never evicted: an unanswered question, an unread share inside its delivery window, a share within its read grace (so a bulk read-mark cannot delete a week of deliveries), and structured decision receipts through the completed share window. unread shares past their window yield with updates, since exempting them once let a store reach 2744 against a cap of 500. unowned alerts yield last and oldest first, so the cap is an age-out for noise; aged-out unread alerts move to `evicted/` rather than being deleted. `protect` is the item the caller just wrote, which survives its own post.
fn evict_to_cap_in(
    items_dir: &Path,
    items: &mut Vec<InboxItem>,
    retention: InboxRetention,
    protect: Option<&str>,
) -> Result<()> {
    let max_items = retention.max_items;
    if max_items == 0 || items.len() <= max_items {
        return Ok(());
    }
    let now = crate::session::now_ms();
    let completed_share_retention_ms = crate::share::completed_share_retention_ms();
    let local_share_ids = std::cell::OnceCell::new();
    let evictable = |item: &&InboxItem| {
        if item.has_pending_decision() {
            return false;
        }
        if item.answer_data.is_some()
            && let Some(answered_at) = item.answered_at_ms
            && let Some(share_id) = item
                .payload
                .as_ref()
                .and_then(|payload| payload.share_id.as_ref())
            && (completed_share_retention_ms
                .is_none_or(|age| now.saturating_sub(answered_at) <= age)
                || local_share_ids
                    .get_or_init(|| {
                        crate::share::read_all_explicit()
                            .into_iter()
                            .map(|share| share.share_id)
                            .collect::<std::collections::HashSet<_>>()
                    })
                    .contains(share_id))
        {
            return false;
        }
        if item.item_id.starts_with("fy-") && item.read_at_ms.is_none() {
            return false;
        }
        if item.kind != InboxKind::Share {
            return true;
        }
        // an unread share inside its delivery window has not reached the reader yet: the row is what pops it on the phone, so deleting it loses the share. past the window it yields oldest-first with updates; a share read within the grace stays findable.
        match item.read_at_ms {
            None => retention
                .auto_open_max_age_ms
                .is_some_and(|age| now.saturating_sub(item.created_at_ms) > age),
            Some(read_at) => retention
                .share_read_grace_ms
                .is_none_or(|age| now.saturating_sub(read_at) > age),
        }
    };
    // rows the cap never evicts do not spend its budget: counting them left one evictable row, so each new alert deleted the one before it and repeat collapse never found its prior row.
    let over = items
        .iter()
        .filter(evictable)
        .count()
        .saturating_sub(max_items);
    if over == 0 {
        return Ok(());
    }
    let mut candidates: Vec<&InboxItem> = items
        .iter()
        .filter(|item| protect != Some(item.item_id.as_str()))
        .filter(evictable)
        .filter(|item| {
            if item.read_at_ms.is_some()
                || item.kind != InboxKind::Alert
                || item.escalated_ok == Some(true)
            {
                return true;
            }
            // info is a durable activity row with no promised reader. unknown and legacy spellings stay protected: deleting an alert this binary could not classify turns version skew into loss.
            crate::commands::alert::stored_severity_name(item.severity.as_deref())
                .and_then(|name| crate::commands::alert::AlertSeverity::parse(name).ok())
                .is_some_and(|severity| severity < crate::commands::alert::AlertSeverity::Warn)
        })
        .collect();
    candidates.sort_by_key(|item| (eviction_rank(item), item.created_at_ms));

    let mut doomed: Vec<String> = candidates
        .into_iter()
        .take(over)
        .map(|item| item.item_id.clone())
        .collect();
    let ranked = doomed.len();
    if doomed.len() < over {
        let mut oldest_unowned: Vec<&InboxItem> = items
            .iter()
            .filter(|item| protect != Some(item.item_id.as_str()))
            .filter(|item| !doomed.contains(&item.item_id))
            .filter(|item| !item.has_pending_decision())
            .filter(|item| item.kind == InboxKind::Alert)
            .filter(|item| item.escalated_ok != Some(true))
            .collect();
        oldest_unowned.sort_by_key(|item| item.created_at_ms);
        doomed.extend(
            oldest_unowned
                .into_iter()
                .take(over - doomed.len())
                .map(|item| item.item_id.clone()),
        );
    }
    // an unowned warn or critical alert leaving here was never read, so its row moves to `evicted/` instead of being deleted: the cap still bounds what every post parses and the content stays recoverable.
    let evicted_dir = items_dir.with_file_name("evicted");
    let mut gone = Vec::with_capacity(doomed.len());
    for (index, item_id) in doomed.iter().enumerate() {
        let path = item_path_in(items_dir, item_id)?;
        let left = if index >= ranked || item_id.starts_with("fy-") {
            fs::create_dir_all(&evicted_dir)
                .and_then(|()| fs::rename(&path, evicted_dir.join(format!("{item_id}.json"))))
        } else {
            fs::remove_file(&path)
        };
        // only a completed op or a NotFound lookup proves the row left; `exists()` reads EACCES or any io error as absence and would drop a present row.
        let absent = || {
            fs::symlink_metadata(&path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        };
        if left.is_ok() || absent() {
            gone.push(item_id.clone());
        }
    }
    items.retain(|item| !gone.contains(&item.item_id));
    Ok(())
}

fn eviction_rank(item: &InboxItem) -> u8 {
    if !item.is_unread() {
        return 0;
    }
    match item.kind {
        InboxKind::Update | InboxKind::Share => 1,
        InboxKind::Alert => 2,
        InboxKind::Question => 3,
    }
}

/// group items into threads, newest activity first, with unanswered questions pinned above everything and unread shares next, so approval shares stand apart from alert noise and a watcher posting every 30 seconds cannot push a parked agent below the fold.
pub fn threads(items: &[InboxItem]) -> Vec<InboxThread> {
    let mut by_key: HashMap<&str, Vec<&InboxItem>> = HashMap::new();
    for item in items {
        by_key
            .entry(item.thread_key.as_str())
            .or_default()
            .push(item);
    }
    let mut threads: Vec<InboxThread> = by_key
        .into_iter()
        .map(|(key, mut grouped)| {
            grouped.sort_by_key(|item| item.last_repeat_ms.max(item.created_at_ms));
            let latest = grouped.last().expect("group is non-empty");
            InboxThread {
                thread_key: key.to_string(),
                title: latest.thread_title.clone(),
                project_id: latest.project_id.clone(),
                machine_id: latest.machine_id.clone(),
                unread: grouped.iter().filter(|item| item.is_unread()).count(),
                blocking_questions: grouped
                    .iter()
                    .filter(|item| item.has_pending_decision())
                    .count(),
                muted: latest.muted,
                last_activity_ms: latest.last_repeat_ms.max(latest.created_at_ms),
                latest_title: latest.title.clone(),
                latest_kind: latest.kind,
                items: grouped.into_iter().cloned().collect(),
            }
        })
        .collect();
    threads.sort_by(|a, b| {
        (b.blocking_questions > 0)
            .cmp(&(a.blocking_questions > 0))
            .then_with(|| {
                let unread_share = |thread: &InboxThread| {
                    thread
                        .items
                        .iter()
                        .any(|item| item.kind == InboxKind::Share && item.is_unread())
                };
                unread_share(b).cmp(&unread_share(a))
            })
            .then(b.last_activity_ms.cmp(&a.last_activity_ms))
    });
    threads
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct InboxThread {
    pub thread_key: String,
    pub title: String,
    pub project_id: Option<String>,
    pub machine_id: Option<String>,
    pub unread: usize,
    pub blocking_questions: usize,
    pub muted: bool,
    pub last_activity_ms: u64,
    pub latest_title: String,
    pub latest_kind: InboxKind,
    pub items: Vec<InboxItem>,
}

/// one rolled-up line per thread: what a fresh coordinator reads instead of thousands of unread rows. built on [`threads`] so the digest and the list cannot disagree.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InboxDigestThread {
    pub thread_key: String,
    pub title: String,
    pub total: usize,
    pub unread: usize,
    pub blocking_questions: usize,
    pub alerts: usize,
    pub oldest_ms: u64,
    pub newest_ms: u64,
    pub latest_title: String,
    pub latest_kind: InboxKind,
}

pub fn digest(items: &[InboxItem]) -> Vec<InboxDigestThread> {
    threads(items)
        .into_iter()
        .map(|thread| {
            let oldest_ms = thread
                .items
                .iter()
                .map(|item| item.created_at_ms)
                .min()
                .unwrap_or(thread.last_activity_ms);
            InboxDigestThread {
                thread_key: thread.thread_key,
                title: thread.title,
                total: thread.items.len(),
                unread: thread.unread,
                blocking_questions: thread.blocking_questions,
                alerts: thread
                    .items
                    .iter()
                    .filter(|item| item.kind == InboxKind::Alert)
                    .count(),
                oldest_ms,
                newest_ms: thread.last_activity_ms,
                latest_title: thread.latest_title,
                latest_kind: thread.latest_kind,
            }
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxDelivery {
    pub notify: crate::config::InboxNotify,
    pub escalate_to: Option<String>,
}

/// apply the user's rules to one item; first match wins and no match is silent, so a push is something a rule must ask for.
pub fn decide(item: &InboxItem, config: &crate::config::InboxConfig, now_ms: u64) -> InboxDelivery {
    // items stored before severity existed hold the tier in this field; the spellings map one-to-one, so read them as what they meant.
    let severity = crate::commands::alert::stored_severity_name(item.severity.as_deref());
    let Some(rule) = config.rules.iter().find(|rule| {
        rule.match_on.matches(
            item.kind.as_str(),
            item.project_id.as_deref(),
            severity,
            &item.thread_key,
        )
    }) else {
        return InboxDelivery {
            notify: crate::config::InboxNotify::Silent,
            escalate_to: None,
        };
    };

    let escalate_to = rule
        .escalate
        .as_ref()
        // a rule fires once per item: `escalated_at_ms` makes `after_repeats = 3` mean "at the third repeat". it is the claim, deliberately, so a failed send is not retried every pass against a gone target; something reading `escalated_ok` picks up an item nobody was told about.
        .filter(|_| item.escalated_at_ms.is_none())
        .filter(|escalate| escalation_is_due(item, escalate, now_ms))
        .map(|escalate| escalate.to.clone());

    InboxDelivery {
        notify: rule.notify,
        escalate_to,
    }
}

fn escalation_is_due(
    item: &InboxItem,
    escalate: &crate::config::InboxEscalate,
    now_ms: u64,
) -> bool {
    let by_repeats = escalate
        .after_repeats
        .is_some_and(|threshold| item.repeat_count >= threshold);
    let by_age = escalate.or_unresolved_minutes.is_some_and(|minutes| {
        item.is_unread() && now_ms.saturating_sub(item.created_at_ms) >= minutes * 60_000
    });
    // a rule naming neither condition asks to hand off immediately (the old always-on alert delivery), so it must not silently never fire.
    if escalate.after_repeats.is_none() && escalate.or_unresolved_minutes.is_none() {
        return true;
    }
    by_repeats || by_age
}

/// items whose time-based escalation came due: the repeat condition is answered at post time because a repeat is a write, but "nobody has looked in twenty minutes" becomes true while nothing happens, so something must come back and ask.
pub fn due_escalations_for(items: &[InboxItem], now_ms: u64) -> Vec<(InboxItem, String)> {
    let Ok(config) = crate::config::Config::load() else {
        return Vec::new();
    };
    items
        .iter()
        .filter(|item| item.escalated_at_ms.is_none())
        .filter_map(|item| {
            let decision = decide(item, &config.inbox, now_ms);
            decision.escalate_to.map(|target| (item.clone(), target))
        })
        .collect()
}

/// hand one item to an agent and record it so it happens once. the only path from the inbox to an agent: "who owns this lane" has one implementation and escalating is the reader's policy decision.
pub fn escalate(item: &InboxItem, target: &str) -> Result<Option<String>> {
    // claim the item before delivering and treat a failed claim as fatal: the alert handler (on a repeat) and the reconcile loop (on age) can reach one item at once, a marker written after delivery lets both send, and a swallowed marker error lets a rule fire on every repeat.
    let mut already = false;
    mutate(&item.item_id, |stored| {
        already = stored.escalated_at_ms.is_some();
        if !already {
            stored.escalated_at_ms = Some(crate::session::now_ms());
            stored.escalated_kind = Some(EscalationKind::ManagerSend);
            stored.escalated_ok = None;
        }
    })
    .context("claim an inbox item for escalation")?;
    if already {
        return Ok(None);
    }

    // bracket the delivery so both outcomes are recorded: a failed send (wedged daemon, exited agent) would otherwise read as escalated forever.
    let delivered = (|| -> Result<String> {
        let client = crate::commands::federated::DaemonClient::load()
            .context("load daemon client to escalate an inbox item")?;

        let session_id = if target == "lane_manager" {
            client
                .get_json::<crate::commands::alert::AlertRoute>(&format!(
                    "/api/alerts/route?project={}",
                    item.project_id.as_deref().unwrap_or_default()
                ))
                .context("resolve the lane manager for an inbox escalation")?
                .session_id
        } else {
            target.to_string()
        };

        let repeats = if item.repeat_count > 0 {
            format!(" (x{})", item.repeat_count + 1)
        } else {
            String::new()
        };
        let path = crate::commands::federated::session_path(&session_id, "send");
        client
        .post_json_with_timeout::<_, crate::delivery::SendDelivery>(
            &path,
            &serde_json::json!({
                "text": format!("READ - inbox escalation{repeats}: {} - {}", item.title, item.body),
                "enter": true,
                "source_session": "inbox@local",
                "client_message_id": null,
                "priority": "urgent",
            }),
            std::time::Duration::from_secs(5),
        )
        .context("deliver an inbox escalation to its agent")?;

        Ok(session_id)
    })();

    match delivered {
        Ok(session_id) => {
            mutate(&item.item_id, |stored| stored.escalated_ok = Some(true))
                .context("record a delivered inbox escalation")?;
            Ok(Some(session_id))
        }
        Err(error) => {
            let _ = mutate(&item.item_id, |stored| stored.escalated_ok = Some(false));
            Err(error)
        }
    }
}

fn item_path_in(items_dir: &Path, item_id: &str) -> Result<PathBuf> {
    if item_id.is_empty()
        || !item_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        bail!("invalid inbox item id `{item_id}`");
    }
    Ok(items_dir.join(format!("{item_id}.json")))
}

fn write_item_in(items_dir: &Path, item: &InboxItem) -> Result<()> {
    fs::create_dir_all(items_dir).with_context(|| format!("create {}", items_dir.display()))?;
    write_json_atomic(&item_path_in(items_dir, &item.item_id)?, item)
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    crate::paths::atomic_write_json_private(path, value)
}

#[cfg(test)]
const TEST_AUTO_OPEN_MAX_AGE_MS: u64 = 24 * 60 * 60 * 1000;

#[cfg(test)]
fn test_retention(max_items: usize) -> InboxRetention {
    InboxRetention {
        max_items,
        auto_open_max_age_ms: Some(TEST_AUTO_OPEN_MAX_AGE_MS),
        share_read_grace_ms: Some(7 * 24 * 60 * 60 * 1000),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn final_share_session(id: &str, root: &Path) -> crate::session::SessionRecord {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "command": ["codex"],
            "pid": 999_999,
            "cwd": root,
            "scope": "test",
            "harness": "codex",
            "state": "idle",
            "started_at_ms": 1,
            "last_state_change_ms": 1,
            "socket_path": root.join("session.sock"),
            "pty_log_path": root.join("session.pty"),
            "events_path": root.join("events.jsonl"),
            "summary_path": root.join("summary.md"),
        }))
        .unwrap()
    }

    pub(crate) fn request_final_share_in<'a>(
        root: &'a Path,
        session_id: &'a str,
        turn_id: &str,
    ) -> impl Fn(&[crate::turns::TimelineEntry]) -> Vec<InboxItem> + 'a {
        let storage = FinalMessageStorage::new(root, session_id);
        write_json_atomic(&storage.request, &[turn_id]).unwrap();
        let session = final_share_session(session_id, root);
        move |entries| {
            deliver_final_messages_in(root, &session, entries, false, true, test_retention(2))
                .unwrap();
            load_pending_items(&root.join("pending")).unwrap()
        }
    }

    #[test]
    fn final_shares_settle_only_the_requested_turns_and_survive_replay() {
        use crate::turns::{TimelineKind, TimelineRole};

        let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        let origin = tempfile::tempdir().unwrap();
        let reader = tempfile::tempdir().unwrap();
        let ts = 1_795_182_000_001;
        let end = |seq, turn: &str, status: &str| crate::turns::TimelineEntry {
            turn_id: Some(turn.to_string()),
            marker: Some(status.to_string()),
            ..crate::turns::empty_entry(seq, ts + seq)
        };
        let reply = |seq, turn: &str, text: &str| crate::turns::TimelineEntry {
            turn_id: Some(turn.to_string()),
            role: TimelineRole::Assistant,
            kind: TimelineKind::Message,
            text: Some(text.to_string()),
            ..crate::turns::empty_entry(seq, ts + seq)
        };
        let long_body = format!("{}{}", "x".repeat(MAX_BODY_BYTES - 1), "🌴 beyond one page");
        let rows = vec![
            reply(1, "quiet", "previous answer"),
            end(2, "quiet", "completed"),
            reply(3, "requested", "still working"),
            reply(4, "requested", "ready to try"),
            end(5, "requested", "completed"),
            reply(6, "long", &long_body),
            end(7, "long", "completed"),
            reply(8, "interrupted", "partial answer"),
            end(9, "interrupted", "interrupted"),
            reply(10, "next", "the next turn has no request"),
            end(11, "next", "completed"),
        ];
        let session = final_share_session("session", origin.path());
        let deliver = |root: &Path, entries: &[_], final_messages| {
            deliver_final_messages_in(
                root,
                &session,
                entries,
                final_messages,
                true,
                test_retention(1),
            )
            .unwrap();
            load_pending_items(&root.join("pending")).unwrap()
        };
        let storage = FinalMessageStorage::new(origin.path(), "session");
        let requests = ["requested", "long", "interrupted"].map(str::to_string);
        write_json_atomic(&storage.request, &requests).unwrap();
        assert!(deliver(origin.path(), &rows[..4], false).is_empty());

        let pending = deliver(origin.path(), &rows, false);
        assert_eq!(pending.len(), 2);
        assert!(!storage.request.exists());
        assert_eq!(load_items_in(&items_dir_in(origin.path())).len(), 2);
        let first = pending
            .iter()
            .find(|item| item.body == "ready to try")
            .unwrap()
            .clone();
        let document = pending
            .into_iter()
            .find(|item| item.item_id != first.item_id)
            .unwrap();
        assert_eq!(document.kind, InboxKind::Share);
        assert!(document.body.is_empty());
        accept_federated_in(reader.path(), document.clone(), 1).unwrap();
        let attachment = document.payload.unwrap().share_id.unwrap();
        let record = crate::share::find_explicit_for_session(&session.id, &attachment).unwrap();
        assert_eq!(
            fs::read_to_string(record.source_path.unwrap()).unwrap(),
            long_body
        );
        accept_federated_in(reader.path(), first.clone(), 1).unwrap();
        mutate_in(&items_dir_in(reader.path()), &first.item_id, |item| {
            item.read_at_ms = Some(ts + 9);
        })
        .unwrap();

        fs::remove_file(&storage.cursor).unwrap();
        write_json_atomic(&storage.request, &requests).unwrap();
        assert_eq!(deliver(origin.path(), &rows, false).len(), 2);
        assert_eq!(
            accept_federated_in(reader.path(), first, 1)
                .unwrap()
                .read_at_ms,
            Some(ts + 9)
        );

        let auto = tempfile::tempdir().unwrap();
        assert_eq!(deliver(auto.path(), &rows, true).len(), 4);
    }

    #[test]
    fn inbox_keeps_unanswered_items_and_durable_settlements_under_retention() {
        {
            let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
            let root = inbox_dir().unwrap();
            let question = post_in(&root, item(InboxKind::Question, "ship?", "ship"), 500).unwrap();
            let items_dir = items_dir_in(&root);
            assert_eq!(snapshot().len(), 1);
            assert!(root.join(".project-id-v1").exists());
            let first = snapshot();
            let unchanged = load_items_snapshot_in(&items_dir);
            assert!(std::sync::Arc::ptr_eq(&first, &unchanged));

            record_answer_in(&root, &question.item_id, "yes").unwrap();
            let answered = snapshot();
            assert_eq!(answered[0].answer.as_deref(), Some("yes"));
            assert!(first[0].answer.is_none(), "held snapshots stay immutable");
            assert_eq!(
                stop_waiting_for_ended_askers_in(&root, |_| true)
                    .unwrap()
                    .len(),
                0
            );
            assert_eq!(load_items_in(&items_dir)[0].answer.as_deref(), Some("yes"));

            let other = tempfile::tempdir().unwrap();
            assert!(load_items_in(&items_dir_in(other.path())).is_empty());
            assert_eq!(load_items_in(&items_dir).len(), 1);

            let partial = items_dir.join("partial.json");
            fs::write(&partial, b"{").unwrap();
            assert_eq!(load_items_in(&items_dir).len(), 1);
            let mut recovered = question;
            recovered.item_id = "partial".to_string();
            fs::write(&partial, serde_json::to_vec(&recovered).unwrap()).unwrap();
            assert_eq!(load_items_in(&items_dir).len(), 2);
            fs::remove_file(&partial).unwrap();
            assert_eq!(load_items_in(&items_dir).len(), 1);
        }

        {
            let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
            let root = tempfile::tempdir().unwrap();
            let now_ms = crate::session::now_ms();
            let day_ago = now_ms - TEST_AUTO_OPEN_MAX_AGE_MS;

            let mut old_share = item(InboxKind::Share, "old share", "s-old");
            old_share.payload.share_id = Some("share-old".into());
            old_share.payload.auto_open = Some(true);
            let old_share = post_in(root.path(), old_share, 500).unwrap();
            backdate_created_in(root.path(), &old_share.item_id, day_ago - 1);

            let mut legacy_share = item(InboxKind::Share, "legacy share", "s-legacy");
            legacy_share.payload.share_id = Some("share-legacy".into());
            let legacy_share = post_in(root.path(), legacy_share, 500).unwrap();
            backdate_created_in(root.path(), &legacy_share.item_id, day_ago - 1);

            let mut fresh_share = item(InboxKind::Share, "fresh share", "s-fresh");
            fresh_share.payload.share_id = Some("share-fresh".into());
            fresh_share.payload.auto_open = Some(true);
            let fresh_share = post_in(root.path(), fresh_share, 500).unwrap();

            let alert = post_in(
                root.path(),
                item(InboxKind::Alert, "old alert", "s-alert"),
                500,
            )
            .unwrap();
            backdate_created_in(root.path(), &alert.item_id, day_ago - 1);

            let disarmed =
                disarm_stale_auto_open_in(root.path(), now_ms, TEST_AUTO_OPEN_MAX_AGE_MS).unwrap();
            assert_eq!(disarmed, 2, "old armed shares retire, nothing else");

            let old = load_in(root.path(), &old_share.item_id);
            assert_eq!(old.payload.unwrap().auto_open, Some(false));
            assert!(
                old.read_at_ms.is_none(),
                "disarming must not mark read: read drives eviction, and a retired delivery stays as history"
            );
            let legacy = load_in(root.path(), &legacy_share.item_id);
            assert_eq!(legacy.payload.unwrap().auto_open, Some(false));
            let fresh = load_in(root.path(), &fresh_share.item_id);
            assert_eq!(fresh.payload.unwrap().auto_open, Some(true));

            let rerun =
                disarm_stale_auto_open_in(root.path(), now_ms, TEST_AUTO_OPEN_MAX_AGE_MS).unwrap();
            assert_eq!(rerun, 0, "a second pass finds nothing to do");
        }

        {
            let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
            let root = tempfile::tempdir().unwrap();
            let mut no_wait = item(InboxKind::Question, "create and store keys?", "creds");
            no_wait.payload.awaiting_answer = Some(false);
            no_wait.payload.options = vec![
                InboxQuestionOption {
                    label: "Create and store keys".to_string(),
                },
                InboxQuestionOption {
                    label: "I will provide keys".to_string(),
                },
            ];
            let no_wait = post_in(root.path(), no_wait, 500).unwrap();
            assert!(
                !no_wait.is_blocking_question(),
                "no-wait has no active waiter"
            );

            let waiting = post_in(
                root.path(),
                item(InboxKind::Question, "cut the build?", "release"),
                1,
            )
            .unwrap();

            let remaining = load_items_in(&items_dir_in(root.path()));
            let kept = remaining
                .iter()
                .find(|kept| kept.item_id == no_wait.item_id)
                .expect("an unanswered no-wait question must survive cap pressure");
            assert!(
                remaining.iter().any(|kept| kept.item_id == waiting.item_id),
                "the parked question survives too"
            );
            assert_eq!(
                kept.payload.as_ref().map(|payload| payload.options.len()),
                Some(2),
                "the pending decision keeps its options"
            );
            assert!(
                kept.answered_at_ms.is_none() && kept.answer.is_none(),
                "the pending decision is untouched"
            );
            assert!(
                !kept.is_blocking_question(),
                "still nonblocking: wait state never became a settlement"
            );
        }

        {
            let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
            let root = tempfile::tempdir().unwrap();
            let question = InboxItem {
                item_id: "i-1-2-9".to_string(),
                kind: InboxKind::Question,
                thread_key: "r1".to_string(),
                thread_title: "asker (r1)".to_string(),
                session_id: Some("r1".to_string()),
                machine_id: Some("mc-peer".to_string()),
                project_id: None,
                title: "create and store keys?".to_string(),
                body: String::new(),
                severity: None,
                payload: Some(InboxPayload {
                    options: vec![
                        InboxQuestionOption {
                            label: "Create and store keys".to_string(),
                        },
                        InboxQuestionOption {
                            label: "I will provide keys".to_string(),
                        },
                    ],
                    awaiting_answer: Some(false),
                    ..InboxPayload::default()
                }),
                created_at_ms: 1_000,
                read_at_ms: None,
                answered_at_ms: None,
                answer: None,
                answer_data: None,
                muted: false,
                repeat_count: 0,
                last_repeat_ms: 1_000,
                digest: "d".to_string(),
                escalated_at_ms: None,
                escalated_kind: None,
                escalated_ok: None,
                withdrawn: None,
            };
            let accepted = accept_federated_in(root.path(), question.clone(), 500).unwrap();
            assert!(
                !accepted.is_blocking_question(),
                "no-wait stays nonblocking while pending"
            );
            answer_in(root.path(), "i-1-2-9", "Create and store keys");
            let mut stale = question.clone();
            stale.title = "create and store keys? (retry)".to_string();
            let kept = accept_federated_in(root.path(), stale, 500).unwrap();
            assert_eq!(kept.title, "create and store keys?");
            assert_eq!(
                kept.answer.as_deref(),
                Some("Create and store keys"),
                "stale replay preserves settlement while the row exists"
            );

            let filler = post_in(
                root.path(),
                item(InboxKind::Update, "replay finished", "soot"),
                1,
            )
            .unwrap();
            let remaining = load_items_in(&items_dir_in(root.path()));
            assert!(
                !remaining.iter().any(|item| item.item_id == "i-1-2-9"),
                "an answered question yields to the cap"
            );
            assert!(
                remaining.iter().any(|item| item.item_id == filler.item_id),
                "the fresh row survives"
            );

            let revived = accept_federated_in(root.path(), question.clone(), 1).unwrap();
            assert_eq!(
                revived.answer.as_deref(),
                Some("Create and store keys"),
                "a stale replay must not clear the recorded answer"
            );
            assert!(
                revived.answered_at_ms.is_some(),
                "a stale replay must not clear the settlement mark"
            );
            assert!(
                !revived.has_pending_decision(),
                "a stale replay must not recreate a pending decision"
            );
            assert!(
                !load_items_in(&items_dir_in(root.path()))
                    .iter()
                    .any(|item| item.item_id == "i-1-2-9"),
                "the settlement returns without writing a new row"
            );
        }

        {
            let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
            let origin = tempfile::tempdir().unwrap();
            let reader = tempfile::tempdir().unwrap();
            for title in ["first failure", "second failure"] {
                let mut alert = item(InboxKind::Alert, title, "production");
                alert.severity = Some("warn".into());
                post_in(reader.path(), alert, 1).unwrap();
            }
            let mut share = item(InboxKind::Share, "factory status", "r44965");
            share.payload.share_id = Some("share-file-r44965-proof".into());
            let sent = post_in(origin.path(), share, 1).unwrap();
            let accepted = accept_federated_in(reader.path(), sent, 1).unwrap();

            assert!(
                load_items_in(&items_dir_in(reader.path()))
                    .iter()
                    .any(|item| item.item_id == accepted.item_id),
                "the reader must keep a share it acknowledged to its sender"
            );
        }

        {
            let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
            let root = tempfile::tempdir().unwrap();
            let mut oversized = item(InboxKind::Update, "the whole plan", "deploy");
            oversized.body = "x".repeat(MAX_BODY_BYTES + 1);
            assert!(post_in(root.path(), oversized, 500).is_err());
            assert_eq!(load_items_in(&items_dir_in(root.path())).len(), 0);
        }
    }

    fn item(kind: InboxKind, title: &str, thread: &str) -> NewInboxItem {
        NewInboxItem {
            kind: Some(kind),
            title: title.to_string(),
            body: String::new(),
            thread: Some(thread.to_string()),
            session_id: Some("p1".into()),
            project_id: Some("team-machine".into()),
            ..NewInboxItem::default()
        }
    }

    fn backdate_created_in(root: &Path, item_id: &str, created_at_ms: u64) {
        let items_dir = items_dir_in(root);
        let path = item_path_in(&items_dir, item_id).unwrap();
        let mut item: InboxItem = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        item.created_at_ms = created_at_ms;
        write_item_in(&items_dir, &item).unwrap();
    }

    fn load_in(root: &Path, item_id: &str) -> InboxItem {
        let items_dir = items_dir_in(root);
        let path = item_path_in(&items_dir, item_id).unwrap();
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap()
    }

    #[test]
    fn inbox_answers_preserve_original_owner_and_do_not_duplicate_delivery() {
        {
            let root = tempfile::tempdir().unwrap();
            let mut question = InboxItem {
                item_id: "i-1-2-3".to_string(),
                kind: InboxKind::Question,
                thread_key: "r1".to_string(),
                thread_title: "asker (r1)".to_string(),
                session_id: Some("r1".to_string()),
                machine_id: Some("mc-peer".to_string()),
                project_id: None,
                title: "cut the build?".to_string(),
                body: String::new(),
                severity: None,
                payload: Some(InboxPayload {
                    awaiting_answer: Some(true),
                    ..InboxPayload::default()
                }),
                created_at_ms: 1_000,
                read_at_ms: None,
                answered_at_ms: None,
                answer: None,
                answer_data: None,
                muted: false,
                repeat_count: 0,
                last_repeat_ms: 1_000,
                digest: "d".to_string(),
                escalated_at_ms: None,
                escalated_kind: None,
                escalated_ok: None,
                withdrawn: None,
            };
            let stored = accept_federated_in(root.path(), question.clone(), 500).unwrap();
            assert_eq!(stored.item_id, "i-1-2-3");
            assert_eq!(stored.machine_id.as_deref(), Some("mc-peer"));

            answer_in(root.path(), "i-1-2-3", "wait");
            question.title = "cut the build? (retry)".to_string();
            let kept = accept_federated_in(root.path(), question, 500).unwrap();
            assert_eq!(kept.answer.as_deref(), Some("wait"));
            assert_eq!(kept.title, "cut the build?");
        }

        {
            let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
            write_answer_test_session("ask-sess-shared-1", "ask-scope-shared");
            let root = tempfile::tempdir().unwrap();
            let now = crate::session::now_ms();
            let remote = InboxItem {
                item_id: "i-remote-1".to_string(),
                kind: InboxKind::Question,
                thread_key: "ask-sess-shared-1".to_string(),
                thread_title: "asker (ask-sess-shared-1)".to_string(),
                session_id: Some("ask-sess-shared-1".to_string()),
                machine_id: Some("mc-peer".to_string()),
                project_id: None,
                title: "create and store keys?".to_string(),
                body: String::new(),
                severity: None,
                payload: Some(InboxPayload {
                    options: vec![InboxQuestionOption {
                        label: "Create and store keys".to_string(),
                    }],
                    awaiting_answer: Some(false),
                    ..InboxPayload::default()
                }),
                created_at_ms: now,
                read_at_ms: None,
                answered_at_ms: None,
                answer: None,
                answer_data: None,
                muted: false,
                repeat_count: 0,
                last_repeat_ms: now,
                digest: "d".to_string(),
                escalated_at_ms: None,
                escalated_kind: None,
                escalated_ok: None,
                withdrawn: None,
            };
            write_item_in(&items_dir_in(root.path()), &remote).expect("stage remote question");

            let answered = record_answer_in(root.path(), "i-remote-1", "Create and store keys")
                .expect("remote-origin answer still settles");
            assert_eq!(answered.answer.as_deref(), Some("Create and store keys"));
            assert!(
                load_settlement_in(root.path(), "i-remote-1")
                    .expect("read settlement")
                    .is_some(),
                "the settlement still preserves the decision for stale retries"
            );
            assert!(
                crate::mailbox::read_unread("ask-scope-shared", "ask-sess-shared-1")
                    .expect("read mailbox")
                    .is_empty(),
                "no delivery to a local session that merely shares the id"
            );
        }

        {
            let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
            write_answer_test_session("ask-sess-red-1", "ask-scope-red");
            let root = tempfile::tempdir().unwrap();
            let item = post_in(
                root.path(),
                no_wait_question("ask-sess-red-1", "create and store keys?"),
                500,
            )
            .unwrap();

            let answered = record_answer_in(root.path(), &item.item_id, "Create and store keys")
                .expect("answer records");
            assert_eq!(answered.answer.as_deref(), Some("Create and store keys"));

            let mail = crate::mailbox::read_unread("ask-scope-red", "ask-sess-red-1")
                .expect("read mailbox");
            assert_eq!(mail.len(), 1, "one human answer message, no more");
            assert_eq!(
                mail[0].client_message_id.as_deref(),
                Some(format!("inbox-answer:{}", item.item_id).as_str()),
                "keyed by item id so retries land once"
            );
            assert!(
                mail[0].body.contains("Create and store keys"),
                "the session reads the human answer: {}",
                mail[0].body
            );
            assert!(
                mail[0].deliver_after_ms.is_none(),
                "due immediately through the existing wrapper nudge"
            );
        }

        {
            let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
            write_answer_test_session("ask-sess-dedupe-1", "ask-scope-dedupe");
            let root = tempfile::tempdir().unwrap();
            let item = post_in(
                root.path(),
                no_wait_question("ask-sess-dedupe-1", "create and store keys?"),
                500,
            )
            .unwrap();
            record_answer_in(root.path(), &item.item_id, "Create and store keys").unwrap();

            let again =
                record_answer_in(root.path(), &item.item_id, "Create and store keys").unwrap();
            assert_eq!(again.answer.as_deref(), Some("Create and store keys"));
            assert_eq!(
                crate::mailbox::read_unread("ask-scope-dedupe", "ask-sess-dedupe-1")
                    .expect("read mailbox")
                    .len(),
                1,
                "a duplicate press must not enqueue another copy"
            );

            let dir = answer_test_mailbox_dir("ask-scope-dedupe", "ask-sess-dedupe-1");
            std::fs::create_dir_all(dir.join("consumed")).expect("consumed dir");
            std::fs::rename(
                dir.join("000001.json"),
                dir.join("consumed").join("000001.json"),
            )
            .expect("consume the answer message");
            assert!(
                crate::mailbox::read_unread("ask-scope-dedupe", "ask-sess-dedupe-1")
                    .expect("read mailbox")
                    .is_empty(),
                "consumed setup: nothing pending"
            );
            record_answer_in(root.path(), &item.item_id, "Create and store keys").unwrap();
            let all = crate::mailbox::read_all("ask-scope-dedupe", "ask-sess-dedupe-1")
                .expect("read all mail");
            assert_eq!(
                all.len(),
                1,
                "a replay after consume must not enqueue another copy"
            );
            assert_eq!(
                all[0].client_message_id.as_deref(),
                Some(format!("inbox-answer:{}", item.item_id).as_str())
            );

            let conflict = record_answer_in(root.path(), &item.item_id, "I will provide keys");
            assert!(
                conflict.is_err(),
                "a retried answer must not silently disagree with the durable message"
            );
            let kept = load_in(root.path(), &item.item_id);
            assert_eq!(
                kept.answer.as_deref(),
                Some("Create and store keys"),
                "the first delivered answer keeps its identity"
            );
            assert_eq!(
                crate::mailbox::read_all("ask-scope-dedupe", "ask-sess-dedupe-1")
                    .expect("read all mail")
                    .len(),
                1,
                "the refused answer queues nothing"
            );
        }

        {
            let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
            let remote_exec_root = tempfile::tempdir().unwrap();
            let item = post_in(
                remote_exec_root.path(),
                no_wait_question("b125290", "deploy ready?"),
                500,
            )
            .unwrap();
            let recorded = record_answer_in(remote_exec_root.path(), &item.item_id, "ship it")
                .expect("remote-exec host records answer without local session record");
            assert_eq!(recorded.answer.as_deref(), Some("ship it"));

            write_answer_test_session("b125290", "remote-exec-scope");
            record_federated_answer(
                &item.item_id,
                "ship it",
                None,
                Some("b125290"),
                Some("deploy ready?"),
            )
            .expect("owning host delivers federated answer straight to session mailbox");
            let mail = crate::mailbox::read_unread("remote-exec-scope", "b125290")
                .expect("read owning session mailbox");
            assert_eq!(mail.len(), 1);
            assert_eq!(mail[0].from, "user");
            assert!(mail[0].body.contains("ship it"));
            assert_eq!(
                mail[0].client_message_id.as_deref(),
                Some(format!("inbox-answer:{}", item.item_id).as_str())
            );
        }
    }

    fn answer_in(root: &Path, item_id: &str, answer: &str) {
        record_answer_in(root, item_id, answer).unwrap();
    }

    fn write_answer_test_session(id: &str, scope: &str) {
        let record: crate::session::SessionRecord = serde_json::from_value(serde_json::json!({
            "id": id,
            "pid": 1,
            "command": ["test"],
            "cwd": "/tmp/proj",
            "scope": scope,
            "harness": "codex",
            "state": "running",
            "awaiting_answer": false,
            "started_at_ms": 1,
            "socket_path": format!("/tmp/{id}.sock"),
            "pty_log_path": format!("/tmp/{id}.pty.log"),
            "events_path": format!("/tmp/{id}.events.jsonl"),
            "summary_path": format!("/tmp/{id}.md"),
        }))
        .expect("test session record");
        crate::session::write_record(&record).expect("persist test session record");
    }

    fn no_wait_question(session_id: &str, title: &str) -> NewInboxItem {
        NewInboxItem {
            kind: Some(InboxKind::Question),
            title: title.to_string(),
            body: String::new(),
            thread: None,
            session_id: Some(session_id.to_string()),
            project_id: Some("team-machine".to_string()),
            payload: InboxPayload {
                options: vec![InboxQuestionOption {
                    label: "Create and store keys".to_string(),
                }],
                awaiting_answer: Some(false),
                ..InboxPayload::default()
            },
            ..NewInboxItem::default()
        }
    }

    fn answer_test_mailbox_dir(scope: &str, session_id: &str) -> std::path::PathBuf {
        crate::paths::scope_dir(scope)
            .expect("scope dir")
            .join("mailbox")
            .join(session_id)
    }
}
