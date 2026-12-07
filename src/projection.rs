//! Engine-neutral projection: durable session history → derived store rows.
//!
//! Everything here is a pure function of the durable sources (the per-session
//! event log) and the projection cursor. No storage engine appears in this
//! module, deliberately: it is the half of the mirror that must survive any
//! store replacement unchanged, and the half whose behaviour the
//! `durable_history_contract` tests below pin.
//!
//! The contract these types encode, learned from a production data-loss
//! incident (`313f95d8`, 87 durable messages projected as 5 rows):
//!
//! 1. The durable event log is the truth. The derived store is a cache of a
//!    fold over it, and can always be rebuilt from zero.
//! 2. [`MirrorSeq`] is a claim about what the store *durably holds*. It may
//!    only advance past a write that actually landed — see [`MirrorSeq::advanced`].
//! 3. Losing the derived store must cost nothing but the work to refold it.
//!
//! Scope note, so the next reader does not mistake it for an omission: of the
//! projected classes, only messages carry a persistent cursor. the
//! reconcile pass re-upserts every session, task, project and worktree from a
//! full enumeration of the durable source on every tick and then prunes to that
//! same set (`write_tasks_prune`, `write_sessions_reconcile`,
//! `write_projects_prune`, `write_worktrees_prune`), so losing their rows costs
//! exactly one tick and cannot amputate history. messages are the class that
//! can, which is where the incident happened and what these tests therefore
//! cover in depth. turn consumers fold the durable event log directly instead
//! of maintaining a second derived row.

/// Keep only the most-recent N compact chat rows per session in the Zero store.
/// Consecutive tool and file activity becomes one message row, so retention is
/// row-count based instead of raw event-sequence distance. Full detail stays in
/// the durable event log (the REST `/context` + terminal/transcript lanes).
pub(crate) const MESSAGE_MIRROR_WINDOW: u64 = 500;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MirrorSeq {
    pub(crate) last_message_seq: u64,
    pub(crate) event_file: Option<EventFileFingerprint>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct EventFileFingerprint {
    pub(crate) len: u64,
    modified_ns: u128,
}

/// What one mirror tick folded, and whether each side's write actually landed
/// in the derived store.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MirrorWrite {
    pub(crate) max_message_seq: u64,
    pub(crate) messages_landed: bool,
    pub(crate) event_file: Option<EventFileFingerprint>,
}

impl MirrorSeq {
    /// Advance the cursor for one tick's outcome.
    ///
    /// The cursor is a record of what the derived store *durably holds*, so it
    /// only moves for a side whose write landed. Advancing it past a dropped
    /// write is permanent history loss: later folds project only above the
    /// watermark, so those rows are never reconsidered and the session's floor
    /// climbs instead of being rebuilt. Leaving `event_file`
    /// unset on failure is what schedules the retry — [`mirror_should_scan`]
    /// rescans a session whose fingerprint is missing, which refolds the whole
    /// log from the durable event file.
    ///
    /// This is the rule that `313f95d8` fixed in production, where a watermark
    /// that advanced over a failed write left 87 durable messages projected as
    /// 5 rows.
    pub(crate) fn advanced(self, write: MirrorWrite) -> MirrorSeq {
        MirrorSeq {
            last_message_seq: if write.messages_landed {
                self.last_message_seq.max(write.max_message_seq)
            } else {
                self.last_message_seq
            },
            event_file: if write.messages_landed {
                write.event_file
            } else {
                None
            },
        }
    }
}

/// What a reconcile pass is allowed to do with the keep set a scan produced.
///
/// The keep set is returned by value rather than read from the caller's slice so
/// a prune cannot be issued without first consulting [`prune_plan`].
pub(crate) enum PrunePlan<'a> {
    /// The scan is authoritative: delete every row outside this set.
    PruneTo(&'a [String]),
    /// The scan could not be trusted. Leave the store alone.
    Skip,
}

/// Decide whether a scan's keep set may be treated as authoritative.
///
/// A reconcile deletes every derived row outside its keep set, so an empty keep
/// set is the dangerous case: "this class is genuinely empty" and "my scan
/// found nothing because it failed" are indistinguishable at this point, and
/// acting on the second reading deletes everything.
///
/// This is the same shape as the cursor rule above. A failed read must never be
/// allowed to look like an empty truth. Production incident `72b29284` is what
/// it costs when the reconcile half is missing entirely: 15 duplicate projects
/// and roughly 1300 phantom sessions on device.
pub(crate) fn prune_plan(keep: &[String]) -> PrunePlan<'_> {
    if keep.is_empty() {
        PrunePlan::Skip
    } else {
        PrunePlan::PruneTo(keep)
    }
}

pub(crate) fn event_file_fingerprint(path: &std::path::Path) -> Option<EventFileFingerprint> {
    event_file_fingerprint_through(path, None)
}

pub(crate) fn event_file_fingerprint_through(
    path: &std::path::Path,
    len: Option<u64>,
) -> Option<EventFileFingerprint> {
    let meta = std::fs::metadata(path).ok()?;
    let modified_ns = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    Some(EventFileFingerprint {
        len: len.unwrap_or(meta.len()),
        modified_ns,
    })
}

pub(crate) fn mirror_should_scan(
    previous: MirrorSeq,
    current: Option<EventFileFingerprint>,
) -> bool {
    current.is_none() || previous.event_file != current
}

/// The per-kind display fields a `message` row carries beyond its identity
/// (`id`/`session_id`/`seq`/`kind`/`ts_ms`). The GUI's session-detail renders
/// each kind from these — see `message_fields_for_entry` for the contract.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct MessageFields {
    /// `title not null default ''` — never `None`.
    pub title: String,
    pub body: Option<String>,
    pub status: Option<String>,
    /// jsonb array `[{label, description}]` for question rows; `None` otherwise.
    pub options: Option<serde_json::Value>,
}

#[derive(serde::Serialize)]
pub(crate) struct MessageInsertRow {
    pub(crate) id: String,
    pub(crate) session_id: String,
    pub(crate) seq: i64,
    pub(crate) kind: String,
    pub(crate) title: String,
    pub(crate) body: Option<String>,
    pub(crate) sender: Option<serde_json::Value>,
    pub(crate) status: Option<String>,
    pub(crate) options: Option<serde_json::Value>,
    pub(crate) ts_ms: i64,
}

pub(crate) const ACTIVITY_GROUP_EDGE_ITEMS: usize = 3;
pub(crate) const ACTIVITY_GROUP_ITEM_BODY_MAX: usize = 2_000;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct StoredActivityGroup {
    count: usize,
    #[serde(default)]
    summary: crate::turns::ActivityGroupSummaryCounts,
    items: Vec<StoredActivityItem>,
}

pub(crate) type StoredActivityItem = crate::turns::TimelineActivityItem;

pub(crate) struct ActivityGroup<'a> {
    boundary_seq: Option<u64>,
    entries: Vec<&'a crate::turns::TimelineEntry>,
    anchor: &'a crate::turns::TimelineEntry,
    id_override: Option<&'a str>,
    // a fleet command's own group, keyed by the call's seq.
    fleet_seq: Option<u64>,
}

// a call that drives the fleet reads as its own timeline event instead of
// folding into the tool burst around it, so clients can show it as one chip.
const FLEET_VERBS: &[&str] = &[
    "send", "run", "share", "handoff", "respawn", "stop", "finish", "ask", "update", "alert",
    "task", "wait", "git",
];

