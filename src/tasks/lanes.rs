use super::*;

/// Resolve the project task cache. Git projects use
/// `<git-common-dir>/team-machine/tasks/`, shared by every worktree and invisible to
/// `git status`. In a solo lane this directory holds the durable task files.
///
/// This never waits on the network: it ensures the lane marker, merges local
/// state, and triggers background sync. Every CLI command and daemon request
/// path resolves through here, so all of them stay fast.
pub fn project_dir_for_cwd(cwd: &Path) -> PathBuf {
    let (dir, lane) = lane_target(cwd);
    let Some(lane) = lane else {
        return dir;
    };
    // Sync trouble never prints from here: the command prints its own result
    // first and flushes these notices after (see
    // [`flush_task_sync_notices`]), so a stale error about another task
    // cannot land ahead of e.g. the `created t-...` line an agent parses.
    note_sync_dir(&dir);
    if let Err(error) = prepare_git_lane(&dir, &lane) {
        note_sync_local_error(format!("task ref sync failed: {error:#}"));
    }
    dir
}

/// Read the project's merged task observations without publishing the lane,
/// keeping the tasks `filter` keeps. The writer and mirror retain
/// reconciliation; listing never waits for it. A lane read costs a pass over
/// every task, so a filtered read asks the lane's read index which tasks can
/// match and merges only those (see [`indexed_read`]).
pub(crate) fn project_records_for_read(
    cwd: &Path,
    project: Option<&str>,
    filter: &TaskFilter,
) -> Result<(PathBuf, Vec<TaskRecord>)> {
    let (dir, lane) = lane_target(cwd);
    let Some(lane) = lane else {
        let records = scan_complete_matching(&dir, project, filter)?;
        return Ok((dir, records));
    };
    ensure_lane_marker(&dir, &lane)?;
    note_sync_dir(&dir);
    if let Some(key) = cloud_key(&lane) {
        let records = cloud_records_for_read(&dir, &lane, &key, project, filter)?;
        return Ok((dir, records));
    }
    let reader = format!("local:{}", lane.remote.as_deref().unwrap_or(""));
    let mut records = indexed_read(
        &lane,
        &reader,
        filter,
        || lane_input_hashes(&dir, &lane),
        |only| {
            let TaskLaneObservations {
                mut records,
                local_records,
                remote_records,
                read_gap,
                ..
            } = observe_local_lane(&dir, &lane, only)?;
            for (id, record) in &mut records {
                if let Some(published) = remote_records.get(id).or_else(|| local_records.get(id)) {
                    pin_claim(record, published);
                }
                if project.is_some() {
                    record.project = project.map(str::to_string);
                }
            }
            Ok((records.into_values().collect(), read_gap))
        },
    )?;
    // listing never starts a lane sync: every concurrent list spawned a
    // detached fetch when the window was due, and those overlapping fetches
    // contended on the lane's refs and pack files until the listing itself
    // timed out (t-mvrs77fx-sjg0). the writer and the daemon mirror own
    // convergence; staleness surfaces through the freshness note.
    records.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
    Ok((dir, records))
}

/// Resolve a write lane without reconciling unrelated tasks. The saved cache
/// and individual ref form the outbox; the worker and mirror reconcile the lane.
pub fn project_dir_for_write(cwd: &Path) -> Result<PathBuf> {
    let (dir, lane) = lane_target(cwd);
    // a failed git query must not turn a checkout into a file lane. the next
    // successful query would select a different store and hide the new task.
    if lane.is_none() && dir.ends_with(".team-machine/tasks") && crate::scope::in_git_project(cwd) {
        bail!(
            "cannot resolve Git task storage in {}; refusing machine-local file storage for a Git checkout",
            cwd.display()
        );
    }
    if let Some(lane) = lane {
        ensure_lane_marker(&dir, &lane)?;
        note_sync_dir(&dir);
    }
    Ok(dir)
}

/// Resolve the write lane for `tm task create`. A child lives in its parent's
/// lane: when `--parent` names a task in another configured project or the
/// global lane, the child is written there, because a lane's slots, board and
/// inbox read only their own lane and would never see a child stranded in the
/// caller's.
#[derive(Debug)]
pub(crate) struct CloudParentLookupUnavailable;

impl std::fmt::Display for CloudParentLookupUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("parent task authority lookup unavailable")
    }
}

