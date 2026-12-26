use super::*;

/// scan every `*.md` task file in `dir`. a `project` tags every task: the directory is authoritative for scope, whatever the frontmatter cached. malformed files are skipped, never fatal; `INDEX.md`/`TASKS.md` are ignored.
pub fn scan(dir: &Path, project: Option<&str>) -> Vec<TaskRecord> {
    scan_shared(dir)
        .into_iter()
        .map(|task| {
            let mut record = Arc::unwrap_or_clone(task);
            if let Some(project) = project {
                record.project = Some(project.to_owned());
            }
            record
        })
        .collect()
}

/// same order as scan, without copying task bodies or overriding their cached project.
pub(crate) fn scan_shared(dir: &Path) -> Vec<Arc<TaskRecord>> {
    let mut out = scan_files_listed_shared(dir, false, None, &Cell::new(false), &|_| true)
        .unwrap_or_default();
    out.sort_by(|a, b| a.cmp_newest_first(b));
    out
}

/// how many tasks in `dir`'s cache `filter` keeps. reuses the warm in-memory
/// task cache in the daemon and the sqlite read index in cold one-shot CLIs
/// instead of keeping a second full-lane frontmatter cache.
pub(crate) fn count_matching(dir: &Path, filter: &TaskFilter) -> usize {
    if has_warm_task_cache(dir)
        && let Ok(listing) = md_listing_stamped(dir)
        && let Ok(entries) = scan_task_listing_cached(&listing, false, &Cell::new(false))
    {
        return entries
            .into_iter()
            .filter(|(_, _, cached)| cached.keep_filter(filter))
            .count();
    }
    let no_bodies = TaskFilter {
        bodies: false,
        ..filter.clone()
    };
    scan_dir_indexed(dir, None, &no_bodies).map_or(0, |records| records.len())
}

pub(crate) fn scan_complete(dir: &Path, project: Option<&str>) -> Result<Vec<TaskRecord>> {
    scan_complete_matching(dir, project, &TaskFilter::everything())
}

pub(crate) fn scan_complete_matching(
    dir: &Path,
    project: Option<&str>,
    filter: &TaskFilter,
) -> Result<Vec<TaskRecord>> {
    let mut records = scan_complete_shared(dir, filter)?;
    records.sort_by(|a, b| a.cmp_newest_first(b));
    Ok(records
        .into_iter()
        .map(|task| {
            let mut record = Arc::unwrap_or_clone(task);
            if !filter.bodies {
                record.body = String::new();
            }
            if let Some(project) = project {
                record.project = Some(project.to_owned());
            }
            record
        })
        .collect())
}

/// read via the lane's sqlite read index when available, else a full file scan.
pub(crate) fn scan_dir_indexed(
    dir: &Path,
    project: Option<&str>,
    filter: &TaskFilter,
) -> Result<Vec<TaskRecord>> {
    if let Some(lane) = git_lane(dir) {
        if let Some(key) = cloud_key(&lane) {
            return cloud_records_for_read(dir, &lane, &key, project, filter);
        }
        let reader = format!("local:{}", lane.remote.as_deref().unwrap_or(""));
        let mut records = indexed_read(
            &lane,
            &reader,
            filter,
            || lane_input_hashes(dir, &lane),
            |only| {
                let TaskLaneObservations {
                    mut records,
                    local_records,
                    remote_records,
                    read_gap,
                    ..
                } = observe_local_lane(dir, &lane, only)?;
                for (id, record) in &mut records {
                    if let Some(published) =
                        remote_records.get(id).or_else(|| local_records.get(id))
                    {
                        pin_claim(record, published);
                    }
                }
                Ok((records.into_values().collect(), read_gap))
            },
        )?;
        if project.is_some() {
            for record in &mut records {
                record.project = project.map(str::to_string);
            }
        }
        records.sort_by(TaskRecord::cmp_newest_first);
        return Ok(records);
    }
    scan_complete_matching(dir, project, filter)
}

/// the task subtree under `root` plus the lane's terminal task ids for dependency checks, via the read index so unrelated closed records are not deserialized.
pub(crate) fn scan_subtree_indexed(
    dir: &Path,
    root: &str,
    include_root: bool,
    include_terminal: bool,
) -> Result<(Vec<TaskRecord>, BTreeSet<String>)> {
    if let Some(lane) = git_lane(dir) {
        if let Some(key) = cloud_key(&lane) {
            refresh_cloud_lane(dir, &key, false);
            if has_warm_task_cache(dir) {
                return select_subtree_entries(
                    scan_complete_entries(dir, None)?,
                    root,
                    include_root,
                    include_terminal,
                );
            }
            return indexed_read_subtree(
                &lane,
                "cloud",
                root,
                include_root,
                include_terminal,
                || cache_file_hashes(dir),
                |only| {
                    let ids = only.map(|ids| Arc::new(ids.clone()));
                    let everything = TaskFilter {
                        ids,
                        ..TaskFilter::everything()
                    };
                    Ok((scan_complete_matching(dir, None, &everything)?, false))
                },
            );
        }
        let reader = format!("local:{}", lane.remote.as_deref().unwrap_or(""));
        return indexed_read_subtree(
            &lane,
            &reader,
            root,
            include_root,
            include_terminal,
            || lane_input_hashes(dir, &lane),
            |only| {
                let TaskLaneObservations {
                    mut records,
                    local_records,
                    remote_records,
                    read_gap,
                    ..
                } = observe_local_lane(dir, &lane, only)?;
                for (id, record) in &mut records {
                    if let Some(published) =
                        remote_records.get(id).or_else(|| local_records.get(id))
                    {
                        pin_claim(record, published);
                    }
                }
                Ok((records.into_values().collect(), read_gap))
            },
        );
    }
    select_subtree_entries(
        scan_complete_entries(dir, None)?,
        root,
        include_root,
        include_terminal,
    )
}

fn select_subtree_entries(
    entries: Vec<MirrorEntry>,
    root: &str,
    include_root: bool,
    include_terminal: bool,
) -> Result<(Vec<TaskRecord>, BTreeSet<String>)> {
    let mut terminal = BTreeSet::new();
    let mut root_entry = None;
    let mut children: HashMap<Option<&str>, Vec<usize>> = HashMap::new();
    for (idx, entry) in entries.iter().enumerate() {
        if entry.status().is_terminal() {
            terminal.insert(entry.id().to_owned());
        }
        if include_root && entry.id() == root {
            root_entry = Some(idx);
            continue;
        }
        children.entry(entry.parent_id()).or_default().push(idx);
    }
    let mut seen: BTreeSet<&str> = BTreeSet::from([root]);
    let mut pending: Vec<&str> = vec![root];
    let mut wanted = Vec::new();
    if let Some(idx) = root_entry {
        wanted.push(idx);
    }
    while let Some(id) = pending.pop() {
        if let Some(kids) = children.get(&Some(id)) {
            for &idx in kids {
                let kid = &entries[idx];
                if seen.insert(kid.id()) {
                    pending.push(kid.id());
                    if include_terminal || !kid.status().is_terminal() {
                        wanted.push(idx);
                    }
                }
            }
        }
    }
    let mut result = Vec::with_capacity(wanted.len());
    for idx in wanted {
        let mut record = Arc::unwrap_or_clone(entries[idx].materialize()?);
        record.body.clear();
        result.push(record);
    }
    result.sort_by(TaskRecord::cmp_newest_first);
    Ok((result, terminal))
}

