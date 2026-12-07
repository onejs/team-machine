use super::*;

pub(super) const QUEUE_ORDER_KEY: &str = "queue_order";
pub(super) const TASK_NOTE_PREFIX: &str = "task_note:";
pub(super) const TASK_NOTE_FLUSHED_PREFIX: &str = "task_note_flushed:";

/// Canonical 5-value status (org-mode's not-done / done split). Every backend's
/// richer status maps onto one of these; the raw value is preserved in `extra`
/// so nothing is lost on a future round-trip.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    Default,
    utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// not started
    #[default]
    Open,
    /// actively worked
    InProgress,
    /// waiting on something
    Blocked,
    /// completed
    Done,
    /// won't do
    Canceled,
}

impl TaskStatus {
    /// The "done side of the `|`" — completed or abandoned. Used by views that
    /// float active work up and sink finished work down.
    pub fn is_terminal(self) -> bool {
        matches!(self, TaskStatus::Done | TaskStatus::Canceled)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Open => "open",
            TaskStatus::InProgress => "in_progress",
            TaskStatus::Blocked => "blocked",
            TaskStatus::Done => "done",
            TaskStatus::Canceled => "canceled",
        }
    }

    /// Parse a user-supplied status string (CLI `--status`, REST body). Accepts
    /// a couple of friendly aliases; unknown values error rather than silently
    /// coercing.
    pub fn parse(value: &str) -> Result<TaskStatus> {
        let normalized = value.trim().to_ascii_lowercase().replace(['-', ' '], "_");
        Ok(match normalized.as_str() {
            "open" | "todo" | "backlog" => TaskStatus::Open,
            "in_progress" | "started" | "doing" | "wip" => TaskStatus::InProgress,
            "blocked" | "waiting" => TaskStatus::Blocked,
            "done" | "completed" | "complete" => TaskStatus::Done,
            "canceled" | "cancelled" | "wontfix" | "wont_do" => TaskStatus::Canceled,
            other => {
                bail!("unknown status `{other}` (want open|in_progress|blocked|done|canceled)")
            }
        })
    }
}

/// Evidence attached to a completion — a done-claim that carries proof. Lives
/// ON the task (never a sidecar file), so it can't drift from the task it
/// belongs to (the ClawTeam bug the design calls out).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TaskEvidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Test / validation commands that were run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<String>,
    /// Artifact / diff / screenshot paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,
}

impl TaskEvidence {
    pub(super) fn is_empty(&self) -> bool {
        self.summary.is_none() && self.commands.is_empty() && self.artifacts.is_empty()
    }
}

/// The owner's one-line lane report: where this task stands, in the owner's
/// own words, with the time the owner wrote it. Advisory only — it never
/// moves [`TaskStatus`], claims, or any other field, so there is exactly one
/// task status authority. Sweeps read it with `tm task list --json` instead
/// of waking the owner.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum OwnerState {
    /// owner is stopped on something outside the lane.
    Blocked,
    /// owner needs something (review, input, a dependency) to proceed.
    Needs,
    /// owner landed the work (commit, release, handoff) named in the text.
    Landed,
}

impl OwnerState {
    pub fn as_str(self) -> &'static str {
        match self {
            OwnerState::Blocked => "blocked",
            OwnerState::Needs => "needs",
            OwnerState::Landed => "landed",
        }
    }

    pub(super) fn parse(value: &str) -> Result<OwnerState> {
        Ok(match value.trim().to_ascii_lowercase().as_str() {
            "blocked" | "block" => OwnerState::Blocked,
            "needs" | "need" => OwnerState::Needs,
            "landed" | "land" => OwnerState::Landed,
            other => {
                bail!("unknown owner state `{other}` (want blocked|needs|landed)")
            }
        })
    }
}

