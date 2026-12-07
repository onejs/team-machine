use super::*;

#[derive(Serialize, Deserialize)]
struct Entry {
    id: String,
    text: String,
}

pub(super) fn pending(record: &TaskRecord) -> BTreeMap<String, String> {
    record
        .extra
        .iter()
        .filter_map(|(key, value)| {
            Some((
                key.strip_prefix(TASK_NOTE_PREFIX)?.to_string(),
                value.as_str()?.to_string(),
            ))
        })
        .collect()
}

fn marker(lane: &GitTaskLane, id: &str) -> Result<String> {
    git_input(
        lane,
        &["hash-object", "--stdin"],
        marker_text(id).as_bytes(),
    )
}

fn marker_text(id: &str) -> String {
    format!("team-machine task notes {id}")
}

fn git_log(lane: &GitTaskLane, id: &str) -> Result<BTreeMap<String, String>> {
    let object = marker(lane, id)?;
    let lookup = git_output(lane, &["notes", "--ref=team-machine", "list", &object])?;
    if !lookup.status.success() {
        let error = String::from_utf8_lossy(&lookup.stderr);
        anyhow::ensure!(
            error.contains("no note found for object"),
            "read task notes: {error}"
        );
        return Ok(BTreeMap::new());
    }
    let oid = String::from_utf8(lookup.stdout)?;
    // git notes show invokes git show, which loads unrelated repository data.
    let text = git_input_untrimmed(lane, &["cat-file", "blob", oid.trim()], b"")?;
    parse_log(&text)
}

fn git_logs(
    lane: &GitTaskLane,
    records: &[&TaskRecord],
) -> BTreeMap<String, BTreeMap<String, String>> {
    if records.len() > 1 {
        match batch_git_logs(lane, records) {
            Ok(logs) => return logs,
            Err(error) => tracing::debug!("batch task notes read failed: {error:#}"),
        }
    }
    records
        .iter()
        .filter_map(|record| match git_log(lane, &record.id) {
            Ok(log) => Some((record.id.clone(), log)),
            Err(error) => {
                tracing::debug!(task_id = %record.id, "task notes read failed: {error:#}");
                None
            }
        })
        .collect()
}