/// Resolve the write lane for `tm task create` and, when `--parent` is given,
/// resolve and cache that immediate parent once so lane authorization, intake
/// hooks, and `create_once` all observe the same parent and lane.
pub(crate) fn resolve_create_lane(
    cwd: &Path,
    parent_id: Option<&str>,
) -> Result<(PathBuf, Option<TaskRecord>)> {
    let dir = project_dir_for_write(cwd)?;
    let Some(parent_id) = parent_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return Ok((dir, None));
    };
    let _ = paths::task_record_path(&dir, parent_id)?;
    if let Some((record, _)) = load_merged_record(&dir, parent_id)? {
        return Ok((dir, Some(record)));
    }
    if let Some(parent_lane) = find_in_other_lanes(&dir, parent_id)? {
        if !task_lane_is_machine_local(&parent_lane) {
            note_sync_dir(&parent_lane);
        }
        let record = load_merged_record(&parent_lane, parent_id)?.map(|(record, _)| record);
        return Ok((parent_lane, record));
    }
    if let Some((parent_lane, record)) =
        fetch_and_cache_cloud_related_task(&dir, parent_id, Duration::from_secs(3))
            .context(CloudParentLookupUnavailable)?
    {
        if let Some(parent_lane) = parent_lane {
            if !task_lane_is_machine_local(&parent_lane) {
                note_sync_dir(&parent_lane);
            }
            return Ok((parent_lane, Some(record)));
        }
        return Ok((dir, Some(record)));
    }
    Ok((dir, None))
}

pub fn project_dir_for_create(cwd: &Path, parent_id: Option<&str>) -> Result<PathBuf> {
    let dir = project_dir_for_write(cwd)?;
    let Some(parent_id) = parent_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return Ok(dir);
    };
    let parent_path = paths::task_record_path(&dir, parent_id)?;
    if parent_path.exists() || load_merged_record(&dir, parent_id)?.is_some() {
        return Ok(dir);
    }
    if let Some(parent_lane) = find_in_other_lanes(&dir, parent_id)? {
        if !task_lane_is_machine_local(&parent_lane) {
            note_sync_dir(&parent_lane);
        }
        return Ok(parent_lane);
    }
    Ok(dir)
}

/// The configured shared global lane: its repository's git dir, the remote and
/// the cache dir. `None` while `tasks.global` is not configured, which leaves
/// the machine-local legacy dir in use. The repository must already exist and
/// name a real remote: the lane never clones or invents either.
pub(super) fn configured_global_lane() -> Result<Option<(PathBuf, GitTaskLane)>> {
    let Some(settings) = crate::config_engine::runtime_global_engine()?.tasks.global else {
        return Ok(None);
    };
    let repo = PathBuf::from(paths::expand_home(&settings.repository));
    let git_dir = git_common_dir_complete(&repo).with_context(|| {
        format!(
            "tasks.global.repository `{}` is not a git repository",
            settings.repository
        )
    })?;
    if git_stdout_worktree(&repo, &["remote", "get-url", &settings.remote]).is_none() {
        bail!(
            "tasks.global.remote `{}` is not a remote of {}",
            settings.remote,
            settings.repository
        );
    }
    let lane = GitTaskLane {
        scope: TaskLaneScope::Global,
        git_dir,
        remote: Some(settings.remote),
    };
    Ok(Some((lane_cache_dir(&lane), lane)))
}

/// whether the resolved task directory has only file storage, with no Git lane.
pub fn task_lane_is_machine_local(dir: &Path) -> bool {
    git_lane(dir).is_none()
}

pub(crate) fn task_lane_is_shared(dir: &Path) -> bool {
    git_lane(dir).is_some_and(|lane| lane.remote.is_some() || cloud_key(&lane).is_some())
}

/// The global task dir a command reads and writes. Configured: the shared
/// Git lane's cache, with machine-local legacy records imported and the lane
/// merged and synced like a project lane. Unconfigured: the legacy dir.
pub fn global_tasks_dir() -> Result<PathBuf> {
    let Some((dir, lane)) = configured_global_lane()? else {
        return paths::global_tasks_dir();
    };
    ensure_lane_marker(&dir, &lane)?;
    import_legacy_global_records(&dir)?;
    prepare_git_lane(&dir, &lane)?;
    Ok(dir)
}