/// One coherent owner report: a state, one line of text, and the owner's
/// write time (ms since epoch). Stored whole on the task and merged whole
/// (last-writer-wins by its field mark), so concurrent edits to other fields
/// never tear it apart.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, utoipa::ToSchema,
)]
pub struct OwnerStatus {
    pub state: OwnerState,
    /// Single line, at most [`OWNER_STATUS_MAX_LEN`] chars.
    pub text: String,
    /// `now_ms` when the owner wrote it — the time lane reports show.
    pub updated_at: u64,
}

/// Longest owner line a lane report carries: one readable line, not a note.
pub const OWNER_STATUS_MAX_LEN: usize = 280;

impl OwnerStatus {
    /// Parse a persisted owner status. Active work uses [`OwnerReport`] instead.
    #[cfg(test)]
    pub fn parse(value: &str) -> Result<OwnerStatus> {
        match OwnerReport::parse(value)? {
            OwnerReport::Status(report) => Ok(report),
            OwnerReport::Working(_) => bail!("working progress belongs in active_form"),
        }
    }

    /// One-line lane rendering: `blocked: waiting on CI`.
    pub fn display(&self) -> String {
        if self.text.is_empty() {
            self.state.as_str().to_string()
        } else {
            format!("{}: {}", self.state.as_str(), self.text)
        }
    }
}

/// Validated owner input. Active work uses the existing progress field so
/// readers with the closed persisted owner-state enum can still read the task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerReport {
    Working(String),
    Status(OwnerStatus),
}

impl OwnerReport {
    /// Parse and validate the whole input before any task mutation runs.
    pub fn parse(value: &str) -> Result<OwnerReport> {
        let value = value.trim();
        let (state_raw, text) = match value.split_once(':') {
            Some((state, text)) => (state, text),
            None => match value.split_once(char::is_whitespace) {
                Some((state, text)) => (state, text),
                None => (value, ""),
            },
        };
        let state = if state_raw.trim().eq_ignore_ascii_case("working") {
            None
        } else {
            Some(OwnerState::parse(state_raw)?)
        };
        let text = text.trim();
        if text.is_empty() && state.is_some_and(|state| state != OwnerState::Blocked) {
            bail!("needs and landed owner status require one line of text after the state");
        }
        if text.contains(['\n', '\r']) {
            bail!("owner status must stay one line");
        }
        if text.chars().count() > OWNER_STATUS_MAX_LEN {
            bail!(
                "owner status is {} chars, over the {OWNER_STATUS_MAX_LEN}-char one-line limit",
                text.chars().count()
            );
        }
        Ok(match state {
            Some(state) => OwnerReport::Status(OwnerStatus {
                state,
                text: text.to_string(),
                updated_at: now_ms(),
            }),
            None => OwnerReport::Working(text.to_string()),
        })
    }

    pub(super) fn apply(self, record: &mut TaskRecord) {
        // consecutive reports can share a millisecond; a clear must still win.
        let mark = now_ms().max(mark_of(record, MARK_OWNER_STATUS).saturating_add(1));
        match self {
            Self::Working(text) => {
                record.active_form = (!text.is_empty()).then_some(text);
                record.owner_status = None;
                // the clear must beat an older blocker on every merge replica.
                record.field_marks.insert(
                    MARK_ACTIVE_FORM.into(),
                    mark.max(mark_of(record, MARK_ACTIVE_FORM).saturating_add(1)),
                );
            }
            Self::Status(report) => {
                record.owner_status = Some(report);
            }
        }
        record.field_marks.insert(MARK_OWNER_STATUS.into(), mark);
    }
}

/// The id-map row for an external backend (Phase 2). Modeled now so the file
/// format is stable; unused until GitHub/Linear adapters land.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, utoipa::ToSchema,
)]
pub struct TaskLink {
    pub backend: String,
    pub remote_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
}

/// One blocker a task names, as `tm task show` reports it. A blocker no lane
/// holds has neither title nor status.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct BlockerRow {
    pub id: String,
    pub title: Option<String>,
    pub status: Option<TaskStatus>,
}