fn batch_git_logs(
    lane: &GitTaskLane,
    records: &[&TaskRecord],
) -> Result<BTreeMap<String, BTreeMap<String, String>>> {
    let listing = git_input(lane, &["notes", "--ref=team-machine", "list"], b"")?;
    let objects = listing
        .lines()
        .map(|line| {
            let (blob, marker) = line.split_once(' ').context("parse task note object")?;
            Ok((marker, blob))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    let Some((sample, _)) = objects.first_key_value() else {
        return Ok(BTreeMap::new());
    };
    let algorithm = match sample.len() {
        40 => &aws_lc_rs::digest::SHA1_FOR_LEGACY_USE_ONLY,
        64 => &aws_lc_rs::digest::SHA256,
        _ => bail!("unexpected task note object format"),
    };
    let mut requests = String::new();
    let mut matching = Vec::new();
    for record in records {
        let marker = crate::crypto::git_blob_hash(marker_text(&record.id).as_bytes(), algorithm);
        if let Some(blob) = objects.get(marker.as_str()) {
            requests.push_str(blob);
            requests.push('\n');
            matching.push(record.id.clone());
        }
    }
    if matching.is_empty() {
        return Ok(BTreeMap::new());
    }
    let output = git_input_untrimmed(
        lane,
        &["cat-file", "--batch=%(objecttype) %(objectsize)"],
        requests.as_bytes(),
    )?;
    let mut remaining = output.as_str();
    let mut logs = BTreeMap::new();
    for id in matching {
        let (header, rest) = remaining
            .split_once('\n')
            .context("read task notes header")?;
        let size = header
            .strip_prefix("blob ")
            .and_then(|value| value.parse::<usize>().ok())
            .with_context(|| format!("cannot read task notes for {id}: {header}"))?;
        let (text, rest) = rest
            .split_at_checked(size)
            .context("read task notes blob")?;
        remaining = rest
            .strip_prefix('\n')
            .context("read task notes delimiter")?;
        logs.insert(id, parse_log(text)?);
    }
    anyhow::ensure!(remaining.is_empty(), "unexpected extra task notes output");
    Ok(logs)
}

/// The log at an immutable notes commit. git notes refuses refs outside refs/notes/, so
/// this walks the fanout the notes tree may use for the marker.
fn snapshot_log(lane: &GitTaskLane, tip: &str, id: &str) -> Result<BTreeMap<String, String>> {
    let object = marker(lane, id)?;
    for depth in 0..=3 {
        let mut path = String::new();
        for level in 0..depth {
            path.push_str(&object[level * 2..level * 2 + 2]);
            path.push('/');
        }
        path.push_str(&object[depth * 2..]);
        if let Some(blob) = git_stdout(
            lane,
            &["rev-parse", "--verify", "--quiet", &format!("{tip}:{path}")],
        )? {
            let text = git_stdout(lane, &["cat-file", "blob", &blob])?.unwrap_or_default();
            return parse_log(&text);
        }
    }
    Ok(BTreeMap::new())
}

pub(super) fn archive_entries_removed(lane: &GitTaskLane, old: &str, new: &str) -> Result<bool> {
    if old == new {
        return Ok(false);
    }
    let diff = git_output(
        lane,
        &[
            "diff-tree",
            "-r",
            "-U0",
            "--text",
            "--no-renames",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--diff-filter=DMT",
            old,
            new,
        ],
    )?;
    anyhow::ensure!(
        diff.status.success(),
        "compare task notes archives: {}",
        String::from_utf8_lossy(&diff.stderr).trim()
    );
    Ok(diff
        .stdout
        .split(|byte| *byte == b'\n')
        .any(|line| line.starts_with(b"-{") && serde_json::from_slice::<Entry>(&line[1..]).is_ok()))
}

fn parse_log(output: &str) -> Result<BTreeMap<String, String>> {
    let mut entries = BTreeMap::new();
    for line in output.lines().filter(|line| !line.is_empty()) {
        let entry: Entry = serde_json::from_str(line).context("parse task note")?;
        if let Some(old) = entries.insert(entry.id, entry.text.clone()) {
            anyhow::ensure!(old == entry.text, "conflicting task note entries");
        }
    }
    Ok(entries)
}

fn file_log_path(dir: &Path, id: &str) -> Result<PathBuf> {
    paths::validate_task_id(id)?;
    Ok(dir.join("task-logs").join(format!("{id}.json")))
}

fn file_log(path: &Path) -> Result<BTreeMap<String, String>> {
    match fs::read(path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct MissingTaskNotes {
    pub count: usize,
    pub source: String,
}

impl std::fmt::Display for MissingTaskNotes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let noun = if self.count == 1 { "note" } else { "notes" };
        write!(f, "{} {noun} missing from {}", self.count, self.source)
    }
}

/// One note as a reader sees it: when it was written and its text.
#[derive(Serialize, Deserialize, utoipa::ToSchema)]
pub(crate) struct TaskNote {
    /// Unix milliseconds, from the note id.
    pub at: u64,
    pub text: String,
}

impl TaskNote {
    pub(crate) fn new(id: &str, text: String) -> Self {
        let at = id
            .split(':')
            .next()
            .and_then(|part| part.parse().ok())
            .unwrap_or(0);
        Self { at, text }
    }
}

#[derive(Default)]
pub(crate) struct TaskNotes {
    pub entries: BTreeMap<String, String>,
    pub missing: Option<MissingTaskNotes>,
}

pub(crate) fn read(dir: &Path, record: &TaskRecord) -> Result<TaskNotes> {
    read_many(dir, [record])?
        .remove(&record.id)
        .context("task missing from note read")
}

pub(super) fn read_many<'a>(
    dir: &Path,
    records: impl IntoIterator<Item = &'a TaskRecord>,
) -> Result<BTreeMap<String, TaskNotes>> {
    let mut archived = Vec::new();
    let mut notes = BTreeMap::new();
    for record in records {
        if has_archived(record) {
            archived.push(record);
        } else {
            notes.insert(
                record.id.clone(),
                TaskNotes {
                    entries: pending(record),
                    missing: None,
                },
            );
        }
    }
    if archived.is_empty() {
        return Ok(notes);
    }
    let lane = git_lane_for_write(dir)?;
    let mut logs = lane
        .as_ref()
        .map(|lane| git_logs(lane, &archived))
        .unwrap_or_default();
    for record in archived {
        let log = if lane.is_some() {
            merge_archived(
                record,
                logs.remove(&record.id).unwrap_or_default(),
                Path::new(NOTES_REF),
            )?
        } else {
            let path = file_log_path(dir, &record.id)?;
            merge_archived(record, file_log(&path)?, &path)?
        };
        notes.insert(record.id.clone(), log);
    }
    Ok(notes)
}

fn merge_archived(
    record: &TaskRecord,
    mut entries: BTreeMap<String, String>,
    source: &Path,
) -> Result<TaskNotes> {
    for (id, text) in pending(record) {
        if let Some(old) = entries.insert(id, text.clone()) {
            anyhow::ensure!(old == text, "conflicting task note entries");
        }
    }
    let count = archived_ids(record)
        .filter(|id| !entries.contains_key(*id))
        .count();
    let missing = (count != 0).then(|| MissingTaskNotes {
        count,
        source: source.display().to_string(),
    });
    Ok(TaskNotes { entries, missing })
}

pub(super) fn machine_tag() -> String {
    crate::machine::this_machine_id()
        .map(|id| crate::crypto::sha256_hex(id.as_bytes())[..16].to_string())
        .unwrap_or_default()
}

fn eligible(id: &str, machine: &str, now: u64) -> bool {
    let mut parts = id.split(':');
    let timestamp = parts
        .next()
        .and_then(|part| part.parse::<u64>().ok())
        .unwrap_or(0);
    let _nonce = parts.next();
    let writer = parts.next().unwrap_or("");
    if !machine.is_empty() && writer == machine {
        return true;
    }
    let digest = crate::crypto::sha256(format!("{machine}:{id}").as_bytes());
    let stagger = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) as u64 % 300_000;
    now.saturating_sub(timestamp) >= 600_000 + stagger
}