/// The directory [`global_tasks_dir`] resolves, without importing or
/// reconciling it. Reads of an already cached record use this; the lane's
/// detached sync and the daemon mirror keep the cache current.
pub(crate) fn global_cache_dir() -> Result<PathBuf> {
    match configured_global_lane()? {
        Some((dir, _)) => Ok(dir),
        None => paths::global_tasks_dir(),
    }
}

/// [`global_tasks_dir`] for the daemon mirror: synchronous sync, no import
/// prompt beyond the same idempotent legacy import, errors logged not raised.
pub fn global_dir_for_mirror() -> Result<PathBuf> {
    let Some((dir, lane)) = configured_global_lane()? else {
        return paths::global_tasks_dir();
    };
    ensure_lane_marker(&dir, &lane)?;
    if let Some(key) = cloud_key(&lane) {
        refresh_cloud_lane(&dir, &key, true);
        return Ok(dir);
    }
    import_legacy_global_records(&dir)?;
    finish_lane_sync(&dir, lane_sync_full(&dir, &lane, &[]));
    warn_sync_errors(&dir);
    Ok(dir)
}

pub(super) const LEGACY_IMPORT_RECEIPT: &str = ".legacy-import.json";

/// Import the machine-local global records into the shared lane through the
/// normal merger, so every id, body, mark, claim and history survives and a
/// record already on the lane merges instead of being replaced. The legacy
/// files stay where they are. A receipt of each file's content digest makes
/// the import idempotent and lets a later legacy write import again. A record
/// that does not parse, or whose id disagrees with its file name, refuses the
/// whole import rather than dropping it.
pub(super) fn import_legacy_global_records(dir: &Path) -> Result<()> {
    let legacy = paths::global_tasks_dir()?;
    if legacy == dir || !legacy.is_dir() {
        return Ok(());
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(&legacy).with_context(|| format!("read {}", legacy.display()))? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with('.') || !name.ends_with(".md") {
            continue;
        }
        files.push(path);
    }
    files.sort();
    let mut digests: BTreeMap<String, String> = BTreeMap::new();
    let mut parsed = Vec::new();
    for path in &files {
        let content =
            fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let record = parse(&content)
            .with_context(|| format!("legacy global task {} does not parse", path.display()))?;
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("");
        if record.id != stem {
            bail!(
                "legacy global task {} names id `{}`; refusing to import",
                path.display(),
                record.id
            );
        }
        paths::validate_task_id(&record.id)?;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(&content, &mut hasher);
        digests.insert(
            record.id.clone(),
            format!("{:016x}", std::hash::Hasher::finish(&hasher)),
        );
        parsed.push(record);
    }
    let receipt_path = dir.join(LEGACY_IMPORT_RECEIPT);
    let imported: BTreeMap<String, String> = fs::read(&receipt_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    if imported == digests {
        return Ok(());
    }
    for record in parsed {
        if imported.get(&record.id) == digests.get(&record.id) {
            continue;
        }
        let merged = match load_merged_record(dir, &record.id)? {
            Some((existing, _)) => merge_records(existing, record),
            None => record,
        };
        write_record(dir, &merged)?;
    }
    let receipt = serde_json::to_vec_pretty(&digests).context("serialize legacy import receipt")?;
    fs::write(&receipt_path, receipt).with_context(|| format!("write {}", receipt_path.display()))
}

/// Resolve the lane and synchronously reconcile it through the same engine
/// commands trigger detached ([`lane_sync_full`], every op bounded by
/// [`TASK_GIT_NETWORK_TIMEOUT`]). The daemon's 30-second mirror ONLY — it
/// runs on a blocking thread where no command waits, and it needs fresh
/// remote state BEFORE the cache read that follows.
pub fn project_dir_for_mirror(cwd: &Path) -> PathBuf {
    let (dir, lane) = lane_target(cwd);
    let Some(lane) = lane else {
        return dir;
    };
    if let Err(error) = ensure_lane_marker(&dir, &lane) {
        eprintln!("Team Machine: task ref sync failed: {error:#}");
    } else if let Some(key) = cloud_key(&lane) {
        if let Err(error) = sync_lane_notes(&dir, &lane, None) {
            tracing::warn!(repo = %cwd.display(), "commit notes sync failed: {error:#}");
        }
        refresh_cloud_lane(&dir, &key, true);
        return dir;
    } else {
        finish_lane_sync(&dir, lane_sync_full(&dir, &lane, &[]));
    }
    warn_sync_errors(&dir);
    dir
}

/// Copy a Git lane's open tasks and those touched in the last 30 days, live or
/// archived, into the cloud task store with their Git notes inlined. Older closed
/// tasks stay readable from the lane cache and the frozen refs. A stored task keeps
/// its row unless the Git copy is newer. Returns how many were imported and how many were
/// already there.
pub fn import_to_cloud(cwd: &Path, global: bool) -> Result<(usize, usize)> {
    let (dir, lane) = if global {
        configured_global_lane()?.context("tasks.global is not configured")?
    } else {
        let (dir, lane) = lane_target(cwd);
        (
            dir,
            lane.context("the cloud import needs a Git repository task lane")?,
        )
    };
    ensure_lane_marker(&dir, &lane)?;
    let key = crate::task_store::lane_key(&lane.git_dir, lane.remote.as_deref(), global)
        .context("the task lane has no remote, so its tasks stay on this machine")?;
    if let Some(remote) = lane.remote.as_deref() {
        {
            let _fetch = TaskWriteDeadline::fresh(TASK_GIT_NETWORK_TIMEOUT);
            fetch_refs_oneshot(&lane, remote).context("fetch source tasks for cloud import")?;
        }
        let _notes = lock_task_file(&dir, "notes-sync")?;
        let _fetch = TaskWriteDeadline::fresh(TASK_GIT_NETWORK_TIMEOUT);
        fetch_notes_oneshot(&lane, remote).context("fetch source task notes for cloud import")?;
        reconcile_notes(&lane, remote, &notes_shard(remote)?.1)?;
    }
    let TaskLaneObservations {
        records,
        remote_records,
        read_gap,
        ..
    } = observe_local_lane_with(&dir, &lane, None, true)?;
    anyhow::ensure!(!read_gap, "cloud import could not read every source task");
    let since = now_ms().saturating_sub(30 * 24 * 60 * 60 * 1000);
    let mut stored = std::collections::HashMap::new();
    crate::task_store::scan(Some(&key), since, true, |task| {
        stored.insert(task.id, task.updated_at);
        Ok(())
    })?;
    let (mut kept, mut pending) = (0, Vec::new());
    for mut record in records.into_values() {
        if record.status.is_terminal() && record.updated_at < since {
            continue;
        }
        if stored
            .get(&record.id)
            .is_some_and(|at| *at >= record.updated_at)
        {
            kept += 1;
            continue;
        }
        if let Some(published) = remote_records.get(&record.id) {
            pin_claim(&mut record, published);
        }
        let notes = notes::read(&dir, &record)?;
        if let Some(missing) = notes.missing {
            bail!("cannot import task `{}`: {missing}", record.id);
        }
        record
            .field_marks
            .retain(|key, _| !key.starts_with(TASK_NOTE_FLUSHED_PREFIX));
        // note ids lead with their time: keep the newest notes the store's record
        // limit holds; older ones stay in the frozen Git notes.
        let mut room =
            crate::task_store::MAX_RECORD_BYTES.saturating_sub(to_file_string(&record)?.len());
        let total = notes.entries.len();
        let mut dropped = 0;
        for (id, text) in notes.entries.into_iter().rev() {
            let cost = (id.len() + text.len()) * 5 / 4 + 32;
            if dropped > 0 || cost > room {
                dropped += 1;
                continue;
            }
            room -= cost;
            record.extra.insert(
                format!("{TASK_NOTE_PREFIX}{id}"),
                serde_json::Value::String(text),
            );
        }
        if dropped > 0 {
            eprintln!(
                "{}: kept the newest {} of {total} notes; the rest stay in the Git notes",
                record.id,
                total - dropped
            );
        }
        pending.push(record);
    }
    // the store answers each write in about half a second; a few at once keep a
    // large lane to minutes.
    let imported = std::sync::atomic::AtomicUsize::new(0);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let dir = &dir;
    std::thread::scope(|scope| -> Result<()> {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| -> Result<()> {
                    use std::sync::atomic::Ordering::Relaxed;
                    while let Some(record) = pending.get(next.fetch_add(1, Relaxed)) {
                        if crate::task_store::import(&key, record, |held, stored| {
                            preserve_cloud_note_archive(held, dir, stored)
                        })? {
                            imported.fetch_add(1, Relaxed);
                        }
                    }
                    Ok(())
                })
            })
            .collect();
        for worker in workers {
            worker.join().expect("import worker")?;
        }
        Ok(())
    })?;
    let imported = imported.into_inner();
    kept += pending.len() - imported;
    Ok((imported, kept))
}