/// The canonical Task. A small fixed core plus an open `extra` bag. The `body`
/// field is the markdown *after* the frontmatter fence — it is serialized as
/// the file body, never inside the YAML (`#[serde(skip)]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TaskRecord {
    /// Stable opaque local id (`t-<base36ms>-<pid><seq>`).
    pub id: String,
    /// One-line imperative title ("Fix send tap regression").
    pub title: String,
    #[serde(default)]
    pub status: TaskStatus,

    /// Markdown description / notes / acceptance criteria — the file body, kept
    /// out of the YAML frontmatter.
    #[serde(skip)]
    pub body: String,

    /// Present-continuous label for the live multi-agent UI ("Fixing send tap
    /// regression"). Set by working owner reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_form: Option<String>,

    /// The owner's timestamped one-line lane report (`blocked`/`needs`/
    /// `landed` plus text). Advisory only: it never moves `status`. Absent
    /// on records written before owner reports existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_status: Option<OwnerStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>)]
    pub placement: Option<crate::task_slots::Placement>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assignees: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// Canonical priority 0..4 (none/low/med/high/urgent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,

    /// Owning project id (scope). Set by the writer from the directory the task
    /// lives in; global-lane tasks have `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Project id persisted in the task ref before a replica maps the row to
    /// its own local project id. This never appears in the file or API.
    #[serde(skip)]
    pub(crate) origin_project: Option<String>,
    /// Owning backend — `"file"` in Phase 1. A plain string (not an enum) so we
    /// don't ship the `TaskBackend` seam early.
    #[serde(default = "default_backend")]
    pub backend: String,

    // claim / lease — liveness-based (see module docs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_at: Option<u64>,
    /// Machine that owns the session in `claimed_by` (see `holder_machine`).
    /// The lease sweep trusts only this machine's liveness verdict for the
    /// holder; peers keep the claim unless this machine is revoked from the
    /// fleet. `None` on claims that predate attribution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_by_machine: Option<String>,

    // provenance + evidence — the durability payload.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commits: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_ref: Option<String>,
    #[serde(default, skip_serializing_if = "TaskEvidence::is_empty")]
    pub evidence: TaskEvidence,

    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<TaskLink>,
    #[serde(
        default,
        deserialize_with = "deserialize_task_extra",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub extra: BTreeMap<String, serde_json::Value>,

    /// Per-scalar-field last-writer marks (`field name -> now_ms at write`).
    /// Concurrent edits to different fields converge by taking each field
    /// from its latest writer instead of taking the whole newest record and
    /// dropping the other writer's change. Union fields (sessions,
    /// links, ...) need no marks; assignees, labels and commits carry per-item
    /// tombstone marks so removals survive merges. Absent on records written
    /// before marks existed; the merge falls back to `created_at`
    /// (`claimed_at` for the claim), so old records behave as if every field
    /// dates to creation.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub field_marks: BTreeMap<String, u64>,
}

fn deserialize_task_extra<'de, D>(
    deserializer: D,
) -> std::result::Result<BTreeMap<String, serde_json::Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let mut extra = BTreeMap::deserialize(deserializer)?;
    extra.remove("lane_memory");
    Ok(extra)
}

impl TaskRecord {
    // marks preserve edge membership through writers that predate dependencies.
    pub fn blockers(&self) -> Vec<String> {
        self.field_marks
            .keys()
            .filter_map(|key| key.strip_prefix("blocker_added:"))
            .filter(|id| !dependencies::edge_removed(&self.field_marks, id))
            .map(str::to_string)
            .collect()
    }

    /// The JSON contract: the frontmatter fields plus the body, which the
    /// frontmatter serialization skips because the file keeps it below.
    pub fn to_json(&self) -> serde_json::Result<serde_json::Value> {
        self.to_json_fields(true, true)
    }