const RUN_VALUE_FLAGS: &[&str] = &[
    "-s",
    "--slug",
    "-m",
    "--model",
    "-e",
    "--effort",
    "--group",
    "--runner",
    "--profile",
    "--who",
    "-p",
    "--prompt",
    "--brief",
    "--cwd",
    "-w",
    "--worktree",
    "--task",
    "--machine",
    "--pool",
    "--execution-target",
    "--account",
    "--account-strategy",
    "--account-pool",
    "--wait-timeout",
    "--window",
    "--cores",
    "--max",
    "--prepare",
    "--kind",
    "--param",
    "--permissions",
    "--compact-at",
    "--parent",
    "--parent-id",
    "--option",
    "--avoid",
    "--tier-authority",
    "--account-authority",
];

const RUN_AGENT_FLAGS: &[&str] = &[
    "-s",
    "--slug",
    "-m",
    "--model",
    "--group",
    "--runner",
    "--profile",
    "--who",
    "--task",
];

const RUN_PROMPT_FLAGS: &[&str] = &["-p", "--prompt", "--brief"];

const RUN_SHELL_FLAGS: &[&str] = &[
    "--window",
    "--pool",
    "--wait",
    "--wait-timeout",
    "--cores",
    "--max",
    "--prepare",
    "--kind",
];

const SHARE_SUBCOMMANDS: &[&str] = &["get", "list", "open", "show", "help"];

fn is_agent_run_command(args: &[&str]) -> bool {
    let mut has_double_dash = false;
    let mut has_shell_flag = false;
    let mut has_agent_selector = false;
    let mut has_prompt = false;
    let mut first_positional: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        let word = args[i];
        if word == "--" {
            has_double_dash = true;
            break;
        }
        if word.starts_with('-') {
            let (flag, inline_val) = match word.split_once('=') {
                Some((k, v)) => (k, Some(v)),
                None => (word, None),
            };
            if matches!(flag, "--help" | "-h" | "--dry-run") {
                return false;
            }
            if RUN_SHELL_FLAGS.contains(&flag) {
                has_shell_flag = true;
            }
            if RUN_AGENT_FLAGS.contains(&flag) {
                has_agent_selector = true;
            }
            if RUN_PROMPT_FLAGS.contains(&flag) {
                has_prompt = true;
            }
            if inline_val.is_none() && RUN_VALUE_FLAGS.contains(&flag) {
                i += 1;
            }
            i += 1;
            continue;
        }
        if word.starts_with('<')
            || word.starts_with('>')
            || word
                .trim_start_matches(|c: char| c.is_ascii_digit())
                .starts_with(['<', '>'])
        {
            if matches!(
                word.trim_start_matches(|c: char| c.is_ascii_digit()),
                "<" | ">" | ">>" | ">&" | "<&"
            ) {
                i += 1;
            }
            i += 1;
            continue;
        }
        if first_positional.is_none() {
            first_positional = Some(word);
        }
        i += 1;
    }
    if matches!(first_positional, Some("local" | "sh"))
        || first_positional.is_some_and(|w| w.ends_with('…'))
    {
        return false;
    }
    if (has_double_dash || has_shell_flag) && !has_agent_selector {
        return false;
    }
    let has_complete_runner =
        first_positional.is_some_and(|w| !w.ends_with('…') && !w.starts_with(['.', '/', '~']));
    has_agent_selector || has_prompt || has_complete_runner
}

pub(crate) fn fleet_command_verb(command: &str) -> Option<&'static str> {
    // adapters preview a command as plain text or json (`{"cmd":"tm send ..."}`,
    // `["bash","-lc","tm run ..."]`), so quotes and brackets also end a segment.
    command
        .split(['&', ';', '|', '(', '"', '\'', ',', '[', '{'])
        .find_map(|segment| {
            let mut words = segment
                .split_whitespace()
                .skip_while(|word| word.contains('=') && !word.starts_with('-'));
            if words.next()? != "tm" {
                return None;
            }
            let verb = words.next()?;
            let matched = FLEET_VERBS
                .iter()
                .copied()
                .find(|candidate| *candidate == verb)?;
            let rest: Vec<&str> = words.collect();
            if matched == "run" && !is_agent_run_command(&rest) {
                return None;
            }
            if matched == "share"
                && (rest.is_empty()
                    || rest.first().is_some_and(|w| SHARE_SUBCOMMANDS.contains(w))
                    || rest
                        .iter()
                        .any(|w| matches!(*w, "--help" | "-h" | "--watch")))
            {
                return None;
            }
            if matched == "task"
                && !matches!(
                    rest.first().copied(),
                    Some("create" | "update" | "slots" | "link")
                )
            {
                return None;
            }
            if matched == "wait" {
                let is_arming = rest.iter().any(|w| {
                    let flag = w.split_once('=').map_or(*w, |(k, _)| k);
                    matches!(
                        flag,
                        "--exec" | "--reply" | "--task" | "--board" | "--pid" | "--process-exit"
                    )
                });
                let is_non_arming = rest.iter().any(|w| {
                    let flag = w.split_once('=').map_or(*w, |(k, _)| k);
                    matches!(flag, "--help" | "-h" | "--list" | "--cancel" | "--open")
                });
                if !is_arming || is_non_arming {
                    return None;
                }
            }
            if matched == "git" {
                let is_mutating_git = match rest.first().copied() {
                    Some("land") => {
                        !rest
                            .get(1)
                            .is_some_and(|w| matches!(*w, "status" | "list" | "help"))
                            && !rest
                                .iter()
                                .any(|w| matches!(*w, "--dry-run" | "--help" | "-h"))
                    }
                    Some("worktree") => {
                        matches!(rest.get(1).copied(), Some("add" | "remove"))
                            && !rest.iter().any(|w| matches!(*w, "--help" | "-h"))
                    }
                    _ => false,
                };
                if !is_mutating_git {
                    return None;
                }
            }
            Some(matched)
        })
}

pub(crate) struct FederatedBoundarySeed {
    pub(crate) boundary_seq: u64,
    pub(crate) group_id: Option<String>,
}