fn write_git(
    lane: &GitTaskLane,
    record: &TaskRecord,
    machine: &str,
) -> Result<BTreeMap<String, String>> {
    let log = git_log(lane, &record.id)?;
    let entries: BTreeMap<_, _> = pending(record)
        .into_iter()
        .filter(|(id, _)| log.contains_key(id) || eligible(id, machine, now_ms()))
        .collect();
    append_git(lane, &record.id, &entries)?;
    Ok(entries)
}

fn archived_ids(record: &TaskRecord) -> impl Iterator<Item = &str> {
    record
        .field_marks
        .keys()
        .filter_map(|key| key.strip_prefix(TASK_NOTE_FLUSHED_PREFIX))
}

pub(super) fn has_archived(record: &TaskRecord) -> bool {
    archived_ids(record).next().is_some()
}

pub(super) fn copy_archive(
    source: &GitTaskLane,
    destination: &GitTaskLane,
    record: &TaskRecord,
) -> Result<()> {
    let _deadline = TaskWriteDeadline::fresh(TASK_GIT_NETWORK_TIMEOUT);
    let mut log = git_log(source, &record.id)?;
    if archived_ids(record).any(|id| !log.contains_key(id))
        && let Some(remote) = source.remote.as_deref()
    {
        fetch_notes_oneshot(source, remote)?;
        let (tip, _) = reconcile_notes(source, remote, &notes_shard(remote)?.1)?;
        if let Some(tip) = tip {
            log = snapshot_log(source, &tip, &record.id)?;
        }
    }
    let remote = destination
        .remote
        .as_deref()
        .context("destination task archive needs a remote")?;
    sync_notes_with_archive(destination, remote, Some((record, log))).map(|_| ())
}