pub(super) fn select_subtree_records(
    records: Vec<TaskRecord>,
    root: &str,
    include_root: bool,
    include_terminal: bool,
) -> (Vec<TaskRecord>, BTreeSet<String>) {
    let terminal: BTreeSet<String> = records
        .iter()
        .filter(|task| task.status.is_terminal())
        .map(|task| task.id.clone())
        .collect();
    let mut root_record = None;
    let mut children: HashMap<Option<String>, Vec<TaskRecord>> = HashMap::new();
    for record in records {
        if include_root && record.id == root {
            root_record = Some(record);
            continue;
        }
        children
            .entry(record.parent_id.clone())
            .or_default()
            .push(record);
    }
    let mut seen = BTreeSet::from([root.to_string()]);
    let mut pending = vec![root.to_string()];
    let mut result = Vec::new();
    if let Some(root_record) = root_record {
        result.push(root_record);
    }
    while let Some(id) = pending.pop() {
        for task in children.remove(&Some(id)).unwrap_or_default() {
            if seen.insert(task.id.clone()) {
                pending.push(task.id.clone());
                if include_terminal || !task.status.is_terminal() {
                    result.push(task);
                }
            }
        }
    }
    result.sort_by(TaskRecord::cmp_newest_first);
    (result, terminal)
}

pub(crate) fn scan_complete_shared(
    dir: &Path,
    filter: &TaskFilter,
) -> Result<Vec<Arc<TaskRecord>>> {
    let found = if filter.reads_closed() && !filter.words.is_empty() {
        Some(ids_with_words(dir, filter.ids.as_deref(), &filter.words)?)
    } else {
        None
    };
    scan_files_listed_matching(
        dir,
        true,
        found.as_ref().or(filter.ids.as_deref()),
        &Cell::new(false),
        &|cached| cached.keep_filter(filter),
        &|task| filter.keep(task),
    )
}

pub(super) fn read_only_task_remote(git_dir: &Path) -> Option<String> {
    let probe = GitTaskLane {
        scope: TaskLaneScope::Project,
        git_dir: git_dir.to_path_buf(),
        remote: None,
    };
    git_stdout(&probe, &["config", "--get", "team-machine.tasksRemote"])
        .ok()
        .flatten()
        .or_else(|| {
            git_stdout(&probe, &["remote", "get-url", "origin"])
                .ok()
                .flatten()
                .map(|_| "origin".to_string())
        })
}

pub(super) fn read_only_project_cloud_key(git_dir: &Path, dir: &Path) -> Option<String> {
    let remote =
        read_only_task_remote(git_dir).or_else(|| git_lane(dir).and_then(|lane| lane.remote));
    crate::task_store::cloud_lane_key(git_dir, remote.as_deref(), false)
}

pub(super) fn scan_cloud_durable(
    dir: &Path,
    key: &str,
    project: Option<&str>,
) -> Result<Vec<TaskRecord>> {
    if !crate::task_store::uses_local_authority()? {
        return scan_complete(dir, project);
    }
    let mut out = Vec::new();
    crate::task_store::scan_zero_authority(Some(key), 0, false, |task| {
        let mut record = crate::task_store::VersionedTask::try_from(&task)?.record;
        if let Some(project) = project {
            record.project = Some(project.to_string());
        }
        out.push(record);
        Ok(())
    })?;
    out.sort_by(TaskRecord::cmp_newest_first);
    Ok(out)
}

/// every task the durable sources behind `root` hold, writing nothing. [`scan`] reads the derived cache, which a fresh clone or wiped `.git/team-machine/tasks` lacks while `refs/team-machine/tasks/*` holds every task; this reads the lane's configured authority instead.
pub fn scan_durable(root: &Path, project: Option<&str>) -> Result<Vec<TaskRecord>> {
    let git_dir = git_common_dir_complete(root)?;
    let dir = lane_cache_dir_for_git_dir(&git_dir);
    if !uses_git_task_lane(&git_dir) {
        return scan_complete(&dir, project);
    }
    if let Some(key) = read_only_project_cloud_key(&git_dir, &dir) {
        return scan_cloud_durable(&dir, &key, project);
    }
    scan_durable_only(&git_dir, project, None)
}

pub(crate) fn scan_durable_global() -> Result<Vec<TaskRecord>> {
    let Some((dir, lane)) = configured_global_lane()? else {
        return scan_complete(&paths::global_tasks_dir()?, None);
    };
    if let Some(key) = cloud_key(&lane) {
        return scan_cloud_durable(&dir, &key, None);
    }
    scan_durable_with_scope(lane.scope, &lane.git_dir, None, None, None, None)
}

pub(crate) fn scan_durable_matching(
    root: &Path,
    project: Option<&str>,
    filter: &TaskFilter,
) -> Result<Vec<TaskRecord>> {
    let git_dir = git_common_dir_complete(root)?;
    let dir = lane_cache_dir_for_git_dir(&git_dir);
    if !uses_git_task_lane(&git_dir) {
        return scan_complete_matching(&dir, project, filter);
    }
    let lane = GitTaskLane {
        scope: TaskLaneScope::Project,
        git_dir: git_dir.clone(),
        remote: None,
    };
    if let Some(key) = read_only_project_cloud_key(&git_dir, &dir) {
        return cloud_records_for_read(&dir, &lane, &key, project, filter);
    }
    let mut records = indexed_read(
        &lane,
        "durable",
        filter,
        || lane_input_hashes(&dir, &lane),
        |only| Ok((scan_durable_only(&git_dir, project, only)?, false)),
    )?;
    records.sort_by(TaskRecord::cmp_newest_first);
    Ok(records)
}

pub(crate) fn scan_durable_ids(
    root: &Path,
    project: Option<&str>,
    ids: &BTreeSet<String>,
) -> Result<Vec<TaskRecord>> {
    let git_dir = git_common_dir_complete(root)?;
    let dir = lane_cache_dir_for_git_dir(&git_dir);
    if uses_git_task_lane(&git_dir) && read_only_project_cloud_key(&git_dir, &dir).is_none() {
        scan_durable_only(&git_dir, project, Some(ids))
    } else {
        scan_complete_matching(
            &dir,
            project,
            &TaskFilter {
                ids: Some(Arc::new(ids.clone())),
                ..TaskFilter::everything()
            },
        )
    }
}

/// fold copies of one task held by different lanes into one record per id: a peer launch materializes the spawner's copy in the worker's project, so one lane's copy can trail the other's release or unassignment.
pub(crate) fn merge_copies(copies: impl IntoIterator<Item = TaskRecord>) -> Vec<TaskRecord> {
    let mut records = BTreeMap::new();
    for copy in copies {
        merge_into(&mut records, copy);
    }
    records.into_values().collect()
}

pub(super) fn scan_durable_only(
    git_dir: &Path,
    project: Option<&str>,
    only: Option<&BTreeSet<String>>,
) -> Result<Vec<TaskRecord>> {
    scan_durable_for_owner(git_dir, project, only, None)
}

