use super::*;

/// Directories to search for an existing task id: this project first, then the
/// global lane. Missing/invalid global state should not make project-local
/// lookups fail.
pub fn lookup_dirs_for_cwd(cwd: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![project_dir_for_cwd(cwd)];
    if let Ok(global) = global_tasks_dir()
        && !dirs.contains(&global)
    {
        dirs.push(global);
    }
    dirs
}

/// Directories holding cached records, without reconciling the task lanes.
pub fn cached_lookup_dirs_for_cwd(cwd: &Path) -> Vec<PathBuf> {
    let mut dirs = project_dir_for_write(cwd).into_iter().collect::<Vec<_>>();
    if let Ok(global) = global_cache_dir()
        && !dirs.contains(&global)
    {
        dirs.push(global);
    }
    dirs
}

/// configured project lanes shared by task listing and lookup. their caches
/// are read as the daemon's mirror last reconciled them: preparing every lane
/// here cost a full reconcile and a sync worker per project on each command.
/// a lane a command writes is prepared by [`locate_in_lanes`] first.
pub fn configured_project_lanes() -> Result<Vec<(PathBuf, Option<String>)>> {
    let mut lanes = Vec::new();
    for project in crate::projects::configured_projects_present(None)? {
        let root = project.git_root.as_deref().unwrap_or(&project.cwd);
        let dir = project_cache_dir_for_root(Path::new(root));
        if !lanes.iter().any(|(existing, _)| existing == &dir) {
            lanes.push((dir, Some(project.project_id)));
        }
    }
    Ok(lanes)
}

/// resolve a task's lane and full id. exact local hits stay cheap; otherwise
/// configured projects participate, cached files first and fetches only on a
/// miss. prefixes must be unique across all searched lanes before any caller
/// can mutate one.
#[cfg(test)]
pub fn locate_for_cwd(cwd: &Path, task_id: &str) -> Result<(PathBuf, String)> {
    locate_in_lanes(lookup_dirs_for_cwd(cwd), task_id, configured_lane_dirs)
}

pub(super) fn configured_lane_dirs() -> Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    for project in crate::projects::configured_projects_present(None)? {
        let root = project.git_root.as_deref().unwrap_or(&project.cwd);
        let dir = project_dir_for_write(Path::new(root))?;
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    Ok(dirs)
}