/// Project a timeline entry into the per-kind `message` display fields. PURE
/// (no I/O) so it carries a unit-testable input→output contract. The skeleton
/// projection used to write the kind label into `title` and drop everything
/// else; this populates each kind's real fields:
///
/// - `message`     → title = role (`user`/`assistant`), body = text.
/// - `tool_call`   → title = tool name, body = args preview,
///   status = `running`/`done`, or `error` when the result outcome is an error.
/// - `question`    → title = `question` (role), body = prompt text,
///   options = `[{label, description}]`.
/// - `file_change` → title = change-type (`added`/`modified`/`deleted`/`unknown`),
///   body = path.
/// - `turn_marker` → title = marker text (turn trigger / end status).
pub(crate) fn message_fields_for_entry(entry: &crate::turns::TimelineEntry) -> MessageFields {
    use crate::turns::TimelineKind;

    // role string (`user`/`assistant`/`tool`/`question`/`file`/`state`) — the
    // legacy skeleton title; reused where it's still the right title.
    let role = serde_json::to_value(entry.role)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();

    match entry.kind {
        TimelineKind::ToolCall => {
            // `error` overrides the running/done status when the result failed —
            // ToolStatus has no Error variant; the failure lives in `result`.
            let status = match &entry.result {
                Some(crate::activity::ToolResult::Error { .. }) => Some("error".to_string()),
                _ => entry.status.clone(),
            };
            MessageFields {
                title: entry.tool.clone().unwrap_or_default(),
                body: entry.args_preview.clone(),
                status,
                options: None,
            }
        }
        TimelineKind::Question => MessageFields {
            title: role,
            body: entry.text.clone(),
            status: None,
            // serialize to the [{label, description}] jsonb shape the GUI reads.
            options: entry
                .options
                .as_ref()
                .and_then(|opts| serde_json::to_value(opts).ok()),
        },
        TimelineKind::FileChange => MessageFields {
            // change-type (added/modified/deleted/unknown) as the title.
            title: entry
                .change
                .and_then(|c| serde_json::to_value(c).ok())
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default(),
            body: entry.path.clone(),
            status: None,
            options: None,
        },
        TimelineKind::TurnMarker => MessageFields {
            // the turn trigger / end status string.
            title: entry.marker.clone().unwrap_or_default(),
            body: None,
            status: None,
            options: None,
        },
        TimelineKind::ActivityGroup => {
            let items = entry.activity_items.clone().unwrap_or_default();
            let count = entry.activity_count.unwrap_or(items.len());
            MessageFields {
                title: entry.tool.clone().unwrap_or_default(),
                body: serde_json::to_string(&StoredActivityGroup {
                    count,
                    summary: entry
                        .activity_summary
                        .clone()
                        .unwrap_or_else(|| activity_group_summary_counts_with_total(&items, count)),
                    items,
                })
                .ok(),
                status: entry.status.clone(),
                options: None,
            }
        }
        // message + session_diff: role is the title, text is the body.
        TimelineKind::Message
        | TimelineKind::SessionDiff
        | TimelineKind::Share
        | TimelineKind::Notice => MessageFields {
            title: role,
            body: entry.text.clone(),
            status: None,
            options: None,
        },
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct TimelineItemSources {
    shares: Option<EventFileFingerprint>,
    causes: Option<EventFileFingerprint>,
    exited_at_ms: Option<u64>,
}

impl TimelineItemSources {
    pub(crate) fn revision(&self) -> String {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        self.hash(&mut hasher);
        format!("{:016x}", hasher.finish())
    }

    pub(crate) fn of(record: &crate::session::SessionRecord) -> Self {
        let shares = crate::paths::share_record_path(&record.id)
            .ok()
            .and_then(|path| event_file_fingerprint(&path));
        Self {
            shares,
            causes: event_file_fingerprint(&crate::events::cause_history_path(&record.events_path)),
            exited_at_ms: record.exited_at_ms,
        }
    }
}

pub(crate) fn read_timeline_items(
    record: &crate::session::SessionRecord,
) -> anyhow::Result<Vec<crate::turns::TimelineEntry>> {
    use crate::turns::TimelineKind;

    let history = crate::events::read_cause_history(&record.events_path)?;
    let mut items = Vec::new();
    for receipt in history.iter().flat_map(|history| history.timeline()) {
        let mut entry = crate::turns::empty_entry(0, receipt.ts_ms);
        entry.id = format!("{}:notice:{}:{}", record.id, receipt.ts_ms, receipt.action);
        entry.kind = TimelineKind::Notice;
        entry.text = Some(receipt.summary());
        items.push(entry);
    }
    if let Some(exited_at_ms) = record.exited_at_ms
        && !items
            .iter()
            .any(|notice| notice.ts_ms.abs_diff(exited_at_ms) < 60_000)
    {
        let mut entry = crate::turns::empty_entry(0, exited_at_ms);
        entry.id = format!("{}:notice:ended", record.id);
        entry.kind = TimelineKind::Notice;
        entry.text = Some("Session ended".into());
        items.push(entry);
    }

    for share in crate::share::read_explicit_for_session(&record.id)?
        .into_iter()
        .filter(|share| !share.is_markdown_attachment())
    {
        let share = share.as_item();
        let mut entry = crate::turns::empty_entry(0, share.created_at_ms);
        entry.id = format!("{}:share:{}", record.id, share.share_id);
        entry.kind = TimelineKind::Share;
        entry.text = Some(
            serde_json::json!({
                "share_id": share.share_id,
                "kind": share.kind,
                "title": share.title,
                "subtitle": share.subtitle,
                "path": share.path,
                "url": share.url,
                "mime_type": share.mime_type,
                "image_dimensions": share.image_dimensions,
                "machine_id": share.machine_id,
                "project_id": share.project_id,
                "auto_open": share.auto_open,
                "created_at_ms": share.created_at_ms,
            })
            .to_string(),
        );
        items.push(entry);
    }
    items.sort_by(compare_timeline_entries);
    Ok(items)
}

pub(crate) fn has_markdown_attachment_candidate(body: &str) -> bool {
    body.contains('[') || body.contains("<file://")
}

pub(crate) fn project_markdown_attachments(
    record: &crate::session::SessionRecord,
    seq: u64,
    ts_ms: u64,
    body: &mut String,
) {
    if has_markdown_attachment_candidate(body) {
        let (prepared, _) = crate::share::prepare_message_shares(record, seq, ts_ms, body);
        if let std::borrow::Cow::Owned(prepared) = prepared {
            *body = prepared;
        }
    }
}

/// Place items from other durable files between event rows without moving the
/// raw event cursor. Ties in the message window use timestamp and row id.
pub(crate) fn anchor_timeline_items(
    items: &mut [crate::turns::TimelineEntry],
    events: &[(u64, crate::events::Event)],
) {
    let floor = events.first().map_or(0, |(seq, _)| seq.saturating_sub(1));
    let mut remaining = items.iter_mut().rev().peekable();
    for (seq, event) in events.iter().rev() {
        while remaining
            .peek()
            .is_some_and(|item| item.ts_ms >= event.ts_ms())
        {
            if let Some(item) = remaining.next() {
                item.seq = *seq;
            }
        }
        if remaining.peek().is_none() {
            return;
        }
    }
    for item in remaining {
        if item.seq == 0 || item.seq >= floor {
            item.seq = floor;
        }
    }
}

pub(crate) fn compare_timeline_entries(
    left: &crate::turns::TimelineEntry,
    right: &crate::turns::TimelineEntry,
) -> std::cmp::Ordering {
    left.seq
        .cmp(&right.seq)
        .then_with(|| left.ts_ms.cmp(&right.ts_ms))
        .then_with(|| right.id.cmp(&left.id))
}

pub(crate) fn is_timeline_item(kind: crate::turns::TimelineKind) -> bool {
    matches!(
        kind,
        crate::turns::TimelineKind::Share | crate::turns::TimelineKind::Notice
    )
}

pub(crate) fn message_insert_rows_for_entries(
    session_id: &str,
    entries: &[crate::turns::TimelineEntry],
    last_msg: u64,
) -> (Vec<MessageInsertRow>, u64) {
    message_insert_rows_for_entries_with_boundary(session_id, entries, last_msg, None)
}

pub(crate) fn message_insert_rows_for_entries_with_boundary(
    session_id: &str,
    entries: &[crate::turns::TimelineEntry],
    last_msg: u64,
    initial_seed: Option<&FederatedBoundarySeed>,
) -> (Vec<MessageInsertRow>, u64) {
    use crate::turns::TimelineKind;

    let new_max_msg = entries
        .iter()
        .filter(|entry| !is_timeline_item(entry.kind))
        .fold(last_msg, |max, entry| max.max(entry.seq));
    let mut rows = Vec::with_capacity(entries.len());
    let mut groups: Vec<ActivityGroup<'_>> = Vec::new();
    let mut active_group: Option<usize> = None;
    let mut latest_chat_boundary = initial_seed.map(|seed| seed.boundary_seq);
    let mut initial_group_available = initial_seed.is_some();
    // a running fleet call's result joins its call's group: by the same args, or
    // with empty args (codex) when that call is its tool's latest running call.
    let mut open_fleet_calls = Vec::<(&str, &str, usize)>::new();
    let mut latest_running_tool = std::collections::HashMap::<&str, u64>::new();
    let mut identified_calls = std::collections::HashMap::<_, usize>::new();

    for entry in entries {
        let tool = entry.tool.as_deref().unwrap_or_default();
        let args = entry.args_preview.as_deref().unwrap_or_default();
        let running = is_running_activity_status(entry.status.as_deref());
        let call = tool_identity(entry);
        if let Some(index) = call.and_then(|identity| identified_calls.get(&identity).copied()) {
            groups[index].entries.push(entry);
            continue;
        }
        if entry.kind == TimelineKind::ToolCall && !running && call.is_none() {
            let open = open_fleet_calls
                .iter()
                .position(|(open_tool, open_args, index)| {
                    *open_tool == tool
                        && (*open_args == args
                            || (args.is_empty()
                                && latest_running_tool.get(tool)
                                    == groups[*index].fleet_seq.as_ref()))
                });
            if let Some(position) = open {
                let (_, _, index) = open_fleet_calls.remove(position);
                groups[index].entries.push(entry);
                groups[index].anchor = entry;
                continue;
            }
        }
        if entry.kind == TimelineKind::ToolCall && running {
            latest_running_tool.insert(tool, entry.seq);
        }
        match entry.kind {
            TimelineKind::ToolCall if fleet_command_verb(args).is_some() => {
                groups.push(ActivityGroup {
                    boundary_seq: latest_chat_boundary,
                    entries: vec![entry],
                    anchor: entry,
                    id_override: None,
                    fleet_seq: Some(entry.seq),
                });
                if let Some(identity) = call {
                    identified_calls.insert(identity, groups.len() - 1);
                } else if running {
                    open_fleet_calls.push((tool, args, groups.len() - 1));
                }
                active_group = None;
                latest_chat_boundary = Some(entry.seq);
                initial_group_available = false;
                continue;
            }
            TimelineKind::ToolCall | TimelineKind::FileChange => {
                let index = active_group.unwrap_or_else(|| {
                    groups.push(ActivityGroup {
                        boundary_seq: latest_chat_boundary,
                        entries: Vec::new(),
                        anchor: entry,
                        id_override: initial_group_available
                            .then(|| initial_seed.and_then(|seed| seed.group_id.as_deref()))
                            .flatten(),
                        fleet_seq: None,
                    });
                    let index = groups.len() - 1;
                    active_group = Some(index);
                    index
                });
                if let Some(identity) = call {
                    identified_calls.insert(identity, index);
                }
                groups[index].anchor = entry;
                groups[index].entries.push(entry);
                continue;
            }
            // turn markers and cumulative session diffs are operational metadata,
            // not chat content. They remain available in the durable event/log
            // views and never consume the initial conversation window.
            TimelineKind::TurnMarker | TimelineKind::SessionDiff => continue,
            TimelineKind::Share | TimelineKind::Notice => {}
            TimelineKind::Message | TimelineKind::Question | TimelineKind::ActivityGroup => {
                active_group = None;
                latest_chat_boundary = Some(entry.seq);
                initial_group_available = false;
            }
        }
        if entry.seq <= last_msg && !is_timeline_item(entry.kind) {
            continue;
        }
        let kind = serde_json::to_value(entry.kind)
            .ok()
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .unwrap_or_else(|| "message".to_string());
        let fields = message_fields_for_entry(entry);
        // entry.id is only session-unique (synthetic `evt-{seq}`); scope it so
        // it can't collide with another session's row on the global message pk.
        let id = crate::turns::scoped_message_id(session_id, &entry.id);
        rows.push(MessageInsertRow {
            id,
            session_id: session_id.to_string(),
            seq: entry.seq as i64,
            kind,
            title: fields.title,
            body: fields.body,
            sender: entry
                .sender
                .as_ref()
                .and_then(|sender| serde_json::to_value(sender).ok()),
            status: fields.status,
            options: fields.options,
            ts_ms: entry.ts_ms as i64,
        });
    }

    let progress = TurnProgress::of(entries);
    for group in groups {
        let Some(row) = activity_group_insert_row(session_id, &group, &progress, last_msg) else {
            continue;
        };
        rows.push(row);
    }
    rows.sort_by(|left, right| {
        left.seq
            .cmp(&right.seq)
            .then_with(|| left.ts_ms.cmp(&right.ts_ms))
            .then_with(|| right.id.cmp(&left.id))
    });
    (rows, new_max_msg)
}

pub(crate) fn compact_chat_timeline_entries(
    session_id: &str,
    entries: &[crate::turns::TimelineEntry],
    since_seq: u64,
) -> Vec<crate::turns::TimelineEntry> {
    use crate::turns::{TimelineKind, TimelineRole};

    let (rows, _) = message_insert_rows_for_entries(session_id, entries, since_seq);
    rows.into_iter()
        .filter_map(|row| {
            let seq = u64::try_from(row.seq).ok()?;
            let ts_ms = u64::try_from(row.ts_ms).ok()?;
            let source = entries
                .binary_search_by_key(&seq, |entry| entry.seq)
                .ok()
                .and_then(|index| entries.get(index))?;
            if row.kind != "activity_group" {
                let mut entry = source.clone();
                entry.id = row.id;
                return Some(entry);
            }
            let mut stored = row
                .body
                .as_deref()
                .and_then(|body| serde_json::from_str::<StoredActivityGroup>(body).ok())?;
            if activity_group_summary_total(&stored.summary) == 0 && stored.count > 0 {
                stored.summary =
                    activity_group_summary_counts_with_total(&stored.items, stored.count);
            }
            let mut entry = crate::turns::empty_entry(seq, ts_ms);
            entry.id = row.id;
            entry.turn_id = source.turn_id.clone();
            entry.role = TimelineRole::Tool;
            entry.kind = TimelineKind::ActivityGroup;
            entry.tool = Some(row.title);
            entry.status = row.status;
            entry.activity_count = Some(stored.count);
            entry.activity_summary = Some(stored.summary);
            entry.activity_items = Some(stored.items);
            Some(entry)
        })
        .collect()
}

/// the newest turn progress entry (a message, question, activity group or
/// turn marker) in a timeline, overall and per turn, read in one pass. each
/// activity group asks for progress after it; scanning the whole timeline
/// per group was quadratic in a long session and the largest share of a
/// hub daemon's cpu.
struct TurnProgress<'a> {
    any: Option<&'a crate::turns::TimelineEntry>,
    by_turn: std::collections::HashMap<&'a str, &'a crate::turns::TimelineEntry>,
}

impl<'a> TurnProgress<'a> {
    fn of(timeline: &'a [crate::turns::TimelineEntry]) -> Self {
        let mut progress = TurnProgress {
            any: None,
            by_turn: std::collections::HashMap::new(),
        };
        for entry in timeline.iter().filter(|entry| {
            matches!(
                entry.kind,
                crate::turns::TimelineKind::Message
                    | crate::turns::TimelineKind::Question
                    | crate::turns::TimelineKind::ActivityGroup
                    | crate::turns::TimelineKind::TurnMarker
            )
        }) {
            if progress.any.is_none_or(|newest| entry.seq >= newest.seq) {
                progress.any = Some(entry);
            }
            if let Some(turn) = entry.turn_id.as_deref() {
                let newest = progress.by_turn.entry(turn).or_insert(entry);
                if entry.seq >= newest.seq {
                    *newest = entry;
                }
            }
        }
        progress
    }

    /// the newest progress after `seq`, within `turn` when the group has one.
    fn after(&self, seq: u64, turn: Option<&str>) -> Option<&'a crate::turns::TimelineEntry> {
        match turn {
            Some(turn) => self.by_turn.get(turn).copied(),
            None => self.any,
        }
        .filter(|entry| entry.seq > seq)
    }
}