    pub(crate) fn to_json_fields(
        &self,
        include_body: bool,
        include_field_marks: bool,
    ) -> serde_json::Result<serde_json::Value> {
        let mut value = serde_json::to_value(self)?;
        if let serde_json::Value::Object(map) = &mut value {
            if !include_field_marks {
                map.remove("field_marks");
            }
            map.insert(
                "blocked_by".to_string(),
                serde_json::to_value(self.blockers())?,
            );
            if let Some(serde_json::Value::Object(extra)) = map.get_mut("extra") {
                extra.retain(|key, _| !key.starts_with(TASK_NOTE_PREFIX));
            }
            if include_body {
                map.insert(
                    "body".to_string(),
                    serde_json::Value::String(self.body.clone()),
                );
            }
        }
        Ok(value)
    }

    pub(crate) fn public_extra(&self) -> BTreeMap<String, serde_json::Value> {
        self.extra
            .iter()
            .filter(|(key, _)| !key.starts_with(TASK_NOTE_PREFIX))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }

    // A task authored in a git lane omits `project:` in frontmatter (`origin_project == None`)
    // and gets its lane's project stamped on scan; treat that as owned here while still
    // rejecting foreign-clone files whose frontmatter names a different project.
    pub(crate) fn is_cloud_authority(&self) -> bool {
        self.origin_project.is_none() || self.origin_project == self.project
    }

    /// What a reader needs to tell a task's story: every claim state in the
    /// order it was written (`holder` is null for a release) and the owner's
    /// current report. Derived from the record on each projection, so the
    /// mirror carries it without a column of its own.
    pub(crate) fn activity(&self) -> serde_json::Value {
        let mut claims: Vec<ClaimState> = claim_states(self).into_iter().collect();
        claims.sort_by_key(|state| state.mark);
        serde_json::json!({
            "claims": claims
                .iter()
                .map(|state| serde_json::json!({
                    "at": state.claimed_at.unwrap_or(state.mark),
                    "holder": state.holder,
                }))
                .collect::<Vec<_>>(),
            "owner_status": self.owner_status.as_ref().map(|report| serde_json::json!({
                "state": report.state.as_str(),
                "text": report.text,
                "at": report.updated_at,
            })),
        })
    }
}

pub(crate) use notes::read as task_notes;
pub(crate) use notes::{MissingTaskNotes, TaskNote};

pub(super) fn default_backend() -> String {
    "file".to_string()
}

/// Fields a create/update can set. `None` leaves a field untouched on update.
#[derive(Debug, Clone, Default, Serialize)]
pub struct TaskPatch {
    pub title: Option<String>,
    pub status: Option<TaskStatus>,
    /// Raw `--owner-status` transport form (`STATE: one line`); parsed and
    /// validated into [`OwnerReport`] before any mutation runs.
    pub owner_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placement: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slot_park: Option<String>,
    pub body: Option<String>,
    /// Append one paragraph to the body (update only, conflicts with `body`).
    /// `create` rejects it: there is no existing body to preserve yet.
    pub append_body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip)]
    pub(crate) note_author: Option<String>,
    /// the session or origin making this edit, when the daemon applies it
    /// for an authenticated caller; a local write names its own session.
    #[serde(skip)]
    pub(crate) editor: Option<String>,
    pub priority: Option<u8>,
    pub add_assignees: Vec<String>,
    pub remove_assignees: Vec<String>,
    pub add_labels: Vec<String>,
    pub remove_labels: Vec<String>,
    pub parent_id: Option<String>,
    #[serde(default)]
    pub add_blockers: Vec<String>,
    #[serde(default)]
    pub remove_blockers: Vec<String>,
    /// Position in its assignees' queue; lower runs first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_order: Option<f64>,
    /// Caller identity that makes an interrupted update safe to repeat.
    #[serde(skip)]
    pub request: Option<UpdateRequest>,
}

