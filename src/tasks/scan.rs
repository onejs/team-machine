use super::*;

/// Scan every `*.md` task file in `dir`. When `project` is `Some`, every task
/// is tagged with it — the **directory is authoritative** for scope (a file
/// inside project A's task lane belongs to A no matter what its frontmatter
/// cached), which keeps the Zero `task.project` → `project` id-map
/// consistent regardless of who wrote the file. Unreadable / malformed files
/// are skipped, never fatal — one bad hand-edit can't blank the whole list.
/// `INDEX.md`/`TASKS.md` (the generated human glance file) is ignored. Modeled
/// on `local_servers::scan` / `sites::read_all`.
pub fn scan(dir: &Path, project: Option<&str>) -> Vec<TaskRecord> {
    let mut out = scan_files(dir);
    for record in &mut out {
        if project.is_some() {
            record.project = project.map(str::to_string);
        }
    }
    out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
    out
}

/// the frontmatter fields a [`TaskFilter`] reads, for counting matches
/// without parsing a full record. `id` and `title` stay required the way
/// [`parse`] requires them, so a file a full scan skips for a missing
/// identity stays skipped here too.
#[derive(Deserialize, Clone)]
pub(super) struct FilterFields {
    pub(super) id: String,
    // presence is the check; the value is unused.
    #[allow(dead_code)]
    pub(super) title: serde::de::IgnoredAny,
    #[serde(default)]
    pub(super) status: TaskStatus,
    #[serde(default)]
    pub(super) assignees: Vec<String>,
    #[serde(default)]
    pub(super) claimed_by: Option<String>,
    #[serde(default)]
    pub(super) sessions: Vec<String>,
    #[serde(default)]
    pub(super) labels: Vec<String>,
    #[serde(default)]
    pub(super) parent_id: Option<String>,
}

/// how many tasks in `dir`'s cache `filter` keeps, for the empty-list hint
/// that names matching lanes. a full [`scan`] parses every record, inserts
/// each into the parsed-task cache, and sorts; this keeps only the filter
/// fields of each file version and shards wide lanes across threads, so an
/// 18k-file lane costs a fraction of a full parse. files skipped for missing
/// fences, identity, or filter fields match [`scan`]; a file corrupt outside
/// the filter fields may count here while a full scan skips it.
pub(crate) fn count_matching(dir: &Path, filter: &TaskFilter) -> usize {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return 0,
    };
    let mut paths = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
            continue;
        }
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| matches!(name, "INDEX.md" | "TASKS.md"))
        {
            continue;
        }
        paths.push(path);
    }
    if paths.is_empty() {
        return 0;
    }
    // one worker per few hundred files, capped: tiny lanes stay single
    // threaded while wide lanes stop serializing behind one yaml parser.
    let workers = paths.len().div_ceil(500).clamp(1, 8);
    let chunk = paths.len().div_ceil(workers);
    std::thread::scope(|scope| {
        paths
            .chunks(chunk)
            .map(|paths| {
                scope.spawn(move || {
                    let mut count = 0;
                    for path in paths {
                        let Some(fields) = filter_fields(path) else {
                            continue;
                        };
                        if filter.keep_fields(
                            fields.status,
                            &fields.assignees,
                            fields.claimed_by.as_deref(),
                            &fields.labels,
                            fields.parent_id.as_deref(),
                            &fields.sessions,
                        ) {
                            count += 1;
                        }
                    }
                    count
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|handle| handle.join().unwrap_or(0))
            .sum()
    })
}

/// a task file's [`FilterFields`], parsed once per file version: every empty
/// listing counts every other lane, and those files rarely change between
/// listings.
pub(super) fn filter_fields(path: &Path) -> Option<FilterFields> {
    type Cache = Mutex<std::collections::HashMap<PathBuf, ((u64, u128), Option<FilterFields>)>>;
    static CACHE: std::sync::LazyLock<Cache> = std::sync::LazyLock::new(Default::default);
    const MAX: usize = 131_072;
    let stamp = crate::session::file_fingerprint(path)?;
    if let Some((seen, fields)) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(path)
        && *seen == stamp
    {
        return fields.clone();
    }
    let content = fs::read_to_string(path).ok()?;
    let fields = split_frontmatter(&content)
        .ok()
        .and_then(|(yaml, _)| serde_yaml::from_str::<FilterFields>(&yaml).ok())
        .filter(|fields| !fields.id.trim().is_empty());
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= MAX {
        cache.clear();
    }
    cache.insert(path.to_path_buf(), (stamp, fields.clone()));
    fields
}

pub(crate) fn scan_complete(dir: &Path, project: Option<&str>) -> Result<Vec<TaskRecord>> {
    scan_complete_matching(dir, project, &TaskFilter::everything())
}

pub(crate) fn scan_complete_matching(
    dir: &Path,
    project: Option<&str>,
    filter: &TaskFilter,
) -> Result<Vec<TaskRecord>> {
    let mut out: Vec<_> = scan_complete_shared(dir, filter)?
        .into_iter()
        .map(Arc::unwrap_or_clone)
        .collect();
    for record in &mut out {
        if !filter.bodies {
            record.body = String::new();
        }
        if project.is_some() {
            record.project = project.map(str::to_string);
        }
    }
    out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
    Ok(out)
}

/// Read tasks from `dir` using the lane's SQLite read index when available
/// (cloud or local git lane), falling back to a full file scan otherwise.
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
        records.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
        return Ok(records);
    }
    scan_complete_matching(dir, project, filter)
}

