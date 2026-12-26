use super::*;

/// The value pattern `git config --unset-all` matches task mappings by.
pub(super) const TASK_FETCH_REFSPEC_PATTERN: &str = "refs/team-machine/(tasks/|task-archive)";

pub(crate) fn is_task_fetch_refspec(value: &str) -> bool {
    value.contains(TASK_REF_PREFIX) || value.contains(TASK_ARCHIVE_REF)
}

pub(crate) fn task_fetch_refspec(remote: &str) -> String {
    format!("{TASK_REF_PREFIX}*:{TASK_REMOTE_REF_PREFIX}{remote}/tasks/*")
}

/// Owned tracking ref for the notes lane. Ordinary fetch never touches it;
/// the lane fetches here explicitly and merges into [`NOTES_REF`].
pub(crate) fn notes_tracking_ref(remote: &str) -> String {
    format!("{TASK_REMOTE_REF_PREFIX}{remote}/{NOTES_TRACKING_SUFFIX}")
}

/// the notes ref only this machine pushes: one shared ref took a push from every host and a loaded host lost its lease on it pass after pass, so each host publishes the union it holds to its own ref and merges the rest.
pub(super) fn notes_shard(remote: &str) -> Result<(String, String)> {
    let machine =
        crate::machine::this_machine_id().context("notes sync needs this machine's identity")?;
    anyhow::ensure!(
        !machine.is_empty()
            && machine
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'),
        "machine id `{machine}` cannot name a notes ref"
    );
    Ok((
        format!("{NOTES_REF}-{machine}"),
        format!("{}-{machine}", notes_tracking_ref(remote)),
    ))
}

/// Explicit notes fetch into owned tracking, covering every machine's notes
/// ref. The wildcard succeeds before the first remote notes exist, so setup
/// never needs to seed an empty ref.
pub(crate) fn notes_fetch_refspec(remote: &str) -> String {
    format!("{NOTES_REF}*:{TASK_REMOTE_REF_PREFIX}{remote}/{NOTES_TRACKING_SUFFIX}*")
}

/// a direct notes mapping into a writable notes ref, the managed refspec an older setup installed in ordinary fetch. both [`NOTES_REF`] and the pre-rename [`LEGACY_NOTES_REF`] count: the legacy mapping fails every fetch once the remote ref is gone. tracking mappings (dest under [`TASK_REMOTE_REF_PREFIX`]) and foreign notes refs are left alone.
pub(crate) fn is_notes_fetch_refspec(value: &str) -> bool {
    let bare = value.strip_prefix('+').unwrap_or(value);
    matches!(bare.split_once(':'), Some((_, dst)) if dst == NOTES_REF || dst == LEGACY_NOTES_REF)
}

pub(crate) fn is_notes_push_refspec(value: &str) -> bool {
    let bare = value.strip_prefix('+').unwrap_or(value);
    match bare.split_once(':') {
        Some((src, dst)) => src == NOTES_REF || dst == NOTES_REF,
        None => bare == NOTES_REF,
    }
}

/// Value patterns matching only the managed direct notes mappings, never
/// tracking (whose dest is under `refs/team-machine/remotes/`) and never
/// branch or foreign refspecs.
pub(super) const NOTES_DIRECT_REFSPEC_PATTERN: &str =
    "refs/notes/team-machine:refs/notes/team-machine";
pub(super) const LEGACY_NOTES_DIRECT_REFSPEC_PATTERN: &str =
    "refs/notes/agentbus:refs/notes/agentbus";

/// Drop managed direct notes mappings from `remote.<remote>.fetch`, leaving
/// every other refspec. Reports whether any were present.
pub(crate) fn remove_notes_fetch_refspecs(repo: &Path, remote: &str) -> bool {
    let key = format!("remote.{remote}.fetch");
    let fetches = git_stdout_worktree(repo, &["config", "--get-all", &key]).unwrap_or_default();
    if !fetches.lines().any(is_notes_fetch_refspec) {
        return false;
    }
    for pattern in [
        NOTES_DIRECT_REFSPEC_PATTERN,
        LEGACY_NOTES_DIRECT_REFSPEC_PATTERN,
    ] {
        let _ = git_worktree_output(repo, &["config", "--unset-all", &key, pattern]);
    }
    true
}

/// Drop managed direct notes mappings from `remote.<remote>.push`, restoring
/// `push.default` when the only remaining push is the `HEAD` setup added to
/// preserve branch pushing. Leaves user push refspecs alone.
pub(crate) fn remove_managed_notes_push(repo: &Path, remote: &str) -> bool {
    let key = format!("remote.{remote}.push");
    let pushes = git_stdout_worktree(repo, &["config", "--get-all", &key]).unwrap_or_default();
    if !pushes.lines().any(is_notes_push_refspec) {
        return false;
    }
    let _ = git_worktree_output(
        repo,
        &["config", "--unset-all", &key, NOTES_DIRECT_REFSPEC_PATTERN],
    );
    // setup added `HEAD` only to keep branch pushing alongside its explicit
    // notes push; with notes gone the original push.default returns.
    let remaining = git_stdout_worktree(repo, &["config", "--get-all", &key]).unwrap_or_default();
    if remaining.lines().collect::<Vec<_>>() == ["HEAD"] {
        let _ = git_worktree_output(repo, &["config", "--unset-all", &key, "^HEAD$"]);
    }
    true
}

pub(super) fn archive_ref_for_prefix(prefix: &str) -> String {
    if prefix == TASK_REF_PREFIX {
        TASK_ARCHIVE_REF.to_string()
    } else if prefix == GLOBAL_TASK_REF_PREFIX {
        GLOBAL_TASK_ARCHIVE_REF.to_string()
    } else if let Some(prefix) = prefix.strip_suffix("/global-tasks/") {
        format!("{prefix}/global-task-archive")
    } else {
        format!("{}task-archive", prefix.trim_end_matches("tasks/"))
    }
}

pub(super) fn archive_entries(
    lane: &GitTaskLane,
    archive_ref: &str,
) -> Result<BTreeMap<String, String>> {
    let Some(oid) = git_stdout(lane, &["rev-parse", "--verify", archive_ref])? else {
        return Ok(BTreeMap::new());
    };
    Ok(Arc::unwrap_or_clone(archive_listing(
        lane,
        archive_ref,
        &oid,
    )?))
}