pub(super) fn complete_archive(
    destination: &GitTaskLane,
    record: &TaskRecord,
    mut source: BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>> {
    // a task moved before archive copying was introduced can already have
    // part of its archive in the destination it is returning to.
    let mut existing = if archived_ids(record).any(|id| !source.contains_key(id)) {
        git_log(destination, &record.id)?
    } else {
        BTreeMap::new()
    };
    archived_ids(record)
        .map(|id| {
            let text = source
                .remove(id)
                .or_else(|| existing.remove(id))
                .with_context(|| {
                    format!(
                        "archive for task {} is missing note {id} in both lanes",
                        record.id
                    )
                })?;
            Ok((id.to_owned(), text))
        })
        .collect()
}

pub(super) fn verify_archive(
    lane: &GitTaskLane,
    tip: &str,
    task_id: &str,
    entries: &BTreeMap<String, String>,
) -> Result<()> {
    let log = snapshot_log(lane, tip, task_id)?;
    anyhow::ensure!(
        entries.iter().all(|(id, text)| log.get(id) == Some(text)),
        "notes commit {tip} does not hold the expected archive for task {task_id}"
    );
    Ok(())
}

// validate against the same tip the CAS replaces, including after a racing append.
pub(super) fn append_git(
    lane: &GitTaskLane,
    task_id: &str,
    entries: &BTreeMap<String, String>,
) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    const APPEND_ATTEMPTS: usize = 20;
    let object = marker(lane, task_id)?;
    let scratch = format!(
        "{NOTES_REF}-append-{}-{:016x}",
        std::process::id(),
        rand::random::<u64>()
    );
    let result = (|| {
        for _ in 0..APPEND_ATTEMPTS {
            let old = rev_parse_optional(lane, NOTES_REF)?;
            let log = old
                .as_deref()
                .map(|oid| snapshot_log(lane, oid, task_id))
                .transpose()?
                .unwrap_or_default();
            let mut lines = String::new();
            for (id, text) in entries {
                if let Some(existing) = log.get(id) {
                    anyhow::ensure!(
                        existing == text,
                        "conflicting task note {id} on task {task_id}"
                    );
                    continue;
                }
                lines.push_str(&serde_json::to_string(&Entry {
                    id: id.clone(),
                    text: text.clone(),
                })?);
                lines.push('\n');
            }
            if lines.is_empty() {
                return Ok(());
            }
            let seeded = match &old {
                Some(oid) => git_output(lane, &["update-ref", &scratch, oid])?,
                None => git_output(lane, &["update-ref", "-d", &scratch])?,
            };
            anyhow::ensure!(
                seeded.status.success(),
                "seed notes append: {}",
                String::from_utf8_lossy(&seeded.stderr).trim()
            );
            git_input(
                lane,
                &[
                    "notes",
                    &format!("--ref={scratch}"),
                    "append",
                    "-F",
                    "-",
                    &object,
                ],
                lines.as_bytes(),
            )?;
            let new = git_stdout(lane, &["rev-parse", "--verify", &scratch])?
                .context("notes append produced no ref")?;
            let installed = git_output(
                lane,
                &["update-ref", NOTES_REF, &new, old.as_deref().unwrap_or("")],
            )?;
            if installed.status.success() {
                return Ok(());
            }
        }
        bail!("notes append did not converge")
    })();
    let _ = git_output(lane, &["update-ref", "-d", &scratch]);
    result
}

fn write_file(dir: &Path, record: &TaskRecord) -> Result<BTreeMap<String, String>> {
    let path = file_log_path(dir, &record.id)?;
    let mut log = file_log(&path)?;
    let entries = pending(record);
    for (id, text) in &entries {
        if let Some(old) = log.insert(id.clone(), text.clone()) {
            anyhow::ensure!(old == *text, "conflicting task note entries");
        }
    }
    fs::create_dir_all(path.parent().context("task log has no directory")?)?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, serde_json::to_vec(&log)?)?;
    fs::rename(&tmp, &path)?;
    Ok(entries)
}