pub(super) fn scan_durable_for_owner(
    git_dir: &Path,
    project: Option<&str>,
    only: Option<&BTreeSet<String>>,
    owner: Option<&str>,
) -> Result<Vec<TaskRecord>> {
    scan_durable_with(git_dir, project, only, owner, None)
}

/// a strict complete read of one task cache directory, kept so a fallback merge does not list it again; other tasks' cache copies are read by path when a ref makes them candidates.
pub(crate) struct CacheSnapshot {
    pub(super) owner: String,
    pub(super) mentioned: Vec<Arc<TaskRecord>>,
}

pub(super) fn mentions_owner(record: &TaskRecord, owner: &str) -> bool {
    record.claimed_by.as_deref() == Some(owner)
        || record.assignees.iter().any(|id| id == owner)
        || record
            .field_marks
            .keys()
            .filter_map(|key| ClaimState::decode(key))
            .any(|state| state.holder.as_deref() == Some(owner))
}

/// with a `snapshot`, cache copies come from it instead of a second listing. it predates the ref reads below: a write publishes its cache file before its ref, so a write the snapshot missed was in flight when the census began.
pub(super) fn scan_durable_with(
    git_dir: &Path,
    project: Option<&str>,
    only: Option<&BTreeSet<String>>,
    owner: Option<&str>,
    snapshot: Option<CacheSnapshot>,
) -> Result<Vec<TaskRecord>> {
    scan_durable_with_scope(
        TaskLaneScope::Project,
        git_dir,
        project,
        only,
        owner,
        snapshot,
    )
}

pub(super) fn scan_durable_with_scope(
    scope: TaskLaneScope,
    git_dir: &Path,
    project: Option<&str>,
    only: Option<&BTreeSet<String>>,
    owner: Option<&str>,
    snapshot: Option<CacheSnapshot>,
) -> Result<Vec<TaskRecord>> {
    // `remote: None` on purpose: resolving the configured remote writes `remote.<name>.fetch` and `team-machine.tasksRemote` into git config, while already-fetched tracking refs can be read without changing it.
    let lane = GitTaskLane {
        scope,
        git_dir: git_dir.to_path_buf(),
        remote: None,
    };
    let cache_dir = lane_cache_dir(&lane);
    let from_snapshot = snapshot.is_some();
    let output = git_output(
        &lane,
        &[
            "for-each-ref",
            "--format=%(refname)",
            TASK_REMOTE_REF_PREFIX,
        ],
    )?;
    anyhow::ensure!(
        output.status.success(),
        "git fetched task ref scan failed in {}: {}",
        lane.git_dir.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let names = String::from_utf8(output.stdout)
        .context("git fetched task ref scan output is not utf-8")?;
    let leaf = lane.cache_leaf();
    let archive_suffix = match lane.scope {
        TaskLaneScope::Project => "/task-archive",
        TaskLaneScope::Global => "/global-task-archive",
    };
    let tasks_infix = format!("/{leaf}/");
    let mut prefixes = BTreeSet::new();
    for name in names.lines() {
        if let Some(remote) = name.strip_suffix(archive_suffix) {
            prefixes.insert(format!("{remote}/{leaf}/"));
        } else if let Some((remote, _)) = name.rsplit_once(&tasks_infix) {
            prefixes.insert(format!("{remote}/{leaf}/"));
        }
    }
    // when scoping to one owner without an explicit id set, inspect compact cached summaries first so tens of thousands of unrelated terminal tasks never re-parse from disk or git blobs.
    let (mut cache, local, remote, candidates) = if let (Some(owner), None) = (owner, only) {
        let mut candidate_ids = BTreeSet::new();
        let mut cache_records = Vec::new();
        match snapshot {
            Some(snapshot) => {
                anyhow::ensure!(
                    snapshot.owner == owner,
                    "cache snapshot does not match its census"
                );
                for record in snapshot.mentioned {
                    if mentions_owner(&record, owner) {
                        candidate_ids.insert(record.id.clone());
                    }
                    cache_records.push(record);
                }
            }
            None => {
                for (_, _, entry) in scan_files_listed_cached(&cache_dir, true, &Cell::new(false))?
                {
                    if entry.mentions_owner(owner) {
                        candidate_ids.insert(entry.id().to_string());
                    }
                }
            }
        }
        let read_cached_refs = |prefix: &str| {
            let gaps = Cell::new(false);
            let refs = listed_task_refs(&lane, prefix, true, None, &gaps)?;
            shared_cached_for_refs(&lane, refs, true, &gaps)
        };
        let local_cached = read_cached_refs(lane.task_prefix())?;
        let mut remote_cached = Vec::new();
        for prefix in &prefixes {
            remote_cached.extend(read_cached_refs(prefix)?);
        }
        for (id, entry, _) in local_cached.iter().chain(&remote_cached) {
            if entry.mentions_owner(owner) {
                candidate_ids.insert(id.clone());
            }
        }
        let materialize_refs = |entries: Vec<(String, CachedTask, String)>| {
            let mut out = Vec::new();
            let mut missing = Vec::new();
            for (id, entry, oid) in entries {
                if !candidate_ids.contains(&id) {
                    continue;
                }
                match entry {
                    CachedTask::Full(record) => out.push((id, record, oid)),
                    CachedTask::Terminal(_) => missing.push((id, oid)),
                }
            }
            if !missing.is_empty() {
                out.extend(shared_records_for_refs(
                    &lane,
                    missing,
                    true,
                    &Cell::new(false),
                )?);
            }
            Ok::<_, anyhow::Error>(out)
        };
        let local = materialize_refs(local_cached)?;
        let remote = materialize_refs(remote_cached)?;
        if !from_snapshot && !candidate_ids.is_empty() {
            cache_records = scan_files_listed_shared(
                &cache_dir,
                true,
                Some(&candidate_ids),
                &Cell::new(false),
                &|_| true,
            )?;
        }
        (cache_records, local, remote, Some(candidate_ids))
    } else {
        let cache = match snapshot {
            Some(snapshot) => {
                anyhow::ensure!(
                    only.is_none() && owner == Some(snapshot.owner.as_str()),
                    "cache snapshot does not match its census"
                );
                snapshot.mentioned
            }
            None => scan_files_listed_shared(&cache_dir, true, only, &Cell::new(false), &|_| true)?,
        };
        // this lane's refs hold the claims it last accepted; the cache fold must not re-pick another lineage's owner over them.
        let read_refs = |prefix: &str| {
            let gaps = Cell::new(false);
            let refs = listed_task_refs(&lane, prefix, true, only, &gaps)?;
            shared_records_for_refs(&lane, refs, true, &gaps)
        };
        let local = read_refs(lane.task_prefix())?;
        let mut remote = Vec::new();
        for prefix in prefixes {
            remote.extend(read_refs(&prefix)?);
        }
        // a merge can revive a historical claim or combine an assignment with another copy's status, so keep every copy of any task mentioning the owner (claim history included), then fold normally.
        let candidates = owner.map(|owner| {
            cache
                .iter()
                .chain(local.iter().chain(&remote).map(|(_, record, _)| record))
                .filter(|record| mentions_owner(record, owner))
                .map(|record| record.id.clone())
                .collect::<BTreeSet<_>>()
        });
        (cache, local, remote, candidates)
    };
    if from_snapshot {
        // a ref copy can name the owner where its cache copy does not; read those cache files by path.
        let held: BTreeSet<String> = cache.iter().map(|record| record.id.clone()).collect();
        for id in candidates.iter().flatten().filter(|id| !held.contains(*id)) {
            cache.extend(read_cached_task(&cache_dir, id)?.map(Arc::new));
        }
    }
    let keep = |record: &TaskRecord| {
        candidates
            .as_ref()
            .is_none_or(|ids| ids.contains(&record.id))
    };
    let mut records: BTreeMap<String, TaskRecord> = BTreeMap::new();
    for record in cache.into_iter().filter(|record| keep(record)) {
        merge_into(&mut records, Arc::unwrap_or_clone(record));
    }
    let mut published: BTreeMap<String, TaskRecord> = BTreeMap::new();
    for (_, record, _) in local.into_iter().filter(|(_, record, _)| keep(record)) {
        let record = Arc::unwrap_or_clone(record);
        merge_into(&mut records, record.clone());
        merge_into(&mut published, record);
    }
    for (_, record, _) in remote.into_iter().filter(|(_, record, _)| keep(record)) {
        merge_into(&mut records, Arc::unwrap_or_clone(record));
    }
    for (id, record) in &mut records {
        if let Some(published) = published.get(id) {
            pin_claim(record, published);
        }
    }
    let mut out: Vec<TaskRecord> = records.into_values().collect();
    for record in &mut out {
        if project.is_some() {
            record.project = project.map(str::to_string);
        }
    }
    out.sort_by(TaskRecord::cmp_newest_first);
    Ok(out)
}

/// which tasks a read keeps; one definition for the listing and the finish guard.
#[derive(Clone)]
pub(crate) struct TaskFilter {
    /// only this status; `include_terminal` is moot when set.
    pub status: Option<TaskStatus>,
    pub include_terminal: bool,
    pub assignees: Vec<String>,
    /// also read open, unclaimed tasks linked to this session for release checks.
    pub released_by: Option<String>,
    pub labels: Vec<String>,
    pub parent_ids: Vec<String>,
    /// whether each kept task must carry its body; without bodies, unchanged tasks answer from the read index.
    pub bodies: bool,
    pub ids: Option<Arc<BTreeSet<String>>>,
    /// lowercase words a task's id, title and body must all hold between them; needs `bodies`.
    pub words: Vec<String>,
}

impl TaskFilter {
    pub(crate) fn everything() -> Self {
        TaskFilter {
            status: None,
            include_terminal: true,
            assignees: Vec::new(),
            released_by: None,
            labels: Vec::new(),
            parent_ids: Vec::new(),
            bodies: true,
            ids: None,
            words: Vec::new(),
        }
    }

    /// open tasks stay parsed in memory; closed ones are read from their files.
    pub(super) fn reads_closed(&self) -> bool {
        self.include_terminal || self.status.is_some_and(|status| status.is_terminal())
    }

    pub(crate) fn search_words(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_lowercase).collect()
    }

    pub(crate) fn finds(&self, id: &str, title: &str, body: &str) -> bool {
        if self.words.is_empty() {
            return true;
        }
        let text = format!("{id} {title} {body}").to_lowercase();
        self.words.iter().all(|word| text.contains(word.as_str()))
    }

    pub(crate) fn keeps_everything(&self) -> bool {
        self.ids.is_none()
            && self.status.is_none()
            && self.include_terminal
            && self.assignees.is_empty()
            && self.released_by.is_none()
            && self.labels.is_empty()
            && self.parent_ids.is_empty()
    }

    pub(super) fn keep_fields<S: AsRef<str>>(
        &self,
        status: TaskStatus,
        assignees: &[S],
        claimed_by: Option<&str>,
        labels: &[S],
        parent_id: Option<&str>,
        sessions: &[S],
    ) -> bool {
        if !self.parent_ids.is_empty()
            && !self
                .parent_ids
                .iter()
                .any(|wanted| parent_id == Some(wanted.as_str()))
        {
            return false;
        }
        if !self
            .labels
            .iter()
            .all(|label| labels.iter().any(|item| item.as_ref() == label))
        {
            return false;
        }
        match self.status {
            Some(wanted) if status != wanted => return false,
            None if !self.include_terminal && status.is_terminal() => return false,
            _ => {}
        }
        (self.assignees.is_empty() && self.released_by.is_none())
            || self.assignees.iter().any(|who| {
                assignees.iter().any(|item| item.as_ref() == who)
                    || claimed_by == Some(who.as_str())
            })
            || (claimed_by.is_none()
                && !status.is_terminal()
                && self
                    .released_by
                    .as_ref()
                    .is_some_and(|id| sessions.iter().any(|item| item.as_ref() == id)))
    }

    pub(crate) fn keep(&self, task: &TaskRecord) -> bool {
        self.ids.as_ref().is_none_or(|ids| ids.contains(&task.id))
            && self.keep_fields(
                task.status,
                &task.assignees,
                task.claimed_by.as_deref(),
                &task.labels,
                task.parent_id.as_deref(),
                &task.sessions,
            )
    }
}

