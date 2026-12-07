use super::*;

/// A caller-chosen update identity. The first application stores a receipt in
/// the task record's `extra`, one key per request so merges union receipts;
/// a repeat of the same request is a no-op and a reused id with a different
/// update is refused.
#[derive(Debug, Clone)]
pub struct UpdateRequest {
    pub(super) id: String,
    pub(super) fingerprint: String,
}

pub(super) const UPDATE_RECEIPT_PREFIX: &str = "update_receipt.";

impl UpdateRequest {
    /// Bind `id` to everything the update does, including the claim and release.
    pub fn new(id: &str, patch: &TaskPatch, claim: Option<&str>, release: bool) -> Result<Self> {
        paths::validate_task_id(id)?;
        let fingerprint = crate::crypto::sha256_hex(serde_json::to_vec(&(patch, claim, release))?);
        Ok(Self {
            id: id.to_string(),
            fingerprint,
        })
    }

    pub(super) fn key(&self) -> String {
        format!("{UPDATE_RECEIPT_PREFIX}{}", self.id)
    }
}

/// whether `request` already took effect on `record`; refuses a reused id.
pub(super) fn update_already_applied(
    record: &TaskRecord,
    request: Option<&UpdateRequest>,
) -> Result<bool> {
    let Some(request) = request else {
        return Ok(false);
    };
    let Some(receipt) = record.extra.get(&request.key()) else {
        return Ok(false);
    };
    anyhow::ensure!(
        receipt["fingerprint"].as_str() == Some(request.fingerprint.as_str()),
        "update request `{}` was already used for a different update of `{}`",
        request.id,
        record.id
    );
    Ok(true)
}

/// a receipt proves a request already ran, never that its claimant still owns
/// the task: the claim may have been released, swept or taken since. a claim
/// receipt names the claim state (epoch) it took, so a replay succeeds only
/// while that exact state is still the one shown: a release followed by a new
/// claim of the same session is a different epoch. a receipt written before
/// epochs were recorded falls back to the holder's session id.
pub(super) fn ensure_replayed_claim_held(
    record: &TaskRecord,
    session_id: &str,
    request: Option<&UpdateRequest>,
) -> Result<()> {
    let epoch = request
        .and_then(|request| record.extra.get(&request.key()))
        .and_then(|receipt| receipt["claim_state"].as_str());
    let held = record.claimed_by.as_deref() == Some(session_id)
        && epoch.is_none_or(|epoch| shown_claim(record).is_some_and(|shown| shown.0 == epoch));
    anyhow::ensure!(
        held,
        "update request `{}` already ran, but `{}` is no longer claimed by {session_id} (holder: {}); claim it again with a new request",
        request.map_or("", |request| request.id.as_str()),
        record.id,
        record.claimed_by.as_deref().unwrap_or("none")
    );
    Ok(())
}

/// name the claim state a claim request just took in its receipt, so a replay
/// can tell its own epoch from a later claim by the same session.
pub(super) fn bind_receipt_claim(record: &mut TaskRecord, request: &UpdateRequest) {
    let epoch = shown_claim(record).map(|epoch| epoch.0);
    if let Some(receipt) = record.extra.get_mut(&request.key()) {
        receipt["claim_state"] = serde_json::json!(epoch);
    }
}

pub(super) fn record_update_request(record: &mut TaskRecord, request: &UpdateRequest) {
    // A caller can retry after any number of later writes. Dropping a receipt
    // would let that retry append again or release a new claimant.
    record.extra.insert(
        request.key(),
        serde_json::json!({"fingerprint": request.fingerprint, "at": now_ms()}),
    );
}

/// Create a task in `dir`, deriving a fresh id and stamping timestamps.
/// `project` scopes it (the containing project's id, or `None` for global).
#[cfg(test)]
pub fn create(dir: &Path, project: Option<&str>, patch: TaskPatch) -> Result<TaskRecord> {
    let creator = crate::authorization::current_session()
        .unwrap_or_else(|| "command:team-machine".to_string());
    create_as(dir, project, patch, Some(creator))
}