fn activity_group_insert_row(
    session_id: &str,
    group: &ActivityGroup<'_>,
    progress: &TurnProgress<'_>,
    last_msg: u64,
) -> Option<MessageInsertRow> {
    let latest_seq = group.entries.last()?.seq;
    let turn_id = group
        .entries
        .first()
        .and_then(|entry| entry.turn_id.as_deref());
    let later_turn_progress = progress.after(group.anchor.seq, turn_id);
    if latest_seq <= last_msg
        && later_turn_progress
            .map(|entry| entry.seq)
            .unwrap_or_default()
            <= last_msg
    {
        return None;
    }
    let mut logical = logical_activity_items(&group.entries);
    if logical.is_empty() {
        return None;
    }
    let turn_progressed = later_turn_progress.is_some();
    if turn_progressed {
        for item in &mut logical {
            if is_running_activity_status(item.status.as_deref()) {
                item.status = Some("done".to_string());
            }
        }
    }
    let status = if later_turn_progress
        .is_some_and(|entry| entry.marker.as_deref() == Some("errored"))
        || logical
            .iter()
            .any(|item| item.status.as_deref() == Some("error"))
    {
        "error"
    } else if logical
        .iter()
        .any(|item| is_running_activity_status(item.status.as_deref()))
    {
        "running"
    } else {
        "done"
    };
    let items = if logical.len() <= ACTIVITY_GROUP_EDGE_ITEMS * 2 {
        logical.clone()
    } else {
        logical[..ACTIVITY_GROUP_EDGE_ITEMS]
            .iter()
            .chain(logical[logical.len() - ACTIVITY_GROUP_EDGE_ITEMS..].iter())
            .cloned()
            .collect()
    };
    let stored = StoredActivityGroup {
        count: logical.len(),
        summary: activity_group_summary_counts(&logical),
        items,
    };
    let title = format!(
        "{} {}",
        stored.count,
        if stored.count == 1 {
            "action"
        } else {
            "actions"
        }
    );
    Some(MessageInsertRow {
        id: match (group.id_override, group.fleet_seq) {
            (Some(id), _) => id.to_string(),
            (None, Some(seq)) => format!("{session_id}:fleet:{seq}"),
            (None, None) => format!(
                "{session_id}:activity-burst:{}",
                group.boundary_seq.unwrap_or_default()
            ),
        },
        session_id: session_id.to_string(),
        seq: group.anchor.seq as i64,
        kind: "activity_group".to_string(),
        title,
        body: serde_json::to_string(&stored).ok(),
        sender: None,
        status: Some(status.to_string()),
        options: None,
        ts_ms: group.anchor.ts_ms as i64,
    })
}