pub(super) struct IndexEntry {
    pub(super) inputs: u64,
    /// the merged record without its body and other serialization-skipped fields; `None` when the inputs held no readable record.
    pub(super) record: Option<TaskRecord>,
}

/// a lane's merged tasks with the input hash of each record. a full lane read parses every cache file and ref blob and a one-shot command has no warm cache, so a record is trusted only while its live input hashes (cache stat, ref listing, archive tree) are unchanged. the store is derived; a lost update only costs the next reader work.
pub(super) const LANE_READ_INDEX_VERSION: &str = "6";

pub(super) const INDEX_MERGE_CHUNK: usize = 250;

pub(super) const READ_INDEX_LOOKUP_SCHEMA: &str = "
    CREATE INDEX IF NOT EXISTS entry_parent ON entry (parent_id);
    CREATE TABLE IF NOT EXISTS holder (
        session TEXT NOT NULL,
        id TEXT NOT NULL,
        PRIMARY KEY (session, id)
    ) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS holder_task ON holder (id);";

pub(super) const READ_INDEX_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS entry (
        id TEXT PRIMARY KEY,
        inputs INTEGER NOT NULL,
        status TEXT,
        parent_id TEXT
    ) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS entry_status_parent ON entry (status, parent_id);
    CREATE TABLE IF NOT EXISTS open_record (
        id TEXT PRIMARY KEY,
        record BLOB NOT NULL
    );
    CREATE TABLE IF NOT EXISTS closed_record (
        id TEXT PRIMARY KEY,
        record BLOB NOT NULL
    );";

pub(super) fn read_lane_index_stamp(connection: &rusqlite::Connection) -> rusqlite::Result<String> {
    connection.query_row("SELECT value FROM meta WHERE key = 'stamp'", [], |row| {
        row.get(0)
    })
}