/// Create on behalf of the authenticated caller rather than the daemon process.
pub(crate) fn create_as(
    dir: &Path,
    project: Option<&str>,
    patch: TaskPatch,
    creator: Option<String>,
) -> Result<TaskRecord> {
    create_once(dir, project, patch, creator, new_task_id())
}

#[derive(Debug)]
pub(crate) struct TaskCreateValidation;

impl std::fmt::Display for TaskCreateValidation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("validate new task")
    }
}

pub(super) fn create_request_fingerprint(
    project: Option<&str>,
    patch: &TaskPatch,
    creator: Option<&str>,
) -> Result<String> {
    Ok(crate::crypto::sha256_hex(serde_json::to_vec(&(
        project, patch, creator,
    ))?))
}

pub(crate) fn has_local_create_receipt(
    dir: &Path,
    project: Option<&str>,
    patch: &TaskPatch,
    creator: Option<&str>,
    id: &str,
) -> Result<bool> {
    if paths::validate_task_id(id).is_err() {
        return Ok(false);
    }
    let fingerprint = create_request_fingerprint(project, patch, creator)?;
    Ok(load_merged_record(dir, id)?.is_some_and(|(record, _)| {
        record
            .extra
            .get("create_fingerprint")
            .and_then(|v| v.as_str())
            == Some(fingerprint.as_str())
    }))
}

pub(crate) fn has_cloud_create_receipt(
    dir: &Path,
    project: Option<&str>,
    patch: &TaskPatch,
    creator: Option<&str>,
    id: &str,
    timeout: Duration,
) -> bool {
    let Some(lane_key) = cloud_lane(dir) else {
        return false;
    };
    if paths::validate_task_id(id).is_err() {
        return false;
    }
    let Ok(fingerprint) = create_request_fingerprint(project, patch, creator) else {
        return false;
    };
    let Ok(Some(task)) = crate::task_store::get_once_bounded(id, timeout) else {
        return false;
    };
    if task.project != lane_key {
        return false;
    }
    crate::task_store::VersionedTask::try_from(&task).is_ok_and(|stored| {
        stored
            .record
            .extra
            .get("create_fingerprint")
            .and_then(|v| v.as_str())
            == Some(fingerprint.as_str())
    })
}

/// Create a caller-identified task once, including after a lost reply.
pub(crate) fn create_once(
    dir: &Path,
    project: Option<&str>,
    patch: TaskPatch,
    creator: Option<String>,
    id: String,
) -> Result<TaskRecord> {
    paths::validate_task_id(&id).context(TaskCreateValidation)?;
    let fingerprint = create_request_fingerprint(project, &patch, creator.as_deref())?;
    let mut record =
        new_task_record(dir, project, patch, creator, id.clone()).context(TaskCreateValidation)?;
    record
        .extra
        .insert("create_fingerprint".into(), fingerprint.clone().into());
    let _deadline = task_write_deadline();
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    if let Some(key) = cloud_lane(dir) {
        // a retried create finds its own row and returns it.
        let (stored, created) = crate::task_store::create(&key, record)?;
        anyhow::ensure!(
            created
                || stored
                    .record
                    .extra
                    .get("create_fingerprint")
                    .and_then(|v| v.as_str())
                    == Some(fingerprint.as_str()),
            "task `{id}` already exists with a different create request"
        );
        cache_cloud_record(dir, &stored)?;
        return Ok(stored.record);
    }
    let record = {
        let _lock = lock_task_file(dir, &id)?;
        let path = paths::task_record_path(dir, &id)?;
        let cached = path.try_exists()?;
        let existing = if cached {
            Some(load_record(dir, &id)?)
        } else {
            load_merged_record(dir, &id)?.map(|(record, _)| record)
        };
        if let Some(existing) = existing {
            anyhow::ensure!(
                existing
                    .extra
                    .get("create_fingerprint")
                    .and_then(|v| v.as_str())
                    == Some(fingerprint.as_str()),
                "task `{id}` already exists with a different create request"
            );
            if !cached {
                return Ok(existing);
            }
            existing
        } else {
            write_cache_record(dir, &record)?;
            record
        }
    };
    publish_ref_record(dir, &record)?;
    Ok(record)
}