fn activity_group_summary_counts(
    items: &[StoredActivityItem],
) -> crate::turns::ActivityGroupSummaryCounts {
    static FACETS: std::sync::LazyLock<std::collections::HashMap<&'static str, &'static str>> =
        std::sync::LazyLock::new(|| {
            let groups: std::collections::HashMap<&str, Vec<&str>> =
                serde_json::from_str(include_str!("../gui/features/tm/tool-facets.json"))
                    .expect("tool facet catalog");
            groups
                .into_iter()
                .flat_map(|(facet, names)| names.into_iter().map(move |name| (name, facet)))
                .collect()
        });
    let mut counts = crate::turns::ActivityGroupSummaryCounts::default();
    for item in items {
        if item.status.as_deref().is_some_and(|value| {
            ["error", "failed"]
                .iter()
                .any(|status| value.trim().eq_ignore_ascii_case(status))
        }) {
            counts.failed += 1;
        }
        if item.kind == "file" {
            counts.edit += 1;
            continue;
        }
        let normalized = item
            .title
            .chars()
            .filter(|character| {
                !character.is_whitespace() && *character != '_' && *character != '-'
            })
            .flat_map(char::to_lowercase)
            .collect::<String>();
        match FACETS.get(normalized.as_str()).copied() {
            Some("run") => counts.run += 1,
            Some("edit") => counts.edit += 1,
            Some("read") => counts.read += 1,
            Some("search") => counts.search += 1,
            Some("fetch") => counts.fetch += 1,
            Some("todo") => counts.todo += 1,
            Some("wait") => counts.wait += 1,
            Some("notice") => counts.notice += 1,
            None if item.title.trim().chars().any(char::is_whitespace)
                && item
                    .body
                    .as_deref()
                    .is_none_or(|body| body.trim().is_empty()) =>
            {
                counts.run += 1
            }
            _ => counts.other += 1,
        }
    }
    counts
}

fn activity_group_summary_counts_with_total(
    items: &[StoredActivityItem],
    total: usize,
) -> crate::turns::ActivityGroupSummaryCounts {
    let mut counts = activity_group_summary_counts(items);
    counts.other += total.saturating_sub(activity_group_summary_total(&counts));
    counts
}

fn activity_group_summary_total(counts: &crate::turns::ActivityGroupSummaryCounts) -> usize {
    counts.run
        + counts.edit
        + counts.read
        + counts.search
        + counts.fetch
        + counts.todo
        + counts.wait
        + counts.notice
        + counts.other
}

fn tool_identity(entry: &crate::turns::TimelineEntry) -> Option<(Option<&str>, &str)> {
    (entry.kind == crate::turns::TimelineKind::ToolCall)
        .then_some(entry.tool_call_id.as_deref())
        .flatten()
        .filter(|id| !id.is_empty())
        .map(|id| (entry.turn_id.as_deref(), id))
}