/// Read the task subtree under `root` (and the full set of terminal task ids
/// in the lane for dependency checks) using the SQLite read index when
/// available, avoiding deserializing unrelated closed records.
pub(crate) fn scan_subtree_indexed(
    dir: &Path,
    root: &str,
    include_root: bool,
    include_terminal: bool,
) -> Result<(Vec<TaskRecord>, BTreeSet<String>)> {
    if let Some(lane) = git_lane(dir) {
        if let Some(key) = cloud_key(&lane) {
            refresh_cloud_lane(dir, &key, false);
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
    let filter = TaskFilter {
        bodies: false,
        ..TaskFilter::everything()
    };
    let records = scan_complete_matching(dir, None, &filter)?;
    Ok(select_subtree_records(
        records,
        root,
        include_root,
        include_terminal,
    ))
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
    result.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
    (result, terminal)
}

pub(crate) fn scan_complete_shared(
    dir: &Path,
    filter: &TaskFilter,
) -> Result<Vec<Arc<TaskRecord>>> {
    scan_files_listed_shared(
        dir,
        true,
        filter.ids.as_deref(),
        &Cell::new(false),
        &|task| filter.keep(task),
    )
}

/// Resolve a project lane's configured remote without mutating `.git/config`.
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
    let mut records = if crate::task_store::uses_local_authority()? {
        let mut out = Vec::new();
        crate::task_store::scan_zero_authority(Some(key), 0, false, |task| {
            let mut record = crate::task_store::VersionedTask::try_from(&task)?.record;
            if let Some(project) = project {
                record.project = Some(project.to_string());
            }
            out.push(record);
            Ok(())
        })?;
        out
    } else {
        scan_complete(dir, project)?
    };
    records.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
    Ok(records)
}

/// Every task the durable sources behind `root` hold, reading and writing
/// nothing.
///
/// [`scan`] reads the cache directory under the Git common dir, which is
/// derived: a fresh clone, a wiped `.git/team-machine/tasks`, or a checkout that
/// has never run a task command has none of it while `refs/team-machine/tasks/*`
/// holds every new task. This reads the lane's configured authority (`Zero` or
/// cloud cache when the lane is task-store backed, canonical Git refs + cache
/// when Git-backed, or plain files otherwise) without mutating durable state.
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

/// Every task the configured global lane (or machine-local global task dir)
/// holds, reading and writing nothing.
pub(crate) fn scan_durable_global() -> Result<Vec<TaskRecord>> {
    let Some((dir, lane)) = configured_global_lane()? else {
        return scan_complete(&paths::global_tasks_dir()?, None);
    };
    if let Some(key) = cloud_key(&lane) {
        return scan_cloud_durable(&dir, &key, None);
    }
    scan_durable_with_scope(lane.scope, &lane.git_dir, None, None, None, None)
}

/// [`scan_durable`] for the tasks `filter` keeps, through the lane's read
/// index.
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
    records.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
    Ok(records)
}

/// [`scan_durable`] for the named tasks only.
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

/// Fold copies of one task held by different lanes into one record per id, the
/// way a lane folds its own cache and refs. Two lanes can hold the same task
/// (a peer launch materializes the spawner's copy in the worker's project, and
/// each lane then takes its own writes); a lane's copy alone can trail the
/// release or unassignment the other recorded.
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

/// A strict complete read of one task cache directory, kept so a fallback
/// merge does not list the directory again. It holds every cached task that
/// mentions the owner; any other task's cache copy is read by path when a ref
/// makes it a candidate.
pub(crate) struct CacheSnapshot {
    pub(super) owner: String,
    pub(super) mentioned: Vec<Arc<TaskRecord>>,
}