pub(super) fn new_task_record(
    dir: &Path,
    project: Option<&str>,
    patch: TaskPatch,
    creator: Option<String>,
    id: String,
) -> Result<TaskRecord> {
    if let Some(body) = patch.body.as_deref() {
        check_body_size(
            "task body",
            body,
            "keep the brief and acceptance criteria concise",
        )?;
    }
    if patch.append_body.is_some() || patch.note.is_some() {
        bail!(
            "`append` needs an existing task body; pass the initial text as the create body instead"
        );
    }
    let title = patch
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .context("task title must not be empty")?
        .to_string();
    let parent_id = normalize_parent_id(dir, patch.parent_id.as_deref(), &id)?;
    let owner_status = patch
        .owner_status
        .as_deref()
        .map(OwnerReport::parse)
        .transpose()?;
    let now = now_ms();
    let mut record = TaskRecord {
        id,
        title,
        status: patch.status.unwrap_or_default(),
        body: patch.body.unwrap_or_default(),
        active_form: None,
        owner_status: None,
        placement: crate::task_slots::parse_task_placement(patch.placement.as_deref())?.flatten(),
        assignees: patch.add_assignees,
        labels: patch.add_labels,
        priority: patch.priority,
        parent_id,
        project: project.map(str::to_string),
        origin_project: project.map(str::to_string),
        backend: if writable_task_lane(dir)?.is_some() {
            "git".to_string()
        } else {
            default_backend()
        },
        claimed_by: None,
        claimed_at: None,
        claimed_by_machine: None,
        sessions: Vec::new(),
        commits: Vec::new(),
        recovery_ref: None,
        evidence: TaskEvidence::default(),
        created_at: now,
        updated_at: now,
        links: Vec::new(),
        // the filer identifies the calling session or non-agent origin.
        extra: creator
            .map(|session| {
                BTreeMap::from([("created_by".to_string(), serde_json::Value::String(session))])
            })
            .unwrap_or_default(),
        // No stamps: a fresh id has no concurrent twin, and the merge
        // reads unstamped fields as dating to creation (see `mark_of`).
        field_marks: BTreeMap::new(),
    };
    if let Some(order) = patch.queue_order {
        anyhow::ensure!(order.is_finite(), "queue order must be a finite number");
        record.set_queue_order(order);
    }
    dependencies::patch_edges(dir, &mut record, patch.add_blockers, patch.remove_blockers)?;
    if let Some(report) = owner_status {
        report.apply(&mut record);
    }
    Ok(record)
}

/// Join an append onto the current body: one blank line between paragraphs.
/// An empty current body yields just the addition; surrounding whitespace on
/// either side never leaks extra blank lines into the record.
/// refuses a task body or hand-written launch brief over the configured
/// `tasks.body_max_bytes`.
pub(crate) fn check_body_size(what: &str, body: &str, hint: &str) -> Result<()> {
    if let Some(cap) = crate::config_engine::runtime_global_engine()?
        .tasks
        .body_max_bytes
    {
        anyhow::ensure!(
            body.len() <= cap,
            "{what} is {} bytes, over tasks.body_max_bytes ({cap}); {hint}",
            body.len()
        );
    }
    Ok(())
}

pub fn join_appended_body(current: &str, addition: &str) -> String {
    let addition = addition.trim();
    let current = current.trim_end();
    if current.trim().is_empty() {
        return addition.to_string();
    }
    format!("{current}\n\n{addition}")
}