pub(crate) fn logical_activity_items(
    entries: &[&crate::turns::TimelineEntry],
) -> Vec<StoredActivityItem> {
    use crate::turns::TimelineKind;
    use std::collections::VecDeque;

    let mut items = Vec::<StoredActivityItem>::new();
    let mut pending = VecDeque::<(String, String, usize)>::new();
    let mut identified = std::collections::HashMap::<_, usize>::new();
    for entry in entries {
        let fields = message_fields_for_entry(entry);
        let mut item = StoredActivityItem {
            id: entry.id.clone(),
            kind: match entry.kind {
                TimelineKind::ToolCall => "tool",
                TimelineKind::FileChange => "file",
                _ => continue,
            }
            .to_string(),
            title: fields.title,
            body: fields.body.map(|body| truncate_activity_body(&body)),
            status: fields.status,
            ts_ms: entry.ts_ms,
            seq: entry.seq,
        };
        if let Some(identity) = tool_identity(entry) {
            match identified.entry(identity) {
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(items.len());
                    items.push(item);
                }
                std::collections::hash_map::Entry::Occupied(slot) => {
                    let previous = &mut items[*slot.get()];
                    item.id = std::mem::take(&mut previous.id);
                    item.seq = previous.seq;
                    item.ts_ms = previous.ts_ms;
                    if item.body.as_deref().is_none_or(str::is_empty) {
                        item.body = previous.body.take();
                    }
                    *previous = item;
                }
            }
            continue;
        }
        if entry.kind == TimelineKind::ToolCall {
            let key = serde_json::to_string(&(
                entry.tool.as_deref().unwrap_or_default(),
                entry.args_preview.as_deref().unwrap_or_default(),
            ))
            .unwrap_or_default();
            if is_running_activity_status(item.status.as_deref()) {
                let index = items.len();
                items.push(item);
                pending.push_back((key, entry.tool.clone().unwrap_or_default(), index));
                continue;
            }
            let tool = entry.tool.as_deref().unwrap_or_default();
            let exact = pending
                .iter()
                .position(|(pending_key, _, _)| pending_key == &key);
            let same_tool = pending
                .iter()
                .enumerate()
                .filter(|(_, (_, pending_tool, _))| pending_tool == tool)
                .map(|(position, _)| position)
                .collect::<Vec<_>>();
            let fallback = if entry.args_preview.as_deref().unwrap_or_default().is_empty()
                || same_tool.len() == 1
            {
                same_tool.first().copied()
            } else {
                None
            };
            if let Some((_, _, index)) = exact
                .or(fallback)
                .and_then(|position| pending.remove(position))
            {
                let mut terminal = item;
                if terminal.body.as_deref().is_none_or(str::is_empty) {
                    terminal.body = items[index].body.clone();
                }
                items[index] = terminal;
                continue;
            }
        }
        items.push(item);
    }
    items
}

pub(crate) fn is_running_activity_status(status: Option<&str>) -> bool {
    matches!(
        status,
        Some("running" | "input-streaming" | "input-available")
    )
}

pub(crate) fn truncate_activity_body(body: &str) -> String {
    if body.len() <= ACTIVITY_GROUP_ITEM_BODY_MAX {
        return body.to_string();
    }
    let mut end = ACTIVITY_GROUP_ITEM_BODY_MAX;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", body[..end].trim_end())
}

pub(crate) fn trim_federated_timeline(
    timeline: &mut Vec<crate::turns::TimelineEntry>,
    max_entries: usize,
) {
    if timeline.len() <= max_entries {
        return;
    }
    let trim = timeline.len() - max_entries;
    let boundary = timeline[..trim]
        .iter()
        .rev()
        .find(|entry| {
            matches!(
                entry.kind,
                crate::turns::TimelineKind::Message | crate::turns::TimelineKind::Question
            )
        })
        .cloned();
    timeline.drain(..trim);
    if let Some(boundary) = boundary {
        timeline.insert(0, boundary);
    }
}
#[cfg(test)]
mod message_fields_tests {
    use super::*;
    use crate::activity::{Activity, FileChangeKind, ToolResult, ToolStatus};
    use crate::events::{Confidence, Event};
    use crate::turns::{TimelineKind, build_timeline};

    fn activity_event(ts_ms: u64, activity: Activity) -> Event {
        Event::Activity {
            ts_ms,
            turn_id: Some("turn-1".into()),
            source: "test".into(),
            confidence: Confidence::Exact,
            activity,
        }
    }

    #[test]
    fn identified_tool_updates_keep_the_original_chat_position() {
        let tool = |seq, id: &str, tool: &str, status, result| {
            (
                seq,
                activity_event(
                    seq * 1000,
                    Activity::ToolCall {
                        call_id: Some(id.into()),
                        tool: tool.into(),
                        args_preview: String::new(),
                        status,
                        result,
                    },
                ),
            )
        };
        let (call_id, other_id) = ("background", "foreground");
        let initial = [
            tool(1, call_id, "first title", ToolStatus::Running, None),
            (
                2,
                activity_event(
                    2000,
                    Activity::UserMessage {
                        text: "keep going".into(),
                        message_id: None,
                        session_id: None,
                    },
                ),
            ),
            tool(3, other_id, "first title", ToolStatus::Running, None),
        ];
        let snapshot = compact_chat_timeline_entries("session", &build_timeline(&initial, 0), 0);
        let mut events = initial.to_vec();
        events.extend([
            tool(4, call_id, "new title", ToolStatus::Running, None),
            tool(
                5,
                call_id,
                "new title",
                ToolStatus::Done,
                Some(ToolResult::Error {
                    exit_code: Some(1),
                    message: None,
                }),
            ),
        ]);
        let entries = build_timeline(&events, 0);
        let delta = compact_chat_timeline_entries("session", &entries, 3);
        assert_eq!(delta.len(), 1);
        assert_eq!(delta[0].id, snapshot[0].id);
        assert_eq!(delta[0].seq, 1);
        assert_eq!(delta[0].status.as_deref(), Some("error"));
        let items = delta[0].activity_items.as_ref().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "new title");
        assert_eq!(items[0].seq, 1);
        let history = compact_chat_timeline_entries("session", &entries, 0);
        assert_eq!(
            history.iter().map(|entry| entry.seq).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert_eq!(history[2].status.as_deref(), Some("running"));
    }