/// Whether `record` names `owner` as assignee, current claimant or a decoded
/// historical claimant.
pub(super) fn mentions_owner(record: &TaskRecord, owner: &str) -> bool {
    record.claimed_by.as_deref() == Some(owner)
        || record.assignees.iter().any(|id| id == owner)
        || record
            .field_marks
            .keys()
            .filter_map(|key| ClaimState::decode(key))
            .any(|state| state.holder.as_deref() == Some(owner))
}

/// [`scan_durable_for_owner`]; with a `snapshot`, the cache copies come from it
/// instead of a second directory listing. The snapshot predates the ref reads
/// below, the same order as the listing it replaces: a task write publishes its
/// cache file before its ref, so a write the snapshot missed was still in flight
/// when the census began.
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
    // `remote: None` deliberately: resolving the configured task remote
    // writes `remote.<name>.fetch` and `team-machine.tasksRemote` back into git
    // config. already-fetched tracking refs are observations we can read
    // without running reconciliation or changing that configuration.
    let lane = GitTaskLane {
        scope,
        git_dir: git_dir.to_path_buf(),
        remote: None,
    };
    let cache_dir = lane_cache_dir(&lane);
    let from_snapshot = snapshot.is_some();
    let mut cache = match snapshot {
        Some(snapshot) => {
            anyhow::ensure!(
                only.is_none() && owner == Some(snapshot.owner.as_str()),
                "cache snapshot does not match its census"
            );
            snapshot.mentioned
        }
        None => scan_files_listed_shared(&cache_dir, true, only, &Cell::new(false), &|_| true)?,
    };
    // this lane's refs hold the claims it last accepted; the cache fold must
    // not re-pick another lineage's owner over them.
    let read_refs = |prefix: &str| {
        let gaps = Cell::new(false);
        let refs = listed_task_refs(&lane, prefix, true, only, &gaps)?;
        shared_records_for_refs(&lane, refs, true, &gaps)
    };
    let local = read_refs(lane.task_prefix())?;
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
    let mut remote = Vec::new();
    for prefix in prefixes {
        remote.extend(read_refs(&prefix)?);
    }
    // A merge can revive a historical claim, or combine an assignment with
    // another copy's status. Keep every copy of any task that mentions the
    // owner, including in claim history, then fold those copies normally.
    // All inputs were read strictly before filtering, including unowned tasks.
    let candidates = owner.map(|owner| {
        cache
            .iter()
            .chain(local.iter().chain(&remote).map(|(_, record, _)| record))
            .filter(|record| mentions_owner(record, owner))
            .map(|record| record.id.clone())
            .collect::<BTreeSet<_>>()
    });
    if from_snapshot {
        // a ref copy can name the owner where its cache copy does not, and
        // the merge needs both: read those cache files by path.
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
    out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
    Ok(out)
}

// ===========================================================================
// filtered lane reads through the lane's read index
// ===========================================================================

/// Which tasks a read keeps. One definition for the listing and the finish
/// guard, applied to merged records and to the index's summaries alike.
#[derive(Clone)]
pub(crate) struct TaskFilter {
    /// only this status; `include_terminal` is moot when set.
    pub status: Option<TaskStatus>,
    /// done and canceled tasks are hidden unless asked for.
    pub include_terminal: bool,
    /// equivalent names to match, such as a run id and its durable slug.
    pub assignees: Vec<String>,
    /// also read open, unclaimed tasks linked to this session for release checks.
    pub released_by: Option<String>,
    /// every one of these labels.
    pub labels: Vec<String>,
    /// only direct children of any of these tasks, when set.
    pub parent_ids: Vec<String>,
    /// whether each kept task must carry its body. A read without bodies may
    /// answer unchanged tasks from the lane read index instead of merging them.
    pub bodies: bool,
    /// only these task ids, read by id instead of listing the lane.
    pub ids: Option<Arc<BTreeSet<String>>>,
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
        }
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

    pub(super) fn keep_fields(
        &self,
        status: TaskStatus,
        assignees: &[String],
        claimed_by: Option<&str>,
        labels: &[String],
        parent_id: Option<&str>,
        sessions: &[String],
    ) -> bool {
        if !self.parent_ids.is_empty()
            && !self
                .parent_ids
                .iter()
                .any(|wanted| parent_id == Some(wanted.as_str()))
        {
            return false;
        }
        if !self.labels.iter().all(|label| labels.contains(label)) {
            return false;
        }
        match self.status {
            Some(wanted) if status != wanted => return false,
            None if !self.include_terminal && status.is_terminal() => return false,
            _ => {}
        }
        (self.assignees.is_empty() && self.released_by.is_none())
            || self
                .assignees
                .iter()
                .any(|who| assignees.contains(who) || claimed_by == Some(who.as_str()))
            || (claimed_by.is_none()
                && !status.is_terminal()
                && self
                    .released_by
                    .as_ref()
                    .is_some_and(|id| sessions.contains(id)))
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
    /// hash of every input the task's merge consumed when `record` was taken.
    pub(super) inputs: u64,
    /// the merged record without its body and the other fields its
    /// serialization skips; `None` for a task whose inputs held no readable
    /// record.
    pub(super) record: Option<TaskRecord>,
}