pub(super) fn load_lane_read_index(
    path: &Path,
    stamp: &str,
    reader: &str,
    filter: &TaskFilter,
) -> rusqlite::Result<BTreeMap<String, IndexEntry>> {
    lane_read_phase(LaneReadPhase::OpeningIndex);
    let mut connection =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    lane_read_phase(LaneReadPhase::CheckingIndexStamp);
    let mut transaction = connection.transaction()?;
    let stored = read_lane_index_stamp(&transaction)?;
    if stored != stamp {
        if stored.strip_prefix("5 ") != Some(reader) {
            return Ok(BTreeMap::new());
        }
        drop(transaction);
        upgrade_lane_read_index(path, &stored, stamp)?;
        transaction = connection.transaction()?;
        if read_lane_index_stamp(&transaction)? != stamp {
            return Ok(BTreeMap::new());
        }
    }
    lane_read_phase(LaneReadPhase::ScanningIndexMetadata);
    let mut entries = BTreeMap::new();
    {
        let mut statement = transaction.prepare("SELECT id, inputs FROM entry")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            entries.insert(
                row.get(0)?,
                IndexEntry {
                    inputs: row.get::<_, i64>(1)? as u64,
                    record: None,
                },
            );
        }
    }
    let mut values = Vec::new();
    let mut conditions = Vec::new();
    if let Some(status) = filter.status {
        values.push(status.as_str());
        conditions.push("e.status = ?1".to_owned());
    }
    if !filter.parent_ids.is_empty() {
        let params = (values.len() + 1..=values.len() + filter.parent_ids.len())
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        values.extend(filter.parent_ids.iter().map(String::as_str));
        conditions.push(format!("e.parent_id IN ({params})"));
    }
    let mut owners = Vec::new();
    if !filter.assignees.is_empty() {
        let params = (values.len() + 1..=values.len() + filter.assignees.len())
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        values.extend(filter.assignees.iter().map(String::as_str));
        owners.push(format!(
            "r.id IN (SELECT id FROM holder WHERE session IN ({params}))"
        ));
    }
    if let Some(session) = &filter.released_by {
        values.push(session);
        owners.push(format!(
            "(e.status NOT IN ('done', 'canceled')
              AND json_type(CAST(r.record AS TEXT), '$.claimed_by') IS NULL
              AND ?{} IN (SELECT value FROM json_each(CAST(r.record AS TEXT), '$.sessions')))",
            values.len()
        ));
    }
    if !owners.is_empty() {
        conditions.push(format!("({})", owners.join(" OR ")));
    }
    let select = |table| {
        if conditions.is_empty() {
            format!("SELECT id, record FROM {table}")
        } else {
            let conditions = conditions.join(" AND ");
            format!(
                "SELECT r.id, r.record FROM {table} r JOIN entry e ON e.id = r.id WHERE {conditions}"
            )
        }
    };
    let tables: &[(&str, LaneReadPhase)] = match filter.status {
        Some(status) if status.is_terminal() => {
            &[("closed_record", LaneReadPhase::QueryingClosedRecords)]
        }
        None if filter.include_terminal => &[
            ("open_record", LaneReadPhase::QueryingOpenRecords),
            ("closed_record", LaneReadPhase::QueryingClosedRecords),
        ],
        _ => &[("open_record", LaneReadPhase::QueryingOpenRecords)],
    };
    for &(table, phase) in tables {
        lane_read_phase(phase);
        let mut statement = transaction.prepare(&select(table))?;
        let mut rows = statement.query(rusqlite::params_from_iter(&values))?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let bytes: Vec<u8> = row.get(1)?;
            match serde_json::from_slice::<TaskRecord>(&bytes) {
                Ok(record) => {
                    if let Some(entry) = entries.get_mut(&id) {
                        entry.record = Some(record);
                    }
                }
                Err(_) => {
                    entries.remove(&id);
                }
            }
        }
    }
    transaction.commit()?;
    Ok(entries)
}

fn is_corrupt_sqlite(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
    )
}

fn remove_corrupt_lane_index(path: &Path, error: &rusqlite::Error) -> bool {
    if !is_corrupt_sqlite(error) {
        return false;
    }
    tracing::warn!(
        path = %path.display(),
        %error,
        "removing corrupt derived task read index so the next write rebuilds it"
    );
    for suffix in ["", "-wal", "-shm"] {
        let mut target = path.as_os_str().to_os_string();
        target.push(suffix);
        let _ = fs::remove_file(PathBuf::from(target));
    }
    true
}

pub(super) fn open_lane_index_writer(path: &Path) -> rusqlite::Result<rusqlite::Connection> {
    let open = || -> rusqlite::Result<rusqlite::Connection> {
        lane_read_phase(LaneReadPhase::OpeningIndexWriter);
        let connection = rusqlite::Connection::open(path)?;
        lane_read_phase(LaneReadPhase::SettingIndexJournalMode);
        // cache updates are optional; another writer may save its own snapshot meanwhile.
        connection.busy_timeout(Duration::ZERO)?;
        let mode: String = connection.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
        if mode != "wal" {
            connection.pragma_update(None, "journal_mode", "WAL")?;
        }
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        Ok(connection)
    };
    match open() {
        Ok(connection) => Ok(connection),
        Err(error) if remove_corrupt_lane_index(path, &error) => open(),
        Err(error) => Err(error),
    }
}

pub(super) fn upgrade_lane_read_index(
    path: &Path,
    previous: &str,
    stamp: &str,
) -> rusqlite::Result<()> {
    let mut connection = open_lane_index_writer(path)?;
    let transaction =
        connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if read_lane_index_stamp(&transaction)? == previous {
        lane_read_phase(LaneReadPhase::SavingIndex);
        transaction.execute_batch(&format!(
            "DROP TABLE IF EXISTS holder;
             {READ_INDEX_LOOKUP_SCHEMA}
             WITH records(id, data) AS (
                 SELECT id, CAST(record AS TEXT) FROM open_record
                 UNION ALL
                 SELECT id, CAST(record AS TEXT) FROM closed_record
             )
             INSERT OR IGNORE INTO holder (session, id)
             SELECT json_extract(data, '$.claimed_by'), id
             FROM records WHERE json_type(data, '$.claimed_by') = 'text'
             UNION ALL
             SELECT assignee.value, records.id
             FROM records, json_each(data, '$.assignees') AS assignee
             WHERE assignee.type = 'text';"
        ))?;
        transaction.execute("UPDATE meta SET value = ?1 WHERE key = 'stamp'", [stamp])?;
    }
    transaction.commit()
}