/// Apply a patch to an existing task and write it back. `add_assignees`/
/// `add_labels` union in (deduped); `remove_labels` removes named labels.
/// Label removals run after additions; scalar `Some` fields overwrite.
/// `body` replaces the body; `append_body` preserves it and adds one
/// paragraph (see [`join_appended_body`]). Passing both is ambiguous and
/// refused here as well as at the CLI, so no caller can pick a winner by
/// accident. The read-modify-write runs under the task lock
/// ([`mutate_record`]), so concurrent appends serialize and all survive.
pub fn apply_patch(dir: &Path, task_id: &str, patch: TaskPatch) -> Result<TaskRecord> {
    apply_patch_when(dir, task_id, patch, |_| Ok(()))
}

/// check a mutation's ownership premise under the same task writer lock.
pub(crate) fn apply_patch_when(
    dir: &Path,
    task_id: &str,
    patch: TaskPatch,
    precondition: impl Fn(&TaskRecord) -> Result<()>,
) -> Result<TaskRecord> {
    patch_record(dir, task_id, patch, false, precondition)
}

pub fn release_with_patch(dir: &Path, task_id: &str, patch: TaskPatch) -> Result<TaskRecord> {
    patch_record(dir, task_id, patch, true, |_| Ok(()))
}

pub(super) fn patch_record(
    dir: &Path,
    task_id: &str,
    patch: TaskPatch,
    release: bool,
    precondition: impl Fn(&TaskRecord) -> Result<()>,
) -> Result<TaskRecord> {
    let _graph_lock = (patch.parent_id.is_some()
        || !patch.add_blockers.is_empty()
        || !patch.remove_blockers.is_empty())
    .then(|| lock_task_file(dir, "dependency-graph"))
    .transpose()?;
    let (editor, status) = (patch.editor.clone(), patch.status);
    let precondition = |record: &TaskRecord| {
        if let Some(editor) = editor.as_deref()
            && (release || status.is_some_and(|status| status != record.status))
        {
            refuse_superseded_claimant(record, editor)?;
        }
        precondition(record)
    };
    if patch.request.is_some()
        && let Some(lane) = writable_task_lane(dir)?
        && lane.remote.is_some()
        && cloud_key(&lane).is_none()
    {
        return request_published(dir, &lane, task_id, patch, release, None, &precondition);
    }
    let mut closed = false;
    let record = mutate_record(dir, task_id, |record| {
        precondition(record)?;
        if update_already_applied(record, patch.request.as_ref())? {
            return Ok(false);
        }
        let before = record.clone();
        closed = apply_patch_to_record(dir, task_id, record, patch.clone())?;
        if release {
            revert_claim_in_place(record);
        }
        if *record == before {
            return Ok(false);
        }
        stamp_editor(record, patch.editor.as_deref());
        Ok(true)
    })?;
    finish_task_patch(&record, closed);
    Ok(record)
}