    #[test]
    fn activity_bursts_stay_bounded_and_survive_replay() {
        {
            let events = vec![
                activity_event(
                    100,
                    Activity::UserMessage {
                        text: "inspect it".into(),
                        session_id: None,
                        message_id: None,
                    },
                ),
                activity_event(
                    200,
                    Activity::ToolCall {
                        call_id: None,
                        tool: "run_command".into(),
                        args_preview: r#"{"cmd":"rg activity_group src gui"}"#.into(),
                        status: ToolStatus::Running,
                        result: None,
                    },
                ),
                activity_event(
                    300,
                    Activity::ToolCall {
                        call_id: None,
                        tool: "run_command".into(),
                        args_preview: String::new(),
                        status: ToolStatus::Done,
                        result: Some(ToolResult::Ok { exit_code: Some(0) }),
                    },
                ),
                activity_event(
                    400,
                    Activity::ToolCall {
                        call_id: None,
                        tool: "read_file".into(),
                        args_preview: "src/sync/writer.rs".into(),
                        status: ToolStatus::Running,
                        result: None,
                    },
                ),
                activity_event(
                    500,
                    Activity::FileChange {
                        path: "src/sync/writer.rs".into(),
                        change: FileChangeKind::Modified,
                        diff: None,
                        additions: Some(3),
                        deletions: Some(1),
                        tool_call_id: None,
                        session_id: None,
                    },
                ),
                activity_event(
                    600,
                    Activity::ToolCall {
                        call_id: None,
                        tool: "exec_command".into(),
                        args_preview: r#"{"cmd":"cargo test --bin tm sync::writer"}"#.into(),
                        status: ToolStatus::Done,
                        result: Some(ToolResult::Ok { exit_code: Some(0) }),
                    },
                ),
                activity_event(
                    700,
                    Activity::AssistantMessage {
                        text: "done".into(),
                        model: None,
                        effort: None,
                    },
                ),
            ];
            let indexed = events
                .into_iter()
                .enumerate()
                .map(|(index, event)| ((index + 1) as u64, event))
                .collect::<Vec<_>>();
            let entries = build_timeline(&indexed, 0);
            let tool_and_file_entries = entries
                .iter()
                .filter(|entry| {
                    matches!(
                        entry.kind,
                        TimelineKind::ToolCall | TimelineKind::FileChange
                    )
                })
                .collect::<Vec<_>>();
            let logical = logical_activity_items(&tool_and_file_entries);
            assert_eq!(
                logical.len(),
                4,
                "empty terminal args still match the running call"
            );
            assert_eq!(
                logical[0].body.as_deref(),
                Some(r#"{"cmd":"rg activity_group src gui"}"#),
                "terminal row preserves the running command preview"
            );
            let (rows, new_max) = message_insert_rows_for_entries("session-1", &entries, 0);

            assert_eq!(new_max, 7);
            assert_eq!(rows.len(), 3, "user + one activity group + assistant");
            let group = &rows[1];
            assert_eq!(group.kind, "activity_group");
            assert_eq!(group.seq, 6);
            assert_eq!(group.status.as_deref(), Some("done"));
            let body: serde_json::Value =
                serde_json::from_str(group.body.as_deref().unwrap()).unwrap();
            assert_eq!(body["count"], 4, "running/done is one logical tool call");
            assert_eq!(body["summary"]["run"], 2);
            assert_eq!(body["summary"]["read"], 1);
            assert_eq!(body["summary"]["edit"], 1);
            assert_eq!(
                body["items"].as_array().unwrap().len(),
                4,
                "short activity groups keep every detail"
            );
            assert_eq!(
                body["items"][0]["body"], r#"{"cmd":"rg activity_group src gui"}"#,
                "the first activity detail remains visible"
            );
            assert_eq!(
                body["items"][3]["body"],
                r#"{"cmd":"cargo test --bin tm sync::writer"}"#
            );
            assert_eq!(
                body["items"][0]["status"], "done",
                "later assistant progress clears an orphaned running tool"
            );

            let (incremental, _) = message_insert_rows_for_entries("session-1", &entries, 3);
            assert_eq!(incremental.len(), 2, "updated group + later assistant only");
            let incremental_group: serde_json::Value =
                serde_json::from_str(incremental[0].body.as_deref().unwrap()).unwrap();
            assert_eq!(
                incremental_group["count"], 4,
                "incremental writes retain the whole burst count"
            );
            assert_eq!(
                incremental_group["summary"], body["summary"],
                "incremental writes retain authoritative facet counts"
            );

            let (closed, _) = message_insert_rows_for_entries("session-1", &entries, 6);
            assert_eq!(
                closed.len(),
                2,
                "assistant progress rewrites the prior group status"
            );
            assert_eq!(closed[0].kind, "activity_group");
            assert_eq!(closed[0].status.as_deref(), Some("done"));
        }

        {
            let event = |ts_ms, turn_id: &str, activity| Event::Activity {
                ts_ms,
                turn_id: Some(turn_id.to_string()),
                source: "test".into(),
                confidence: Confidence::Exact,
                activity,
            };
            let events = vec![
                (
                    1,
                    event(
                        100,
                        "first-turn",
                        Activity::ToolCall {
                            call_id: None,
                            tool: "prepare".into(),
                            args_preview: String::new(),
                            status: ToolStatus::Done,
                            result: Some(ToolResult::Ok { exit_code: Some(0) }),
                        },
                    ),
                ),
                (
                    2,
                    event(
                        200,
                        "first-turn",
                        Activity::AssistantMessage {
                            text: "the next checks follow".into(),
                            model: None,
                            effort: None,
                        },
                    ),
                ),
                (
                    3,
                    event(
                        300,
                        "first-turn",
                        Activity::ToolCall {
                            call_id: None,
                            tool: "check-one".into(),
                            args_preview: String::new(),
                            status: ToolStatus::Done,
                            result: Some(ToolResult::Ok { exit_code: Some(0) }),
                        },
                    ),
                ),
                (
                    4,
                    event(
                        400,
                        "second-turn",
                        Activity::ToolCall {
                            call_id: None,
                            tool: "check-two".into(),
                            args_preview: String::new(),
                            status: ToolStatus::Done,
                            result: Some(ToolResult::Ok { exit_code: Some(0) }),
                        },
                    ),
                ),
                (
                    5,
                    event(
                        500,
                        "second-turn",
                        Activity::ToolCall {
                            call_id: None,
                            tool: "check-three".into(),
                            args_preview: String::new(),
                            status: ToolStatus::Done,
                            result: Some(ToolResult::Ok { exit_code: Some(0) }),
                        },
                    ),
                ),
            ];

            let full_entries = build_timeline(&events, 0);
            let (full_rows, _) = message_insert_rows_for_entries("session-1", &full_entries, 0);
            let full_group = full_rows
                .iter()
                .find(|row| row.id == "session-1:activity-burst:2")
                .unwrap();

            let incremental_entries = build_timeline(&events, 0);
            let (incremental_rows, _) =
                message_insert_rows_for_entries("session-1", &incremental_entries, 3);
            let incremental_group = incremental_rows
                .iter()
                .find(|row| row.kind == "activity_group")
                .unwrap();

            assert_eq!(incremental_group.id, full_group.id);
        }
    }
}

/// **P0 contract: derived-store loss must never become durable history loss.**
///
/// The derived store is a cache of a fold over the durable event log. Losing it
/// must cost nothing but the work to refold. Production proved this is not free:
/// commit `313f95d8` recorded a live daemon projecting 87 durable messages as 5
/// rows, because the projection cursor claimed rows the store no longer held.
///
/// These tests are deliberately engine-free, with no SQLite and no SQL.
/// They assert the contract in its own terms (durable input → projected
/// output), so every store implementation inherits the same spec.
#[cfg(test)]
mod durable_history_contract {
    use super::*;
    use crate::activity::{Activity, ToolStatus};
    use crate::events::{Confidence, Event, TurnStatus, TurnTrigger};
    use std::collections::BTreeMap;

    const SESSION: &str = "contract-session";

    fn activity_event(ts_ms: u64, turn: &str, activity: Activity) -> Event {
        Event::Activity {
            ts_ms,
            turn_id: Some(turn.to_string()),
            source: "test".into(),
            confidence: Confidence::Exact,
            activity,
        }
    }