impl TaskRecord {
    /// queue position first, unordered tasks after every ordered one.
    pub fn queue_cmp(&self, other: &Self) -> std::cmp::Ordering {
        match (self.queue_order(), other.queue_order()) {
            (Some(a), Some(b)) => a.total_cmp(&b),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
    }

    pub fn queue_order(&self) -> Option<f64> {
        self.extra
            .get(QUEUE_ORDER_KEY)
            .and_then(|order| order.get("value"))
            .and_then(serde_json::Value::as_f64)
    }

    // strictly newer than the stored write, so a same-millisecond reorder still wins the merge.
    pub(super) fn set_queue_order(&mut self, value: f64) {
        let prior = self
            .extra
            .get(QUEUE_ORDER_KEY)
            .and_then(|order| order.get("updated_at"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        self.extra.insert(
            QUEUE_ORDER_KEY.to_string(),
            serde_json::json!({ "value": value, "updated_at": now_ms().max(prior.saturating_add(1)) }),
        );
    }
}

/// Allocate a fresh task id. `t-<base36(now_ms)>-<base36(pid)><base36(seq)>` —
/// the ms+pid pair is unique across processes and the process-global seq
/// disambiguates rapid same-ms creates within one process (e.g. the daemon).
pub fn new_task_id() -> String {
    let seq = TASK_SEQ.fetch_add(1, Ordering::Relaxed);
    format!(
        "t-{}-{}{}",
        crate::session_id::base36(now_ms()),
        crate::session_id::base36(std::process::id() as u64),
        crate::session_id::base36(seq)
    )
}

// ===========================================================================
// file format — YAML frontmatter + markdown body
// ===========================================================================

/// Render a task to its on-disk form: `---\n<yaml>\n---\n<body>\n`. The YAML
/// carries every structured field except `body`; the body is appended verbatim.
pub fn to_file_string(record: &TaskRecord) -> Result<String> {
    let yaml = serde_yaml::to_string(record).context("serialize task frontmatter")?;
    let mut out = String::with_capacity(yaml.len() + record.body.len() + 16);
    out.push_str("---\n");
    out.push_str(&yaml);
    if !yaml.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("---\n");
    let body = record.body.trim_end();
    if !body.is_empty() {
        out.push_str(body);
        out.push('\n');
    }
    Ok(out)
}

/// Parse a task file (frontmatter + body) into a record. The YAML fills the
/// structured fields; everything after the closing `---` becomes `body`.
pub fn parse(content: &str) -> Result<TaskRecord> {
    let (yaml, body) = split_frontmatter(content)?;
    let mut record: TaskRecord =
        serde_yaml::from_str(&yaml).context("parse task frontmatter yaml")?;
    record.body = body;
    if record.id.trim().is_empty() {
        bail!("task frontmatter missing required `id`");
    }
    if record.backend.trim().is_empty() {
        record.backend = default_backend();
    }
    record.origin_project = record.project.clone();
    Ok(record)
}

/// Split a frontmatter document into (yaml, body). The file must open with a
/// line that is exactly `---` and the frontmatter is terminated by the next
/// such line. Tolerant of `\n` and `\r\n` endings.
pub(super) fn split_frontmatter(content: &str) -> Result<(String, String)> {
    let mut lines = content.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        bail!("task file is missing its opening `---` frontmatter fence");
    }
    let mut yaml = String::new();
    let mut body_lines: Vec<&str> = Vec::new();
    let mut closed = false;
    for line in lines {
        if !closed {
            if line.trim_end() == "---" {
                closed = true;
                continue;
            }
            yaml.push_str(line);
            yaml.push('\n');
        } else {
            body_lines.push(line);
        }
    }
    if !closed {
        bail!("task file frontmatter is not terminated by a closing `---`");
    }
    Ok((yaml, body_lines.join("\n")))
}

// ===========================================================================
// task lane resolution
// ===========================================================================