pub(super) fn save_lane_read_index<'a>(
    connection: Option<&mut rusqlite::Connection>,
    stamp: &str,
    entries: &BTreeMap<String, IndexEntry>,
    changed: impl IntoIterator<Item = &'a String>,
    removed: &[String],
) {
    let Some(connection) = connection else {
        return;
    };
    let write = |connection: &mut rusqlite::Connection| -> rusqlite::Result<()> {
        let transaction =
            connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if read_lane_index_stamp(&transaction).as_deref().ok() != Some(stamp) {
            transaction.execute_batch(&format!(
                "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 DROP TABLE IF EXISTS entry;
                 DROP TABLE IF EXISTS open_record;
                 DROP TABLE IF EXISTS closed_record;
                 DROP TABLE IF EXISTS holder;
                 {READ_INDEX_SCHEMA}
                 {READ_INDEX_LOOKUP_SCHEMA}"
            ))?;
            transaction.execute(
                "INSERT OR REPLACE INTO meta (key, value) VALUES ('stamp', ?1)",
                [stamp],
            )?;
        }
        {
            let mut upsert_entry = transaction.prepare_cached(
                "INSERT OR REPLACE INTO entry (id, inputs, status, parent_id) VALUES (?1, ?2, ?3, ?4)",
            )?;
            let mut upsert_open = transaction.prepare_cached(
                "INSERT OR REPLACE INTO open_record (id, record) VALUES (?1, ?2)",
            )?;
            let mut upsert_closed = transaction.prepare_cached(
                "INSERT OR REPLACE INTO closed_record (id, record) VALUES (?1, ?2)",
            )?;
            let mut delete_open =
                transaction.prepare_cached("DELETE FROM open_record WHERE id = ?1")?;
            let mut delete_closed =
                transaction.prepare_cached("DELETE FROM closed_record WHERE id = ?1")?;
            let mut delete_holders =
                transaction.prepare_cached("DELETE FROM holder WHERE id = ?1")?;
            let mut insert_holder = transaction
                .prepare_cached("INSERT OR IGNORE INTO holder (session, id) VALUES (?1, ?2)")?;
            for id in changed {
                let Some(entry) = entries.get(id) else {
                    continue;
                };
                delete_holders.execute([id])?;
                let serialized = entry.record.as_ref().and_then(|record| {
                    serde_json::to_vec(record).ok().map(|bytes| (record, bytes))
                });
                match serialized {
                    Some((record, bytes)) => {
                        upsert_entry.execute(rusqlite::params![
                            id,
                            entry.inputs as i64,
                            record.status.as_str(),
                            record.parent_id.as_deref(),
                        ])?;
                        for session in record.assignees.iter().chain(&record.claimed_by) {
                            insert_holder.execute(rusqlite::params![session, id])?;
                        }
                        if record.status.is_terminal() {
                            delete_open.execute([id])?;
                            upsert_closed.execute(rusqlite::params![id, bytes])?;
                        } else {
                            delete_closed.execute([id])?;
                            upsert_open.execute(rusqlite::params![id, bytes])?;
                        }
                    }
                    None => {
                        upsert_entry.execute(rusqlite::params![
                            id,
                            entry.inputs as i64,
                            Option::<&str>::None,
                            Option::<&str>::None,
                        ])?;
                        delete_open.execute([id])?;
                        delete_closed.execute([id])?;
                    }
                }
            }
            let mut delete_entry = transaction.prepare_cached("DELETE FROM entry WHERE id = ?1")?;
            for id in removed {
                delete_entry.execute([id])?;
                delete_open.execute([id])?;
                delete_closed.execute([id])?;
                delete_holders.execute([id])?;
            }
        }
        transaction.commit()
    };
    if let Err(error) = write(connection)
        && let Some(path) = connection.path().filter(|path| !path.is_empty())
    {
        remove_corrupt_lane_index(Path::new(path), &error);
    }
}