/// Compact closed Git tasks and publish through the normal bounded lease retry path.
pub fn archive_closed(cwd: &Path) -> Result<()> {
    let (dir, lane) = lane_target(cwd);
    let lane = lane.context("task archive compaction requires a Git repository")?;
    anyhow::ensure!(
        cloud_key(&lane).is_none(),
        "this task lane lives in the cloud task store; its Git refs are frozen"
    );
    ensure_lane_marker(&dir, &lane)?;
    // one 400-ref batch per lane-sync hold: a large backlog is minutes of
    // pushes, and holding the lock across all of them kept every write's
    // publication waiting behind it until the waiting syncs timed out.
    // changed open tasks stay pending across batches: a later pass's merge no
    // longer reports them, and the completion check must still see them.
    let mut pending: Vec<String> = Vec::new();
    loop {
        let _lane_lock = lock_task_file_timeout(
            &dir,
            "lane-sync",
            task_fetch_timeout().saturating_mul(MAX_PUSH_ATTEMPTS * 2 + 1),
        )?;
        if let Some(remote) = lane.remote.as_deref() {
            fetch_refs_oneshot(&lane, remote)?;
            mark_fetch(&lane, remote);
        }
        for id in reconcile_local(&dir, &lane)? {
            push_unique(&mut pending, id);
        }
        push_refs_converging(&dir, &lane, &pending, true)?;
        if task_push_plan(&lane, &pending, true)?.is_none() {
            return Ok(());
        }
    }
}