// apply fields to a candidate, leaving persistence to its transaction.
pub(super) fn apply_patch_to_record(
    dir: &Path,
    task_id: &str,
    record: &mut TaskRecord,
    patch: TaskPatch,
) -> Result<bool> {
    if let Some(body) = patch.body.as_deref() {
        check_body_size(
            "task body",
            body,
            "keep the brief and acceptance criteria concise",
        )?;
    }
    if patch.body.is_some() && patch.append_body.is_some() {
        bail!("pass either `--body` (replace) or `--append` (add a paragraph), not both");
    }
    if let Some(addition) = patch.append_body.as_deref()
        && addition.trim().is_empty()
    {
        bail!("append text must not be empty");
    }
    if patch
        .note
        .as_deref()
        .is_some_and(|note| note.trim().is_empty())
    {
        bail!("note text must not be empty");
    }
    let owner_status = patch
        .owner_status
        .as_deref()
        .map(OwnerReport::parse)
        .transpose()?;
    let placement = crate::task_slots::parse_task_placement(patch.placement.as_deref())?;
    let was_terminal = record.status.is_terminal();
    if let Some(title) = patch.title {
        let title = title.trim();
        if title.is_empty() {
            bail!("task title must not be empty");
        }
        record.title = title.to_string();
        stamp_mark(record, MARK_TITLE);
    }
    if let Some(status) = patch.status {
        record.status = status;
        stamp_mark(record, MARK_STATUS);
    }
    if let Some(report) = owner_status {
        report.apply(record);
    }
    if let Some(placement) = placement {
        record.placement = placement;
        stamp_mark(record, MARK_PLACEMENT);
    }
    if let Some(body) = patch.body {
        record.body = body;
        stamp_mark(record, MARK_BODY);
    }
    if let Some(addition) = patch.append_body {
        let body = join_appended_body(&record.body, &addition);
        check_body_size("task body", &body, "use --note for progress updates")?;
        record.body = body;
        stamp_mark(record, MARK_BODY);
    }
    if let Some(note) = patch.note {
        let key = format!(
            "{TASK_NOTE_PREFIX}{:020}:{:032x}:{}:{}",
            now_ms(),
            rand::random::<u128>(),
            notes::machine_tag(),
            patch.note_author.as_deref().unwrap_or_default(),
        );
        record.extra.insert(key, serde_json::Value::String(note));
    }
    if let Some(order) = patch.queue_order {
        anyhow::ensure!(order.is_finite(), "queue order must be a finite number");
        record.set_queue_order(order);
    }
    if let Some(priority) = patch.priority {
        record.priority = Some(priority);
        stamp_mark(record, MARK_PRIORITY);
    }
    if patch.parent_id.is_some() {
        let parent = normalize_parent_id(dir, patch.parent_id.as_deref(), task_id)?;
        if parent != record.parent_id
            && let Some(parent_id) = parent.as_deref()
            && let Some(parent) = load_related_task(dir, parent_id)?
        {
            anyhow::ensure!(
                !dependencies::reaches(dir, parent, task_id)?,
                "dependency cycle: task `{parent_id}` already depends on `{task_id}` through blockers or task parents"
            );
        }
        record.parent_id = parent;
        stamp_mark(record, MARK_PARENT);
    }
    if let Some(reason) = patch.slot_park {
        let reason = if reason.is_empty() {
            None
        } else {
            let reason = reason.trim();
            anyhow::ensure!(!reason.is_empty(), "park reason must not be blank");
            check_body_size("park reason", reason, "keep the reason concise")?;
            Some(reason)
        };
        record.write_slot_state(
            "slot_park",
            serde_json::json!({
                "reason": reason,
                "by": patch.editor.as_deref().unwrap_or(EDITOR_PERSON),
            }),
        );
    }
    // an assignment that changes nothing is not stamped: each stamp adds a permanent event key.
    for a in patch.add_assignees {
        if !record.assignees.contains(&a) {
            stamp_mark(record, &format!("{MARK_ASSIGNED}{a}"));
            push_unique(&mut record.assignees, a);
        }
    }
    for a in patch.remove_assignees {
        if record.assignees.contains(&a) {
            stamp_mark(record, &format!("{MARK_UNASSIGNED}{a}"));
            record.assignees.retain(|held| *held != a);
        }
    }
    for l in patch.add_labels {
        let l = l.trim();
        // a label the record already holds is no change, so it is not stamped.
        if !l.is_empty() && !record.labels.iter().any(|held| held == l) {
            stamp_label(record, l, false);
            record.labels.push(l.to_string());
        }
    }
    for l in patch.remove_labels {
        let l = l.trim();
        if !l.is_empty() {
            stamp_label(record, l, true);
            record.labels.retain(|held| held != l);
        }
    }
    dependencies::patch_edges(dir, record, patch.add_blockers, patch.remove_blockers)?;
    if let Some(request) = patch.request.as_ref() {
        record_update_request(record, request);
    }
    Ok(!was_terminal && record.status.is_terminal())
}

// lifecycle git runs only after the accepted mutation and outside task locks.
pub(super) fn finish_task_patch(record: &TaskRecord, closed: bool) {
    if closed {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        if let Ok(reports) = crate::worktree_lifecycle::on_task_closed(&record.id, &cwd) {
            for report in reports {
                tracing::info!(
                    "worktree {} after task {}: {:?}",
                    report.path,
                    record.id,
                    report.action
                );
            }
        }
    }
}