    /// A durable event log of `exchanges` complete chat exchanges: a turn
    /// opening, a user message, a tool call opening and closing, an assistant
    /// reply, the turn closing. That is the ordinary shape of a coding session,
    /// so the fold has real activity bursts to collapse and real turn
    /// boundaries to refold across rather than a flat run of chat rows.
    fn durable_chat_log(exchanges: usize) -> Vec<(u64, Event)> {
        let mut events = Vec::new();
        for i in 0..exchanges {
            let ts = 1_000 + (i as u64) * 1_000;
            let turn = format!("turn-{i}");
            events.push(Event::TurnStart {
                ts_ms: ts,
                turn_id: turn.clone(),
                native_turn_id: None,
                trigger: TurnTrigger::UserPrompt,
                source: "test".into(),
            });
            // every text is unique: `UserMessageDedup` drops a repeat of the
            // same text inside a 10-minute window, which would silently shrink
            // the durable set these assertions count against.
            events.push(activity_event(
                ts + 100,
                &turn,
                Activity::UserMessage {
                    text: format!("user asks {i}"),
                    session_id: None,
                    message_id: None,
                },
            ));
            events.push(activity_event(
                ts + 200,
                &turn,
                Activity::ToolCall {
                    call_id: None,
                    tool: "Read".into(),
                    args_preview: format!("file-{i}.rs"),
                    status: ToolStatus::Running,
                    result: None,
                },
            ));
            events.push(activity_event(
                ts + 300,
                &turn,
                Activity::ToolCall {
                    call_id: None,
                    tool: "Read".into(),
                    args_preview: format!("file-{i}.rs"),
                    status: ToolStatus::Done,
                    result: None,
                },
            ));
            events.push(activity_event(
                ts + 400,
                &turn,
                Activity::AssistantMessage {
                    text: format!("assistant answers {i}"),
                    model: None,
                    effort: None,
                },
            ));
            events.push(Event::TurnEnd {
                ts_ms: ts + 500,
                turn_id: turn,
                status: TurnStatus::Completed,
                source: "test".into(),
                error: None,
            });
        }
        events
            .into_iter()
            .enumerate()
            .map(|(index, event)| (index as u64 + 1, event))
            .collect()
    }

    /// one mirror tick's projection, exactly as the writer sequences it: replay
    /// the retained horizon, then project only rows above the cursor.
    fn tick(events: &[(u64, Event)], cursor: MirrorSeq) -> (Vec<MessageInsertRow>, u64) {
        let entries = crate::turns::build_timeline(events, 0);
        message_insert_rows_for_entries(SESSION, &entries, cursor.last_message_seq)
    }

    /// The chat bodies a client would render, in durable order.
    fn chat_bodies(rows: &[MessageInsertRow]) -> Vec<String> {
        let mut chat: Vec<&MessageInsertRow> =
            rows.iter().filter(|row| row.kind == "message").collect();
        chat.sort_by_key(|row| row.seq);
        chat.iter()
            .map(|row| row.body.clone().unwrap_or_default())
            .collect()
    }

    /// The projected store keyed the way the writer upserts it.
    fn store_of(rows: &[MessageInsertRow]) -> BTreeMap<String, serde_json::Value> {
        rows.iter()
            .map(|row| {
                (
                    row.id.clone(),
                    serde_json::to_value(row).expect("row serializes"),
                )
            })
            .collect()
    }

    fn landed(max_message_seq: u64) -> MirrorWrite {
        MirrorWrite {
            max_message_seq,
            messages_landed: true,
            event_file: None,
        }
    }

    #[test]
    fn projection_rebuild_and_incremental_fold_keep_the_same_durable_rows() {
        // Arm 1 — an empty store rebuilds the *complete* durable history.
        //
        // The failure this guards against reads as a windowing bug in the client:
        // "chat only loads the last few things". So the assertion is content and
        // order over the whole log, never "some rows came back".
        {
            const EXCHANGES: usize = 150;
            let events = durable_chat_log(EXCHANGES);

            let (rows, new_max) = tick(&events, MirrorSeq::default());

            let expected: Vec<String> = (0..EXCHANGES)
                .flat_map(|i| [format!("user asks {i}"), format!("assistant answers {i}")])
                .collect();
            assert_eq!(
                chat_bodies(&rows),
                expected,
                "a cold rebuild must reproduce every durable message in order"
            );

            // the activity between the messages survives as one bounded group per
            // burst, so a rebuild does not quietly drop the tool history either.
            let groups = rows
                .iter()
                .filter(|row| row.kind == "activity_group")
                .count();
            assert_eq!(groups, EXCHANGES);

            // turn views and checkpoints rebuild from the same durable log.
            let raw: Vec<Event> = events.iter().map(|(_, event)| event.clone()).collect();
            assert_eq!(crate::turns::build_turns(&raw).len(), EXCHANGES);

            // keep the fixture inside the retention bound, so the assertions above
            // are about the fold and not about the separate, intentional window.
            assert!(
                (rows.len() as u64) < MESSAGE_MIRROR_WINDOW,
                "fixture must not collide with the retention window"
            );
            assert_eq!(new_max, events.len() as u64);
        }

        // Arm 3, the stronger form — the incremental fold and the cold rebuild
        // agree.
        //
        // The store is a cache of a fold, so ticking event by event and upserting
        // each row set by id must land on exactly the state one cold rebuild
        // produces. If they diverge, a rebuild silently changes what the user sees,
        // which makes recovery itself a data-loss event.
        {
            let events = durable_chat_log(40);

            let mut store: BTreeMap<String, serde_json::Value> = BTreeMap::new();
            let mut cursor = MirrorSeq::default();
            for upto in 1..=events.len() {
                let (rows, new_max) = tick(&events[..upto], cursor);
                store.extend(store_of(&rows));
                cursor = cursor.advanced(landed(new_max));
            }

            let (cold, _) = tick(&events, MirrorSeq::default());
            assert_eq!(store, store_of(&cold));
        }
    }
}

/// **Reconcile authority: an incomplete scan must never look like an empty
/// truth.**
///
/// The sibling of the cursor contract above. Sessions, tasks, projects and
/// worktrees have no cursor because every reconcile tick re-upserts them from a
/// full enumeration of the durable source and then deletes everything outside
/// that set. That is only safe while the enumeration is complete: a scan that
/// failed returns the same empty set as a class that is genuinely empty, and
/// acting on it deletes real rows.
#[cfg(test)]
mod reconcile_authority_contract {
    use super::*;
    use std::collections::BTreeSet;

    /// One reconcile pass over a derived store, gated the way the writers gate
    /// it. The delete is `not (id = any($keep))` in SQL; here it is `retain`,
    /// which is the same statement about which rows survive.
    fn reconcile(store: &mut BTreeSet<String>, scanned: &[String]) {
        let PrunePlan::PruneTo(keep) = prune_plan(scanned) else {
            return;
        };
        store.retain(|id| keep.contains(id));
    }

    fn store(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    fn scan(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    #[test]
    fn an_incomplete_scan_never_prunes_the_rows_it_failed_to_see() {
        // a complete scan is authoritative: rows outside it are stale and go.
        let mut derived = store(&["machine-a", "machine-b", "machine-dead"]);
        reconcile(&mut derived, &scan(&["machine-a", "machine-b"]));
        assert_eq!(
            derived,
            store(&["machine-a", "machine-b"]),
            "a complete scan must still prune the stale row"
        );

        // a scan that produced nothing is not evidence that nothing exists.
        // Reading it as authoritative deletes every row in the class, which is
        // the failure `72b29284` fixed by adding the reconcile, and the failure
        // the guard exists to keep from being reintroduced by it.
        let mut derived = store(&["machine-a", "machine-b", "machine-dead"]);
        reconcile(&mut derived, &scan(&[]));
        assert_eq!(
            derived,
            store(&["machine-a", "machine-b", "machine-dead"]),
            "an empty scan wiped the derived store"
        );

        // and the skip is not permanent: the next complete scan reconciles.
        reconcile(&mut derived, &scan(&["machine-a"]));
        assert_eq!(derived, store(&["machine-a"]));
    }
}