/// A lane's merged tasks, recorded with the inputs each record came from.
/// A full lane read costs a read and a parse of every cache file and ref blob,
/// and a one-shot command cannot keep a warm parse cache. A record is only
/// trusted while its task's inputs hash the same, and the hashes are taken
/// from the live lane on every read (one stat per cache file, one ref listing
/// per ref prefix, one tree listing per archive), so a ref another machine
/// published and this one fetched, a cache write, or an archive move shows up
/// as a changed hash and the task is merged again. The store is derived and
/// any reader may rewrite it; a lost update only costs the next reader work.
/// A changed task rewrites only its own rows.
pub(super) const LANE_READ_INDEX_VERSION: &str = "6";

/// how many stale tasks one merge covers before the index is saved.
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
    // the stamp and both record tables must come from the same snapshot.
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

pub(super) fn open_lane_index_writer(path: &Path) -> rusqlite::Result<rusqlite::Connection> {
    lane_read_phase(LaneReadPhase::OpeningIndexWriter);
    let connection = rusqlite::Connection::open(path)?;
    lane_read_phase(LaneReadPhase::SettingIndexJournalMode);
    // cache updates are optional. another writer can save its own snapshot
    // while this reader answers from the live lane.
    connection.busy_timeout(Duration::ZERO)?;
    let mode: String = connection.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
    if mode != "wal" {
        connection.pragma_update(None, "journal_mode", "WAL")?;
    }
    connection.pragma_update(None, "synchronous", "NORMAL")?;
    Ok(connection)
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
        // backfill the lookup without remerging every unchanged git blob.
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

/// write the rows for `changed` and drop the rows for `removed`.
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
    let _ = write(connection);
}

/// per task id, a hash of everything a merged read of the lane consumes for
/// it: its cache file's live identity, every local and remote-tracking ref
/// with its object id, and its entry in every task archive.
pub(super) fn lane_input_hashes(dir: &Path, lane: &GitTaskLane) -> Result<BTreeMap<String, u64>> {
    use std::hash::{Hash, Hasher};
    let mut parts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    // the stamped listing restats nothing while the directory is quiet and
    // unchanged; cache files land by rename, which moves the directory stamp.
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

/// The merged tasks of a lane that `filter` keeps. `read` merges the lane's
/// inputs for the given tasks (all when `None`) and says whether it had to
/// skip an input it could not read. Tasks whose input hash differs from the
/// index are merged and recorded; the recorded records then name the tasks
/// that can match. A read that needs no bodies answers from them; one that
/// needs bodies merges only the matches again. Cost follows what is asked for
/// and what changed, not the size of the lane. Any trouble with the index
/// falls back to merging the whole lane.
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
    let mut meta = load_lane_entry_meta(&path, &stamp, reader).unwrap_or_default();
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
    let mut loaded =
        load_lane_records_by_ids(&path, &stamp, &open_ids, &closed_ids).unwrap_or_default();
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
    out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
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
    // with bodies, every task is merged anyway, so the index adds nothing.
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
    let mut entries = load_lane_read_index(&path, &stamp, reader, filter).unwrap_or_default();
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
    // a cold or long-stale lane merges in chunks and records each one, so a
    // bounded caller that abandons the read (finish waits 20s per lane) still
    // leaves the merged chunks behind and its next attempt resumes from them.
    let stale_ids: Vec<&String> = stale.iter().collect();
    for chunk in stale_ids.chunks(INDEX_MERGE_CHUNK) {
        lane_read_phase(LaneReadPhase::MergingStaleTasks);
        let ids: BTreeSet<String> = chunk.iter().map(|id| (*id).clone()).collect();
        let (records, gap) = read(Some(&ids))?;
        if gap {
            // a skipped input would read as "no such task" in the index.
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
        // an unchanged task merges to the record the index already holds.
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

// ===========================================================================
// mutations — create / apply patch / claim / link (used by CLI + REST)
// ===========================================================================