pub(super) fn normalize_parent_id(
    dir: &Path,
    parent_id: Option<&str>,
    task_id: &str,
) -> Result<Option<String>> {
    let Some(parent_id) = parent_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return Ok(None);
    };
    if task_id == parent_id {
        bail!("task cannot be its own parent");
    }
    let parent_path = paths::task_record_path(dir, parent_id)?;
    if !parent_path.exists() && load_merged_record(dir, parent_id)?.is_none() {
        // creation does not hydrate the whole lane; a fetched parent can
        // still be validated directly from its durable refs. the id is the
        // link, so a parent held by the global lane or another configured
        // project counts, as it does for show/link/update. no fetch: only
        // observations this machine already holds.
        if !held_in_other_lanes(dir, parent_id)? {
            bail!(
                "task `{parent_id}` does not exist in this task lane, the global lane, or configured projects' local task data; fetch it first (`tm task show {parent_id}`) if another machine holds it"
            );
        }
    }
    Ok(Some(parent_id.to_string()))
}

/// Locate the global lane or a configured project lane other than `dir` that
/// already holds `task_id` in its durable local observations (no fetch, no reconcile).
pub(crate) fn load_related_task(dir: &Path, task_id: &str) -> Result<Option<TaskRecord>> {
    if let Some(task) = load_cloud_record(dir, task_id, note_sync_local_error)? {
        return Ok(Some(task));
    }
    if let Some((task, _)) = load_merged_record(dir, task_id)? {
        return Ok(Some(task));
    }
    find_in_other_lanes(dir, task_id)?
        .map(|dir| load_record_for_read(&dir, task_id))
        .transpose()
}

pub(super) fn fetch_and_cache_cloud_related_task(
    dir: &Path,
    task_id: &str,
    cloud_timeout: Duration,
) -> Result<Option<(Option<PathBuf>, TaskRecord)>> {
    let mut candidate_dirs = vec![dir.to_path_buf()];
    if let Ok(global) = global_cache_dir()
        && !candidate_dirs.contains(&global)
    {
        candidate_dirs.push(global);
    }
    if let Ok(configured) = configured_lane_dirs() {
        for lane in configured {
            if !candidate_dirs.contains(&lane) {
                candidate_dirs.push(lane);
            }
        }
    }
    let lanes: Vec<(PathBuf, String)> = candidate_dirs
        .into_iter()
        .filter_map(|lane_dir| Some((lane_dir.clone(), cloud_lane(&lane_dir)?)))
        .collect();
    if lanes.is_empty() {
        return Ok(None);
    }
    let Some(task) = crate::task_store::get_once_bounded(task_id, cloud_timeout)? else {
        return Ok(None);
    };
    let stored = crate::task_store::VersionedTask::try_from(&task)?;
    if let Some((lane_dir, _)) = lanes.into_iter().find(|(_, key)| *key == task.project) {
        let record = cache_cloud_record(&lane_dir, &stored)?.unwrap_or(stored.record);
        return Ok(Some((Some(lane_dir), record)));
    }
    Ok(Some((None, stored.record)))
}

/// Resolve a related task from local observations first (cache and refs across
/// configured lanes), falling back to one bounded authority read only on a true
/// local cache miss in a cloud/Zero-backed lane. A fetched record is materialized
/// into its matching local lane cache so downstream parent validation sees it.
pub(crate) fn load_related_task_local_first(
    dir: &Path,
    task_id: &str,
    cloud_timeout: Duration,
) -> Result<Option<TaskRecord>> {
    if let Some((task, _)) = load_merged_record(dir, task_id)? {
        return Ok(Some(task));
    }
    if let Some(other_dir) = find_in_other_lanes(dir, task_id)?
        && let Some((task, _)) = load_merged_record(&other_dir, task_id)?
    {
        return Ok(Some(task));
    }
    Ok(
        fetch_and_cache_cloud_related_task(dir, task_id, cloud_timeout)
            .ok()
            .flatten()
            .map(|(_, record)| record),
    )
}