/// The entries of the archive commit `oid` that `archive_ref` names.
pub(super) fn archive_listing(
    lane: &GitTaskLane,
    archive_ref: &str,
    oid: &str,
) -> Result<Arc<BTreeMap<String, String>>> {
    type Listings =
        Mutex<std::collections::HashMap<PathBuf, (String, Arc<BTreeMap<String, String>>)>>;
    static LISTINGS: std::sync::LazyLock<Listings> = std::sync::LazyLock::new(Default::default);
    // an archive commit names an immutable tree and a large archive costs a second to list, so the listing is cached beside the read index per archive ref and trusted only while the ref points at its oid. a caller naming an archive commit directly shares one slot: a file per commit grew by hundreds of megabytes per repository.
    let slot = if archive_ref.starts_with("refs/") {
        archive_ref.replace('/', "_")
    } else {
        "commit".to_string()
    };
    let cache_path = lane
        .git_dir
        .join("team-machine")
        .join(format!("task-archive-listing-{slot}.json"));
    if let Some((cached_oid, entries)) = LISTINGS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&cache_path)
        && cached_oid == oid
    {
        return Ok(Arc::clone(entries));
    }
    let remember = |entries: BTreeMap<String, String>| {
        let entries = Arc::new(entries);
        let mut listings = LISTINGS.lock().unwrap_or_else(|e| e.into_inner());
        if listings.len() >= 256 {
            listings.clear();
        }
        listings.insert(cache_path.clone(), (oid.to_string(), Arc::clone(&entries)));
        entries
    };
    if let Some((cached_oid, entries)) = fs::read(&cache_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<(String, BTreeMap<String, String>)>(&bytes).ok())
        && cached_oid == oid
    {
        return Ok(remember(entries));
    }
    let output = git_output(lane, &["ls-tree", oid])?;
    if !output.status.success() {
        bail!(
            "cannot read task archive {archive_ref}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let mut entries = BTreeMap::new();
    for line in String::from_utf8(output.stdout)?.lines() {
        let (metadata, name) = line
            .split_once('\t')
            .context("invalid task archive entry")?;
        let id = name
            .strip_suffix(".md")
            .context("invalid task archive filename")?;
        paths::validate_task_id(id)?;
        let mut fields = metadata.split_whitespace();
        if fields.next() != Some("100644") || fields.next() != Some("blob") {
            bail!("task archive entry {name} is not a regular blob");
        }
        entries.insert(
            id.to_string(),
            fields
                .next()
                .context("missing archive blob id")?
                .to_string(),
        );
    }
    // a lost update only costs the next reader a listing.
    let staged = cache_path.with_extension(format!(
        "json.{}.{:x}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let written = serde_json::to_vec(&(&oid, &entries))
        .ok()
        .is_some_and(|bytes| fs::write(&staged, bytes).is_ok());
    if !written || fs::rename(&staged, &cache_path).is_err() {
        let _ = fs::remove_file(staged);
    }
    Ok(remember(entries))
}

/// moves terminal records into the archive tree. lock-free: cache files are atomic whole-file reads, blobs are content-addressed, and the install is one guarded transaction, so a concurrent writer fails it (the caller retries) instead of being overwritten.
pub(super) fn compact_task_storage(dir: &Path, lane: &GitTaskLane) -> Result<()> {
    // only a record with an individual ref, or whose terminal state disagrees with the archive, can change it; the rest sit at their fixed point, and rereading the archive tree for thousands of them made every compaction cost minutes.
    let with_ref = task_ref_oids(lane)?;
    let archived = archive_entries(lane, lane.archive_ref())?;
    let mut record_ids: Vec<String> = scan_files_listed_cached(dir, false, &Cell::new(false))?
        .into_iter()
        .filter_map(|(_, _, cached)| {
            let id = cached.id();
            (with_ref.contains_key(id)
                || cached.status().is_terminal() != archived.contains_key(id))
            .then(|| id.to_string())
        })
        .collect();
    let mut quarantined = Vec::new();
    let refs_lock = record_ids
        .iter()
        .any(|id| merge_lock_path(lane, id).exists())
        .then(|| lock_task_refs(lane, "local-refs").ok())
        .flatten();
    record_ids.retain(|id| {
        let lock = merge_lock_path(lane, id);
        if !lock.exists() {
            return true;
        }
        if let Some(refs_lock) = &refs_lock
            && crate::task_ref_locks::remove_if_writer_dead(&lane.git_dir, &lock, refs_lock)
        {
            return true;
        }
        quarantined.push(quarantine_entry(lane, id, &lock));
        false
    });
    drop(refs_lock);
    for batch in record_ids.chunks(64) {
        let updates = batch
            .iter()
            .map(|id| load_record(dir, id))
            .collect::<Result<Vec<_>>>()?;
        update_task_storage(lane, &updates, true)?;
    }
    if !quarantined.is_empty() {
        bail!(
            "compaction skipped {} locked ref(s): {}",
            quarantined.len(),
            quarantined.join("; ")
        );
    }
    Ok(())
}

/// serializes task ref writers in the common git directory, across worktrees and both task scopes. never acquire a cache/task lock while holding it. network/tracking writers use a separate lock so fetch cannot block a foreground local publication.
pub(super) fn lock_task_refs(lane: &GitTaskLane, kind: &str) -> Result<TaskFileLock> {
    #[cfg(test)]
    if kind == "local-refs"
        && let Some(observe) = tests::BEFORE_LOCAL_REF_LOCK.with(Cell::take)
    {
        observe();
    }
    lock_task_file_timeout(
        &lane.git_dir.join("team-machine"),
        kind,
        TASK_GIT_LOCAL_TIMEOUT,
    )
    .map_err(|error| {
        if let Some(deadline) = WRITE_DEADLINE
            .get()
            .filter(|deadline| Instant::now() >= deadline.at)
        {
            git_timeout(format!("task {kind} admission"), deadline.budget)
        } else {
            error
        }
    })
}

/// ordinary writes change only individual refs; explicit compaction moves records and the archive together in one transaction. serialize local writers before reading the snapshot, without a cache/task lock; expected-old checks and bounded rebuilds handle independent git writers.
pub(super) fn update_task_storage(
    lane: &GitTaskLane,
    updates: &[TaskRecord],
    compact: bool,
) -> Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    let refs_lock = lock_task_refs(lane, "local-refs")?;
    // a stalled read must not hold foreground writers out for its full kill bound.
    let _bounded = LockedReads::begin();
    let mut attempts = 0;
    loop {
        attempts += 1;
        match update_task_storage_once(lane, updates, compact) {
            Ok(()) => return Ok(()),
            // a wedged disk fails fast: rebuilding would time out the same way.
            Err(error) if attempts < REF_TRANSACTION_ATTEMPTS && !is_git_timeout(&error) => {
                // a crashed writer's lock never clears itself; remove it only
                // when provably abandoned, then retry at once.
                let text = format!("{error:#}");
                if !crate::task_ref_locks::recover(&lane.git_dir, &text)
                    && !crate::task_ref_locks::recover_dead_writer(&lane.git_dir, &text, &refs_lock)
                {
                    ref_transaction_backoff(attempts);
                }
                continue;
            }
            Err(error) => {
                let holder =
                    crate::task_ref_locks::holder_report(&lane.git_dir, &format!("{error:#}"));
                return Err(error).with_context(|| {
                    format!(
                        "task ref transaction failed after {attempts} attempts{}",
                        holder.map(|h| format!(" ({h})")).unwrap_or_default()
                    )
                });
            }
        }
    }
}

pub(super) fn task_ref_snapshot(
    lane: &GitTaskLane,
    targets: &[String],
) -> Result<BTreeMap<String, String>> {
    // task refs are scanned by prefix and filtered here: a lane with tens of
    // thousands of tasks overflows the argument list when each is named.
    let wanted: BTreeSet<&str> = targets.iter().map(String::as_str).collect();
    let mut args = vec![
        "for-each-ref",
        "--format=%(refname) %(objectname)",
        lane.archive_ref(),
    ];
    if targets
        .iter()
        .any(|target| target.starts_with(lane.task_prefix()))
    {
        args.push(lane.task_prefix());
    }
    args.extend(
        targets
            .iter()
            .map(String::as_str)
            .filter(|target| !target.starts_with(lane.task_prefix())),
    );
    let output = git_output(lane, &args)?;
    if !output.status.success() {
        bail!(
            "cannot snapshot task refs: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let mut refs = BTreeMap::new();
    for line in String::from_utf8(output.stdout)?.lines() {
        let (name, oid) = line.split_once(' ').context("invalid task ref snapshot")?;
        if name == lane.archive_ref() || wanted.contains(name) {
            refs.insert(name.to_string(), oid.to_string());
        }
    }
    Ok(refs)
}

pub(super) fn update_task_storage_once(
    lane: &GitTaskLane,
    updates: &[TaskRecord],
    compact: bool,
) -> Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    // one snapshot supplies every expected-old, including absent refs. the
    // transaction still checks each value after all merges and object writes.
    let targets: Vec<_> = updates
        .iter()
        .map(|record| format!("{}{}", lane.task_prefix(), record.id))
        .collect();
    let refs = task_ref_snapshot(lane, &targets)?;
    let old = refs.get(lane.archive_ref()).cloned();
    // compaction guards this exact tree. ordinary writes overlay it without
    // changing it; durable reads merge the archive and individual task refs.
    let mut entries = match old
        .as_ref()
        .filter(|_| compact || targets.iter().any(|target| !refs.contains_key(target)))
    {
        Some(oid) => archive_entries(lane, oid)?,
        None => BTreeMap::new(),
    };
    let before = entries.clone();
    let live_refs = updates
        .iter()
        .zip(&targets)
        .flat_map(|(record, target)| {
            let current = refs.get(target);
            let archived = (compact || current.is_none())
                .then(|| entries.get(&record.id))
                .flatten();
            current
                .into_iter()
                .chain(archived)
                .map(move |oid| (record.id.clone(), oid.clone()))
        })
        .collect();
    let live_records = records_for_refs(lane, live_refs, true)?
        .into_iter()
        .map(|(_, record, oid)| (oid, record))
        .collect::<BTreeMap<_, _>>();
    let cache_dir = lane_cache_dir(lane);
    let mut merged_updates = Vec::with_capacity(updates.len());
    for (record, target) in updates.iter().zip(&targets) {
        let current = refs.get(target);
        let archived = (compact || current.is_none())
            .then(|| entries.get(&record.id))
            .flatten();
        let mut merged = record.clone();
        for oid in current.into_iter().chain(archived) {
            merged = merge_records(
                merged,
                live_records
                    .get(oid)
                    .context("missing task snapshot object")?
                    .clone(),
            );
        }
        if paths::task_record_path(&cache_dir, &record.id)?.try_exists()? {
            merged = merge_records(merged, load_record(&cache_dir, &record.id)?);
        }
        // pin the writer's decided claim after every live/cache fold, before
        // the batch hashes the immutable merged payloads.
        pin_claim(&mut merged, record);
        merged_updates.push(merged);
    }
    let oids = hash_task_blobs(lane, &merged_updates)?;
    let oid_len = oids[0].len();
    let mut transaction = String::from("start\n");
    for ((record, oid), task_ref) in merged_updates.iter().zip(oids).zip(targets) {
        let current = refs.get(&task_ref);
        if compact && record.status.is_terminal() {
            entries.insert(record.id.clone(), oid.clone());
            if let Some(current) = current {
                transaction.push_str(&format!("delete {task_ref} {current}\n"));
            }
        } else {
            if compact {
                entries.remove(&record.id);
            }
            if current != Some(&oid) {
                transaction.push_str(&format!(
                    "update {task_ref} {oid} {}\n",
                    current.cloned().unwrap_or_else(|| "0".repeat(oid.len()))
                ));
            }
        }
    }
    if entries != before {
        let tree = entries
            .iter()
            .map(|(id, oid)| format!("100644 blob {oid}\t{id}.md\n"))
            .collect::<String>();
        let oid = git_input(lane, &["mktree"], tree.as_bytes())?;
        transaction.push_str(&format!(
            "update {} {oid} {}\n",
            lane.archive_ref(),
            old.unwrap_or_else(|| "0".repeat(oid.len()))
        ));
    } else if compact {
        // verify takes an exclusive git lock, so only archive writers use
        // it. an overlay's expected-old task ref arbitrates compaction;
        // a concurrent archive edit remains durable in the unchanged tree.
        transaction.push_str(&format!(
            "verify {} {}\n",
            lane.archive_ref(),
            old.unwrap_or_else(|| "0".repeat(oid_len))
        ));
    }
    transaction.push_str("prepare\ncommit\n");
    git_input(lane, &["update-ref", "--stdin"], transaction.as_bytes())?;
    Ok(())
}

/// fast lane setup for commands: marker, local merge, detached sync trigger. fetching and pushing run in the detached worker, so a stalled remote cannot slow a command.
pub(super) fn prepare_git_lane(dir: &Path, lane: &GitTaskLane) -> Result<()> {
    prepare_git_lane_checked(dir, lane, |_| Ok(()))
}

/// `before_reconcile` runs only when a merge will rewrite the cache, so a
/// caller can inspect the cache first without paying for it on a converged lane.
pub(super) fn prepare_git_lane_checked(
    dir: &Path,
    lane: &GitTaskLane,
    before_reconcile: impl FnOnce(Option<&LaneInputs>) -> Result<()>,
) -> Result<()> {
    ensure_lane_marker(dir, lane)?;
    if let Some(key) = cloud_key(lane) {
        refresh_cloud_lane(dir, &key, false);
        return Ok(());
    }
    // only the mirror records convergence, so after the lane moves every reader redid the same merge until the next mirror pass (two stops landing together each spent seconds of cpu). one reader at a time per lane merges, and the next starts from the inputs that merge began with. a post-merge fingerprint cannot stand in for that baseline: a write landing between the merge's reads and the fingerprint would look merged.
    let gate = reader_gate(dir);
    let _turn = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let snapshot = lane_inputs(dir, lane);
    let inputs = snapshot.as_ref().map(LaneInputs::fingerprint);
    if inputs.is_some() && converged_inputs(dir) == inputs {
        trigger_lane_sync(lane, &[]);
        return Ok(());
    }
    before_reconcile(snapshot.as_ref())?;
    let scope = snapshot.as_ref().and_then(|now| {
        let seen = reader_baselines().lock().ok()?.get(dir).cloned();
        now.changed_since(&seen.or_else(|| converged_baseline(dir))?, lane)
    });
    let merge = reconcile_local_scoped(dir, lane, scope.as_ref())?;
    // a pass that skipped an input or a locked ref leaves no baseline: only a full
    // pass can pick the skipped task up.
    if let Ok(mut seen) = reader_baselines().lock() {
        match snapshot {
            Some(snapshot) if !merge.read_gap && merge.quarantined.is_empty() => {
                seen.insert(dir.to_path_buf(), snapshot);
            }
            _ => {
                seen.remove(dir);
            }
        }
    }
    trigger_lane_sync(lane, &merge.changed);
    Ok(())
}

pub(super) fn reader_gate(dir: &Path) -> std::sync::Arc<Mutex<()>> {
    static GATES: OnceLock<Mutex<std::collections::HashMap<PathBuf, std::sync::Arc<Mutex<()>>>>> =
        OnceLock::new();
    let mut gates = GATES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    gates.entry(dir.to_path_buf()).or_default().clone()
}

/// the inputs this process's last clean reader merge began with, per lane.
pub(super) fn reader_baselines() -> &'static Mutex<std::collections::HashMap<PathBuf, LaneInputs>> {
    static BASELINES: OnceLock<Mutex<std::collections::HashMap<PathBuf, LaneInputs>>> =
        OnceLock::new();
    BASELINES.get_or_init(Default::default)
}

pub(super) fn git_lane(dir: &Path) -> Option<GitTaskLane> {
    let bytes = fs::read(dir.join(GIT_LANE_MARKER)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(super) fn cloud_key(lane: &GitTaskLane) -> Option<String> {
    crate::task_store::cloud_lane_key(
        &lane.git_dir,
        lane.remote.as_deref(),
        matches!(lane.scope, TaskLaneScope::Global),
    )
}

pub(crate) fn cloud_lane(dir: &Path) -> Option<String> {
    cloud_key(&git_lane(dir)?)
}

pub(super) fn writable_task_lane(dir: &Path) -> Result<Option<GitTaskLane>> {
    let lane = git_lane_for_write(dir)?;
    if let Some(lane) = &lane {
        let engine = crate::config_engine::runtime_global_engine()?;
        let paused = &engine.tasks.read_only_lanes;
        if !paused.is_empty()
            && let Some(key) = crate::task_store::lane_key(
                &lane.git_dir,
                lane.remote.as_deref(),
                lane.scope == TaskLaneScope::Global,
            )
        {
            anyhow::ensure!(
                !paused.contains(&key),
                "task lane `{key}` is read-only during migration"
            );
        }
    }
    Ok(lane)
}

/// whether this process holds most of `dir`'s files parsed, as the daemon does. one that has read only a few
/// would open every other file to answer from here. a sample of the listing tells them apart.
pub(super) fn has_warm_task_cache(dir: &Path) -> bool {
    let listed = listing_cache()
        .lock()
        .ok()
        .and_then(|cache| cache.get(dir).map(|listing| Arc::clone(&listing.files)));
    listed.is_some_and(|files| {
        PARSED_TASKS.read().ok().is_some_and(|parsed| {
            let sample = files.len().min(64);
            let held = files
                .values()
                .take(sample)
                .filter(|file| parsed.contains_key(file.path.as_os_str()))
                .count();
            held * 2 > sample
        })
    })
}

pub(super) fn cloud_records_for_read(
    dir: &Path,
    lane: &GitTaskLane,
    key: &str,
    project: Option<&str>,
    filter: &TaskFilter,
) -> Result<Vec<TaskRecord>> {
    refresh_cloud_lane(dir, key, false);
    // a daemon already holds the directory listing and parsed task summaries in memory; non-terminal reads skip both the sqlite index and every unchanged terminal file on disk.
    // a search reads the files' text, which the index does not hold.
    if !filter.words.is_empty()
        || (!filter.include_terminal
            && filter.status.is_none_or(|status| !status.is_terminal())
            && has_warm_task_cache(dir))
    {
        return scan_complete_matching(dir, project, filter);
    }
    // a one-shot command parses no cache file twice only through the index: a cloud lane holds tens of thousands of files and a cold full scan outlasted finish's lane-read bound.
    let mut records = indexed_read(
        lane,
        "cloud",
        filter,
        || cache_file_hashes(dir),
        |only| {
            let ids = only.map(|ids| Arc::new(ids.clone()));
            let everything = TaskFilter {
                ids,
                ..TaskFilter::everything()
            };
            Ok((scan_complete_matching(dir, project, &everything)?, false))
        },
    )?;
    records.sort_by(TaskRecord::cmp_newest_first);
    Ok(records)
}

/// per task id, a hash of its cache file's live identity: everything a cloud
/// lane read consumes.
pub(super) fn cache_file_hashes(dir: &Path) -> Result<BTreeMap<String, u64>> {
    use std::hash::{Hash, Hasher};
    let mut out = BTreeMap::new();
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
                let fingerprint = file
                    .fingerprint
                    .with_context(|| format!("inspect task file {}", file.path.display()))?;
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                fingerprint.hash(&mut hasher);
                out.insert(id.to_string(), hasher.finish());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("read task directory"),
    }
    Ok(out)
}

/// the mirror refreshes before publishing; commands read the current cache while it catches up.
pub(super) fn refresh_cloud_lane(dir: &Path, key: &str, wait: bool) {
    if !crate::task_store::refresh_due(dir) {
        return;
    }
    let turn = match try_lock_task_file(dir, "cloud-refresh") {
        Ok(Some(turn)) if crate::task_store::refresh_due(dir) => turn,
        Ok(_) => return,
        Err(error) => {
            tracing::warn!(lane = key, "could not lock cloud task refresh: {error:#}");
            return;
        }
    };
    let dir = dir.to_path_buf();
    let key = key.to_owned();
    let refresh = move || {
        let _turn = turn;
        let mut updated = Vec::new();
        if let Err(error) = crate::task_store::refresh(
            &dir,
            &key,
            |task| {
                if cache_cloud_fleet_task(&dir, task)? && task.version != 0 {
                    updated.push((task.id.clone(), task.version));
                }
                Ok(())
            },
            |started, seen| reconcile_stale_cloud_cache(&dir, &key, started, seen),
        ) {
            tracing::warn!(lane = key, "cloud task refresh failed: {error:#}");
        }
        evict_moved_cloud_copies(&dir, &key, &updated);
    };
    if wait {
        refresh();
    } else if let Err(error) = std::thread::Builder::new()
        .name("tm-cloud-task-refresh".into())
        .spawn(refresh)
    {
        tracing::warn!("could not start cloud task refresh: {error:#}");
    }
}

/// reconciles locally-open cloud cache files absent from a full open-set scan of `key`: a task that moved to another lane is evicted from `dir` (and cached in its destination lane if configured); a task closed outside the incremental window is updated in place.
pub(super) fn reconcile_stale_cloud_cache(
    dir: &Path,
    key: &str,
    started: SystemTime,
    seen: &std::collections::HashSet<String>,
) -> Result<()> {
    reconcile_stale_cloud_cache_with(dir, key, started, seen, crate::task_store::get)
}

pub(super) fn reconcile_stale_cloud_cache_with(
    dir: &Path,
    key: &str,
    started: SystemTime,
    seen: &std::collections::HashSet<String>,
    mut fetch: impl FnMut(&str) -> Result<Option<crate::fleet::FleetTask>>,
) -> Result<()> {
    let warm_in_memory = listing_cache()
        .lock()
        .is_ok_and(|cache| cache.contains_key(dir));
    let open_ids: Vec<String> = if let Some(lane) = git_lane(dir).filter(|_| !warm_in_memory) {
        let open_filter = TaskFilter {
            include_terminal: false,
            bodies: false,
            ..TaskFilter::everything()
        };
        indexed_read(
            &lane,
            "cloud",
            &open_filter,
            || cache_file_hashes(dir),
            |only| {
                let ids = only.map(|ids| Arc::new(ids.clone()));
                let everything = TaskFilter {
                    ids,
                    ..TaskFilter::everything()
                };
                Ok((scan_complete_matching(dir, None, &everything)?, false))
            },
        )?
        .into_iter()
        .map(|record| record.id)
        .collect()
    } else {
        scan_files_listed_cached(dir, true, &Cell::new(false))?
            .into_iter()
            .filter(|(_, _, cached)| !cached.status().is_terminal())
            .map(|(_, _, cached)| cached.id().to_string())
            .collect()
    };
    for id in open_ids {
        if seen.contains(&id) {
            continue;
        }
        let path = paths::task_record_path(dir, &id)?;
        if cached_cloud_version(&path)?.is_none() {
            continue;
        }
        match fetch(&id)? {
            Some(task) if task.project == key => {
                cache_cloud_fleet_task(dir, &task)?;
            }
            Some(task) => {
                evict_cloud_cache_record(dir, &id, Some(task.version), None)?;
                if let Ok(Some(home)) = configured_cloud_lane(&task.project) {
                    let _ = cache_cloud_fleet_task(&home, &task);
                }
            }
            None => {
                evict_cloud_cache_record(dir, &id, None, Some(started))?;
            }
        }
    }
    Ok(())
}

/// drop older cloud cache copies of tasks that just refreshed in `dir` from any
/// other configured cloud lane with a different lane key.
fn evict_moved_cloud_copies(dir: &Path, key: &str, updated: &[(String, u64)]) {
    if updated.is_empty() {
        return;
    }
    let mut others = configured_lane_dirs().unwrap_or_default();
    if let Ok(global) = global_cache_dir()
        && !others.contains(&global)
    {
        others.push(global);
    }
    for other in others {
        if other == dir
            || cloud_lane(&other)
                .as_deref()
                .is_none_or(|other_key| other_key == key)
        {
            continue;
        }
        for (id, version) in updated {
            let _ = evict_cloud_cache_record(&other, id, Some(*version), None);
        }
    }
}

/// missing metadata in a Git cache is not permission to write a file-only task: callers with a repository initialize it through project_dir_for_write, and raw cache callers must refuse before saving a candidate.
pub(super) fn git_lane_for_write(dir: &Path) -> Result<Option<GitTaskLane>> {
    let marker = dir.join(GIT_LANE_MARKER);
    match fs::read(&marker) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("parse task lane marker {}", marker.display()))
            .map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // the fixed cache layout and Git common directory identify storage independently of a task's editable backend field; a plain-file lane may share the suffix, including a custom TM_HOME.
            if (dir.ends_with("team-machine/tasks") || dir.ends_with("team-machine/global-tasks"))
                && let Some(git_dir) = dir.parent().and_then(Path::parent)
                && git_dir.join("HEAD").try_exists()?
                && (dir.ends_with("team-machine/global-tasks") || uses_git_task_lane(git_dir))
            {
                bail!(
                    "Git task cache {} has no lane marker; resolve its repository task lane before writing",
                    dir.display()
                );
            }
            Ok(None)
        }
        Err(error) => {
            Err(error).with_context(|| format!("read task lane marker {}", marker.display()))
        }
    }
}