/// closed task refs a lane keeps before compaction is worth a pass. below it
/// the refs are noise next to the ref count git already carries.
pub(super) const ARCHIVE_COMPACT_MIN_CLOSED: usize = 256;
/// how often the daemon counts a lane's closed task refs. compaction itself
/// only runs when the count crosses [`ARCHIVE_COMPACT_MIN_CLOSED`].
pub(super) const ARCHIVE_COMPACT_CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);
pub(super) const ARCHIVE_COMPACT_MARKER: &str = ".archive-compact";
pub(super) const ARCHIVE_COMPACT_LOG: &str = ".archive-compact.log";

/// Run compaction detached so a large closed-ref backlog cannot hold the mirror tick.
pub fn compact_closed_refs_if_due(cwd: &Path) {
    let (dir, lane) = lane_target(cwd);
    let marker = dir.join(ARCHIVE_COMPACT_MARKER);
    if file_age(&marker).is_some_and(|age| age < ARCHIVE_COMPACT_CHECK_INTERVAL) {
        return;
    }
    // claim the window before counting so a slow count or a failed spawn is
    // not retried by every tick.
    let _ = fs::create_dir_all(&dir);
    let _ = fs::write(&marker, now_ms().to_string());
    prune_stale_task_locks(&dir, Duration::from_secs(60 * 60));
    let Some(lane) = lane else {
        return;
    };
    if cloud_key(&lane).is_some() {
        return;
    }
    // archiving deletes refs under packed-refs.lock, which a long pack holds,
    // so an hour that archives leaves packing to the next one.
    match closed_task_ref_count(&lane) {
        Ok(closed) if closed >= ARCHIVE_COMPACT_MIN_CLOSED => {
            if let Err(error) = spawn_archive_worker(cwd, &dir.join(ARCHIVE_COMPACT_LOG)) {
                append_sync_error(&dir, &format!("archive spawn failed: {error:#}"));
            }
        }
        Ok(_) => spawn_task_ref_pack(&lane),
        // a count that timed out is the loose-ref backlog itself; skipping the
        // pack here left a slow volume's backlog to time out every later hour.
        Err(error) => {
            append_sync_error(&dir, &format!("archive count failed: {error:#}"));
            spawn_task_ref_pack(&lane);
        }
    }
}