/// resolve an exact task without reconciling unrelated writers.
/// cache misses and prefixes use the normal lane discovery and on-miss fetch.
pub fn locate_for_read(cwd: &Path, task_id: &str) -> Result<(PathBuf, String)> {
    paths::validate_task_id(task_id)?;
    let mut dirs = vec![project_dir_for_write(cwd)?];
    if let Ok(global) = global_cache_dir()
        && !dirs.contains(&global)
    {
        dirs.push(global);
    }
    let primary_dirs = dirs.clone();
    if find_cached(&dirs, task_id).is_none() {
        // a cached hit never pays for the shared lane: preparing it imports
        // legacy records and reconciles every task after each ref movement.
        // only a miss needs that, since the id may live in records the cache
        // has not merged yet. the cache dir is the same path, so `dirs` holds.
        let _ = global_tasks_dir();
        // exact cross-project hits need only their own durable observations.
        // reconciling every task in the caller's project spent the write
        // budget before the selected task could even be saved.
        for dir in configured_lane_dirs()? {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    if let Some(dir) = find_cached(&dirs, task_id) {
        // a cached hit answers from local observations alone and never starts
        // a lane sync: concurrent read-only shows each spawned a detached
        // fetch that contended on the lane's refs and pack files with the
        // reads themselves (t-mvrs77fx-sjg0). the writer and the daemon mirror
        // own convergence; staleness surfaces through the freshness note.
        note_sync_dir(&dir);
        return Ok((dir, task_id.to_string()));
    }
    if let Some(dir) = locate_in_cloud(&dirs, task_id)? {
        return Ok((dir, task_id.to_string()));
    }
    locate_in_lanes_with(primary_dirs, task_id, configured_lane_dirs, false)
}

/// whether any lane [`locate_for_read`] searches already holds `task_id`: the
/// cwd's project, the global lane and every configured project. durable local
/// observations only, with no fetch and no lane reconcile, so a caller can
/// decide whether to materialize a carried copy without a second authority
/// forking the task from the lane that has it.
pub fn held_in_known_lanes(cwd: &Path, task_id: &str) -> Result<bool> {
    paths::validate_task_id(task_id)?;
    let mut dirs = vec![project_dir_for_write(cwd)?];
    if let Ok(global) = global_cache_dir() {
        dirs.push(global);
    }
    for dir in &dirs {
        if load_merged_record(dir, task_id)?.is_some() {
            return Ok(true);
        }
    }
    // configured projects only on a miss, like the lookup: a hit in the cwd
    // lane never pays for resolving every other project.
    for dir in configured_lane_dirs()? {
        if !dirs.contains(&dir) && load_merged_record(&dir, task_id)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// every known lane directory holding a copy of `task_id`: the primary lane a
/// caller already located, the global lane and every configured project.
/// the same task can be materialized in two project stores (created in one,
/// carried into another), and a caller that writes lane-scoped state such as
/// a slot rule must write every copy or the copies diverge by cwd.
pub(crate) fn lanes_holding_task(primary: &Path, task_id: &str) -> Result<Vec<PathBuf>> {
    paths::validate_task_id(task_id)?;
    let mut dirs = vec![primary.to_path_buf()];
    if let Ok(global) = global_cache_dir()
        && !dirs.contains(&global)
    {
        dirs.push(global);
    }
    for dir in configured_lane_dirs()? {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs.retain(|dir| load_merged_record(dir, task_id).ok().flatten().is_some());
    Ok(dirs)
}

/// the work tree whose Git lane holds `task_id`, seen from `cwd`. a task
/// watcher reads that lane's refs, so it runs there whatever the caller's cwd.
pub fn lane_repo_for_cwd(cwd: &Path, task_id: &str) -> Result<(PathBuf, String)> {
    // a watcher only needs the lane's location: the write-path lookup
    // reconciled every record of a configured lane before answering.
    let (dir, id) = locate_for_read(cwd, task_id)?;
    let here = crate::projects::ProjectRecord::derive(cwd, None).git_root;
    let configured = crate::projects::configured_projects_present(None)?
        .into_iter()
        .filter_map(|project| project.git_root);
    here.into_iter()
        .chain(configured)
        .map(PathBuf::from)
        .find(|root| project_cache_dir_for_root(root) == dir)
        .map(|root| (root, id.clone()))
        .with_context(|| {
            format!(
                "task {id} lives in {}, which no Git project owns; only Git task lanes can be watched",
                dir.display()
            )
        })
}

#[cfg(test)]
pub(super) fn locate_in_lanes(
    dirs: Vec<PathBuf>,
    task_id: &str,
    configured: impl FnOnce() -> Result<Vec<PathBuf>>,
) -> Result<(PathBuf, String)> {
    locate_in_lanes_with(dirs, task_id, configured, true)
}

pub(super) fn locate_in_lanes_with(
    mut dirs: Vec<PathBuf>,
    task_id: &str,
    configured: impl FnOnce() -> Result<Vec<PathBuf>>,
    prepare_found: bool,
) -> Result<(PathBuf, String)> {
    paths::validate_task_id(task_id)?;
    if let Some(dir) = find_cached(&dirs, task_id) {
        return Ok((dir, task_id.to_string()));
    }
    // a prefix (or an id cached in another project) resolves from the cached
    // files of every lane first: a fetch round trip per lane only runs when
    // nothing cached matches, so a short id costs directory listings, not
    // the network.
    let primary_count = dirs.len();
    for dir in configured()? {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    // a configured lane's cache can trail its refs until the next mirror
    // pass; the found lane is merged before a caller writes to it.
    let prepared = |(dir, id): (PathBuf, String)| -> Result<(PathBuf, String)> {
        if prepare_found
            && !dirs[..primary_count].contains(&dir)
            && let Some(lane) = git_lane(&dir)
        {
            prepare_git_lane(&dir, &lane)?;
        }
        Ok((dir, id))
    };
    if let Some(found) = find_local(&dirs, task_id)? {
        return prepared(found);
    }
    let mut unreadable = fetch_lookup_lanes(&dirs[..primary_count], task_id);
    if let Some(found) = find_local(&dirs, task_id)? {
        return prepared(found);
    }
    // an unreadable primary lane has not established a miss. preserve its
    // failure instead of spending another network budget on other projects.
    // cached cross-project hits were already checked above; remote discovery
    // in those projects is only needed after the primary lanes confirm absence.
    if unreadable.is_empty() {
        unreadable.extend(fetch_lookup_lanes(&dirs[primary_count..], task_id));
        if let Some(found) = find_local(&dirs, task_id)? {
            return Ok(found);
        }
    }
    // a lane that could not be read says nothing about the task: name it
    // rather than report a not-found the remote never confirmed.
    if !unreadable.is_empty() {
        bail!(
            "task `{task_id}` is not cached and {} lane(s) could not be read: {}",
            unreadable.len(),
            unreadable.join("; ")
        );
    }
    bail!(
        "no such task `{task_id}` in this project, the global lane, or configured projects (searched: {}); a task filed with --global lives only on the machine that created it until `tasks.global` configures the shared lane",
        dirs.iter()
            .map(|dir| dir.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// The cached task `task_id` names in `dirs`: an exact id (first lane wins),
/// else the one id it is a prefix of. A prefix matching several ids is an
/// error, since fetching more can only add matches.
pub(super) fn find_local(dirs: &[PathBuf], task_id: &str) -> Result<Option<(PathBuf, String)>> {
    if let Some(dir) = find_cached(dirs, task_id) {
        return Ok(Some((dir, task_id.to_string())));
    }
    let mut matches = std::collections::BTreeMap::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".md")) else {
                continue;
            };
            if id.starts_with(task_id) && paths::validate_task_id(id).is_ok() {
                matches.entry(id.to_string()).or_insert_with(|| dir.clone());
            }
        }
    }
    if matches.len() <= 1 {
        return Ok(matches.into_iter().next().map(|(id, dir)| (dir, id)));
    }
    // a short prefix can match thousands of ids; name a few and the count.
    const SHOWN: usize = 10;
    let mut listed = matches
        .keys()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if matches.len() > SHOWN {
        listed.push_str(&format!(" and {} more", matches.len() - SHOWN));
    }
    bail!("ambiguous task prefix `{task_id}`: {listed}")
}

/// most lanes fetched at once during a lookup miss.
pub(super) const LOOKUP_FETCH_CONCURRENCY: usize = 4;

/// read each lane's local candidates, then fetch on a miss. returns one
/// message per unreadable lane, so a failed read never means not-found.
/// Lanes on different repositories fetch concurrently; lanes sharing one
/// canonical git dir or cache dir (aliases) run in order on one worker so
/// none is fetched or reconciled twice at once. A lane whose identity cannot
/// be resolved reports an error and is not dispatched. Messages keep the
/// order of `dirs`. The first lane whose cache holds the exact id answers the
/// lookup: pending lanes are skipped and in-flight fetches are ended, so a hit
/// never waits out another lane's fetch timeout.
pub(super) fn fetch_lookup_lanes(dirs: &[PathBuf], task_id: &str) -> Vec<String> {
    type Member<'a> = (usize, &'a PathBuf, GitTaskLane);
    // a group's keys are the canonical git dirs and cache dirs its members
    // touch; lanes sharing any key run in order on one worker.
    let mut groups: Vec<(Vec<PathBuf>, Vec<Member<'_>>)> = Vec::new();
    let mut unidentified: Vec<(usize, String)> = Vec::new();
    for (index, dir) in dirs.iter().enumerate() {
        let Some(lane) = git_lane(dir) else { continue };
        let keys = fs::canonicalize(&lane.git_dir)
            .with_context(|| format!("resolve git dir {}", lane.git_dir.display()))
            .and_then(|git_dir| {
                let cache = fs::canonicalize(dir)
                    .with_context(|| format!("resolve cache dir {}", dir.display()))?;
                Ok(vec![git_dir, cache])
            });
        let keys = match keys {
            Ok(keys) => keys,
            Err(error) => {
                unidentified.push((index, format!("{}: {error:#}", dir.display())));
                continue;
            }
        };
        let mut merged = (keys, vec![(index, dir, lane)]);
        let mut rest = Vec::new();
        for group in groups {
            if group.0.iter().any(|key| merged.0.contains(key)) {
                merged.0.extend(group.0);
                merged.1.extend(group.1);
            } else {
                rest.push(group);
            }
        }
        merged.1.sort_by_key(|(index, _, _)| *index);
        rest.push(merged);
        groups = rest;
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failures = std::sync::Mutex::new(unidentified);
    let workers = groups.len().min(LOOKUP_FETCH_CONCURRENCY);
    let answered = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                LOOKUP_ANSWERED.set(Some(answered.clone()));
                while let Some((_, members)) = groups.get(next.fetch_add(1, Ordering::Relaxed)) {
                    for (index, dir, lane) in members {
                        if answered.load(Ordering::Relaxed) {
                            return;
                        }
                        let freshness = match lane.remote.as_deref() {
                            Some(remote) => match full_fetch_marker_age(lane, remote) {
                                Some(age) => format!("last full-lane fetch {} ago", humane_age(age)),
                                None => "no complete lane fetch recorded".into(),
                            },
                            None => "local task lane".into(),
                        };
                        eprintln!(
                            "Team Machine: reading local sources for uncached task `{task_id}` in {}; {freshness}",
                            lane.git_dir.display()
                        );
                        let result = (|| {
                            reconcile_lookup_tasks(dir, lane, task_id)?;
                            if find_local(std::slice::from_ref(dir), task_id)?.is_some() {
                                return Ok(());
                            }
                            let Some(remote) = lane.remote.as_deref() else {
                                return Ok(());
                            };
                            eprintln!(
                                "Team Machine: task `{task_id}` not cached; waiting for git fetch from {remote} in {} (up to {}s); {freshness}",
                                lane.git_dir.display(),
                                TASK_GIT_NETWORK_TIMEOUT.as_secs()
                            );
                            fetch_task_refs(lane, remote, task_id)?;
                            eprintln!(
                                "Team Machine: reading fetched sources for task `{task_id}` in {}",
                                lane.git_dir.display()
                            );
                            reconcile_lookup_tasks(dir, lane, task_id)
                        })();
                        match result {
                            Ok(()) => {
                                if find_cached(std::slice::from_ref(dir), task_id).is_some() {
                                    answered.store(true, Ordering::Relaxed);
                                }
                            }
                            Err(error) if error.downcast_ref::<LookupAnswered>().is_some() => {}
                            Err(error) => {
                                failures
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                                    .push((*index, format!("{}: {error:#}", dir.display())));
                            }
                        }
                    }
                }
            });
        }
    });
    let mut failures = failures
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    failures.sort_by_key(|(index, _)| *index);
    failures.into_iter().map(|(_, message)| message).collect()
}

/// How many prefix matches a lookup miss materializes before reporting. An
/// exact id resolves through its own sources alone; a prefix matching a whole
/// lane still errors ambiguous without reading every task's blobs.
pub(super) const LOOKUP_PREFIX_MATCH_CAP: usize = 64;

/// Reconcile only the tasks `task_id` names after an on-miss fetch. A lookup
/// miss once ran [`reconcile_local`] per lane, merging thousands of refs and
/// cache files through thousands of sequential git subprocesses before an
/// exact read could answer (t-mvejiohf-18eq0: one `task show` burned four
/// minutes of spawn churn). The lookup only needs its candidates in cache;
/// lane-wide convergence stays with the detached sync and the mirror.
pub(super) fn reconcile_lookup_tasks(dir: &Path, lane: &GitTaskLane, task_id: &str) -> Result<()> {
    // exact sources first: rev-parse per source, no lane scan at all.
    if materialize_lookup_task(dir, task_id)? {
        return Ok(());
    }
    // prefix matches: narrowed ref patterns plus the archive trees, filtered
    // in Rust. task ids carry no glob metacharacters, so the patterns cannot
    // escape their prefix.
    let mut prefixes = vec![lane.task_prefix().to_string()];
    if let Some(remote) = lane.remote.as_deref() {
        prefixes.push(lane.tracking_tasks_prefix(remote));
    }
    let mut ids = BTreeSet::new();
    for prefix in &prefixes {
        let pattern = format!("{prefix}{task_id}*");
        let output = git_output(lane, &["for-each-ref", "--format=%(refname)", &pattern])?;
        if !output.status.success() {
            bail!(
                "git task ref scan failed in {}: {}",
                lane.git_dir.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        for name in String::from_utf8(output.stdout)?.lines() {
            if let Some(id) = name.strip_prefix(prefix.as_str())
                && paths::validate_task_id(id).is_ok()
            {
                ids.insert(id.to_string());
            }
        }
    }
    for prefix in &prefixes {
        match archive_entries(lane, &archive_ref_for_prefix(prefix)) {
            Ok(entries) => ids.extend(entries.into_keys().filter(|id| id.starts_with(task_id))),
            Err(error) if is_git_timeout(&error) => return Err(error),
            Err(_) => {}
        }
    }
    for id in ids.into_iter().take(LOOKUP_PREFIX_MATCH_CAP) {
        // one unreadable candidate must not hide the rest; find_local decides
        // unknown versus ambiguous from what landed in cache.
        let _ = materialize_lookup_task(dir, &id);
    }
    Ok(())
}

/// Merge one task's durable observations into its cache file. `Ok(true)` when
/// some source names the task, `Ok(false)` when it exists nowhere yet. Locks
/// only this task's cache file, rereads it under the lock, and writes only on
/// divergence, mirroring [`reconcile_local`]'s per-record section without its
/// lane scan. Publication stays with the sync: a lookup converges its own
/// task's cache, never the lane's refs.
pub(super) fn materialize_lookup_task(dir: &Path, task_id: &str) -> Result<bool> {
    let Some((mut record, published)) = load_merged_record(dir, task_id)? else {
        return Ok(false);
    };
    {
        let _task_lock = lock_task_file(dir, task_id)?;
        let path = paths::task_record_path(dir, task_id)?;
        if cached_cloud_version(&path)?.is_some() {
            return Ok(true);
        }
        let current_cache = if path.try_exists()? {
            Some(load_record(dir, task_id)?)
        } else {
            None
        };
        if let Some(current) = &current_cache {
            if records_converged(current, &record) {
                return Ok(true);
            }
            record = merge_records(record, current.clone());
        }
        if let Some(published) = published.as_ref() {
            pin_claim(&mut record, published);
        }
        record.backend = "git".to_string();
        if !current_cache
            .as_ref()
            .is_some_and(|cached| records_converged(cached, &record))
        {
            write_cache_record(dir, &record)?;
        }
    }
    Ok(true)
}

pub(super) fn find_cached(dirs: &[PathBuf], task_id: &str) -> Option<PathBuf> {
    dirs.iter()
        .find(|dir| {
            paths::task_record_path(dir, task_id)
                .map(|path| path.exists())
                .unwrap_or(false)
        })
        .cloned()
}

/// The record for `task_id` visible from `dirs` (first hit wins), with the
/// lane that holds it. Unlike [`locate_for_cwd`] this reads the record:
/// remote spawn carries what the spawner can see to a peer whose checkout
/// has not fetched the task's ref yet.
pub fn load_visible_record(dirs: &[PathBuf], task_id: &str) -> Option<(PathBuf, TaskRecord)> {
    for dir in dirs {
        let path = paths::task_record_path(dir, task_id).ok()?;
        if !path.exists() {
            continue;
        }
        if let Ok(record) = load_record(dir, task_id) {
            return Some((dir.clone(), record));
        }
    }
    None
}

// ===========================================================================
// disk IO
// ===========================================================================

/// Atomically write a task's markdown file into `dir` (tmp + rename, matching
/// the session/site convention so a concurrent reader never sees a partial
/// file). Creates `dir` if needed.
pub fn write_record(dir: &Path, record: &TaskRecord) -> Result<()> {
    let _deadline = task_write_deadline();
    let lane = writable_task_lane(dir)?;
    if let Some(key) = lane.as_ref().and_then(cloud_key) {
        let (stored, _) = crate::task_store::create(&key, record.clone())?;
        cache_cloud_record(dir, &stored)?;
        return Ok(());
    }
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    {
        let _lock = lock_task_file(dir, &record.id)?;
        write_cache_record(dir, record)?;
    }
    publish_ref_record(dir, record)
}

/// Publish a just-written cache record to its ref and schedule the detached
/// sync. releases cache locks before taking the local-ref lock; expected-old
/// transactions retry independent git writers, and sync converges the rest.
pub(super) fn publish_ref_record(dir: &Path, record: &TaskRecord) -> Result<()> {
    let Some(lane) = git_lane_for_write(dir)?.filter(|lane| cloud_key(lane).is_none()) else {
        publish_task_event(record);
        return Ok(());
    };
    let result = write_ref_blob(&lane, record);
    // Sync never blocks a write: the push runs in the detached worker,
    // failures land in the lane's sync log (surfaced as a warning by the
    // next command), and every trigger retries what is still unsynced.
    trigger_lane_sync(&lane, std::slice::from_ref(&record.id));
    match result {
        // reconciliation merges the cache with live refs before publishing.
        // preserve the cache as the outbox even when no blob was written.
        Err(error) if is_git_timeout(&error) => Ok(()),
        Ok(()) => {
            publish_task_event(record);
            Ok(())
        }
        Err(error) => Err(error),
    }
}

pub(super) fn publish_task_event(record: &TaskRecord) {
    crate::hooks::publish(crate::hooks::FleetEvent::Task {
        updated_at: record.updated_at,
        task: crate::hooks::events::TaskUpdated {
            id: record.id.clone(),
            project: record
                .project
                .clone()
                .unwrap_or_else(|| "global".to_string()),
            status: record.status,
            claimed_by: record.claimed_by.clone(),
            version: None,
        },
    });
}

#[derive(Debug)]
pub(crate) struct TaskFileLock {
    pub(super) file: File,
}

impl Drop for TaskFileLock {
    fn drop(&mut self) {
        // Best effort: closing the descriptor releases the advisory lock too.
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

pub(super) fn lock_task_file(dir: &Path, task_id: &str) -> Result<TaskFileLock> {
    lock_task_file_timeout(dir, task_id, TASK_FILE_LOCK_TIMEOUT)
}

/// Take the task lock, waiting at most `timeout` for a holder. Locks guard
/// cache-file IO or one bounded ref operation. all admission honors the
/// foreground write deadline instead of hanging the command.
pub(super) fn lock_task_file_timeout(
    dir: &Path,
    task_id: &str,
    timeout: Duration,
) -> Result<TaskFileLock> {
    let timeout = WRITE_DEADLINE.get().map_or(timeout, |deadline| {
        timeout.min(deadline.at.saturating_duration_since(Instant::now()))
    });
    let start = Instant::now();
    loop {
        if let Some(lock) = try_lock_task_file(dir, task_id)? {
            return Ok(lock);
        }
        if start.elapsed() >= timeout {
            bail!("task `{task_id}` is locked by another task command; retry shortly");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// One non-blocking attempt; `None` while another process holds the lock.
pub(super) fn try_lock_task_file(dir: &Path, task_id: &str) -> Result<Option<TaskFileLock>> {
    paths::validate_task_id(task_id)?;
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let path = dir.join(format!(".{task_id}.lock"));
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("open task lock {}", path.display()))?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(Some(TaskFileLock { file }));
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == std::io::ErrorKind::WouldBlock {
        Ok(None)
    } else {
        Err(error).with_context(|| format!("lock task {}", path.display()))
    }
}

/// a cloud lane's stored task, cached for offline reads. `None` outside cloud
/// lanes, or offline, where the cache answers.
pub(super) fn load_cloud_record(
    dir: &Path,
    task_id: &str,
    report_stale: impl FnOnce(String),
) -> Result<Option<TaskRecord>> {
    Ok(load_cloud_record_with_dir(dir, task_id, report_stale)?.map(|(_, record)| record))
}

/// like [`load_cloud_record`], also returning the local lane directory that now
/// owns the task when it moved to another cloud lane.
pub(super) fn load_cloud_record_with_dir(
    dir: &Path,
    task_id: &str,
    report_stale: impl FnOnce(String),
) -> Result<Option<(PathBuf, TaskRecord)>> {
    let Some(key) = cloud_lane(dir) else {
        return Ok(None);
    };
    let task = match crate::task_store::get(task_id) {
        Ok(task) => task,
        Err(error) => {
            report_stale(format!(
                "cloud task store unreachable, showing the cached task: {error:#}"
            ));
            return Ok(None);
        }
    };
    let Some(task) = task else {
        return Ok(None);
    };
    let version = task.version;
    let owner_project = task.project.clone();
    let versioned = crate::task_store::VersionedTask::try_from(&task)?;
    if owner_project == key {
        let record = cache_cloud_record(dir, &versioned)?.unwrap_or(versioned.record);
        return Ok(Some((dir.to_path_buf(), record)));
    }
    let _ = evict_cloud_cache_record(dir, task_id, Some(version), None);
    if let Ok(Some(home)) = configured_cloud_lane(&owner_project) {
        let record = cache_cloud_record(&home, &versioned)?.unwrap_or(versioned.record);
        return Ok(Some((home, record)));
    }
    Ok(Some((dir.to_path_buf(), versioned.record)))
}

/// the cloud lane among `dirs` that holds `task_id`, with its cached copy refreshed.
pub(super) fn locate_in_cloud(dirs: &[PathBuf], task_id: &str) -> Result<Option<PathBuf>> {
    Ok(locate_cloud_record(dirs, task_id, note_sync_local_error)?.map(|(dir, _)| dir))
}

/// one store read answers every cloud lane in `dirs`: a task id names one row fleet-wide.
pub(super) fn locate_cloud_record(
    dirs: &[PathBuf],
    task_id: &str,
    report_stale: impl FnOnce(String),
) -> Result<Option<(PathBuf, TaskRecord)>> {
    let lanes: Vec<(&PathBuf, String)> = dirs
        .iter()
        .filter_map(|dir| Some((dir, cloud_lane(dir)?)))
        .collect();
    if lanes.is_empty() {
        return Ok(None);
    }
    let task = match crate::task_store::get(task_id) {
        Ok(task) => task,
        Err(error) => {
            report_stale(format!(
                "cloud task store unreachable, showing the cached task: {error:#}"
            ));
            return Ok(None);
        }
    };
    let Some(task) = task else {
        return Ok(None);
    };
    for (dir, key) in &lanes {
        if *key != task.project {
            let _ = evict_cloud_cache_record(dir, task_id, Some(task.version), None);
        }
    }
    let Some((dir, _)) = lanes.into_iter().find(|(_, key)| *key == task.project) else {
        return Ok(None);
    };
    let task = crate::task_store::VersionedTask::try_from(&task)?;
    let record = cache_cloud_record(dir, &task)?.unwrap_or(task.record);
    Ok(Some((dir.clone(), record)))
}

/// Load a single task by id from `dir`.
pub fn load_record(dir: &Path, task_id: &str) -> Result<TaskRecord> {
    Ok(read_cached_record(dir, task_id)?.0)
}

pub(super) fn read_cached_record(dir: &Path, task_id: &str) -> Result<(TaskRecord, Option<u64>)> {
    let path = paths::task_record_path(dir, task_id)?;
    let content = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    Ok((
        parse(&content)?,
        content.lines().nth(1).and_then(parse_cloud_version),
    ))
}

/// merge this task's durable observations without taking any writer locks.
pub fn load_record_for_read(dir: &Path, task_id: &str) -> Result<TaskRecord> {
    load_record_for_read_reporting(dir, task_id, note_sync_local_error)
}

pub(crate) fn load_record_for_read_reporting(
    dir: &Path,
    task_id: &str,
    report_stale: impl FnOnce(String),
) -> Result<TaskRecord> {
    Ok(load_record_and_dir_for_read_reporting(dir, task_id, report_stale)?.1)
}

pub(crate) fn load_record_and_dir_for_read_reporting(
    dir: &Path,
    task_id: &str,
    report_stale: impl FnOnce(String),
) -> Result<(PathBuf, TaskRecord)> {
    if let Some(found) = load_cloud_record_with_dir(dir, task_id, report_stale)? {
        return Ok(found);
    }
    Ok((dir.to_path_buf(), load_local_record_for_read(dir, task_id)?))
}

pub(crate) fn load_local_record_for_read(dir: &Path, task_id: &str) -> Result<TaskRecord> {
    load_merged_record(dir, task_id)?
        .map(|(record, _)| record)
        .with_context(|| format!("task `{task_id}` does not exist in this task lane"))
}

pub(crate) fn load_frozen_record(dir: &Path, task_id: &str) -> Result<TaskRecord> {
    load_merged_record(dir, task_id)?
        .map(|(record, _)| record)
        .filter(|record| record.status.is_terminal())
        .with_context(|| format!("task `{task_id}` has no cloud row or closed Git record"))
}

pub(crate) fn refresh_active_task_refs(dir: &Path) -> Result<()> {
    if let Some(lane) = git_lane(dir)
        && let Some(remote) = lane.remote.as_deref()
        && cloud_key(&lane).is_none()
    {
        let _fetch = TaskWriteDeadline::fresh(TASK_GIT_NETWORK_TIMEOUT);
        fetch_task_refspec(&lane, remote, &format!("+{}", lane.fetch_refspec(remote)))?;
    }
    Ok(())
}

/// the merged record after one bounded fetch of this task's remote refs, for a
/// refusal that must not rest on a local observation older than the holder's
/// release. a lane without a remote has no other observer to ask.
pub fn load_record_fresh(dir: &Path, task_id: &str) -> Result<TaskRecord> {
    if cloud_lane(dir).is_some() {
        return load_record_for_read(dir, task_id);
    }
    if let Some(lane) = git_lane(dir)
        && let Some(remote) = lane.remote.as_deref()
    {
        let _fetch = TaskWriteDeadline::fresh(TASK_GIT_NETWORK_TIMEOUT);
        let snapshot = read_remote_task_snapshot(&lane, remote, task_id)
            .with_context(|| format!("confirm the current state of `{task_id}` with {remote}"))?;
        return load_merged_record_with_snapshot(dir, task_id, Some(&snapshot))?
            .map(|merged| merged.record)
            .with_context(|| format!("task `{task_id}` does not exist in this task lane"));
    }
    load_record_for_read(dir, task_id)
}

/// The merged record plus the published observation it pinned its claim from.
/// `Ok(None)` when no cache file, ref, or archive entry names the task.
pub(super) fn load_merged_record(
    dir: &Path,
    task_id: &str,
) -> Result<Option<(TaskRecord, Option<TaskRecord>)>> {
    Ok(
        load_merged_record_with_lease(dir, task_id)?
            .map(|merged| (merged.record, merged.published)),
    )
}

#[derive(Debug)]
pub(super) struct MergedTaskWithLease {
    pub(super) record: TaskRecord,
    pub(super) published: Option<TaskRecord>,
    pub(super) live_oid: String,
    pub(super) archive_oid: String,
}

/// retain both remote ref oids with the exact observation they name, so a
/// concurrent fetch cannot authorize a claim built before that fetch.
pub(super) fn load_merged_record_with_lease(
    dir: &Path,
    task_id: &str,
) -> Result<Option<MergedTaskWithLease>> {
    load_merged_record_with_snapshot(dir, task_id, None)
}

pub(super) fn load_merged_record_with_snapshot(
    dir: &Path,
    task_id: &str,
    remote_snapshot: Option<&RemoteTask>,
) -> Result<Option<MergedTaskWithLease>> {
    let mut local_observed: Option<TaskRecord> = None;
    let mut remote_observed: Option<TaskRecord> = None;
    let mut remote_task_oid = String::new();
    let mut remote_archive_oid = String::new();
    let mut record = if paths::task_record_path(dir, task_id)?.try_exists()? {
        let (record, version) = read_cached_record(dir, task_id)?;
        if version.is_some() {
            return Ok(Some(MergedTaskWithLease {
                record,
                published: None,
                live_oid: String::new(),
                archive_oid: String::new(),
            }));
        }
        Some(record)
    } else {
        None
    };
    if let Some(lane) = git_lane(dir) {
        let mut prefixes = vec![lane.task_prefix().to_string()];
        if remote_snapshot.is_none()
            && let Some(remote) = &lane.remote
        {
            prefixes.push(lane.tracking_tasks_prefix(remote));
        }
        // a claim runs this serially under its one write budget, so the
        // sources resolve in two git spawns (the ref names, then one object
        // batch) instead of up to eight.
        let mut names = Vec::new();
        for prefix in &prefixes {
            names.push(format!("{prefix}{task_id}"));
            names.push(archive_ref_for_prefix(prefix));
        }
        let mut listing_args = vec!["for-each-ref", "--format=%(refname) %(objectname)"];
        listing_args.extend(names.iter().map(String::as_str));
        let listing = git_output(&lane, &listing_args)?;
        anyhow::ensure!(
            listing.status.success(),
            "list task sources for `{task_id}`: {}",
            String::from_utf8_lossy(&listing.stderr).trim()
        );
        let listing = String::from_utf8_lossy(&listing.stdout);
        let oids: BTreeMap<_, _> = listing
            .lines()
            .filter_map(|line| line.split_once(' '))
            .collect();
        if remote_snapshot.is_none()
            && let Some(remote) = lane.remote.as_deref()
        {
            remote_archive_oid = oids
                .get(lane.tracking_archive(remote).as_str())
                .copied()
                .unwrap_or_default()
                .to_string();
        }
        // (is local, is live ref, object to read) in merge order: each
        // prefix's live ref, then its archive entry.
        let mut sources = Vec::new();
        for prefix in &prefixes {
            let local = prefix == lane.task_prefix();
            if let Some(oid) = oids.get(format!("{prefix}{task_id}").as_str()) {
                sources.push((local, true, oid.to_string()));
            }
            if let Some(archive) = oids.get(archive_ref_for_prefix(prefix).as_str()) {
                sources.push((local, false, format!("{archive}:{task_id}.md")));
            }
        }
        let cached: Vec<_> = sources
            .iter()
            .map(|(_, live_ref, object)| live_ref.then(|| parsed_task_object(object)).flatten())
            .collect();
        let requests: String = sources
            .iter()
            .zip(&cached)
            .filter(|(_, cached)| cached.is_none())
            .map(|((_, _, object), _)| format!("{object}\n"))
            .collect();
        let batch = if requests.is_empty() {
            String::new()
        } else {
            git_input_untrimmed(&lane, &["cat-file", "--batch"], requests.as_bytes())?
        };
        // each answer is `<oid> <type> <size>\n<content>\n`, or `<object> missing\n`.
        let mut batch = batch.as_str();
        for ((local, live_ref, object), cached) in sources.into_iter().zip(cached) {
            let observed = match cached {
                Some(observed) => observed,
                None => {
                    let (header, rest) = batch
                        .split_once('\n')
                        .context("task source batch ended early")?;
                    if header.ends_with(" missing") {
                        anyhow::ensure!(!live_ref, "cannot read task blob {object}");
                        // the batch missing response also covers an existing
                        // archive entry whose blob is unavailable. Never
                        // treat that damaged record as an absent task.
                        let (archive, path) = object
                            .split_once(':')
                            .context("archive task source has no path")?;
                        let tree = git_output(&lane, &["ls-tree", archive, "--", path])?;
                        anyhow::ensure!(
                            tree.status.success(),
                            "cannot inspect task archive {archive}: {}",
                            String::from_utf8_lossy(&tree.stderr).trim()
                        );
                        anyhow::ensure!(tree.stdout.is_empty(), "cannot read task blob {object}");
                        batch = rest;
                        continue;
                    }
                    let mut fields = header.split(' ');
                    let blob = fields.next().unwrap_or_default();
                    let size: usize = fields
                        .nth(1)
                        .and_then(|size| size.parse().ok())
                        .with_context(|| format!("task source batch header `{header}`"))?;
                    let content = rest
                        .get(..size)
                        .context("task source batch content ended early")?;
                    batch = rest.get(size + 1..).unwrap_or_default();
                    let observed = parse(content)?;
                    remember_task_object(blob, &observed);
                    observed
                }
            };
            anyhow::ensure!(
                observed.id == task_id,
                "task source has a different identity"
            );
            let slot = if local {
                &mut local_observed
            } else {
                if live_ref {
                    remote_task_oid = object;
                }
                &mut remote_observed
            };
            // read the published claim from the live ref before its
            // archive entry, rather than a fold's arbitration.
            slot.get_or_insert_with(|| observed.clone());
            record = Some(match record {
                Some(current) => merge_records(current, observed),
                None => observed,
            });
        }
    }
    if let Some(snapshot) = remote_snapshot {
        remote_task_oid.clone_from(&snapshot.live);
        remote_archive_oid.clone_from(&snapshot.archive);
        if let Some(observed) = &snapshot.record {
            remote_observed = Some(observed.clone());
            record = Some(match record {
                Some(current) => merge_records(current, observed.clone()),
                None => observed.clone(),
            });
        }
    }
    let Some(mut record) = record else {
        return Ok(None);
    };
    if let Some(published) = remote_observed.as_ref().or(local_observed.as_ref()) {
        pin_claim(&mut record, published);
    }
    let published = remote_observed.or(local_observed);
    Ok(Some(MergedTaskWithLease {
        record,
        published,
        live_oid: remote_task_oid,
        archive_oid: remote_archive_oid,
    }))
}