/// Best-effort ref scan, except watchdog timeouts always propagate: partial
/// ref data must fail the merge, never silently rewrite it.
pub(super) fn ref_records(
    lane: &GitTaskLane,
    prefix: &str,
) -> Result<Vec<(String, TaskRecord, String)>> {
    ref_records_with(lane, prefix, false, None, &Cell::new(false))
}

/// the task refs under `prefix` (and archived ones) a read would load, with
/// the same strictness and gap marking as [`ref_records_with`].
pub(super) fn listed_task_refs(
    lane: &GitTaskLane,
    prefix: &str,
    complete: bool,
    only: Option<&BTreeSet<String>>,
    gaps: &Cell<bool>,
) -> Result<Vec<(String, String)>> {
    Ok(listed_task_refs_with_live(lane, prefix, complete, only, gaps, false)?.refs)
}

pub(super) struct TaskRefListing {
    pub(super) refs: Vec<(String, String)>,
    pub(super) live: BTreeMap<String, String>,
}

pub(super) fn listed_task_refs_with_live(
    lane: &GitTaskLane,
    prefix: &str,
    complete: bool,
    only: Option<&BTreeSet<String>>,
    gaps: &Cell<bool>,
    retain_live: bool,
) -> Result<TaskRefListing> {
    let output = git_output(
        lane,
        &["for-each-ref", "--format=%(refname) %(objectname)", prefix],
    )?;
    if !output.status.success() {
        if complete {
            bail!(
                "git task ref scan failed in {}: {}",
                lane.git_dir.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        gaps.set(true);
        return Ok(TaskRefListing {
            refs: Vec::new(),
            live: BTreeMap::new(),
        });
    }
    let lines =
        String::from_utf8(output.stdout).context("git task ref scan output is not utf-8")?;
    let mut refs = Vec::new();
    for line in lines.lines() {
        let Some((name, oid)) = line.split_once(' ') else {
            if complete {
                bail!("malformed git task ref listing line `{line}`");
            }
            continue;
        };
        let Some(id) = name.strip_prefix(prefix) else {
            if complete {
                bail!("git task ref `{name}` is outside expected prefix `{prefix}`");
            }
            continue;
        };
        if id.contains('/') || paths::validate_task_id(id).is_err() {
            if complete {
                bail!("invalid task id `{id}` in git ref `{name}`");
            }
            continue;
        }
        refs.push((id.to_string(), oid.to_string()));
    }
    let mut live: BTreeMap<_, _> = if retain_live {
        refs.iter().cloned().collect()
    } else {
        BTreeMap::new()
    };
    match archive_entries(lane, &archive_ref_for_prefix(prefix)) {
        Ok(entries) => refs.extend(entries),
        Err(error) if complete || is_git_timeout(&error) => return Err(error),
        Err(_) => gaps.set(true),
    }
    if let Some(only) = only {
        refs.retain(|(id, _)| only.contains(id));
        live.retain(|id, _| only.contains(id));
    }
    Ok(TaskRefListing { refs, live })
}

/// `gaps` is set when a soft (`complete == false`) read skipped an input it could not read this time: the caller gets the readable records and must not call the pass clean. unreadable-for-good content (an unparsable blob, a ref outside the task layout) is not a gap: it reads the same next time and its object id is part of the lane's inputs.
pub(super) fn ref_records_with(
    lane: &GitTaskLane,
    prefix: &str,
    complete: bool,
    only: Option<&BTreeSet<String>>,
    gaps: &Cell<bool>,
) -> Result<Vec<(String, TaskRecord, String)>> {
    let refs = listed_task_refs(lane, prefix, complete, only, gaps)?;
    records_for_refs_noting(lane, refs, complete, gaps)
}

pub(super) type SharedRefRecord = (String, Arc<TaskRecord>, String);

/// proves every task ref readable without returning the records: refs whose
/// blob the object cache already parsed need no read and no clone.
pub(super) fn verify_task_refs(lane: &GitTaskLane, prefix: &str) -> Result<()> {
    let mut refs = listed_task_refs(lane, prefix, true, None, &Cell::new(false))?;
    if let Ok(cache) = task_object_cache().read() {
        refs.retain(|(id, oid)| !cache.get(oid).is_some_and(|cached| cached.id() == id));
    }
    if !refs.is_empty() {
        shared_records_for_refs(lane, refs, true, &Cell::new(false))?;
    }
    Ok(())
}

pub(super) fn records_for_refs(
    lane: &GitTaskLane,
    refs: Vec<(String, String)>,
    complete: bool,
) -> Result<Vec<(String, TaskRecord, String)>> {
    records_for_refs_noting(lane, refs, complete, &Cell::new(false))
}

pub(super) fn records_for_refs_noting(
    lane: &GitTaskLane,
    refs: Vec<(String, String)>,
    complete: bool,
    gaps: &Cell<bool>,
) -> Result<Vec<(String, TaskRecord, String)>> {
    Ok(shared_records_for_refs(lane, refs, complete, gaps)?
        .into_iter()
        .map(|(id, record, oid)| (id, Arc::unwrap_or_clone(record), oid))
        .collect())
}

// batch promised blobs outside the refs lock. cat-file must never fetch per task.
pub(super) fn fetch_promised_task_blobs(lane: &GitTaskLane, present: &str) -> Result<bool> {
    let missing = present
        .lines()
        .filter_map(|line| line.strip_suffix(" missing"))
        .collect::<Vec<_>>();
    if !missing.is_empty()
        && LOCKED_READS.get().is_none()
        && let Some(remote) = lane.remote.as_deref()
    {
        let promisor = format!("remote.{remote}.promisor");
        if git_stdout(lane, &["config", "--type=bool", "--get", &promisor])?.as_deref()
            == Some("true")
        {
            let (no_promisor, no_filter) = unfiltered_fetch_config(remote);
            git_input(
                lane,
                &[
                    "-c",
                    &no_promisor,
                    "-c",
                    &no_filter,
                    "fetch",
                    "--quiet",
                    "--no-tags",
                    "--no-write-fetch-head",
                    remote,
                    "--stdin",
                ],
                (missing.join("\n") + "\n").as_bytes(),
            )
            .context("fetch missing task objects")?;
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn shared_cached_for_refs(
    lane: &GitTaskLane,
    mut refs: Vec<(String, String)>,
    complete: bool,
    gaps: &Cell<bool>,
) -> Result<Vec<(String, CachedTask, String)>> {
    let mut cached = Vec::with_capacity(refs.len());
    if let Ok(cache) = task_object_cache().read() {
        refs.retain_mut(|pair| match cache.get(&pair.1) {
            Some(entry) if entry.id() == pair.0 => {
                let (id, oid) = std::mem::take(pair);
                cached.push((id, entry.clone(), oid));
                false
            }
            _ => true,
        });
    }
    if !refs.is_empty() {
        for (id, record, oid) in shared_records_for_refs(lane, refs, complete, gaps)? {
            cached.push((id, CachedTask::from_record(record), oid));
        }
    }
    cached.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(cached)
}

pub(super) fn shared_records_for_refs(
    lane: &GitTaskLane,
    mut refs: Vec<(String, String)>,
    complete: bool,
    gaps: &Cell<bool>,
) -> Result<Vec<SharedRefRecord>> {
    // a blob id names its exact content, so a task object parsed once never needs cat-file or yaml again; the daemon's lane sync rereads every task ref each pass and nearly all are unchanged.
    let mut records = Vec::with_capacity(refs.len());
    if let Ok(cache) = task_object_cache().read() {
        refs.retain_mut(|pair| match cache.get(&pair.1) {
            Some(CachedTask::Full(record)) if record.id == pair.0 => {
                let (id, oid) = std::mem::take(pair);
                records.push((id, Arc::clone(record), oid));
                false
            }
            _ => true,
        });
    }
    if !refs.is_empty() {
        // an exact copy proves the ref's blob without looking through packs; do it before cat-file, since a stalled object lookup cannot improve that proof.
        let dir = lane_cache_dir(lane);
        let mut missing = Vec::new();
        for (id, oid) in refs {
            let path = paths::task_record_path(&dir, &id)?;
            let fingerprint = task_file_fingerprint(&path);
            let Ok(content) = fs::read_to_string(&path) else {
                missing.push((id, oid));
                continue;
            };
            let content_oid = git_blob_oid(&content);
            let exact = content_oid == oid;
            let shared = match task_from_hashed_content(content_oid, &content) {
                Ok(record) => record,
                Err(error) if exact && complete => return Err(error),
                Err(_) => {
                    missing.push((id, oid));
                    continue;
                }
            };
            if let Some(at) = fingerprint
                && task_file_fingerprint(&path) == Some(at)
            {
                remember_parsed_task(&path, Some(at), &shared, false)?;
            }
            let record = if exact {
                shared
            } else {
                // the writer self-merges cache records to materialize implicit
                // field marks. the normalized bytes must prove the oid too.
                let record = TaskRecord::clone(&shared);
                let published = to_file_string(&merge_records(record.clone(), record))?;
                if git_blob_oid(&published) != oid {
                    missing.push((id, oid));
                    continue;
                }
                match parse(&published) {
                    Ok(record) => Arc::new(record),
                    Err(error) if complete => return Err(error),
                    Err(_) => {
                        missing.push((id, oid));
                        continue;
                    }
                }
            };
            if record.id == id {
                let record = share_task_object(oid.clone(), record);
                records.push((id, record, oid));
            } else if complete {
                anyhow::bail!(
                    "task ref `{id}` disagrees with verified copy id `{}`",
                    record.id
                );
            } else {
                missing.push((id, oid));
            }
        }
        refs = missing;
    }
    if refs.is_empty() {
        records.sort_by(|a, b| a.0.cmp(&b.0));
        return Ok(records);
    }

    let input = refs
        .iter()
        .map(|(_, oid)| oid.as_str())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let present = git_input(lane, &["cat-file", "--batch-check"], input.as_bytes())?;
    fetch_promised_task_blobs(lane, &present)?;
    let timeout = locked_read_budget(TASK_GIT_LOCAL_TIMEOUT)?;
    // the batch protocol has no other bound: a wedged git stalls the reads, so the watchdog kills its group and the reads fail. the kill is detected after the wait and always propagates, even on the soft path.
    let (mut child, deadline) = match crate::session_resources::spawn_with_kill_deadline(
        crate::git::command()
            .arg(format!("--git-dir={}", lane.git_dir.display()))
            .args(["cat-file", "--batch"])
            .env("GIT_NO_LAZY_FETCH", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
        timeout,
    ) {
        Ok(spawned) => spawned,
        Err(error) if complete => {
            return Err(error).with_context(|| {
                format!("start git task object scan in {}", lane.git_dir.display())
            });
        }
        Err(_) => {
            gaps.set(true);
            return Ok(Vec::new());
        }
    };
    let mut stdin = child.stdin.take().expect("piped git cat-file stdin");
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let mut stdout = BufReader::new(child.stdout.take().expect("piped git cat-file stdout"));
    let mut failure = None;
    for (id, oid) in refs {
        let mut header = String::new();
        if stdout
            .read_line(&mut header)
            .ok()
            .filter(|read| *read > 0)
            .is_none()
        {
            if complete {
                failure = Some(anyhow::anyhow!(
                    "git task object scan ended before `{id}` in {}",
                    lane.git_dir.display()
                ));
            }
            gaps.set(true);
            break;
        }
        let mut fields = header.split_whitespace();
        let _object = fields.next();
        let kind = fields.next();
        if kind == Some("missing") {
            gaps.set(true);
            if complete {
                failure = Some(anyhow::anyhow!(
                    "git task ref `{id}` points to missing object `{oid}`; no exact local copy establishes its ownership"
                ));
                break;
            }
            continue;
        }
        if complete && kind != Some("blob") {
            failure = Some(anyhow::anyhow!(
                "git task ref `{id}` points to a non-blob object `{oid}`"
            ));
            break;
        }
        let Some(size) = fields.next().and_then(|value| value.parse::<usize>().ok()) else {
            if complete {
                failure = Some(anyhow::anyhow!(
                    "malformed git cat-file header for task `{id}`: {}",
                    header.trim()
                ));
            }
            gaps.set(true);
            break;
        };
        let mut content = vec![0; size];
        if stdout.read_exact(&mut content).is_err() {
            if complete {
                failure = Some(anyhow::anyhow!(
                    "truncated git task object `{oid}` for `{id}`"
                ));
            }
            gaps.set(true);
            break;
        }
        let mut newline = [0u8; 1];
        if stdout.read_exact(&mut newline).is_err() {
            if complete {
                failure = Some(anyhow::anyhow!(
                    "git task object `{oid}` for `{id}` is missing its delimiter"
                ));
            }
            gaps.set(true);
            break;
        }
        if complete && newline != *b"\n" {
            failure = Some(anyhow::anyhow!(
                "git task object `{oid}` for `{id}` has an invalid delimiter"
            ));
            break;
        }
        let content = match String::from_utf8(content) {
            Ok(content) => content,
            Err(error) if complete => {
                failure = Some(
                    anyhow::Error::new(error)
                        .context(format!("git task object `{oid}` for `{id}` is not utf-8")),
                );
                break;
            }
            Err(_) => continue,
        };
        let record = match parse(&content) {
            Ok(record) => record,
            Err(error) if complete => {
                failure = Some(error.context(format!("parse git task object `{oid}` for `{id}`")));
                break;
            }
            Err(_) => continue,
        };
        if record.id == id {
            let record = share_task_object(oid.clone(), Arc::new(record));
            records.push((id, record, oid));
        } else if complete {
            failure = Some(anyhow::anyhow!(
                "git task ref id `{id}` disagrees with object id `{}`",
                record.id
            ));
            break;
        }
    }
    if failure.is_some() {
        let _ = child.kill();
    }
    match writer.join() {
        Ok(Ok(())) => {}
        Ok(Err(error)) if complete && failure.is_none() => {
            failure = Some(anyhow::Error::new(error).context("write git task object requests"));
        }
        Err(_) if complete && failure.is_none() => {
            failure = Some(anyhow::anyhow!("git task object input writer panicked"));
        }
        _ => gaps.set(true),
    }
    let status = child.wait();
    if deadline.disarm() {
        return Err(git_timeout(
            format!("git cat-file --batch in {}", lane.git_dir.display()),
            timeout,
        ));
    }
    if failure.is_none() && !status.as_ref().is_ok_and(|status| status.success()) {
        gaps.set(true);
        if complete {
            failure = Some(match status {
                Ok(status) => anyhow::anyhow!("git task object scan exited with {status}"),
                Err(error) => anyhow::Error::new(error).context("wait for git task object scan"),
            });
        }
    }
    if let Some(error) = failure {
        return Err(error);
    }
    records.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(records)
}

/// Compact cached view of a terminal (`done` / `canceled`) task.
/// Keeps only the fields read by scans, filters, note flushes, ownership checks
/// and compaction, dropping `body`, `extra`, `field_marks`, `links`, `commits`,
/// `evidence`, `title` and `owner_status` (>95% of heap bytes across tens of
/// thousands of archived tasks).
pub(super) struct TerminalTaskSummary {
    pub(super) id: Box<str>,
    pub(super) status: TaskStatus,
    pub(super) has_pending_notes: bool,
    pub(super) has_slot_rule: bool,
    pub(super) updated_at: u64,
    pub(super) parent_id: Option<Box<str>>,
    pub(super) project: Option<Box<str>>,
    pub(super) origin_project: Option<Box<str>>,
    pub(super) claimed_by: Option<Box<str>>,
    pub(super) claimed_by_machine: Option<Box<str>>,
    pub(super) assignees: Box<[Box<str>]>,
    pub(super) labels: Box<[Box<str>]>,
    pub(super) sessions: Box<[Box<str>]>,
    pub(super) claim_history_holders: Box<[Box<str>]>,
    pub(super) blockers: Box<[Box<str>]>,
}

impl TerminalTaskSummary {
    pub(super) fn from_record(record: &TaskRecord) -> Self {
        let mut holders: Vec<Box<str>> = record
            .field_marks
            .keys()
            .filter_map(|key| ClaimState::decode(key))
            .filter_map(|state| state.holder)
            .map(String::into_boxed_str)
            .collect();
        holders.sort_unstable();
        holders.dedup();
        Self {
            id: record.id.as_str().into(),
            status: record.status,
            has_pending_notes: notes::has_pending(record),
            has_slot_rule: record.extra.contains_key("slots"),
            updated_at: record.updated_at,
            parent_id: record.parent_id.as_deref().map(Into::into),
            project: record.project.as_deref().map(Into::into),
            origin_project: record.origin_project.as_deref().map(Into::into),
            claimed_by: record.claimed_by.as_deref().map(Into::into),
            claimed_by_machine: record.claimed_by_machine.as_deref().map(Into::into),
            assignees: record.assignees.iter().map(|s| s.as_str().into()).collect(),
            labels: record.labels.iter().map(|s| s.as_str().into()).collect(),
            sessions: record.sessions.iter().map(|s| s.as_str().into()).collect(),
            claim_history_holders: holders.into_boxed_slice(),
            blockers: record
                .blockers()
                .into_iter()
                .map(String::into_boxed_str)
                .collect(),
        }
    }
}

#[derive(Clone)]
pub(super) enum CachedTask {
    Full(Arc<TaskRecord>),
    Terminal(Arc<TerminalTaskSummary>),
}

impl CachedTask {
    pub(super) fn from_record(record: Arc<TaskRecord>) -> Self {
        if record.status.is_terminal() {
            Self::Terminal(Arc::new(TerminalTaskSummary::from_record(&record)))
        } else {
            Self::Full(record)
        }
    }

    pub(super) fn id(&self) -> &str {
        match self {
            Self::Full(r) => &r.id,
            Self::Terminal(s) => &s.id,
        }
    }

    pub(super) fn status(&self) -> TaskStatus {
        match self {
            Self::Full(r) => r.status,
            Self::Terminal(s) => s.status,
        }
    }

    pub(super) fn updated_at(&self) -> u64 {
        match self {
            Self::Full(r) => r.updated_at,
            Self::Terminal(s) => s.updated_at,
        }
    }

    pub(super) fn parent_id(&self) -> Option<&str> {
        match self {
            Self::Full(r) => r.parent_id.as_deref(),
            Self::Terminal(s) => s.parent_id.as_deref(),
        }
    }

    pub(super) fn claimed_by(&self) -> Option<&str> {
        match self {
            Self::Full(r) => r.claimed_by.as_deref(),
            Self::Terminal(s) => s.claimed_by.as_deref(),
        }
    }

    pub(super) fn claimed_by_machine(&self) -> Option<&str> {
        match self {
            Self::Full(r) => r.claimed_by_machine.as_deref(),
            Self::Terminal(s) => s.claimed_by_machine.as_deref(),
        }
    }

    pub(super) fn has_slot_rule(&self) -> bool {
        match self {
            Self::Full(r) => r.extra.contains_key("slots"),
            Self::Terminal(s) => s.has_slot_rule,
        }
    }

    pub(super) fn blockers(&self) -> Vec<String> {
        match self {
            Self::Full(r) => r.blockers(),
            Self::Terminal(s) => s.blockers.iter().map(|b| b.to_string()).collect(),
        }
    }

    pub(super) fn is_cloud_authority(&self, project_override: Option<&str>) -> bool {
        match self {
            Self::Full(r) => r.is_cloud_authority(),
            Self::Terminal(s) => {
                let project = project_override.or(s.project.as_deref());
                s.origin_project.is_none() || s.origin_project.as_deref() == project
            }
        }
    }

    fn assignees_sorted_equal<'a>(
        left: impl Iterator<Item = &'a str> + Clone,
        right: impl Iterator<Item = &'a str> + Clone,
    ) -> bool {
        if left.clone().eq(right.clone()) {
            return true;
        }
        let mut l: Vec<&str> = left.collect();
        let mut r: Vec<&str> = right.collect();
        l.sort_unstable();
        r.sort_unstable();
        l == r
    }

    pub(super) fn matches_owner_view(&self, other: &CachedTask) -> bool {
        if self.status() != other.status()
            || self.claimed_by() != other.claimed_by()
            || self.updated_at() != other.updated_at()
        {
            return false;
        }
        match (self, other) {
            (Self::Full(a), Self::Full(b)) => Self::assignees_sorted_equal(
                a.assignees.iter().map(String::as_str),
                b.assignees.iter().map(String::as_str),
            ),
            (Self::Full(a), Self::Terminal(b)) => Self::assignees_sorted_equal(
                a.assignees.iter().map(String::as_str),
                b.assignees.iter().map(Box::as_ref),
            ),
            (Self::Terminal(a), Self::Full(b)) => Self::assignees_sorted_equal(
                a.assignees.iter().map(Box::as_ref),
                b.assignees.iter().map(String::as_str),
            ),
            (Self::Terminal(a), Self::Terminal(b)) => Self::assignees_sorted_equal(
                a.assignees.iter().map(Box::as_ref),
                b.assignees.iter().map(Box::as_ref),
            ),
        }
    }

    pub(super) fn matches_record_owner_view(&self, record: &TaskRecord) -> bool {
        if self.status() != record.status
            || self.claimed_by() != record.claimed_by.as_deref()
            || self.updated_at() != record.updated_at
        {
            return false;
        }
        match self {
            Self::Full(a) => Self::assignees_sorted_equal(
                a.assignees.iter().map(String::as_str),
                record.assignees.iter().map(String::as_str),
            ),
            Self::Terminal(a) => Self::assignees_sorted_equal(
                a.assignees.iter().map(Box::as_ref),
                record.assignees.iter().map(String::as_str),
            ),
        }
    }

    pub(super) fn mentions_owner(&self, owner: &str) -> bool {
        match self {
            Self::Full(r) => mentions_owner(r, owner),
            Self::Terminal(s) => {
                s.claimed_by.as_deref() == Some(owner)
                    || s.assignees.iter().any(|id| id.as_ref() == owner)
                    || s.claim_history_holders
                        .iter()
                        .any(|id| id.as_ref() == owner)
            }
        }
    }

    pub(super) fn has_pending_notes(&self) -> bool {
        match self {
            Self::Full(r) => notes::has_pending(r),
            Self::Terminal(s) => s.has_pending_notes,
        }
    }

    pub(super) fn keep_filter(&self, filter: &TaskFilter) -> bool {
        match self {
            Self::Full(r) => filter.keep(r),
            Self::Terminal(s) => {
                filter
                    .ids
                    .as_ref()
                    .is_none_or(|ids| ids.contains(s.id.as_ref()))
                    && filter.keep_fields(
                        s.status,
                        &s.assignees,
                        s.claimed_by.as_deref(),
                        &s.labels,
                        s.parent_id.as_deref(),
                        &s.sessions,
                    )
            }
        }
    }
}

/// the cap must hold every blob the lanes' ref scans read: archive entries plus each cache file whose bytes differ from its blob (86% of one repository's archived tasks). two lanes already hold ~43k, and a smaller cap dropped the whole map so every sync pass reread every task file cold.
pub(super) const TASK_OBJECT_CACHE_MAX: usize = 196_608;

/// parsed task objects by blob id; see [`ref_records_with`]. past the cap the map is dropped whole. a cache file whose bytes match its published blob shares this entry, and terminal tasks retain only their compact summary.
pub(super) type TaskObjectCache = std::sync::RwLock<std::collections::HashMap<String, CachedTask>>;

pub(super) fn task_object_cache() -> &'static TaskObjectCache {
    static CACHE: OnceLock<TaskObjectCache> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

pub(super) fn parsed_task_object(oid: &str) -> Option<TaskRecord> {
    match task_object_cache().read().ok()?.get(oid)? {
        CachedTask::Full(record) => Some(TaskRecord::clone(record)),
        CachedTask::Terminal(_) => None,
    }
}

/// the record these bytes parse to, shared with every other holder of the
/// same bytes: one blob id names one parse.
pub(super) fn task_from_hashed_content(oid: String, content: &str) -> Result<Arc<TaskRecord>> {
    if let Some(CachedTask::Full(known)) = task_object_cache()
        .read()
        .ok()
        .and_then(|cache| cache.get(&oid).cloned())
    {
        return Ok(known);
    }
    let record = Arc::new(parse(content)?);
    Ok(share_task_object(oid, record))
}

pub(super) fn remember_task_object(oid: &str, record: &TaskRecord) {
    let cached = task_object_cache()
        .read()
        .is_ok_and(|cache| cache.contains_key(oid));
    if !cached {
        share_task_object(oid.to_string(), Arc::new(record.clone()));
    }
}

/// keeps an entry already held for this blob, so its sharers stay shared.
pub(super) fn share_task_object(oid: String, record: Arc<TaskRecord>) -> Arc<TaskRecord> {
    let Ok(mut cache) = task_object_cache().write() else {
        return record;
    };
    if cache.len() >= TASK_OBJECT_CACHE_MAX && !cache.contains_key(&oid) {
        cache.clear();
    }
    let cached = cache
        .entry(oid)
        .or_insert_with(|| CachedTask::from_record(Arc::clone(&record)));
    match cached {
        CachedTask::Full(existing) => Arc::clone(existing),
        CachedTask::Terminal(_) => record,
    }
}

pub(super) type CachedTaskEntry = (PathBuf, Option<(u64, u128)>, CachedTask);

/// `gaps` is set when a soft read could not read a file this time (see [`ref_records_with`]); a file that reads but does not parse is skipped without one. only records `keep` accepts are returned, so a census wanting a few open tasks does not clone every closed one.
pub(super) fn scan_files_with(
    dir: &Path,
    complete: bool,
    only: Option<&BTreeSet<String>>,
    gaps: &Cell<bool>,
    keep: &dyn Fn(&TaskRecord) -> bool,
) -> Result<Vec<TaskRecord>> {
    scan_files_listed(dir, complete, only, gaps, keep)
}

/// the complete read a session stop makes of a task directory: it reuses the last listing and fingerprints while the directory itself has not changed ([`DirStamp`]).
pub(super) fn scan_files_stamped_open(
    dir: &Path,
    keep: &dyn Fn(&TaskRecord) -> bool,
) -> Result<Vec<TaskRecord>> {
    Ok(scan_files_listed_matching(
        dir,
        true,
        None,
        &Cell::new(false),
        &|cached| !cached.status().is_terminal(),
        keep,
    )?
    .into_iter()
    .map(Arc::unwrap_or_clone)
    .collect())
}

/// what a directory looks like from its own inode: task writes land by rename, which moves the directory's mtime and ctime, so an unchanged stamp means no task file was added, replaced or removed.
pub(super) type DirStamp = (u64, i64, i64, i64, i64);

/// a stamp this recent may still be shared by a write landing in the same
/// clock tick, so only a directory quiet for this long is trusted.
pub(super) const DIR_STAMP_QUIET_MS: i64 = 2_000;

pub(super) fn task_dir_stamp(dir: &Path) -> Option<DirStamp> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(dir).ok()?;
    let quiet_before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis() as i64
        - DIR_STAMP_QUIET_MS;
    let newest = (meta.mtime(), meta.mtime_nsec()).max((meta.ctime(), meta.ctime_nsec()));
    let newest_ms = newest.0 * 1000 + newest.1 / 1_000_000;
    (newest_ms < quiet_before).then_some((
        meta.ino(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    ))
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ListedTask {
    pub(super) path: PathBuf,
    pub(super) inode: u64,
    pub(super) fingerprint: Option<(u64, u128)>,
}

#[derive(PartialEq, Eq)]
pub(super) struct CachedListing {
    pub(super) stamp: Option<DirStamp>,
    pub(super) files: Arc<ListedTaskFiles>,
}

pub(super) type ListedTaskFiles = std::collections::HashMap<std::ffi::OsString, Arc<ListedTask>>;

pub(super) type ListingCache = Mutex<std::collections::HashMap<PathBuf, Arc<CachedListing>>>;

pub(super) fn listing_cache() -> &'static ListingCache {
    static CACHE: OnceLock<ListingCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

pub(super) fn listing_cache_path(dir: &Path) -> Option<PathBuf> {
    let parent = dir.parent()?;
    (parent.file_name().and_then(|n| n.to_str()) == Some("team-machine")).then(|| {
        let slot = dir.file_name().and_then(|n| n.to_str()).unwrap_or("tasks");
        parent.join(format!("task-dir-listing-{slot}.tsv"))
    })
}

pub(super) fn load_persisted_listing(
    dir: &Path,
    expected: Option<DirStamp>,
) -> Option<Arc<CachedListing>> {
    // only on apfs can a stale listing spare a stat per unchanged inode.
    if !DIRENT_INODE_NAMES_VERSION && expected.is_none() {
        return None;
    }
    let text = fs::read_to_string(listing_cache_path(dir)?).ok()?;
    let mut lines = text.lines();
    let header = lines.next()?.strip_prefix("v1\t")?;
    let stamp = if header == "none" {
        None
    } else {
        let mut p = header.split(':');
        Some((
            p.next()?.parse().ok()?,
            p.next()?.parse().ok()?,
            p.next()?.parse().ok()?,
            p.next()?.parse().ok()?,
            p.next()?.parse().ok()?,
        ))
    };
    if !DIRENT_INODE_NAMES_VERSION && stamp != expected {
        return None;
    }
    let mut files = ListedTaskFiles::with_capacity(lines.clone().count());
    for line in lines {
        let mut parts = line.split('\t');
        let (name, inode, fp0, fp1) = (
            parts.next()?,
            parts.next()?.parse::<u64>().ok()?,
            parts.next()?,
            parts.next()?,
        );
        if name.is_empty() || name.contains('/') {
            return None;
        }
        let fingerprint = match (fp0.is_empty(), fp1.is_empty()) {
            (false, false) => Some((fp0.parse().ok()?, fp1.parse().ok()?)),
            _ => None,
        };
        files.insert(
            name.into(),
            Arc::new(ListedTask {
                path: dir.join(name),
                inode,
                fingerprint,
            }),
        );
    }
    Some(Arc::new(CachedListing {
        stamp,
        files: Arc::new(files),
    }))
}

pub(super) fn save_persisted_listing(dir: &Path, cached: &CachedListing) {
    // keep unsettled listings in memory instead of rewriting the whole lane.
    let Some((a, b, c, d, e)) = cached.stamp else {
        return;
    };
    let Some(path) = listing_cache_path(dir) else {
        return;
    };
    use std::fmt::Write as _;
    let mut out = String::with_capacity(cached.files.len() * 64 + 64);
    let _ = writeln!(out, "v1\t{a}:{b}:{c}:{d}:{e}");
    for (name, file) in cached.files.iter() {
        let Some(name) = name.to_str() else {
            return;
        };
        if name.contains(['\t', '\n', '\r', '/']) {
            return;
        }
        let inode = file.inode;
        match file.fingerprint {
            Some((id, mtime)) => {
                let _ = writeln!(out, "{name}\t{inode}\t{id}\t{mtime}");
            }
            None => {
                let _ = writeln!(out, "{name}\t{inode}\t\t");
            }
        }
    }
    let staged = path.with_extension(format!(
        "tsv.{}.{:x}",
        std::process::id(),
        rand::random::<u32>()
    ));
    if fs::write(&staged, out.as_bytes()).is_err() || fs::rename(&staged, &path).is_err() {
        let _ = fs::remove_file(staged);
    }
}

/// apfs never reuses a file id and task files land by rename, so a name that
/// keeps its directory-entry inode still holds the version fingerprinted last.
/// ext4 reuses freed inodes, so a deleted and recreated task could match.
pub(super) const DIRENT_INODE_NAMES_VERSION: bool = cfg!(target_vendor = "apple");

/// read the stamp before listing so a concurrent write forces the next read to relist.
pub(super) fn md_listing_stamped(dir: &Path) -> std::io::Result<Arc<CachedListing>> {
    md_listing(dir, false)
}

pub(super) fn md_listing(dir: &Path, refresh: bool) -> std::io::Result<Arc<CachedListing>> {
    use std::os::unix::fs::DirEntryExt;
    let stamp = task_dir_stamp(dir);
    let previous = listing_cache()
        .lock()
        .ok()
        .and_then(|cache| cache.get(dir).cloned())
        .or_else(|| load_persisted_listing(dir, stamp));
    if !refresh
        && let Some(stamp) = stamp
        && let Some(previous) = &previous
        && previous.stamp == Some(stamp)
    {
        if let Ok(mut cache) = listing_cache().lock()
            && !cache.contains_key(dir)
        {
            if cache.len() >= 64 {
                cache.clear();
            }
            cache.insert(dir.to_path_buf(), Arc::clone(previous));
        }
        return Ok(Arc::clone(previous));
    }
    let known = previous.as_ref().map(|listing| &listing.files);
    let mut files = ListedTaskFiles::with_capacity(known.map_or(0, |files| files.len()));
    let mut changed = false;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if Path::new(&name).extension().and_then(|ext| ext.to_str()) != Some("md") {
            continue;
        }
        let inode = entry.ino();
        let previous = known
            .and_then(|files| files.get(&name))
            .filter(|file| file.inode == inode && file.fingerprint.is_some());
        let file = if !refresh
            && DIRENT_INODE_NAMES_VERSION
            && let Some(previous) = previous
        {
            Arc::clone(previous)
        } else {
            // stat relative to the open directory on linux. preserve symlink target identity.
            let fingerprint = match entry.metadata() {
                Ok(meta) if meta.is_symlink() => task_file_fingerprint(&entry.path()),
                Ok(meta) => task_metadata_fingerprint(&meta),
                Err(_) => None,
            };
            if let Some(previous) = previous.filter(|file| file.fingerprint == fingerprint) {
                Arc::clone(previous)
            } else {
                changed = true;
                Arc::new(ListedTask {
                    path: entry.path(),
                    inode,
                    fingerprint,
                })
            }
        };
        files.insert(name, file);
    }
    let files = match known {
        Some(known) if !changed && known.len() == files.len() => Arc::clone(known),
        _ => Arc::new(files),
    };
    let cached = Arc::new(CachedListing { stamp, files });
    save_persisted_listing(dir, &cached);
    if let Ok(mut cache) = listing_cache().lock() {
        if cache.len() >= 64 {
            cache.clear();
        }
        cache.insert(dir.to_path_buf(), Arc::clone(&cached));
    }
    Ok(cached)
}

pub(super) fn scan_files_listed(
    dir: &Path,
    complete: bool,
    only: Option<&BTreeSet<String>>,
    gaps: &Cell<bool>,
    keep: &dyn Fn(&TaskRecord) -> bool,
) -> Result<Vec<TaskRecord>> {
    Ok(scan_files_listed_shared(dir, complete, only, gaps, keep)?
        .into_iter()
        .map(Arc::unwrap_or_clone)
        .collect())
}

/// [`scan_files_listed`] handing out the parse cache's own records, so a
/// caller that only reads them does not copy every task body.
pub(super) fn scan_files_listed_shared(
    dir: &Path,
    complete: bool,
    only: Option<&BTreeSet<String>>,
    gaps: &Cell<bool>,
    keep: &dyn Fn(&TaskRecord) -> bool,
) -> Result<Vec<Arc<TaskRecord>>> {
    scan_files_listed_matching(dir, complete, only, gaps, &|_| true, keep)
}

/// the task files whose text holds every word. parsing is most of what a lane read costs, so a
/// search over closed tasks parses only these; the caller still checks the parsed record.
pub(super) fn ids_with_words(
    dir: &Path,
    only: Option<&BTreeSet<String>>,
    words: &[String],
) -> Result<BTreeSet<String>> {
    // yaml can escape any other character inside a title
    let plain: Vec<&str> = words
        .iter()
        .map(String::as_str)
        .filter(|word| {
            word.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_./".contains(&byte))
        })
        .collect();
    let ids: Vec<String> = match only {
        Some(only) => only.iter().cloned().collect(),
        None => match md_listing_stamped(dir) {
            Ok(listing) => listing
                .files
                .keys()
                .filter_map(|name| name.to_str()?.strip_suffix(".md"))
                .filter(|id| !matches!(*id, "INDEX" | "TASKS"))
                .map(str::to_owned)
                .collect(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(BTreeSet::new());
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("read task directory {}", dir.display()));
            }
        },
    };
    let holds_words = |id: &String| -> Result<bool> {
        let path = paths::task_record_path(dir, id)?;
        match fs::read_to_string(&path) {
            Ok(content) => {
                let content = content.to_lowercase();
                Ok(plain.iter().all(|word| content.contains(word)))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error).with_context(|| format!("read task file {}", path.display())),
        }
    };
    // opening the files is what is left to pay for, and it overlaps well.
    std::thread::scope(|scope| {
        let parts: Vec<_> = ids
            .chunks(ids.len().div_ceil(4).max(1))
            .map(|part| {
                scope.spawn(|| {
                    part.iter()
                        .filter_map(|id| match holds_words(id) {
                            Ok(true) => Some(Ok(id.clone())),
                            Ok(false) => None,
                            Err(error) => Some(Err(error)),
                        })
                        .collect::<Result<Vec<_>>>()
                })
            })
            .collect();
        let mut found = BTreeSet::new();
        for part in parts {
            found.extend(part.join().expect("task text search panicked")?);
        }
        Ok(found)
    })
}

pub(super) fn scan_files_listed_matching(
    dir: &Path,
    complete: bool,
    only: Option<&BTreeSet<String>>,
    gaps: &Cell<bool>,
    keep_cached: &dyn Fn(&CachedTask) -> bool,
    keep: &dyn Fn(&TaskRecord) -> bool,
) -> Result<Vec<Arc<TaskRecord>>> {
    if let Some(only) = only {
        let mut candidates = Vec::with_capacity(only.len());
        let mut fingerprints = Vec::with_capacity(only.len());
        for id in only {
            let path = paths::task_record_path(dir, id)?;
            let fingerprint = task_file_fingerprint(&path);
            if fingerprint.is_none()
                && matches!(fs::symlink_metadata(&path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
            {
                continue;
            }
            candidates.push(path);
            fingerprints.push(fingerprint);
        }
        return scan_fingerprinted_files_matching(
            candidates.iter().zip(fingerprints),
            complete,
            gaps,
            keep_cached,
            keep,
        );
    }
    let listing = match md_listing_stamped(dir) {
        Ok(listing) => listing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) if complete => {
            return Err(error).with_context(|| format!("read task directory {}", dir.display()));
        }
        Err(_) => {
            gaps.set(true);
            return Ok(Vec::new());
        }
    };
    scan_task_listing_matching(&listing, complete, gaps, keep_cached, keep)
}

/// Every task in `dir` as a cached entry (full for open tasks, compact summary
/// for terminal tasks) without re-parsing unchanged terminal files.
pub(super) fn scan_files_listed_cached(
    dir: &Path,
    complete: bool,
    gaps: &Cell<bool>,
) -> Result<Vec<CachedTaskEntry>> {
    let listing = match md_listing_stamped(dir) {
        Ok(listing) => listing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) if complete => {
            return Err(error).with_context(|| format!("read task directory {}", dir.display()));
        }
        Err(_) => {
            gaps.set(true);
            return Ok(Vec::new());
        }
    };
    scan_task_listing_cached(&listing, complete, gaps)
}

pub(super) fn scan_task_listing_cached(
    listing: &CachedListing,
    complete: bool,
    gaps: &Cell<bool>,
) -> Result<Vec<CachedTaskEntry>> {
    let candidates = listing
        .files
        .iter()
        .filter(|(name, _)| !matches!(name.to_str(), Some("INDEX.md" | "TASKS.md")))
        .map(|(_, file)| (&file.path, file.fingerprint));
    let mut entries = Vec::with_capacity(listing.files.len());
    let mut misses = Vec::new();
    if let Ok(cache) = PARSED_TASKS.read() {
        for (path, fingerprint) in candidates {
            if let Some(at) = fingerprint
                && let Some((seen, cached)) = cache.get(path.as_os_str())
                && *seen == at
            {
                entries.push((path.clone(), fingerprint, cached.clone()));
            } else {
                misses.push((path, fingerprint));
            }
        }
    } else {
        misses.extend(candidates);
    }
    for (path, fingerprint) in misses {
        if let Some(record) = read_task_file_uncached(path, fingerprint, complete, gaps, &|_| true)?
        {
            entries.push((path.clone(), fingerprint, CachedTask::from_record(record)));
        }
    }
    Ok(entries)
}

pub(super) fn scan_task_listing_matching(
    listing: &CachedListing,
    complete: bool,
    gaps: &Cell<bool>,
    keep_cached: &dyn Fn(&CachedTask) -> bool,
    keep: &dyn Fn(&TaskRecord) -> bool,
) -> Result<Vec<Arc<TaskRecord>>> {
    let candidates = listing
        .files
        .iter()
        .filter(|(name, _)| !matches!(name.to_str(), Some("INDEX.md" | "TASKS.md")))
        .map(|(_, file)| (&file.path, file.fingerprint));
    scan_fingerprinted_files_matching(candidates, complete, gaps, keep_cached, keep)
}

pub(super) fn scan_fingerprinted_files(
    candidates: Vec<PathBuf>,
    fingerprints: Vec<Option<(u64, u128)>>,
    complete: bool,
    gaps: &Cell<bool>,
    keep_cached: &dyn Fn(&CachedTask) -> bool,
    keep: &dyn Fn(&TaskRecord) -> bool,
) -> Result<Vec<TaskRecord>> {
    Ok(scan_fingerprinted_files_matching(
        candidates.iter().zip(fingerprints),
        complete,
        gaps,
        keep_cached,
        keep,
    )?
    .into_iter()
    .map(Arc::unwrap_or_clone)
    .collect())
}

pub(super) fn scan_fingerprinted_files_matching<'a>(
    candidates: impl Iterator<Item = (&'a PathBuf, Option<(u64, u128)>)>,
    complete: bool,
    gaps: &Cell<bool>,
    keep_cached: &dyn Fn(&CachedTask) -> bool,
    keep: &dyn Fn(&TaskRecord) -> bool,
) -> Result<Vec<Arc<TaskRecord>>> {
    let mut records = Vec::new();
    let mut misses = Vec::new();
    if let Ok(cache) = PARSED_TASKS.read() {
        for (path, fingerprint) in candidates {
            if let Some(at) = fingerprint
                && let Some((seen, cached)) = cache.get(path.as_os_str())
                && *seen == at
            {
                if !keep_cached(cached) {
                    continue;
                }
                match cached {
                    CachedTask::Full(record) => {
                        if keep(record) {
                            records.push(Arc::clone(record));
                        }
                    }
                    CachedTask::Terminal(_) => {
                        misses.push((path, fingerprint));
                    }
                }
            } else {
                misses.push((path, fingerprint));
            }
        }
    } else {
        misses.extend(candidates);
    }
    for (path, fingerprint) in misses {
        records.extend(read_task_file_uncached(
            path,
            fingerprint,
            complete,
            gaps,
            keep,
        )?);
    }
    Ok(records)
}

/// One task file through the parse cache: the record when `keep` accepts it.
/// The cache is trusted only when the file's live identity still matches.
pub(super) fn read_task_file(
    path: &Path,
    fingerprint: Option<(u64, u128)>,
    complete: bool,
    gaps: &Cell<bool>,
    keep: &dyn Fn(&TaskRecord) -> bool,
) -> Result<Option<TaskRecord>> {
    Ok(read_task_file_shared(path, fingerprint, complete, gaps, keep)?.map(Arc::unwrap_or_clone))
}

pub(super) fn read_task_file_shared(
    path: &Path,
    fingerprint: Option<(u64, u128)>,
    complete: bool,
    gaps: &Cell<bool>,
    keep: &dyn Fn(&TaskRecord) -> bool,
) -> Result<Option<Arc<TaskRecord>>> {
    if let Some(at) = fingerprint
        && let Ok(cache) = PARSED_TASKS.read()
        && let Some((seen, CachedTask::Full(record))) = cache.get(path.as_os_str())
        && *seen == at
    {
        return Ok(keep(record).then(|| Arc::clone(record)));
    }
    read_task_file_uncached(path, fingerprint, complete, gaps, keep)
}

pub(super) fn read_task_file_uncached(
    path: &Path,
    fingerprint: Option<(u64, u128)>,
    complete: bool,
    gaps: &Cell<bool>,
    keep: &dyn Fn(&TaskRecord) -> bool,
) -> Result<Option<Arc<TaskRecord>>> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if complete => {
            return Err(error).with_context(|| format!("read task file {}", path.display()));
        }
        Err(_) => {
            gaps.set(true);
            return Ok(None);
        }
    };
    match task_from_hashed_content(git_blob_oid(&content), &content) {
        Ok(record) => {
            remember_parsed_task(path, fingerprint, &record, complete)?;
            Ok(keep(&record).then_some(record))
        }
        Err(error) if complete => {
            Err(error).with_context(|| format!("parse task file {}", path.display()))
        }
        Err(_) => Ok(None),
    }
}

/// The cache copy of one task by path, strictly read like a complete scan, or
/// none when no file exists. No directory listing.
pub(super) fn read_cached_task(dir: &Path, id: &str) -> Result<Option<TaskRecord>> {
    let path = dir.join(format!("{id}.md"));
    let fingerprint = task_file_fingerprint(&path);
    if fingerprint.is_none()
        && matches!(fs::symlink_metadata(&path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        return Ok(None);
    }
    read_task_file(&path, fingerprint, true, &Cell::new(false), &|_| true)
}

/// cache identity includes replacement and permission changes even when a writer
/// preserves size and mtime. ownership summaries must invalidate on those edits.
pub(super) fn task_file_fingerprint(path: &Path) -> Option<(u64, u128)> {
    task_metadata_fingerprint(&fs::metadata(path).ok()?)
}

pub(super) fn task_metadata_fingerprint(meta: &fs::Metadata) -> Option<(u64, u128)> {
    use std::hash::{Hash, Hasher};
    use std::os::unix::fs::MetadataExt;
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    (
        meta.len(),
        meta.dev(),
        meta.ino(),
        meta.ctime(),
        meta.ctime_nsec(),
        meta.mode(),
        meta.uid(),
        meta.gid(),
    )
        .hash(&mut hash);
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((hash.finish(), modified))
}

// the cap must hold every task file the daemon rescans each tick: past it the map drops whole and every scan reparses the yaml (the lanes held about 20k files against the old 16_384 cap).
pub(super) const PARSED_TASK_CACHE_MAX: usize = 131_072;

type ParsedTaskMap = std::collections::HashMap<std::ffi::OsString, ((u64, u128), CachedTask)>;
type ParsedTaskCache = std::sync::RwLock<ParsedTaskMap>;

static PARSED_TASKS: std::sync::LazyLock<ParsedTaskCache> =
    std::sync::LazyLock::new(Default::default);

pub(super) fn remember_parsed_task(
    path: &Path,
    fingerprint: Option<(u64, u128)>,
    record: &Arc<TaskRecord>,
    complete: bool,
) -> Result<()> {
    // a permissive read can return a mismatched record, but a strict census
    // must never inherit it from the cache.
    if path.file_stem().and_then(|stem| stem.to_str()) != Some(record.id.as_str()) {
        anyhow::ensure!(
            !complete,
            "task cache {} disagrees with record id `{}`",
            path.display(),
            record.id
        );
        return Ok(());
    }
    if let Some(fingerprint) = fingerprint
        && let Ok(mut cache) = PARSED_TASKS.write()
    {
        if cache.len() >= PARSED_TASK_CACHE_MAX {
            cache.clear();
        }
        cache.insert(
            path.as_os_str().to_owned(),
            (fingerprint, CachedTask::from_record(Arc::clone(record))),
        );
    }
    Ok(())
}

#[cfg(test)]
mod cached_task_tests {
    use super::*;

    #[test]
    fn terminal_tasks_cache_compact_summary_and_reparse_on_demand() {
        let dir = tempfile::tempdir().unwrap();
        let mut done = parse("---\nid: t-term-cache-1\ntitle: closed work\n---\n").unwrap();
        claim_in_place(&mut done, "s0", None);
        claim_in_place(&mut done, "s1", None);
        done.status = TaskStatus::Done;
        done.body = "x".repeat(4096);
        done.assignees = vec!["s2".into()];
        done.labels = vec!["perf".into()];
        done.parent_id = Some("t-parent".into());
        done.extra.insert(
            format!("{TASK_NOTE_PREFIX}1"),
            serde_json::json!("pending note"),
        );

        let mut open = parse("---\nid: t-open-cache-1\ntitle: active work\n---\n").unwrap();
        open.status = TaskStatus::InProgress;
        open.body = "active body".into();

        let done_path = dir.path().join("t-term-cache-1.md");
        let open_path = dir.path().join("t-open-cache-1.md");
        fs::write(&done_path, to_file_string(&done).unwrap()).unwrap();
        fs::write(&open_path, to_file_string(&open).unwrap()).unwrap();

        let entries = scan_files_listed_cached(dir.path(), true, &Cell::new(false)).unwrap();
        assert_eq!(entries.len(), 2);

        let done_entry = entries
            .iter()
            .find(|(_, _, entry)| entry.id() == "t-term-cache-1")
            .map(|(_, _, entry)| entry)
            .unwrap();
        assert!(
            matches!(done_entry, CachedTask::Terminal(_)),
            "terminal tasks must store compact summaries, not full records"
        );
        assert!(done_entry.has_pending_notes());
        assert!(done_entry.mentions_owner("s1"));
        assert!(done_entry.mentions_owner("s2"));
        assert!(done_entry.mentions_owner("s0"));
        assert!(!done_entry.mentions_owner("other"));
        assert!(done_entry.matches_record_owner_view(&done));

        let open_entry = entries
            .iter()
            .find(|(_, _, entry)| entry.id() == "t-open-cache-1")
            .map(|(_, _, entry)| entry)
            .unwrap();
        assert!(matches!(open_entry, CachedTask::Full(_)));

        // open-only filter skips terminal summary without returning it
        let open_filter = TaskFilter {
            include_terminal: false,
            ..TaskFilter::everything()
        };
        let open_only = scan_complete_shared(dir.path(), &open_filter).unwrap();
        assert_eq!(open_only.len(), 1);
        assert_eq!(open_only[0].id, "t-open-cache-1");

        // explicit terminal query reparses full body on demand
        let all = scan_complete_shared(dir.path(), &TaskFilter::everything()).unwrap();
        let reloaded = all.iter().find(|r| r.id == "t-term-cache-1").unwrap();
        assert_eq!(reloaded.body.len(), 4096);
    }
}