fn mark_flushed(current: &mut TaskRecord, entries: &BTreeMap<String, String>) -> bool {
    let mut changed = false;
    for (id, text) in entries {
        let key = format!("{TASK_NOTE_PREFIX}{id}");
        if current.extra.get(&key).and_then(|value| value.as_str()) == Some(text.as_str()) {
            current
                .field_marks
                .insert(format!("{TASK_NOTE_FLUSHED_PREFIX}{id}"), now_ms());
            current.extra.remove(&key);
            changed = true;
        }
    }
    changed
}

fn finish(dir: &Path, record: &TaskRecord, entries: &BTreeMap<String, String>) -> Result<()> {
    // a cloud row can move while the old lane is publishing its notes.
    mutate_record_with_home(dir, &record.id, false, |current| {
        Ok(mark_flushed(current, entries))
    })?;
    Ok(())
}

pub(super) fn has_pending(record: &TaskRecord) -> bool {
    record
        .extra
        .iter()
        .any(|(key, value)| key.starts_with(TASK_NOTE_PREFIX) && value.as_str().is_some())
}

/// `inputs` is the pass's own fingerprint snapshot of a converged lane: its
/// files did not move, so the flush reads them from the parse cache with no
/// directory listing, no stat and no clone of an unflushed-free task. every
/// other caller passes `None` and lists the directory once.
pub(super) fn flush(
    dir: &Path,
    lane: &GitTaskLane,
    remote: &str,
    inputs: Option<&LaneInputs>,
) -> Result<bool> {
    let mut snapshot = match inputs {
        Some(inputs) => scan_inputs_files(dir, inputs, &has_pending)?,
        None => scan_files_with(dir, true, None, &Cell::new(false), &has_pending)?,
    };
    snapshot.sort_by_cached_key(|record| {
        std::cmp::Reverse(
            record
                .extra
                .iter()
                .filter(|(key, _)| key.starts_with(TASK_NOTE_PREFIX))
                .filter_map(|(_, value)| value.as_str())
                .map(str::len)
                .sum::<usize>(),
        )
    });
    let machine = machine_tag();
    let records: Vec<_> = snapshot
        .into_iter()
        .filter(|record| {
            pending(record)
                .keys()
                .any(|id| eligible(id, &machine, now_ms()))
        })
        .take(16)
        .collect();
    if records.is_empty() {
        return Ok(false);
    }
    if records
        .iter()
        .flat_map(pending)
        .any(|(id, _)| eligible(&id, &machine, now_ms()) && !id.ends_with(&format!(":{machine}")))
    {
        fetch_notes_oneshot(lane, remote)?;
        sync_notes_for_lane(lane, remote)?;
    }
    let mut saved = Vec::new();
    for record in records {
        let entries = write_git(lane, &record, &machine)?;
        if !entries.is_empty() {
            saved.push((record, entries));
        }
    }
    if saved.is_empty() {
        return Ok(false);
    }
    let Some(confirmed) = sync_notes_for_lane(lane, remote)? else {
        return Ok(true);
    };
    // the checkout and its tracking refs can move after the push returns.
    for (record, entries) in saved {
        let log = snapshot_log(lane, &confirmed, &record.id)?;
        let kept: BTreeMap<_, _> = entries
            .into_iter()
            .filter(|(id, text)| log.get(id) == Some(text))
            .collect();
        if !kept.is_empty() {
            finish(dir, &record, &kept)?;
        }
    }
    Ok(true)
}

pub(super) fn flush_file(dir: &Path, record: &TaskRecord) -> Result<()> {
    if pending(record).is_empty() {
        return Ok(());
    }
    let _lock = lock_task_file(dir, "task-log-sync")?;
    let entries = write_file(dir, record)?;
    let _task_lock = lock_task_file(dir, &record.id)?;
    let mut current = load_record(dir, &record.id)?;
    if mark_flushed(&mut current, &entries) {
        write_cache_record(dir, &current)?;
    }
    Ok(())
}
