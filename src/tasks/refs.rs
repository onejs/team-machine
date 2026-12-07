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

/// The notes ref only this machine pushes. One shared ref took a push from
/// every host, and a loaded host lost its lease on it pass after pass; each
/// host now publishes the union it holds to its own ref and merges the rest.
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

/// A direct notes mapping into a writable notes ref — the managed
/// refspec an older setup installed in ordinary fetch. Both the current
/// [`NOTES_REF`] and the pre-rename [`LEGACY_NOTES_REF`] count: the legacy
/// mapping fails every fetch once the remote ref is gone. Tracking mappings
/// (dest under [`TASK_REMOTE_REF_PREFIX`]) and foreign notes refs are not
/// managed and are left alone.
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
    // an archive commit names an immutable tree and a large archive costs a
    // second to list, so the listing is kept beside the read index per
    // archive ref and trusted only while the ref still points at its oid. a
    // caller naming an archive commit directly shares one slot: a file per
    // commit grew by hundreds of megabytes per repository and was never read
    // again once the archive moved.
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

/// Move terminal records into the archive tree. Lock-free: cache files are
/// atomic whole-file reads, blobs are content-addressed, and the install is
/// one guarded transaction — a concurrent writer fails it instead of being
/// overwritten, and the error asks the rare compaction caller to retry.
pub(super) fn compact_task_storage(dir: &Path, lane: &GitTaskLane) -> Result<()> {
    // only a record with an individual ref, or whose terminal state disagrees
    // with the archive, can change the archive. the rest already sit at their
    // fixed point, and rereading the archive tree for each of thousands of
    // them made every compaction pass cost minutes.
    let with_ref = task_ref_oids(lane)?;
    let archived = archive_entries(lane, lane.archive_ref())?;
    let mut records: Vec<_> = scan_files(dir)
        .into_iter()
        .filter(|record| {
            with_ref.contains_key(&record.id)
                || record.status.is_terminal() != archived.contains_key(&record.id)
        })
        .collect();
    let mut quarantined = Vec::new();
    let refs_lock = records
        .iter()
        .any(|record| merge_lock_path(lane, &record.id).exists())
        .then(|| lock_task_refs(lane, "local-refs").ok())
        .flatten();
    records.retain(|record| {
        let lock = merge_lock_path(lane, &record.id);
        if !lock.exists() {
            return true;
        }
        if let Some(refs_lock) = &refs_lock
            && crate::task_ref_locks::remove_if_writer_dead(&lane.git_dir, &lock, refs_lock)
        {
            return true;
        }
        quarantined.push(quarantine_entry(lane, &record.id, &lock));
        false
    });
    drop(refs_lock);
    for batch in records.chunks(64) {
        let updates = batch
            .iter()
            .map(|record| load_record(dir, &record.id))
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

/// serialize task ref writers in the common git directory, including worktrees
/// and both task scopes. never acquire a cache/task lock while holding this
/// lock. network/tracking writers use a separate lock so fetch cannot block a
/// foreground local publication. the existing write deadline bounds admission.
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

/// ordinary writes change only individual refs; explicit compaction moves
/// records and the archive together in one transaction. serialize local
/// writers before reading the snapshot, without holding any cache/task lock.
/// expected-old checks and bounded rebuilds handle independent git writers.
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

/// Fast lane setup for commands: marker, local merge, detached sync trigger.
/// Returns after local IO only — fetching and pushing run in the detached
/// worker, so a stalled remote cannot slow a command.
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
    // only the mirror records convergence, so after the lane moves every reader
    // used to redo the same merge until the next mirror pass: two stops landing
    // together each spent seconds of cpu on one lane (dev-128, 2026-11-10). one
    // reader at a time per lane merges, and the next starts from the inputs that
    // merge began with, so it revisits only what the merge or a concurrent write
    // touched. a post-merge fingerprint cannot stand in for that baseline: a write
    // landing between the merge's reads and the fingerprint would look merged.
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
        let paused = crate::config_engine::runtime_global_engine()?
            .tasks
            .read_only_lanes;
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

pub(super) fn cloud_records_for_read(
    dir: &Path,
    lane: &GitTaskLane,
    key: &str,
    project: Option<&str>,
    filter: &TaskFilter,
) -> Result<Vec<TaskRecord>> {
    refresh_cloud_lane(dir, key, false);
    // a one-shot command parses no cache file twice only through the index:
    // a cloud lane holds tens of thousands of files and a cold full scan
    // outlasted finish's lane-read bound.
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
    records.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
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

/// reconcile locally-open cloud cache files that were absent from a full open-set
/// scan of `key`: a task that moved to another lane is evicted from `dir` (and
/// cached in its destination lane if configured); a task closed outside the
/// incremental window is updated in place.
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
    let open_filter = TaskFilter {
        include_terminal: false,
        bodies: false,
        ..TaskFilter::everything()
    };
    let open = match git_lane(dir) {
        Some(lane) => indexed_read(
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
        )?,
        None => scan_complete_matching(dir, None, &open_filter)?,
    };
    for record in open {
        if seen.contains(&record.id) {
            continue;
        }
        let path = paths::task_record_path(dir, &record.id)?;
        if cached_cloud_version(&path)?.is_none() {
            continue;
        }
        match fetch(&record.id)? {
            Some(task) if task.project == key => {
                cache_cloud_fleet_task(dir, &task)?;
            }
            Some(task) => {
                evict_cloud_cache_record(dir, &record.id, Some(task.version), None)?;
                if let Ok(Some(home)) = configured_cloud_lane(&task.project) {
                    let _ = cache_cloud_fleet_task(&home, &task);
                }
            }
            None => {
                evict_cloud_cache_record(dir, &record.id, None, Some(started))?;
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

/// missing metadata in a Git cache is not permission to write a file-only task.
/// callers with a repository initialize it through project_dir_for_write; raw
/// cache callers must refuse before saving a candidate or reporting a receipt.
pub(super) fn git_lane_for_write(dir: &Path) -> Result<Option<GitTaskLane>> {
    let marker = dir.join(GIT_LANE_MARKER);
    match fs::read(&marker) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("parse task lane marker {}", marker.display()))
            .map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // the fixed cache layout and Git common directory identify storage
            // independently of a task's editable backend field. a plain-file
            // lane may have the same suffix, including a custom TM_HOME.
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

/// `gaps` is set when a soft (`complete == false`) read skipped an input it
/// could not read this time: the caller gets the readable records, and must
/// not call the pass clean. unreadable-for-good content (a blob that does not
/// parse, a ref outside the task layout) is not a gap: the same ref object
/// reads the same way next time, and the object id is part of the lane's
/// inputs, so it is revisited when it changes.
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
    if let Ok(cache) = task_object_cache().lock() {
        refs.retain(|(id, oid)| !cache.get(oid).is_some_and(|record| record.id == *id));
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

pub(super) fn shared_records_for_refs(
    lane: &GitTaskLane,
    mut refs: Vec<(String, String)>,
    complete: bool,
    gaps: &Cell<bool>,
) -> Result<Vec<SharedRefRecord>> {
    // a blob id names its exact content, so a task object parsed once never
    // needs cat-file or yaml again. the daemon's lane sync rereads every task
    // ref each pass, and nearly all of them are unchanged.
    let mut records = Vec::with_capacity(refs.len());
    if let Ok(cache) = task_object_cache().lock() {
        refs.retain(|(id, oid)| match cache.get(oid) {
            Some(record) if record.id == *id => {
                records.push((id.clone(), Arc::clone(record), oid.clone()));
                false
            }
            _ => true,
        });
    }
    if !refs.is_empty() {
        // an exact copy proves the ref's blob without looking through packs.
        // do this before cat-file: a stalled object lookup cannot improve that
        // proof, and used to prevent safe finish/stop even with all bytes here.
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
    // inspect without implicit network work, then fetch all absent promisor
    // blobs together. cat-file otherwise fetches one blob per task.
    let present = git_input(lane, &["cat-file", "--batch-check"], input.as_bytes())?;
    let missing = present
        .lines()
        .filter_map(|line| line.strip_suffix(" missing"))
        .collect::<Vec<_>>();
    // no network under the refs lock: it would hold every writer out.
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
        }
    }
    let timeout = locked_read_budget(TASK_GIT_LOCAL_TIMEOUT)?;
    // the batch protocol has no other bound: a wedged git stalls the reads
    // below, so the watchdog kills its group and the reads fail. the kill is
    // detected after the wait and always propagates, even on the soft path.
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

/// the cap must hold every blob the lanes' ref scans read: archive entries plus
/// each cache file whose bytes differ from its blob (86% of one repository's archived
/// tasks). two lanes already hold ~43k, so the shared file-cache cap dropped the
/// whole map on dev-128 and every sync pass reread every task file cold.
pub(super) const TASK_OBJECT_CACHE_MAX: usize = 196_608;

/// parsed task objects by blob id; see [`ref_records_with`]. bounded like the
/// other parse caches: past the cap the map is dropped whole. a cache file
/// whose bytes match its published blob shares this record, so the lanes are
/// held in memory once rather than once per cache.
pub(super) type TaskObjectCache = Mutex<std::collections::HashMap<String, Arc<TaskRecord>>>;

pub(super) fn task_object_cache() -> &'static TaskObjectCache {
    static CACHE: OnceLock<TaskObjectCache> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

pub(super) fn parsed_task_object(oid: &str) -> Option<TaskRecord> {
    task_object_cache()
        .lock()
        .ok()?
        .get(oid)
        .map(|record| TaskRecord::clone(record))
}

/// the record these bytes parse to, shared with every other holder of the
/// same bytes: one blob id names one parse.
pub(super) fn task_from_hashed_content(oid: String, content: &str) -> Result<Arc<TaskRecord>> {
    if let Some(known) = task_object_cache()
        .lock()
        .ok()
        .and_then(|cache| cache.get(&oid).cloned())
    {
        return Ok(known);
    }
    let record = Arc::new(parse(content)?);
    Ok(share_task_object(oid, record))
}

pub(super) fn matches_owner_view(left: &TaskRecord, right: &TaskRecord) -> bool {
    if left.status != right.status
        || left.claimed_by != right.claimed_by
        || left.updated_at != right.updated_at
    {
        return false;
    }
    if left.assignees == right.assignees {
        return true;
    }
    let mut left: Vec<_> = left.assignees.iter().collect();
    let mut right: Vec<_> = right.assignees.iter().collect();
    left.sort_unstable();
    right.sort_unstable();
    left == right
}

pub(super) fn remember_task_object(oid: &str, record: &TaskRecord) {
    let cached = task_object_cache()
        .lock()
        .is_ok_and(|cache| cache.contains_key(oid));
    if !cached {
        share_task_object(oid.to_string(), Arc::new(record.clone()));
    }
}

/// keeps an entry already held for this blob, so its sharers stay shared.
pub(super) fn share_task_object(oid: String, record: Arc<TaskRecord>) -> Arc<TaskRecord> {
    let Ok(mut cache) = task_object_cache().lock() else {
        return record;
    };
    if cache.len() >= TASK_OBJECT_CACHE_MAX && !cache.contains_key(&oid) {
        cache.clear();
    }
    cache.entry(oid).or_insert(record).clone()
}

pub(super) fn scan_files(dir: &Path) -> Vec<TaskRecord> {
    scan_files_with(dir, false, None, &Cell::new(false), &|_| true).unwrap_or_default()
}

/// `gaps` is set when a soft read could not read a file this time (see
/// [`ref_records_with`]); a file that reads but does not parse is skipped
/// without one, since it reads the same until its size or mtime moves.
/// only records `keep` accepts are returned, so a census that wants a few
/// open tasks does not clone every closed one out of the parse cache.
pub(super) fn scan_files_with(
    dir: &Path,
    complete: bool,
    only: Option<&BTreeSet<String>>,
    gaps: &Cell<bool>,
    keep: &dyn Fn(&TaskRecord) -> bool,
) -> Result<Vec<TaskRecord>> {
    scan_files_listed(dir, complete, only, gaps, keep)
}

/// the complete read a session stop makes of a task directory. it reuses the
/// last listing and fingerprints while the directory itself has not changed
/// ([`DirStamp`]), so a stop does not stat every task file again.
pub(super) fn scan_files_stamped(
    dir: &Path,
    keep: &dyn Fn(&TaskRecord) -> bool,
) -> Result<Vec<TaskRecord>> {
    scan_files_listed(dir, true, None, &Cell::new(false), keep)
}

/// what a directory looks like from its own inode: task writes land by
/// rename, which moves the directory's mtime and ctime, so an unchanged stamp
/// means no task file was added, replaced or removed.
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

pub(super) fn load_persisted_listing(dir: &Path) -> Option<Arc<CachedListing>> {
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
    let mut files = std::collections::HashMap::new();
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

/// every `.md` file in `dir` with its fingerprint, from the cached listing
/// while the directory's [`DirStamp`] is unchanged. the stamp is read before
/// the listing, so a write during it leaves the stored stamp behind the
/// directory and the next read relists. a relist stats only entries whose
/// inode moved: lane bookkeeping renames in the same directory every few
/// seconds, which kept a busy lane from ever reading as quiet.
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
        .or_else(|| load_persisted_listing(dir));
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
            let path = dir.join(&name);
            let fingerprint = task_file_fingerprint(&path);
            if let Some(previous) = previous.filter(|file| file.fingerprint == fingerprint) {
                Arc::clone(previous)
            } else {
                changed = true;
                Arc::new(ListedTask {
                    path,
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
        return scan_fingerprinted_files_shared(
            candidates.iter().zip(fingerprints),
            complete,
            gaps,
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
    scan_task_listing_shared(&listing, complete, gaps, keep)
}

pub(super) fn scan_task_listing_shared(
    listing: &CachedListing,
    complete: bool,
    gaps: &Cell<bool>,
    keep: &dyn Fn(&TaskRecord) -> bool,
) -> Result<Vec<Arc<TaskRecord>>> {
    let candidates = listing
        .files
        .iter()
        .filter(|(name, _)| !matches!(name.to_str(), Some("INDEX.md" | "TASKS.md")))
        .map(|(_, file)| (&file.path, file.fingerprint));
    scan_fingerprinted_files_shared(candidates, complete, gaps, keep)
}

pub(super) fn scan_fingerprinted_files(
    candidates: Vec<PathBuf>,
    fingerprints: Vec<Option<(u64, u128)>>,
    complete: bool,
    gaps: &Cell<bool>,
    keep: &dyn Fn(&TaskRecord) -> bool,
) -> Result<Vec<TaskRecord>> {
    Ok(
        scan_fingerprinted_files_shared(candidates.iter().zip(fingerprints), complete, gaps, keep)?
            .into_iter()
            .map(Arc::unwrap_or_clone)
            .collect(),
    )
}

pub(super) fn scan_fingerprinted_files_shared<'a>(
    candidates: impl Iterator<Item = (&'a PathBuf, Option<(u64, u128)>)>,
    complete: bool,
    gaps: &Cell<bool>,
    keep: &dyn Fn(&TaskRecord) -> bool,
) -> Result<Vec<Arc<TaskRecord>>> {
    let mut records = Vec::new();
    let mut misses = Vec::new();
    if let Ok(cache) = parsed_task_cache().lock() {
        for (path, fingerprint) in candidates {
            if let Some(at) = fingerprint
                && let Some((seen, record)) = cache.get(path)
                && *seen == at
            {
                if keep(record) {
                    records.push(Arc::clone(record));
                }
            } else {
                misses.push((path, fingerprint));
            }
        }
    } else {
        misses.extend(candidates);
    }
    for (path, fingerprint) in misses {
        records.extend(read_task_file_shared(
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
        && let Ok(cache) = parsed_task_cache().lock()
        && let Some((seen, record)) = cache.get(path)
        && *seen == at
    {
        return Ok(keep(record).then(|| Arc::clone(record)));
    }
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

/// parsed task files keyed by path and live file identity. the daemon's task
/// mirror rescans every task file each tick and almost none change between
/// ticks, so the yaml parse (most of the scan) runs once per file version.
/// a write lands by rename, which moves the mtime. bounded like the session
/// caches: past the cap the map is dropped whole.
pub(super) type ParsedTaskCache =
    Mutex<std::collections::HashMap<PathBuf, ((u64, u128), Arc<TaskRecord>)>>;

// the cap must hold every task file the daemon rescans each tick: past it the
// map drops whole and every scan reparses the yaml again (the lanes held about
// 20k files against the old 16_384 cap, so the cache never stayed warm).
pub(super) const PARSED_TASK_CACHE_MAX: usize = 131_072;

pub(super) fn parsed_task_cache() -> &'static ParsedTaskCache {
    static CACHE: OnceLock<ParsedTaskCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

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
        && let Ok(mut cache) = parsed_task_cache().lock()
    {
        if cache.len() >= PARSED_TASK_CACHE_MAX {
            cache.clear();
        }
        cache.insert(path.to_path_buf(), (fingerprint, Arc::clone(record)));
    }
    Ok(())
}