pub(super) fn find_in_other_lanes(dir: &Path, task_id: &str) -> Result<Option<PathBuf>> {
    let mut dirs = Vec::new();
    if let Ok(global) = global_cache_dir() {
        dirs.push(global);
    }
    for lane in configured_lane_dirs()? {
        if !dirs.contains(&lane) {
            dirs.push(lane);
        }
    }
    for lane in dirs.into_iter().filter(|lane| lane.as_path() != dir) {
        if load_merged_record(&lane, task_id)?.is_some() {
            return Ok(Some(lane));
        }
    }
    Ok(None)
}

/// whether the global lane or a configured project other than `dir` already
/// holds `task_id` in its durable local observations (no fetch, no reconcile).
pub(super) fn held_in_other_lanes(dir: &Path, task_id: &str) -> Result<bool> {
    Ok(find_in_other_lanes(dir, task_id)?.is_some())
}

pub(super) fn parent_cloud_lane(dir: &Path, record: &TaskRecord) -> Option<(PathBuf, String)> {
    let parent = record.parent_id.as_deref()?;
    let home = if load_merged_record(dir, parent).ok()?.is_some() {
        dir.to_path_buf()
    } else {
        find_in_other_lanes(dir, parent).ok()??
    };
    let key = cloud_lane(&home)?;
    Some((home, key))
}

pub(super) fn configured_cloud_lane(key: &str) -> Result<Option<PathBuf>> {
    let mut dirs = configured_lane_dirs()?;
    dirs.extend(global_cache_dir());
    Ok(dirs
        .into_iter()
        .find(|dir| cloud_lane(dir).as_deref() == Some(key)))
}

pub(super) fn preserve_cloud_note_archive(
    held: &str,
    destination: &Path,
    record: &TaskRecord,
) -> Result<()> {
    if !notes::has_archived(record) {
        return Ok(());
    }
    let source = configured_cloud_lane(held)?.with_context(|| {
        format!(
            "cannot locate source archive for task {} in {held}",
            record.id
        )
    })?;
    let source = git_lane_for_write(&source)?.context("source task archive needs a Git lane")?;
    let destination =
        git_lane_for_write(destination)?.context("destination task archive needs a Git lane")?;
    notes::copy_archive(&source, &destination, record)
}

pub(super) fn mutate_record(
    dir: &Path,
    task_id: &str,
    mutate: impl FnMut(&mut TaskRecord) -> Result<bool>,
) -> Result<TaskRecord> {
    mutate_record_with_home(dir, task_id, true, mutate)
}

pub(super) fn mutate_record_with_home(
    dir: &Path,
    task_id: &str,
    follow_parent: bool,
    mut mutate: impl FnMut(&mut TaskRecord) -> Result<bool>,
) -> Result<TaskRecord> {
    let _deadline = task_write_deadline();
    let lane = writable_task_lane(dir)?;
    if let Some(key) = lane.as_ref().and_then(cloud_key) {
        let (stored, held) = crate::task_store::mutate(
            &key,
            task_id,
            || load_record(dir, task_id),
            |held, record| {
                if !follow_parent {
                    return Ok((held == key && mutate(record)?, None));
                }
                let changed = mutate(record)?;
                let Some((home, destination)) = parent_cloud_lane(dir, record) else {
                    return Ok((changed, None));
                };
                if held != destination {
                    preserve_cloud_note_archive(held, &home, record)?;
                }
                Ok((changed, Some(destination)))
            },
        )?;
        if held == key {
            cache_cloud_record(dir, &stored)?;
            return Ok(stored.record);
        }
        // the task lives in another lane, so this lane drops its copy and that lane caches it.
        {
            let _lock = lock_task_file(dir, task_id)?;
            let path = paths::task_record_path(dir, task_id)?;
            if path.exists() {
                fs::remove_file(&path).with_context(|| format!("remove {}", path.display()))?;
            }
        }
        if let Some(home) = configured_cloud_lane(&held)? {
            cache_cloud_record(&home, &stored)?;
        }
        return Ok(stored.record);
    }
    // Phase 1 (locks, file IO only): load, mutate, store the cache file.
    let (record, changed) = {
        let _lock = lock_task_file(dir, task_id)?;
        let mut record = load_record(dir, task_id)?;
        let changed = mutate(&mut record)?;
        if changed {
            record.updated_at = now_ms();
            write_cache_record(dir, &record)?;
        }
        (record, changed)
    };
    // phase 2 (no cache locks): publish the ref. an independent writer's move
    // fails the guarded transaction, whose retry rebuilds on live state.
    if changed {
        publish_ref_record(dir, &record)?;
        if git_lane_for_write(dir)?.is_none() {
            notes::flush_file(dir, &record)?;
        }
    }
    Ok(record)
}