/// remove idle per-task `.t-*.lock` files so closed tasks do not double the
/// lane directory forever. an unheld non-blocking flock plus a stale mtime
/// guarantees no active writer shares the old inode.
pub(super) fn prune_stale_task_locks(dir: &Path, min_age: Duration) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(".t-") || !name.ends_with(".lock") {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file()
            || meta
                .modified()
                .ok()
                .and_then(|at| at.elapsed().ok())
                .is_none_or(|age| age < min_age)
        {
            continue;
        }
        let Ok(file) = OpenOptions::new().read(true).write(true).open(&path) else {
            continue;
        };
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            continue;
        }
        let still_stale = file
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|age| age >= min_age);
        if still_stale {
            let _ = fs::remove_file(&path);
        }
        unsafe {
            libc::flock(file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

/// every lane sync writes task and tracking refs as loose files, and on a slow
/// volume (stowe-64's external disk) thousands of them made `for-each-ref`
/// take 26s and a task fetch 155s, past the 60s fetch bound; packed, the same
/// fetch took 15s. Git's own pack-refs maintenance was not running, so the
/// hourly compaction tick packs them. it packs every family: `tm setup git`
/// unregisters a checkout on an external volume from launchd maintenance,
/// so nothing else packs its landing queue, remote and recovery refs, and
/// 7k of them alone kept `for-each-ref` at 30s. Detached: the first pass over
/// a large backlog can take minutes and must not hold the mirror tick or be
/// killed mid-write by a deadline.
pub(super) fn spawn_task_ref_pack(lane: &GitTaskLane) {
    let child = crate::git::command()
        .arg(format!("--git-dir={}", lane.git_dir.display()))
        .args(["pack-refs", "--all"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
    if let Ok(mut child) = child {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

/// Closed tasks `lane` still holds as individual refs, locally or as the
/// remote's tracking copy. A failed archive push leaves the local refs gone
/// (they sit in the local archive) while the remote keeps every individual
/// ref, so counting only local refs would never retry the publication.
/// Unchanged blobs are served from the parsed-object cache.
pub(super) fn closed_task_ref_count(lane: &GitTaskLane) -> Result<usize> {
    let mut refs = task_ref_oids(lane)?;
    if let Some(remote) = lane.remote.as_deref() {
        for (id, oid) in tracking_task_ref_oids(lane, remote)? {
            refs.entry(id).or_insert(oid);
        }
    }
    Ok(records_for_refs(lane, refs.into_iter().collect(), false)?
        .iter()
        .filter(|(_, record, _)| record.status.is_terminal())
        .count())
}

/// task id to object id for every tracking copy of a remote task ref.
pub(super) fn tracking_task_ref_oids(
    lane: &GitTaskLane,
    remote: &str,
) -> Result<BTreeMap<String, String>> {
    let prefix = lane.tracking_tasks_prefix(remote);
    ref_oids_by_id(lane, &prefix)
}

/// task id to object id for every individual task ref in `lane`.
pub(super) fn task_ref_oids(lane: &GitTaskLane) -> Result<BTreeMap<String, String>> {
    ref_oids_by_id(lane, lane.task_prefix())
}

pub(super) fn ref_oids_by_id(lane: &GitTaskLane, prefix: &str) -> Result<BTreeMap<String, String>> {
    let output = git_output(
        lane,
        &["for-each-ref", "--format=%(refname) %(objectname)", prefix],
    )?;
    if !output.status.success() {
        bail!(
            "cannot list task refs: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split_once(' '))
        .filter_map(|(name, oid)| {
            let id = name.strip_prefix(prefix)?;
            (!id.contains('/') && paths::validate_task_id(id).is_ok())
                .then(|| (id.to_string(), oid.to_string()))
        })
        .collect())
}

/// The task directory for `cwd` and its Git lane when repository sync is enabled.
pub(super) fn lane_target(cwd: &Path) -> (PathBuf, Option<GitTaskLane>) {
    let canonical = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let root = if crate::scope::in_git_project(&canonical) {
        crate::git::toplevel(cwd).unwrap_or(canonical)
    } else {
        canonical
    };
    let root = root.as_path();
    let Some(git_dir) = git_common_dir(root) else {
        return (paths::tasks_dir(root), None);
    };
    let dir = lane_cache_dir_for_git_dir(&git_dir);
    let lane = uses_git_task_lane(&git_dir).then(|| GitTaskLane {
        scope: TaskLaneScope::Project,
        remote: cached_task_remote(root, &git_dir),
        git_dir,
    });
    (dir, lane)
}

#[cfg(test)]
pub(crate) fn git_task_fixture(repo: &Path) {
    let lane = GitTaskLane {
        git_dir: git_common_dir_complete(repo).unwrap(),
        remote: None,
        scope: TaskLaneScope::Project,
    };
    ensure_lane_marker(&lane_cache_dir(&lane), &lane).unwrap();
}

pub(super) fn uses_git_task_lane(git_dir: &Path) -> bool {
    if let Ok(snapshot) = crate::config_engine::runtime_global_snapshot()
        && snapshot.engine.as_ref().is_some_and(|engine| {
            engine.value.tasks.store.is_some() || !engine.value.tasks.cloud_lanes.is_empty()
        })
    {
        return true;
    }
    // an existing shared board keeps its authority across upgrades, even if
    // its cache was removed or its task refs were packed.
    if fs::symlink_metadata(lane_cache_dir_for_git_dir(git_dir).join(GIT_LANE_MARKER)).is_ok() {
        return true;
    }
    if !git_dir.join("refs/team-machine").exists() && !git_dir.join("packed-refs").exists() {
        return false;
    }
    let lane = GitTaskLane {
        git_dir: git_dir.to_path_buf(),
        scope: TaskLaneScope::Project,
        remote: None,
    };
    git_stdout(
        &lane,
        &[
            "for-each-ref",
            "--count=1",
            TASK_REF_PREFIX,
            TASK_ARCHIVE_REF,
        ],
    )
    .is_ok_and(|output| output.is_some())
}

/// Reuse a repository's task remote until its config changes.
pub(super) fn cached_task_remote(root: &Path, git_dir: &Path) -> Option<String> {
    type Resolved = (Option<String>, (u64, std::time::SystemTime));
    static RESOLVED: OnceLock<Mutex<std::collections::HashMap<PathBuf, Resolved>>> =
        OnceLock::new();
    let resolved = RESOLVED.get_or_init(Default::default);
    let config_stamp = || {
        let metadata = fs::metadata(git_dir.join("config")).ok()?;
        Some((metadata.len(), metadata.modified().ok()?))
    };
    if let Some((remote, stamp)) = resolved
        .lock()
        .expect("task lane git memo")
        .get(git_dir)
        .cloned()
        && config_stamp() == Some(stamp)
    {
        return remote;
    }
    let remote = task_remote(root);
    // task_remote may rewrite the git config.
    if let Some(stamp) = config_stamp() {
        resolved
            .lock()
            .expect("task lane git memo")
            .insert(git_dir.to_path_buf(), (remote.clone(), stamp));
    }
    remote
}

/// The shared cache dir for a Git lane. Derived from the lane, never passed
/// alongside it, so background sync and the mirror cannot disagree on paths.
pub(super) fn lane_cache_dir(lane: &GitTaskLane) -> PathBuf {
    lane.git_dir.join("team-machine").join(lane.cache_leaf())
}

pub(super) fn lane_cache_dir_for_git_dir(git_dir: &Path) -> PathBuf {
    git_dir.join("team-machine").join("tasks")
}

/// Write the lane marker when it is missing or names a different lane.
/// Creating the dir and writing one small file: local, fast, no network.
pub(super) fn ensure_lane_marker(dir: &Path, lane: &GitTaskLane) -> Result<()> {
    if let Some(existing) = git_lane(dir)
        && existing.git_dir == lane.git_dir
        && existing.remote == lane.remote
        && existing.scope == lane.scope
    {
        return Ok(());
    }
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let marker = serde_json::to_vec_pretty(lane).context("serialize git task lane")?;
    let mut pending = tempfile::NamedTempFile::new_in(dir)?;
    pending.write_all(&marker)?;
    pending
        .persist(dir.join(GIT_LANE_MARKER))
        .with_context(|| format!("write task lane marker in {}", dir.display()))?;
    Ok(())
}

/// Resolve the existing project task cache without synchronizing Git refs,
/// configuring remotes, or writing the lane marker. Daemon inventory reads use
/// this path because ref reconciliation belongs to explicit task commands and
/// the daemon's 30-second mirror, not API request paths.
pub fn project_cache_dir_for_root(root: &Path) -> PathBuf {
    git_common_dir(root)
        .map(|git_dir| git_dir.join("team-machine").join("tasks"))
        .unwrap_or_else(|| paths::tasks_dir(root))
}

pub(super) fn git_common_dir(repo: &Path) -> Option<PathBuf> {
    git_common_dir_complete(repo).ok()
}

/// what `<repo>/.git` looked like when its common dir was resolved. a `.git`
/// directory is its own common dir whatever it holds; a `.git` file names its
/// gitdir, so a rewrite (new inode, size or mtime) resolves again.
pub(super) fn dot_git_stamp(repo: &Path) -> Option<(u64, u64, u64, i128)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::symlink_metadata(repo.join(".git")).ok()?;
    let (len, mtime_ns) = if metadata.is_dir() {
        (0, 0)
    } else {
        (
            metadata.len(),
            i128::from(metadata.mtime()) * 1_000_000_000 + i128::from(metadata.mtime_nsec()),
        )
    };
    Some((metadata.dev(), metadata.ino(), len, mtime_ns))
}

pub(super) type CommonDirs =
    Mutex<std::collections::HashMap<PathBuf, ((u64, u64, u64, i128), PathBuf)>>;

pub(super) fn git_common_dir_complete(repo: &Path) -> Result<PathBuf> {
    // lane healing and the mirror resolve every configured project's lane each
    // pass; a git spawn per project per lane serialized seconds of waiting.
    static RESOLVED: OnceLock<CommonDirs> = OnceLock::new();
    let resolved = RESOLVED.get_or_init(Default::default);
    let stamp = dot_git_stamp(repo);
    if let Some(stamp) = stamp
        && let Some((known, dir)) = resolved.lock().ok().and_then(|map| map.get(repo).cloned())
        && known == stamp
    {
        return Ok(dir);
    }
    let dir = git_common_dir_spawned(repo)?;
    if let Some(stamp) = stamp
        && let Ok(mut map) = resolved.lock()
    {
        map.insert(repo.to_path_buf(), (stamp, dir.clone()));
    }
    Ok(dir)
}

pub(super) fn git_common_dir_spawned(repo: &Path) -> Result<PathBuf> {
    let output = git_worktree_output(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .with_context(|| format!("run git common-dir scan in {}", repo.display()))?;
    if !output.status.success() {
        bail!(
            "git common-dir scan failed in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    if path.as_os_str().is_empty() {
        bail!(
            "git common-dir scan returned an empty path in {}",
            repo.display()
        );
    }
    Ok(path)
}

pub(super) fn task_remote(repo: &Path) -> Option<String> {
    let configured = git_stdout_worktree(repo, &["config", "--get", "team-machine.tasksRemote"]);
    let remote = configured.clone().or_else(|| {
        git_stdout_worktree(repo, &["remote", "get-url", "origin"]).map(|_| "origin".to_string())
    })?;
    // the lane fetches and pushes its own refs with explicit refspecs. a task
    // mapping in `remote.<name>.fetch` made every ordinary `git fetch` rewrite
    // thousands of task refs, colliding on ref locks with claims and lane
    // syncs and printing a line per ref, so a repository configured by an
    // older `setup-git` drops it here.
    let setup_installed = git_stdout_worktree(repo, &["config", "--get-all", "notes.rewriteRef"])
        .is_some_and(|refs| {
            refs.lines()
                .any(|value| value.contains("refs/notes/team-machine"))
        });
    if setup_installed {
        remove_task_fetch_refspecs(repo, &remote);
        // an older setup force-fetched notes into the writable ref, so an
        // ordinary fetch could drop an unpushed local note and race a
        // post-commit write on its lock. the lane owns notes now; drop the
        // direct mappings here so repos that never re-run setup migrate.
        remove_notes_fetch_refspecs(repo, &remote);
        remove_managed_notes_push(repo, &remote);
        if configured.as_deref() != Some(remote.as_str()) {
            let _ = git_worktree_output(repo, &["config", "team-machine.tasksRemote", &remote]);
        }
    }
    Some(remote)
}

/// Drop task and task-archive mappings from `remote.<remote>.fetch`, leaving
/// every other refspec. Reports whether any were present.
pub(crate) fn remove_task_fetch_refspecs(repo: &Path, remote: &str) -> bool {
    let key = format!("remote.{remote}.fetch");
    let fetches = git_stdout_worktree(repo, &["config", "--get-all", &key]).unwrap_or_default();
    if !fetches.lines().any(is_task_fetch_refspec) {
        return false;
    }
    let _ = git_worktree_output(
        repo,
        &["config", "--unset-all", &key, TASK_FETCH_REFSPEC_PATTERN],
    );
    true
}