pub(super) fn lane_input_hashes(dir: &Path, lane: &GitTaskLane) -> Result<BTreeMap<String, u64>> {
    use std::hash::{Hash, Hasher};
    let mut parts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    // the stamped listing restats nothing while the directory is quiet; cache files land by rename, which moves the stamp.
    match md_listing_stamped(dir) {
        Ok(listing) => {
            for (name, file) in listing.files.iter() {
                let name = name.to_str().context("task cache filename is not utf-8")?;
                let Some(id) = name.strip_suffix(".md") else {
                    continue;
                };
                if matches!(name, "INDEX.md" | "TASKS.md") {
                    continue;
                }
                let (identity, modified) = file
                    .fingerprint
                    .with_context(|| format!("inspect task file {}", file.path.display()))?;
                parts
                    .entry(id.to_string())
                    .or_default()
                    .push(format!("f {identity} {modified}"));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("read task directory"),
    }
    let output = lane_ref_scan(lane)?;
    anyhow::ensure!(output.status.success(), "task ref listing failed");
    let listing = String::from_utf8(output.stdout).context("task ref listing is not utf-8")?;
    for line in listing.lines() {
        let Some((name, oid)) = line.split_once(' ') else {
            continue;
        };
        if name == lane.archive_ref()
            || (name.starts_with(TASK_REMOTE_REF_PREFIX)
                && (name.ends_with("/task-archive") || name.ends_with("/global-task-archive")))
        {
            for (id, entry) in archive_listing(lane, name, oid)?.iter() {
                parts
                    .entry(id.clone())
                    .or_default()
                    .push(format!("a {name} {entry}"));
            }
        } else if let Some(id) = ref_task_id(name) {
            parts
                .entry(id.to_string())
                .or_default()
                .push(format!("r {name} {oid}"));
        }
    }
    Ok(parts
        .into_iter()
        .map(|(id, mut parts)| {
            parts.sort();
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            parts.hash(&mut hasher);
            (id, hasher.finish())
        })
        .collect())
}

/// merges the lane's inputs for the given tasks and records them in the index by input hash; a read without bodies answers from the index, one with bodies merges only matches. any index trouble falls back to merging the whole lane.
pub(super) struct EntryMeta {
    pub(super) inputs: u64,
    pub(super) status: Option<String>,
    pub(super) parent_id: Option<String>,
}

pub(super) fn load_lane_entry_meta(
    path: &Path,
    stamp: &str,
    reader: &str,
) -> rusqlite::Result<BTreeMap<String, EntryMeta>> {
    lane_read_phase(LaneReadPhase::OpeningIndex);
    let mut connection =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    lane_read_phase(LaneReadPhase::CheckingIndexStamp);
    let mut transaction = connection.transaction()?;
    let stored = read_lane_index_stamp(&transaction)?;
    if stored != stamp {
        if stored.strip_prefix("5 ") != Some(reader) {
            return Ok(BTreeMap::new());
        }
        drop(transaction);
        upgrade_lane_read_index(path, &stored, stamp)?;
        transaction = connection.transaction()?;
        if read_lane_index_stamp(&transaction)? != stamp {
            return Ok(BTreeMap::new());
        }
    }
    lane_read_phase(LaneReadPhase::ScanningIndexMetadata);
    let mut entries = BTreeMap::new();
    {
        let mut statement =
            transaction.prepare("SELECT id, inputs, status, parent_id FROM entry")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            entries.insert(
                row.get(0)?,
                EntryMeta {
                    inputs: row.get::<_, i64>(1)? as u64,
                    status: row.get(2)?,
                    parent_id: row.get(3)?,
                },
            );
        }
    }
    transaction.commit()?;
    Ok(entries)
}

pub(super) fn load_lane_records_by_ids(
    path: &Path,
    stamp: &str,
    open_ids: &[String],
    closed_ids: &[String],
) -> rusqlite::Result<HashMap<String, TaskRecord>> {
    if open_ids.is_empty() && closed_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut connection =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let transaction = connection.transaction()?;
    if read_lane_index_stamp(&transaction)? != stamp {
        return Ok(HashMap::new());
    }
    let mut out = HashMap::with_capacity(open_ids.len() + closed_ids.len());
    for (table, phase, ids) in [
        ("open_record", LaneReadPhase::QueryingOpenRecords, open_ids),
        (
            "closed_record",
            LaneReadPhase::QueryingClosedRecords,
            closed_ids,
        ),
    ] {
        if ids.is_empty() {
            continue;
        }
        lane_read_phase(phase);
        let sql = format!("SELECT record FROM {table} WHERE id = ?1");
        let mut statement = transaction.prepare(&sql)?;
        for id in ids {
            let mut rows = statement.query([id])?;
            if let Some(row) = rows.next()? {
                let bytes: Vec<u8> = row.get(0)?;
                if let Ok(record) = serde_json::from_slice::<TaskRecord>(&bytes) {
                    out.insert(id.clone(), record);
                }
            }
        }
    }
    transaction.commit()?;
    Ok(out)
}

pub(super) fn indexed_read_subtree(
    lane: &GitTaskLane,
    reader: &str,
    root: &str,
    include_root: bool,
    include_terminal: bool,
    inputs: impl Fn() -> Result<BTreeMap<String, u64>>,
    read: impl Fn(Option<&BTreeSet<String>>) -> Result<(Vec<TaskRecord>, bool)>,
) -> Result<(Vec<TaskRecord>, BTreeSet<String>)> {
    let whole = || -> Result<(Vec<TaskRecord>, BTreeSet<String>)> {
        lane_read_phase(LaneReadPhase::ReadingEntireLane);
        let records = read(None)?.0;
        Ok(select_subtree_records(
            records,
            root,
            include_root,
            include_terminal,
        ))
    };
    lane_read_phase(LaneReadPhase::HashingInputs);
    let Ok(now) = inputs() else {
        return whole();
    };
    let kind = reader.split(':').next().unwrap_or(reader);
    let path = lane
        .git_dir
        .join(format!("team-machine/task-read-index-{kind}.sqlite"));
    let stamp = format!("{LANE_READ_INDEX_VERSION} {reader}");
    let mut meta = match load_lane_entry_meta(&path, &stamp, reader) {
        Ok(meta) => meta,
        Err(error) => {
            remove_corrupt_lane_index(&path, &error);
            BTreeMap::new()
        }
    };
    let stale: BTreeSet<String> = now
        .iter()
        .filter(|(id, hash)| meta.get(*id).map(|entry| entry.inputs) != Some(**hash))
        .map(|(id, _)| id.clone())
        .collect();
    let removed: Vec<String> = meta
        .keys()
        .filter(|id| !now.contains_key(*id))
        .cloned()
        .collect();
    let mut writer = if stale.is_empty() && removed.is_empty() {
        None
    } else {
        open_lane_index_writer(&path).ok()
    };
    let mut fresh_records: HashMap<String, TaskRecord> = HashMap::new();
    let stale_ids: Vec<&String> = stale.iter().collect();
    for chunk in stale_ids.chunks(INDEX_MERGE_CHUNK) {
        lane_read_phase(LaneReadPhase::MergingStaleTasks);
        let ids: BTreeSet<String> = chunk.iter().map(|id| (*id).clone()).collect();
        let (records, gap) = read(Some(&ids))?;
        if gap {
            return whole();
        }
        let mut fresh: BTreeMap<_, _> = records
            .into_iter()
            .map(|task| (task.id.clone(), task))
            .collect();
        let mut save_entries: BTreeMap<String, IndexEntry> = BTreeMap::new();
        for id in &ids {
            let record = fresh.remove(id);
            meta.insert(
                id.clone(),
                EntryMeta {
                    inputs: now[id],
                    status: record.as_ref().map(|r| r.status.as_str().to_owned()),
                    parent_id: record.as_ref().and_then(|r| r.parent_id.clone()),
                },
            );
            save_entries.insert(
                id.clone(),
                IndexEntry {
                    inputs: now[id],
                    record,
                },
            );
        }
        lane_read_phase(LaneReadPhase::SavingIndex);
        save_lane_read_index(writer.as_mut(), &stamp, &save_entries, &ids, &[]);
        for (id, entry) in save_entries {
            if let Some(record) = entry.record {
                fresh_records.insert(id, record);
            }
        }
        LANE_READ_PROGRESS.with(|slot| {
            if let Some(progress) = slot.borrow().as_ref() {
                progress.lock().unwrap().advanced_at = Instant::now();
            }
        });
    }
    if !removed.is_empty() {
        lane_read_phase(LaneReadPhase::SavingIndex);
        let empty = BTreeMap::new();
        save_lane_read_index(writer.as_mut(), &stamp, &empty, [], &removed);
        meta.retain(|id, _| now.contains_key(id));
    }
    drop(writer);
    let mut terminal = BTreeSet::new();
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    for (id, entry) in &meta {
        if matches!(entry.status.as_deref(), Some("done" | "canceled")) {
            terminal.insert(id.clone());
        }
        if let Some(parent) = entry.parent_id.as_deref() {
            children.entry(parent).or_default().push(id.as_str());
        }
    }
    let mut seen: BTreeSet<&str> = BTreeSet::from([root]);
    let mut pending: Vec<&str> = vec![root];
    let mut wanted: Vec<String> = Vec::new();
    if include_root && meta.contains_key(root) {
        wanted.push(root.to_owned());
    }
    while let Some(id) = pending.pop() {
        if let Some(kids) = children.get(id) {
            for &kid in kids {
                if seen.insert(kid) {
                    pending.push(kid);
                    if include_terminal || !terminal.contains(kid) {
                        wanted.push(kid.to_owned());
                    }
                }
            }
        }
    }
    let mut out = Vec::with_capacity(wanted.len());
    let mut open_ids = Vec::new();
    let mut closed_ids = Vec::new();
    for id in wanted {
        if let Some(record) = fresh_records.remove(&id) {
            out.push(record);
        } else if terminal.contains(&id) {
            closed_ids.push(id);
        } else {
            open_ids.push(id);
        }
    }
    let mut loaded = match load_lane_records_by_ids(&path, &stamp, &open_ids, &closed_ids) {
        Ok(loaded) => loaded,
        Err(error) => {
            remove_corrupt_lane_index(&path, &error);
            HashMap::new()
        }
    };
    let mut missing = BTreeSet::new();
    for id in open_ids.into_iter().chain(closed_ids) {
        if let Some(record) = loaded.remove(&id) {
            out.push(record);
        } else if meta.get(&id).is_some_and(|m| m.status.is_some()) {
            missing.insert(id);
        }
    }
    if !missing.is_empty() {
        lane_read_phase(LaneReadPhase::ReadingMatchingTasks);
        let (records, _) = read(Some(&missing))?;
        out.extend(records);
    }
    out.sort_by(TaskRecord::cmp_newest_first);
    Ok((out, terminal))
}

pub(super) fn indexed_read(
    lane: &GitTaskLane,
    reader: &str,
    filter: &TaskFilter,
    inputs: impl Fn() -> Result<BTreeMap<String, u64>>,
    read: impl Fn(Option<&BTreeSet<String>>) -> Result<(Vec<TaskRecord>, bool)>,
) -> Result<Vec<TaskRecord>> {
    let whole = || -> Result<Vec<TaskRecord>> {
        lane_read_phase(LaneReadPhase::ReadingEntireLane);
        Ok(read(None)?
            .0
            .into_iter()
            .filter(|task| filter.keep(task))
            .collect())
    };
    if let Some(ids) = &filter.ids {
        lane_read_phase(LaneReadPhase::ReadingEntireLane);
        return Ok(read(Some(ids))?
            .0
            .into_iter()
            .filter(|task| filter.keep(task))
            .collect());
    }
    if filter.bodies && filter.keeps_everything() {
        return whole();
    }
    lane_read_phase(LaneReadPhase::HashingInputs);
    let Ok(now) = inputs() else {
        return whole();
    };
    let kind = reader.split(':').next().unwrap_or(reader);
    let path = lane
        .git_dir
        .join(format!("team-machine/task-read-index-{kind}.sqlite"));
    let stamp = format!("{LANE_READ_INDEX_VERSION} {reader}");
    let mut entries = match load_lane_read_index(&path, &stamp, reader, filter) {
        Ok(entries) => entries,
        Err(error) => {
            remove_corrupt_lane_index(&path, &error);
            BTreeMap::new()
        }
    };
    let stale: BTreeSet<String> = now
        .iter()
        .filter(|(id, hash)| entries.get(*id).map(|entry| entry.inputs) != Some(**hash))
        .map(|(id, _)| id.clone())
        .collect();
    let removed: Vec<String> = entries
        .keys()
        .filter(|id| !now.contains_key(*id))
        .cloned()
        .collect();
    let mut writer = if stale.is_empty() && removed.is_empty() {
        None
    } else {
        open_lane_index_writer(&path).ok()
    };
    let mut out = Vec::new();
    // a cold lane merges in chunks and records each, so a bounded caller that abandons the read still leaves chunks for the next attempt.
    let stale_ids: Vec<&String> = stale.iter().collect();
    for chunk in stale_ids.chunks(INDEX_MERGE_CHUNK) {
        lane_read_phase(LaneReadPhase::MergingStaleTasks);
        let ids: BTreeSet<String> = chunk.iter().map(|id| (*id).clone()).collect();
        let (records, gap) = read(Some(&ids))?;
        if gap {
            return whole();
        }
        let mut fresh: BTreeMap<_, _> = records
            .into_iter()
            .map(|task| (task.id.clone(), task))
            .collect();
        for id in &ids {
            entries.insert(
                id.clone(),
                IndexEntry {
                    inputs: now[id],
                    record: fresh.remove(id),
                },
            );
        }
        lane_read_phase(LaneReadPhase::SavingIndex);
        save_lane_read_index(writer.as_mut(), &stamp, &entries, &ids, &[]);
        out.extend(
            ids.into_iter()
                .filter_map(|id| entries.remove(&id)?.record)
                .filter(|task| filter.keep(task)),
        );
        LANE_READ_PROGRESS.with(|slot| {
            if let Some(progress) = slot.borrow().as_ref() {
                progress.lock().unwrap().advanced_at = Instant::now();
            }
        });
    }
    if !removed.is_empty() {
        lane_read_phase(LaneReadPhase::SavingIndex);
        save_lane_read_index(writer.as_mut(), &stamp, &entries, [], &removed);
        entries.retain(|id, _| now.contains_key(id));
    }
    lane_read_phase(LaneReadPhase::ReadingMatchingTasks);
    let unchanged = entries
        .into_values()
        .filter_map(|entry| entry.record.filter(|record| filter.keep(record)));
    if !filter.bodies {
        out.extend(unchanged);
        return Ok(out);
    }
    let wanted: BTreeSet<String> = unchanged.map(|record| record.id).collect();
    if !wanted.is_empty() {
        out.extend(
            read(Some(&wanted))?
                .0
                .into_iter()
                .filter(|task| filter.keep(task)),
        );
    }
    Ok(out)
}

#[cfg(test)]
mod read_index_tests {
    use super::*;

    #[test]
    fn search_finds_closed_tasks_by_escaped_title_and_body() {
        let dir = tempfile::tempdir().unwrap();
        for (id, title, body) in [
            (
                "t-one",
                "\"Caf\\u00e9 \\\"menu\\\" Reads\"",
                "Slim the SIMULATOR first.",
            ),
            ("t-two", "Menu", "Nothing here."),
        ] {
            fs::write(
                dir.path().join(format!("{id}.md")),
                format!("---\nid: {id}\ntitle: {title}\nstatus: done\n---\n{body}\n"),
            )
            .unwrap();
        }
        let search = |text: &str| -> Vec<String> {
            let filter = TaskFilter {
                words: TaskFilter::search_words(text),
                ..TaskFilter::everything()
            };
            scan_complete_matching(dir.path(), None, &filter)
                .unwrap()
                .into_iter()
                .filter(|task| filter.finds(&task.id, &task.title, &task.body))
                .map(|task| task.id)
                .collect()
        };
        assert_eq!(search("simulator reads"), ["t-one"]);
        assert_eq!(search("café \"menu\""), ["t-one"]);
        assert_eq!(search("menu").len(), 2);
        assert!(search("menu simulators").is_empty());
    }

    #[test]
    fn corrupt_lane_read_index_is_replaced_on_next_read() {
        let dir = tempfile::tempdir().unwrap();
        let git_dir = dir.path().join(".git");
        let tm_dir = git_dir.join("team-machine");
        let tasks_dir = tm_dir.join("tasks");
        fs::create_dir_all(&tasks_dir).unwrap();
        fs::write(
            tasks_dir.join("t-open.md"),
            "---\nid: t-open\ntitle: Open task\nstatus: open\n---\nbody\n",
        )
        .unwrap();
        fs::write(
            tasks_dir.join("t-done.md"),
            "---\nid: t-done\ntitle: Done task\nstatus: done\n---\nbody\n",
        )
        .unwrap();

        let index_path = tm_dir.join("task-read-index-cloud.sqlite");
        fs::write(&index_path, b"not a valid sqlite database").unwrap();

        let lane = GitTaskLane {
            scope: TaskLaneScope::Project,
            git_dir,
            remote: None,
        };
        let filter = TaskFilter {
            include_terminal: false,
            bodies: false,
            ..TaskFilter::everything()
        };
        let records = indexed_read(
            &lane,
            "cloud",
            &filter,
            || cache_file_hashes(&tasks_dir),
            |only| {
                let ids = only.map(|ids| Arc::new(ids.clone()));
                let everything = TaskFilter {
                    ids,
                    ..TaskFilter::everything()
                };
                Ok((
                    scan_complete_matching(&tasks_dir, None, &everything)?,
                    false,
                ))
            },
        )
        .unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].id, "t-open");

        let reloaded = load_lane_read_index(
            &index_path,
            &format!("{LANE_READ_INDEX_VERSION} cloud"),
            "cloud",
            &filter,
        )
        .unwrap();
        assert_eq!(reloaded.len(), 2);
        assert!(reloaded["t-open"].record.is_some());
        assert_eq!(count_matching(&tasks_dir, &filter), 1);
        assert_eq!(count_matching(&tasks_dir, &TaskFilter::everything()), 2);
    }
}