/// Store a fetched published record into the cache only, without the
/// synchronous local-ref repair [`store_published`] performs. Claim
/// preparation runs under one shared write budget also covering the claim
/// object hash that follows: a slow or blocked ref transaction there exhausts
/// the budget, and the hash then reports an already-expired `task write timed
/// out` without git ever running. The lease push does not read the local ref
/// (it leases the tracking ref), so the derived ref converges afterwards
/// through the claim receipt and the scheduled detached sync.
pub(super) fn store_published_cache(
    dir: &Path,
    task_id: &str,
    published: TaskRecord,
) -> Result<TaskRecord> {
    let merged = {
        let _lock = lock_task_file(dir, task_id)?;
        let path = paths::task_record_path(dir, task_id)?;
        let local = if path.try_exists()? {
            Some(load_record(dir, task_id)?)
        } else {
            None
        };
        let mut merged = match local.as_ref() {
            Some(local) => merge_records(local.clone(), published.clone()),
            None => published.clone(),
        };
        pin_claim(&mut merged, &published);
        if local.as_ref() != Some(&merged) {
            write_cache_record(dir, &merged)?;
        }
        merged
    };
    if let Some(lane) = git_lane_for_write(dir)? {
        trigger_lane_sync(&lane, std::slice::from_ref(&merged.id));
    }
    Ok(merged)
}

/// Store a record origin just accepted, merged with any local write made
/// meanwhile, without restamping `updated_at`: a fresh stamp made the cache
/// differ from the landed blob, so every claim pushed a second time. the
/// accepted cache is the receipt; its derived ref can await reconciliation.
pub(super) fn store_published(
    dir: &Path,
    task_id: &str,
    published: TaskRecord,
) -> Result<TaskRecord> {
    let merged = {
        let _lock = lock_task_file(dir, task_id)?;
        let local = load_record(dir, task_id)?;
        let mut merged = merge_records(local.clone(), published.clone());
        pin_claim(&mut merged, &published);
        if merged != local {
            write_cache_record(dir, &merged)?;
        }
        merged
    };
    // retry the ref even when the cache already matches: an earlier receipt
    // may have saved that cache before its ref update failed.
    if let Err(error) = publish_ref_record(dir, &merged) {
        let message =
            format!("task `{task_id}` cached; local Git ref repair pending: {error:#} [{task_id}]");
        append_sync_error(dir, &message);
        eprintln!("Team Machine: {message}");
    }
    Ok(merged)
}

/// The pure lease transition: drop the claim, revert `in_progress` → `open`,
/// Shared by `release` and the reconcile sweep so both agree.
pub(super) fn revert_claim_in_place(record: &mut TaskRecord) {
    write_claim_state(record, None, None, |_| None);
    if record.status == TaskStatus::InProgress {
        record.status = TaskStatus::Open;
        stamp_mark(record, MARK_STATUS);
    }
}

pub(super) fn push_unique(list: &mut Vec<String>, value: String) {
    let value = value.trim().to_string();
    if !value.is_empty() && !list.iter().any(|v| v == &value) {
        list.push(value);
    }
}

// ===========================================================================
// liveness-lease reconcile (daemon)
// ===========================================================================
