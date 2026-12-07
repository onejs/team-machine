use super::*;

pub(super) struct TaskLaneObservations {
    /// a soft read skipped an input it could not read this time, so the
    /// observation may be missing tasks and must not stand for a clean pass.
    pub(super) read_gap: bool,
    pub(super) cache: BTreeMap<String, TaskRecord>,
    pub(super) records: BTreeMap<String, TaskRecord>,
    pub(super) local_records: BTreeMap<String, TaskRecord>,
    pub(super) remote_records: BTreeMap<String, TaskRecord>,
}

pub(super) fn observe_local_lane(
    dir: &Path,
    lane: &GitTaskLane,
    only: Option<&BTreeSet<String>>,
) -> Result<TaskLaneObservations> {
    observe_local_lane_with(dir, lane, only, false)
}

pub(super) fn observe_local_lane_with(
    dir: &Path,
    lane: &GitTaskLane,
    only: Option<&BTreeSet<String>>,
    complete: bool,
) -> Result<TaskLaneObservations> {
    let gaps = Cell::new(false);
    let cache: BTreeMap<String, TaskRecord> =
        scan_files_with(dir, complete, only, &gaps, &|_| true)?
            .into_iter()
            .map(|record| (record.id.clone(), record))
            .collect();
    let mut records = cache.clone();
    let local = ref_records_with(lane, lane.task_prefix(), complete, only, &gaps)?;
    for (_, record, _) in &local {
        merge_into(&mut records, record.clone());
    }
    let mut local_records = BTreeMap::new();
    for (_, record, _) in &local {
        merge_into(&mut local_records, record.clone());
    }
    let mut remote_records = BTreeMap::new();

    if let Some(remote) = lane.remote.as_deref() {
        let prefix = lane.tracking_tasks_prefix(remote);
        let TaskRefListing { refs, live } =
            listed_task_refs_with_live(lane, &prefix, complete, only, &gaps, true)?;
        let mut published_live = BTreeMap::new();
        for (id, record, oid) in records_for_refs_noting(lane, refs, complete, &gaps)? {
            if live.get(&id) == Some(&oid) {
                published_live.insert(id, record.clone());
            }
            merge_into(&mut records, record.clone());
            merge_into(&mut remote_records, record);
        }
        for id in live.keys().filter(|id| !published_live.contains_key(*id)) {
            gaps.set(true);
            records.remove(id);
            local_records.remove(id);
            remote_records.remove(id);
        }
        for (id, published) in published_live {
            if let Some(record) = remote_records.get_mut(&id) {
                pin_claim(record, &published);
            }
        }
    }
    Ok(TaskLaneObservations {
        read_gap: gaps.get(),
        cache,
        records,
        local_records,
        remote_records,
    })
}

/// Install one merge batch while a locked ref must not stall the rest.
///
/// A `.lock` file on a task ref fails its transaction deterministically: git
/// never removes a pre-existing lock, and abandoned locks stay until manual
/// recovery (see [`crate::task_ref_locks`]). Attempting them anyway would
/// fail the whole batch and, through the merge's `?`, the entire sync pass —
/// one stuck ref starving every ref behind it. So refs carrying a lock file
/// are quarantined for this pass *before* attempting the batch: their caches
/// stay the durable outbox, the lock is never touched, and the next pass
/// retries them. A lock raced in between the check and the transaction is
/// quarantined from the error text instead, and the rest retried. Only lock
/// conflicts quarantine; timeouts (a wedged disk fails fast) and other
/// conflicts propagate as before.
///
/// Returns the quarantined `"<id> (<holder>)"` entries for the sync log.
pub(super) fn install_merge_batch(
    lane: &GitTaskLane,
    batch: &mut Vec<TaskRecord>,
) -> Result<Vec<String>> {
    let mut quarantined = Vec::new();
    // quarantine up front what certainly cannot install: a present lock file
    // fails its transaction, and the check is a stat, not a git spawn.
    // an abandoned lock is recovered under the local-refs lock, which
    // excludes every live tm writer; a busy lock just quarantines.
    let refs_lock = batch
        .iter()
        .any(|record| merge_lock_path(lane, &record.id).exists())
        .then(|| lock_task_refs(lane, "local-refs").ok())
        .flatten();
    batch.retain(|record| {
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
    while !batch.is_empty() {
        match update_task_storage(lane, batch, false) {
            Ok(()) => {
                batch.clear();
                break;
            }
            Err(error) if is_git_timeout(&error) => return Err(error),
            Err(error) => {
                let text = format!("{error:#}");
                let named: Vec<(String, PathBuf)> =
                    crate::task_ref_locks::lock_paths_in_error(&lane.git_dir, &text)
                        .into_iter()
                        .filter_map(|lock| {
                            lock_id_in_batch(lane, batch, &lock).map(|id| (id, lock))
                        })
                        .collect();
                if named.is_empty() {
                    return Err(error);
                }
                for (id, lock) in named {
                    quarantined.push(quarantine_entry(lane, &id, &lock));
                    batch.retain(|record| record.id != id);
                }
            }
        }
    }
    Ok(quarantined)
}

/// The lock path a task ref install would need.
pub(super) fn merge_lock_path(lane: &GitTaskLane, id: &str) -> PathBuf {
    lane.git_dir
        .join(format!("{}{id}.lock", lane.task_prefix()))
}

/// One sync-log entry for a quarantined ref: the id plus why its lock stays.
pub(super) fn quarantine_entry(lane: &GitTaskLane, id: &str, lock: &Path) -> String {
    if crate::task_ref_locks::remove_if_abandoned(&lane.git_dir, lock) {
        return format!("{id} (lock written before boot removed; next pass installs it)");
    }
    let holder = crate::task_ref_locks::live_holder(&lane.git_dir, lock)
        .unwrap_or_else(|| "no live holder found".into());
    tracing::warn!(
        "merge quarantined locked task ref {id}: lock {} kept: {holder}",
        lock.display()
    );
    format!("{id} ({holder})")
}

/// The batch id a lock path belongs to, when it names one of our task refs.
pub(super) fn lock_id_in_batch(
    lane: &GitTaskLane,
    batch: &[TaskRecord],
    lock: &Path,
) -> Option<String> {
    batch.iter().find_map(|record| {
        (merge_lock_path(lane, &record.id).as_path() == lock).then(|| record.id.clone())
    })
}

/// Merge the lane's three sources (cache, local refs, remote-tracking refs),
/// writing cache files and ref blobs for anything the merge moves. Local git
/// only — no fetch, no push — returning the ids that changed and want a push.
///
/// Locking: ref reads run lock-free, each cache read-modify-write runs under
/// that task's lock with file IO only, and ref installs serialize separately
/// as guarded transactions (see [`update_task_storage`]). A record whose ref a
/// concurrent writer moves between the read and the install fails the
/// transaction's expected-old and retries on live state; the cache files stay
/// the durable shared state every pass merges, so races converge instead of
/// clobbering.
pub(super) fn reconcile_local(dir: &Path, lane: &GitTaskLane) -> Result<Vec<String>> {
    Ok(reconcile_local_scoped(dir, lane, None)?.changed)
}

/// What one merge pass did, and whether it saw every input it meant to.
pub(super) struct LaneMerge {
    pub(super) changed: Vec<String>,
    /// a soft read skipped an input it could not read this time, so tasks may
    /// be missing from the merge; the caller must not record the pass clean.
    pub(super) read_gap: bool,
    /// `"<id> (<holder>)"` entries for refs skipped behind a `.lock` file
    /// this pass. their caches stay the durable outbox and the next pass
    /// retries them; the caller reports them so the pass stays unclean.
    pub(super) quarantined: Vec<String>,
    pub(super) observed_live: Option<BTreeMap<String, String>>,
    pub(super) untracked: Vec<String>,
}

/// [`reconcile_local`] over only the tasks in `only` (all when `None`). The
/// daemon mirror passes the tasks whose inputs moved since its last clean
/// sync: every other task merged to a fixed point then and its inputs have
/// the same names, sizes, mtimes and ref object ids, so re-merging 8k tasks
/// per tick only burned CPU.
pub(super) fn reconcile_local_scoped(
    dir: &Path,
    lane: &GitTaskLane,
    only: Option<&BTreeSet<String>>,
) -> Result<LaneMerge> {
    reconcile_local_scoped_excluding(dir, lane, only, &BTreeSet::new(), false)
}

pub(super) fn reconcile_local_scoped_excluding(
    dir: &Path,
    lane: &GitTaskLane,
    only: Option<&BTreeSet<String>>,
    excluded: &BTreeSet<String>,
    require_live_tracking: bool,
) -> Result<LaneMerge> {
    let TaskLaneObservations {
        read_gap,
        cache,
        mut records,
        mut local_records,
        mut remote_records,
    } = observe_local_lane(dir, lane, only)?;
    let mut observed_live = None;
    let mut untracked = Vec::new();
    if require_live_tracking {
        let remote = lane
            .remote
            .as_deref()
            .context("partial sync requires a remote")?;
        let prefix = lane.tracking_tasks_prefix(remote);
        let refs = git_output(
            lane,
            &["for-each-ref", "--format=%(refname) %(objectname)", &prefix],
        )?;
        anyhow::ensure!(refs.status.success(), "cannot snapshot live tracking refs");
        let live: Vec<_> = String::from_utf8(refs.stdout)?
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter_map(|(name, oid)| name.strip_prefix(&prefix).map(|id| (id, oid)))
            .filter(|(id, _)| records.contains_key(*id))
            .map(|(id, oid)| (id.to_string(), oid.to_string()))
            .collect();
        let observed: BTreeMap<_, _> = live.iter().cloned().collect();
        untracked = records
            .keys()
            .filter(|id| !observed.contains_key(*id))
            .cloned()
            .collect();
        observed_live = Some(observed);
        remote_records = records_for_refs(lane, live, true)?
            .into_iter()
            .map(|(id, record, _)| (id, record))
            .collect();
        let targets: Vec<_> = remote_records
            .keys()
            .map(|id| format!("{}{id}", lane.task_prefix()))
            .collect();
        let refs = task_ref_snapshot(lane, &targets)?;
        let live_local = targets
            .iter()
            .filter_map(|target| {
                refs.get(target)
                    .map(|oid| (target[lane.task_prefix().len()..].to_string(), oid.clone()))
            })
            .collect();
        local_records = records_for_refs(lane, live_local, true)?
            .into_iter()
            .map(|(id, record, _)| (id, record))
            .collect();
        records = cache.clone();
        for record in local_records.values().chain(remote_records.values()) {
            merge_into(&mut records, record.clone());
        }
    }
    records.retain(|id, _| {
        !excluded.contains(id) && (!require_live_tracking || remote_records.contains_key(id))
    });
    if !require_live_tracking && let Some(remote) = lane.remote.as_deref() {
        join_archive_snapshot(lane, remote, &mut local_records)?;
    }
    let remote_matches_record = |record: &TaskRecord| {
        lane.remote.is_none()
            || remote_records
                .get(&record.id)
                .is_some_and(|remote| records_converged(remote, record))
    };
    // durable reads merge overlays and the archive. publication must also
    // compare the individual refs: an overlay can still trail that join.
    let targets: Vec<_> = records
        .values()
        .filter(|record| {
            !cache
                .get(&record.id)
                .is_some_and(|cached| records_converged(cached, record))
                || !local_records
                    .get(&record.id)
                    .is_some_and(|local| records_converged(local, record))
        })
        .map(|record| format!("{}{}", lane.task_prefix(), record.id))
        .collect();
    let current_local = if targets.is_empty() {
        BTreeMap::new()
    } else {
        let refs = task_ref_snapshot(lane, &targets)?;
        let objects = targets
            .iter()
            .filter_map(|target| {
                refs.get(target)
                    .map(|oid| (target[lane.task_prefix().len()..].to_string(), oid.clone()))
            })
            .collect();
        records_for_refs(lane, objects, true)?
            .into_iter()
            .map(|(id, record, _)| (id, record))
            .collect()
    };
    let mut changed = Vec::new();
    let mut storage_updates = Vec::new();
    let mut quarantined = Vec::new();
    for mut record in records.into_values() {
        // the shared remote's state (else this lane's ref) is the published
        // claim; the fold's own pick must not stand in for it.
        if let Some(published) = remote_records
            .get(&record.id)
            .or_else(|| local_records.get(&record.id))
        {
            pin_claim(&mut record, published);
        }
        let cache_matches = cache
            .get(&record.id)
            .is_some_and(|cached| records_converged(cached, &record));
        let local_matches = local_records
            .get(&record.id)
            .is_some_and(|local| records_converged(local, &record));
        let remote_matches = remote_matches_record(&record);
        // an unchanged record needs no lock or per-task git subprocess.
        if cache_matches && local_matches {
            if !remote_matches {
                changed.push(record.id.clone());
            }
            continue;
        }
        // merge the batched live-ref snapshot, then the cache under its task
        // lock. the final transaction rereads and merges every selected ref.
        let current_local = current_local.get(&record.id);
        if let Some(current) = current_local {
            record = merge_records(record, current.clone());
        }
        {
            let _task_lock = lock_task_file(dir, &record.id)?;
            let path = paths::task_record_path(dir, &record.id)?;
            // the cloud owns this task now; git neither rewrites nor republishes it.
            if cached_cloud_version(&path)?.is_some() {
                continue;
            }
            let current_cache = if path.try_exists()? {
                Some(load_record(dir, &record.id)?)
            } else {
                None
            };
            if let Some(current) = &current_cache {
                record = merge_records(record, current.clone());
            }
            if let Some(published) = remote_records.get(&record.id).or(current_local) {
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
        // publish the ref when the merge moved it. a concurrent writer
        // moving the ref under us fails the guarded
        // transaction below, whose retry rebuilds on live state.
        if !local_matches || current_local.is_some_and(|local| !records_converged(local, &record)) {
            storage_updates.push(record.clone());
        }
        let remote_matches = remote_matches_record(&record);
        if !local_matches || !remote_matches {
            changed.push(record.id.clone());
        }
        // bound one transaction's size during a large migration. a locked
        // ref quarantines for this pass instead of failing its whole batch.
        if storage_updates.len() >= 64 {
            quarantined.extend(install_merge_batch(lane, &mut storage_updates)?);
        }
    }
    quarantined.extend(install_merge_batch(lane, &mut storage_updates)?);
    Ok(LaneMerge {
        changed,
        read_gap,
        quarantined,
        observed_live,
        untracked,
    })
}

/// Adopt the fetched archive tree into the local one. A compactor may still
/// be publishing its local tree, so adopting a fetched tree must retain it;
/// concurrent compactors move the archive ref, so the install is
/// compare-and-swap on the live old with a bounded rebuild-and-retry.
pub(super) fn join_archive_snapshot(
    lane: &GitTaskLane,
    remote: &str,
    local_records: &mut BTreeMap<String, TaskRecord>,
) -> Result<()> {
    let tracking = lane.tracking_archive(remote);
    for attempt in 1..=REF_TRANSACTION_ATTEMPTS {
        let Some(tracking_oid) = git_stdout(lane, &["rev-parse", "--verify", &tracking])? else {
            return Ok(());
        };
        let local_oid = git_stdout(lane, &["rev-parse", "--verify", lane.archive_ref()])?;
        if local_oid.as_deref() == Some(&tracking_oid) {
            return Ok(());
        }
        let before = archive_entries(lane, lane.archive_ref())?;
        let mut entries = before.clone();
        let tracking_entries = archive_entries(lane, &tracking)?;
        let conflicts: Vec<_> = tracking_entries
            .iter()
            .filter_map(|(id, oid)| {
                before
                    .get(id)
                    .filter(|local| *local != oid)
                    .map(|local| (id.clone(), local.clone(), oid.clone()))
            })
            .collect();
        // a large fetched archive can differ in thousands of records. use the
        // same bounded object reader and batch hasher as ordinary publication.
        let objects = conflicts
            .iter()
            .flat_map(|(id, local, remote)| {
                [(id.clone(), local.clone()), (id.clone(), remote.clone())]
            })
            .collect();
        let objects: BTreeMap<_, _> = records_for_refs(lane, objects, true)?
            .into_iter()
            .map(|(_, record, oid)| (oid, record))
            .collect();
        let merged = conflicts
            .iter()
            .map(|(_, local, remote)| {
                let published = objects
                    .get(remote)
                    .context("missing remote archive object")?;
                let local = objects.get(local).context("missing local archive object")?;
                let mut record = merge_records(local.clone(), published.clone());
                pin_claim(&mut record, published);
                Ok(record)
            })
            .collect::<Result<Vec<_>>>()?;
        for (id, oid) in tracking_entries {
            entries.insert(id, oid);
        }
        for ((id, _, _), oid) in conflicts.iter().zip(hash_task_blobs(lane, &merged)?) {
            entries.insert(id.clone(), oid);
        }
        if entries == before {
            return Ok(());
        }
        let tree = entries
            .iter()
            .map(|(id, oid)| format!("100644 blob {oid}\t{id}.md\n"))
            .collect::<String>();
        let oid = git_input(lane, &["mktree"], tree.as_bytes())?;
        let installed = git_output(
            lane,
            &[
                "update-ref",
                lane.archive_ref(),
                &oid,
                &local_oid.unwrap_or_else(|| "0".repeat(oid.len())),
            ],
        )?;
        if installed.status.success() {
            local_records.clear();
            for (_, record, _) in ref_records(lane, lane.task_prefix())? {
                merge_into(local_records, record);
            }
            return Ok(());
        }
        // lost the install to a concurrent compactor: rebuild on the
        // winner's tree. timeouts already propagated from the reads above.
        if attempt < REF_TRANSACTION_ATTEMPTS {
            ref_transaction_backoff(attempt);
        }
    }
    bail!("task archive join did not converge");
}

/// Order-insensitive equality for sync decisions. Union fields append
/// first-seen-first, so two lanes holding the same SETS can list them in
/// different ORDERS; treating that as "changed" would rewrite the ref, move
/// the lane fingerprint, and push on every tick without any content ever
/// differing. scalar values, `extra`, and effective timestamps compare exactly.
pub(super) fn records_converged(a: &TaskRecord, b: &TaskRecord) -> bool {
    if a == b {
        return true;
    }
    let (a_scalars, a_sets, a_links) = comparison_fields(a);
    let (b_scalars, b_sets, b_links) = comparison_fields(b);
    if a_scalars != b_scalars {
        return false;
    }
    if a.field_marks != b.field_marks
        && !a.field_marks.keys().chain(b.field_marks.keys()).all(|key| {
            if SCALAR_MARKS.contains(&key.as_str()) {
                mark_of(a, key) == mark_of(b, key)
            } else {
                a.field_marks.get(key) == b.field_marks.get(key)
            }
        })
    {
        return false;
    }
    a_sets
        .into_iter()
        .zip(b_sets)
        .all(|(a, b)| unordered_equal(a, b))
        && unordered_equal(a_links, b_links)
}

pub(super) fn comparison_fields(
    record: &TaskRecord,
) -> (impl PartialEq + '_, [&[String]; 6], &[TaskLink]) {
    let TaskRecord {
        id,
        title,
        status,
        body,
        active_form,
        owner_status,
        placement,
        assignees,
        labels,
        priority,
        parent_id,
        project,
        origin_project,
        backend,
        claimed_by,
        claimed_at,
        claimed_by_machine,
        sessions,
        commits,
        recovery_ref,
        evidence:
            TaskEvidence {
                summary,
                commands,
                artifacts,
            },
        created_at,
        updated_at,
        links,
        extra,
        field_marks: _,
    } = record;
    (
        (
            (
                id,
                title,
                status,
                body,
                active_form,
                owner_status,
                priority,
                parent_id,
                project,
                origin_project,
                backend,
                placement,
            ),
            (
                claimed_by,
                claimed_at,
                claimed_by_machine,
                recovery_ref,
                summary,
                created_at,
                updated_at,
                extra,
            ),
        ),
        [assignees, labels, sessions, commits, commands, artifacts],
        links,
    )
}

pub(super) fn unordered_equal<T: Ord>(a: &[T], b: &[T]) -> bool {
    if a == b {
        return true;
    }
    if a.len() != b.len() {
        return false;
    }
    let mut a: Vec<_> = a.iter().collect();
    let mut b: Vec<_> = b.iter().collect();
    a.sort_unstable();
    b.sort_unstable();
    a == b
}

pub(super) const SCALAR_MARKS: [&str; 11] = [
    MARK_TITLE,
    MARK_STATUS,
    MARK_BODY,
    MARK_PRIORITY,
    MARK_PARENT,
    MARK_ACTIVE_FORM,
    MARK_OWNER_STATUS,
    MARK_PLACEMENT,
    MARK_CLAIM,
    MARK_EVIDENCE_SUMMARY,
    MARK_RECOVERY_REF,
];

pub(super) fn normalized_for_compare(mut record: TaskRecord) -> TaskRecord {
    // unstamped fields already carry the creation clock. materializing that
    // same clock during a merge must not create a new individual task ref.
    for key in SCALAR_MARKS {
        let mark = mark_of(&record, key);
        record.field_marks.entry(key.to_string()).or_insert(mark);
    }
    record.assignees.sort();
    record.labels.sort();
    record.sessions.sort();
    record.commits.sort();
    record.evidence.commands.sort();
    record.evidence.artifacts.sort();
    record.links.sort_by(|x, y| {
        (&x.backend, &x.remote_id, &x.remote_url).cmp(&(&y.backend, &y.remote_id, &y.remote_url))
    });
    record
}

/// Field-mark keys for the scalar fields [`merge_records`] resolves per
/// field. Union fields (sessions, links, extra) carry no marks;
/// assignees, labels and commits carry per-item tombstone marks instead.
pub(super) const MARK_TITLE: &str = "title";
pub(super) const MARK_STATUS: &str = "status";
pub(super) const MARK_BODY: &str = "body";
pub(super) const MARK_PRIORITY: &str = "priority";
pub(super) const MARK_PARENT: &str = "parent";
pub(super) const MARK_ACTIVE_FORM: &str = "active_form";
pub(super) const MARK_PLACEMENT: &str = "placement";
pub(crate) const MARK_OWNER_STATUS: &str = "owner_status";
pub(super) const MARK_CLAIM: &str = "claim";
pub(super) const MARK_EVIDENCE_SUMMARY: &str = "evidence_summary";
pub(super) const MARK_RECOVERY_REF: &str = "recovery_ref";
/// per-assignee marks: assignees union across copies, so a removal is a
/// stamped tombstone that beats any add made before it.
pub(super) const MARK_ASSIGNED: &str = "assigned:";
pub(super) const MARK_UNASSIGNED: &str = "unassigned:";

/// whether `id`'s latest removal is newer than its latest add.
pub(super) fn assignee_removed(marks: &BTreeMap<String, u64>, id: &str) -> bool {
    let removed = marks.get(&format!("{MARK_UNASSIGNED}{id}")).copied();
    let added = marks
        .get(&format!("{MARK_ASSIGNED}{id}"))
        .copied()
        .unwrap_or(0);
    removed.is_some_and(|removed| removed > added)
}

// label membership uses per-item marks so stale peers cannot restore removals.
pub(super) const MARK_LABEL_ADDED: &str = "label_added:";
pub(super) const MARK_LABEL_REMOVED: &str = "label_removed:";

pub(super) fn label_removed(marks: &BTreeMap<String, u64>, label: &str) -> bool {
    let removed = marks.get(&format!("{MARK_LABEL_REMOVED}{label}")).copied();
    let added = marks
        .get(&format!("{MARK_LABEL_ADDED}{label}"))
        .copied()
        .unwrap_or(0);
    removed.is_some_and(|removed| removed > added)
}

pub(super) fn stamp_label(record: &mut TaskRecord, label: &str, removing: bool) {
    let added = format!("{MARK_LABEL_ADDED}{label}");
    let removed = format!("{MARK_LABEL_REMOVED}{label}");
    // order observed operations even within one millisecond or after clock skew.
    let previous = record
        .field_marks
        .get(&added)
        .copied()
        .unwrap_or(0)
        .max(record.field_marks.get(&removed).copied().unwrap_or(0));
    record.field_marks.insert(
        if removing { removed } else { added },
        now_ms().max(previous.saturating_add(1)),
    );
}

/// per-commit marks: commits union across copies, so removing an erroneous
/// link is a stamped tombstone that beats any link made before it — the same
/// shape as the assignee tombstones above.
pub(super) const MARK_COMMIT_LINKED: &str = "commit_linked:";
pub(super) const MARK_COMMIT_UNLINKED: &str = "commit_unlinked:";

/// whether `sha`'s latest unlink is newer than its latest link.
pub(super) fn commit_removed(marks: &BTreeMap<String, u64>, sha: &str) -> bool {
    let removed = marks.get(&format!("{MARK_COMMIT_UNLINKED}{sha}")).copied();
    let added = marks
        .get(&format!("{MARK_COMMIT_LINKED}{sha}"))
        .copied()
        .unwrap_or(0);
    removed.is_some_and(|removed| removed > added)
}

pub(super) const MARK_EDITED_BY: &str = "edited_by:";
/// a write with no session behind it: a person through the daemon, or the
/// daemon itself.
pub(crate) const EDITOR_PERSON: &str = "person";
pub(crate) const EDITOR_TEAM_MACHINE: &str = "team-machine";

/// marks merge by key at their newest stamp, so every machine agrees on the
/// latest editor without a scalar field to reconcile.
pub(super) fn stamp_editor(record: &mut TaskRecord, editor: Option<&str>) {
    let editor = editor.map(str::to_owned).unwrap_or_else(|| {
        crate::authorization::current_session().unwrap_or_else(|| EDITOR_TEAM_MACHINE.into())
    });
    record
        .field_marks
        .insert(format!("{MARK_EDITED_BY}{editor}"), now_ms());
}

/// Stamp a scalar field's last-writer mark at now.
pub(super) fn stamp_mark(record: &mut TaskRecord, key: &str) {
    let other = key
        .strip_prefix(MARK_ASSIGNED)
        .map(|id| format!("{MARK_UNASSIGNED}{id}"))
        .or_else(|| {
            key.strip_prefix(MARK_UNASSIGNED)
                .map(|id| format!("{MARK_ASSIGNED}{id}"))
        });
    let mark = if let Some(other) = other {
        let id = key
            .strip_prefix(MARK_ASSIGNED)
            .or_else(|| key.strip_prefix(MARK_UNASSIGNED))
            .unwrap();
        record.field_marks.insert(
            format!("assignment_event:{id}:{:032x}", rand::random::<u128>()),
            1,
        );
        let previous = record
            .field_marks
            .get(key)
            .copied()
            .unwrap_or(0)
            .max(record.field_marks.get(&other).copied().unwrap_or(0));
        now_ms().max(previous.saturating_add(1))
    } else {
        now_ms()
    };
    record.field_marks.insert(key.to_string(), mark);
}

/// A field's effective last-writer mark: the recorded stamp, else the
/// creation time (`claimed_at` for the claim, which is itself a write time).
/// Records that predate marks therefore read as "every field dates to
/// creation", so a marked write always beats an unmarked field.
/// When the `doing` line was last written.
pub(crate) fn active_form_written_at(record: &TaskRecord) -> u64 {
    mark_of(record, MARK_ACTIVE_FORM)
}

pub(super) fn mark_of(record: &TaskRecord, key: &str) -> u64 {
    if let Some(mark) = record.field_marks.get(key) {
        return *mark;
    }
    if key == MARK_CLAIM {
        return record.claimed_at.unwrap_or(record.created_at);
    }
    record.created_at
}

/// Last-writer-wins pick between two values with their effective marks.
/// Commutative by construction (the tie-break is a total order on the
/// values), so merges converge no matter which side is `a` or in what order
/// a lane folds cache, local, and remote copies together.
pub(super) fn pick_lww<T: Ord>(a_mark: u64, a_value: T, b_mark: u64, b_value: T) -> (u64, T) {
    match a_mark.cmp(&b_mark) {
        std::cmp::Ordering::Greater => (a_mark, a_value),
        std::cmp::Ordering::Less => (b_mark, b_value),
        std::cmp::Ordering::Equal if a_value >= b_value => (a_mark, a_value),
        std::cmp::Ordering::Equal => (b_mark, b_value),
    }
}

/// Claim history. Every claim, release, takeover and rollback is a *state*
/// that names the state it was written on (its predecessor) by content id,
/// kept as a keyed field mark:
/// `claim_state:<id>:<mark>:<holder>:<machine>:<claimed_at>:<pred>` -> mark,
/// with `:` and `%` escaped inside ids, `~` for none, `=` prefixing a value,
/// and pred `f` (first claim of an unheld base), `l` (a record written
/// before history existed: ancestry unknown) or `o:<id>`. The id is a digest
/// of every field including the predecessor's id, so independent releases
/// that share a mark and carry no holder are still distinct states, and a
/// successor reaches only the lineage it was written on. A record is the set
/// of its states, merging is set union, and `claim_current:<id>` names which
/// state the scalar claim fields currently show. The visible claim is derived
/// by [`claim_winner`], so no grouping or order of cache, local and remote
/// folds can drop a candidate. History only grows while a task is open: one
/// state key of about 150 bytes per transition, plus a single current key
/// that is rewritten, not retained. Once a task is terminal its claim no
/// longer resolves anything, so installing a claim set keeps only the
/// winner and the superseded states are compacted away; a later claim after
/// a reopen names that winner as its predecessor. Resolving a set costs
/// O(n log n) in ordered maps.
pub(super) const MARK_CLAIM_STATE: &str = "claim_state:";
pub(super) const MARK_CLAIM_CURRENT: &str = "claim_current:";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct ClaimId(pub(super) String);

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ClaimPred {
    First,
    Legacy,
    Of(ClaimId),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct ClaimState {
    pub(super) id: ClaimId,
    pub(super) mark: u64,
    pub(super) holder: Option<String>,
    pub(super) machine: Option<String>,
    pub(super) claimed_at: Option<u64>,
    pub(super) pred: ClaimPred,
}

pub(super) fn escape_claim_token(value: &str) -> String {
    value.replace('%', "%25").replace(':', "%3A")
}

pub(super) fn unescape_claim_token(value: &str) -> String {
    value.replace("%3A", ":").replace("%25", "%")
}

pub(super) fn encode_claim_option(value: Option<&str>) -> String {
    match value {
        None => "~".to_string(),
        Some(value) => format!("={}", escape_claim_token(value)),
    }
}

pub(super) fn decode_claim_option(token: &str) -> Option<Option<String>> {
    if token == "~" {
        Some(None)
    } else {
        token
            .strip_prefix('=')
            .map(|value| Some(unescape_claim_token(value)))
    }
}

pub(super) fn encode_claim_pred(pred: &ClaimPred) -> String {
    match pred {
        ClaimPred::First => "f".to_string(),
        ClaimPred::Legacy => "l".to_string(),
        ClaimPred::Of(id) => format!("o:{}", id.0),
    }
}

impl ClaimState {
    pub(super) fn new(
        mark: u64,
        holder: Option<String>,
        machine: Option<String>,
        claimed_at: Option<u64>,
        pred: ClaimPred,
    ) -> Self {
        let body = format!(
            "{mark}:{}:{}:{}:{}",
            encode_claim_option(holder.as_deref()),
            encode_claim_option(machine.as_deref()),
            claimed_at.map_or_else(|| "~".to_string(), |at| at.to_string()),
            encode_claim_pred(&pred)
        );
        let digest = crate::crypto::sha256(body.as_bytes());
        let id = ClaimId(
            digest[..16]
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
        );
        Self {
            id,
            mark,
            holder,
            machine,
            claimed_at,
            pred,
        }
    }

    pub(super) fn key(&self) -> String {
        format!(
            "{MARK_CLAIM_STATE}{}:{}:{}:{}:{}:{}",
            self.id.0,
            self.mark,
            encode_claim_option(self.holder.as_deref()),
            encode_claim_option(self.machine.as_deref()),
            self.claimed_at
                .map_or_else(|| "~".to_string(), |at| at.to_string()),
            encode_claim_pred(&self.pred)
        )
    }

    pub(super) fn decode(key: &str) -> Option<Self> {
        let tokens: Vec<&str> = key.strip_prefix(MARK_CLAIM_STATE)?.split(':').collect();
        if tokens.len() < 6 {
            return None;
        }
        let pred = match (tokens[5], tokens.len()) {
            ("f", 6) => ClaimPred::First,
            ("l", 6) => ClaimPred::Legacy,
            ("o", 7) => ClaimPred::Of(ClaimId(tokens[6].to_string())),
            _ => return None,
        };
        let claimed_at = match tokens[4] {
            "~" => None,
            at => Some(at.parse().ok()?),
        };
        let state = Self::new(
            tokens[1].parse().ok()?,
            decode_claim_option(tokens[2])?,
            decode_claim_option(tokens[3])?,
            claimed_at,
            pred,
        );
        (state.id.0 == tokens[0]).then_some(state)
    }

    /// whether the record's scalar claim fields are exactly this state.
    pub(super) fn shown_by(&self, record: &TaskRecord) -> bool {
        self.mark == mark_of(record, MARK_CLAIM)
            && self.holder == record.claimed_by
            && self.machine == record.claimed_by_machine
            && self.claimed_at == record.claimed_at
    }

    /// sibling order: the earliest competing state first.
    pub(super) fn sibling_key(&self) -> (u64, Option<String>, ClaimId) {
        (self.mark, self.holder.clone(), self.id.clone())
    }
}

/// whether the record's claim fields describe a claim or release that ever
/// happened: a holder, or a claim mark written by a claim, release, takeover
/// or rollback. The merge itself stamps a claim mark only for a claim state.
pub(super) fn has_claim_history(record: &TaskRecord) -> bool {
    record.claimed_by.is_some()
        || record.field_marks.contains_key(MARK_CLAIM)
        || record
            .field_marks
            .keys()
            .any(|key| key.starts_with(MARK_CLAIM_STATE))
}

/// the recorded state the record's claim fields show: only the stored
/// current id counts, and only while the scalar mark, holder, machine and
/// claimed_at all still equal that state's. A scalar that merely equals some
/// other recorded state proves nothing about ancestry.
pub(super) fn recorded_current(record: &TaskRecord) -> Option<ClaimState> {
    record
        .field_marks
        .keys()
        .filter_map(|key| key.strip_prefix(MARK_CLAIM_CURRENT))
        .find_map(|id| {
            record
                .field_marks
                .keys()
                .filter_map(|key| ClaimState::decode(key))
                .find(|state| state.id.0 == id && state.shown_by(record))
        })
}

pub(crate) fn released_claim_of(record: &TaskRecord, session: &str) -> bool {
    if record.claimed_by.is_some() {
        return false;
    }
    let mut state = recorded_current(record);
    while let Some(ClaimState {
        pred: ClaimPred::Of(previous),
        ..
    }) = state
    {
        state = record
            .field_marks
            .keys()
            .filter_map(|key| ClaimState::decode(key))
            .find(|claim| claim.id == previous);
        if let Some(holder) = state.as_ref().and_then(|claim| claim.holder.as_deref()) {
            return holder == session;
        }
    }
    false
}

/// the unknown-ancestry state for the record's scalar claim fields.
pub(super) fn legacy_state(record: &TaskRecord) -> ClaimState {
    ClaimState::new(
        mark_of(record, MARK_CLAIM),
        record.claimed_by.clone(),
        record.claimed_by_machine.clone(),
        record.claimed_at,
        ClaimPred::Legacy,
    )
}

/// every claim state a record holds: its recorded states plus, when no
/// valid current id vouches for the scalar claim fields (a record written
/// before history existed, or by a binary that does not know it), one
/// `Legacy` state for them. Legacy ancestry is unknown, so nothing is ever
/// inferred from the provenance `sessions`, timestamps or scalar equality.
pub(super) fn claim_states(record: &TaskRecord) -> BTreeSet<ClaimState> {
    let mut states: BTreeSet<ClaimState> = record
        .field_marks
        .keys()
        .filter_map(|key| ClaimState::decode(key))
        .collect();
    if has_claim_history(record) && recorded_current(record).is_none() {
        states.insert(legacy_state(record));
    }
    states
}

/// the state the record's scalar claim fields show: the valid recorded
/// current state, else the record's own Legacy state.
pub(super) fn shown_claim(record: &TaskRecord) -> Option<ClaimId> {
    if let Some(state) = recorded_current(record) {
        return Some(state.id);
    }
    has_claim_history(record).then(|| legacy_state(record).id)
}

/// The claim a set of states resolves to. Walk from a start state, always
/// stepping to the earliest child, until a state has none. With `published`
/// (the state the shared remote currently shows, supplied by the caller that
/// read it) the walk starts there: only its explicit descendants change a
/// published owner, never an unrelated lineage or a larger clock. Without
/// it, the walk starts at the best root: claims before releases of unknown
/// ancestry, then earliest, so concurrent claims keep the first claimant.
/// After a common release the first competing claim keeps the task and only
/// its own descendants advance; a later sibling is a dead branch.
pub(super) fn claim_winner(
    states: &BTreeSet<ClaimState>,
    published: Option<&ClaimId>,
) -> Option<ClaimState> {
    let by_id: BTreeMap<&ClaimId, &ClaimState> =
        states.iter().map(|state| (&state.id, state)).collect();
    let mut children: BTreeMap<&ClaimId, Vec<&ClaimState>> = BTreeMap::new();
    for state in states {
        if let ClaimPred::Of(parent) = &state.pred {
            children.entry(parent).or_default().push(state);
        }
    }
    let mut current = match published {
        Some(id) => *by_id.get(id)?,
        None => states
            .iter()
            .filter(|state| match &state.pred {
                ClaimPred::Of(parent) => !by_id.contains_key(parent),
                _ => true,
            })
            .min_by_key(|state| (state.holder.is_none(), state.sibling_key()))?,
    };
    let mut visited: BTreeSet<&ClaimId> = BTreeSet::new();
    while visited.insert(&current.id) {
        let next = children
            .get(&current.id)
            .into_iter()
            .flatten()
            .filter(|child| !visited.contains(&child.id))
            .min_by_key(|child| child.sibling_key());
        match next {
            Some(child) => current = child,
            None => break,
        }
    }
    Some(current.clone())
}

/// install a claim set on a record: the recorded states, the scalar claim
/// fields of the winner, the claim mark naming it and its current id.
pub(super) fn install_claim(
    record: &mut TaskRecord,
    states: &BTreeSet<ClaimState>,
    winner: Option<&ClaimState>,
) {
    record.field_marks.retain(|key, _| {
        !key.starts_with(MARK_CLAIM_STATE) && !key.starts_with(MARK_CLAIM_CURRENT)
    });
    // a winning Legacy state is the record's own scalar claim fields: it is
    // rederived from them on every read, so storing it would rewrite records
    // (and archive trees) whose claim never changed.
    let derived = winner.filter(|winner| winner.pred == ClaimPred::Legacy);
    // a terminal task's claim resolves nothing further: keep only the winner
    // so superseded states compact away on the next write that installs a
    // claim set (a fold, pin or claim transition).
    let compact = record.status.is_terminal();
    for state in states {
        if derived != Some(state) && (!compact || winner == Some(state)) {
            record.field_marks.insert(state.key(), state.mark);
        }
    }
    if let Some(winner) = winner {
        record.claimed_by.clone_from(&winner.holder);
        record.claimed_at = winner.claimed_at;
        record.claimed_by_machine.clone_from(&winner.machine);
        if derived.is_none() || mark_of(record, MARK_CLAIM) != winner.mark {
            record
                .field_marks
                .insert(MARK_CLAIM.to_string(), winner.mark);
        }
        if derived.is_none() {
            record
                .field_marks
                .insert(format!("{MARK_CLAIM_CURRENT}{}", winner.id.0), winner.mark);
        }
    }
}

/// Resolve `record`'s claim against the state the shared remote currently
/// holds (`published`, a record read from the tracking ref or the ref being
/// replaced). Every path that stores or serves a folded record calls this
/// after its last fold, so a later fold cannot show another lineage's owner.
pub(super) fn pin_claim(record: &mut TaskRecord, published: &TaskRecord) {
    let published_states = claim_states(published);
    let Some(shown) = shown_claim(published) else {
        return;
    };
    let mut states = claim_states(record);
    states.extend(published_states);
    let winner = claim_winner(&states, Some(&shown));
    install_claim(record, &states, winner.as_ref());
}

/// append one claim state describing the record's new claim fields, naming
/// the state the record showed. The mark is strictly after every state held,
/// so back-to-back transitions on one record (release then claim) stay
/// ordered inside one clock tick.
/// The dispatch fence. Every claim transition writes a new claim state whose
/// mark is above every mark before it, linked to the state it replaced, so the
/// lineage is the task's claim epochs. A session that held an earlier epoch
/// and was superseded (released, swept, transferred or taken over, and now held
/// by another session) may not move the task's status or release the newer
/// claim: a wedged worker whose task was reassigned cannot overwrite its
/// successor's state. People write as `person` and are never fenced; the
/// holder's lead (an ancestor session) keeps authority; a session that never
/// held the task is not a dispatched worker of it and is not fenced either.
pub(super) fn refuse_superseded_claimant(record: &TaskRecord, editor: &str) -> Result<()> {
    if matches!(editor, EDITOR_PERSON | EDITOR_TEAM_MACHINE) {
        return Ok(());
    }
    let Some(holder) = record
        .claimed_by
        .as_deref()
        .filter(|holder| *holder != editor)
    else {
        return Ok(());
    };
    let states = claim_states(record);
    let by_id: BTreeMap<&ClaimId, &ClaimState> =
        states.iter().map(|state| (&state.id, state)).collect();
    let Some(mut current) = shown_claim(record).and_then(|id| by_id.get(&id).copied()) else {
        return Ok(());
    };
    let mut visited = BTreeSet::new();
    let superseded = loop {
        if !visited.insert(&current.id) {
            break false;
        }
        if current.holder.as_deref() == Some(editor) {
            break true;
        }
        match &current.pred {
            ClaimPred::Of(parent) => match by_id.get(parent) {
                Some(parent) => current = parent,
                None => break false,
            },
            ClaimPred::First | ClaimPred::Legacy => break false,
        }
    };
    if superseded && !crate::authorization::is_descendant_of(holder, editor) {
        bail!(
            "task `{}` was reassigned: {holder} holds it now, so {editor}'s earlier claim no longer authorizes a status change or release. \
             a person or {holder}'s lead can change it; otherwise leave it to {holder}",
            record.id
        );
    }
    Ok(())
}

pub(super) fn write_claim_state(
    record: &mut TaskRecord,
    holder: Option<String>,
    machine: Option<String>,
    claimed_at: impl FnOnce(u64) -> Option<u64>,
) {
    let mut states = claim_states(record);
    let pred = shown_claim(record).map_or(ClaimPred::First, ClaimPred::Of);
    let mark = states
        .iter()
        .map(|state| state.mark)
        .max()
        .map_or_else(now_ms, |held| now_ms().max(held + 1));
    let state = ClaimState::new(mark, holder, machine, claimed_at(mark), pred);
    states.insert(state.clone());
    install_claim(record, &states, Some(&state));
}

pub(super) fn merge_into(records: &mut BTreeMap<String, TaskRecord>, incoming: TaskRecord) {
    match records.remove(&incoming.id) {
        None => {
            records.insert(incoming.id.clone(), incoming);
        }
        Some(current) => {
            let merged = merge_records(current, incoming);
            records.insert(merged.id.clone(), merged);
        }
    }
}

/// Converge two copies of one task. Scalar fields resolve per field,
/// last-writer-wins by each field's mark ([`mark_of`]): two machines editing
/// different fields (a body here, a status there) keep both changes, where
/// whole-record newest-wins used to drop the older record's half. Collection
/// fields union; `extra` resolves per key the same LWW way. Commutative, so
/// every fold order (cache, local ref, remote ref) lands on the same record.
pub(super) fn merge_records(mut a: TaskRecord, mut b: TaskRecord) -> TaskRecord {
    let (title_mark, title) = pick_lww(
        mark_of(&a, MARK_TITLE),
        std::mem::take(&mut a.title),
        mark_of(&b, MARK_TITLE),
        std::mem::take(&mut b.title),
    );
    let (status_mark, status) = pick_lww(
        mark_of(&a, MARK_STATUS),
        a.status,
        mark_of(&b, MARK_STATUS),
        b.status,
    );
    let (body_mark, body) = pick_lww(
        mark_of(&a, MARK_BODY),
        std::mem::take(&mut a.body),
        mark_of(&b, MARK_BODY),
        std::mem::take(&mut b.body),
    );
    let (priority_mark, priority) = pick_lww(
        mark_of(&a, MARK_PRIORITY),
        a.priority,
        mark_of(&b, MARK_PRIORITY),
        b.priority,
    );
    let (parent_mark, parent_id) = pick_lww(
        mark_of(&a, MARK_PARENT),
        a.parent_id.take(),
        mark_of(&b, MARK_PARENT),
        b.parent_id.take(),
    );
    let (active_form_mark, active_form) = pick_lww(
        mark_of(&a, MARK_ACTIVE_FORM),
        a.active_form.take(),
        mark_of(&b, MARK_ACTIVE_FORM),
        b.active_form.take(),
    );
    let (owner_status_mark, owner_status) = pick_lww(
        mark_of(&a, MARK_OWNER_STATUS),
        a.owner_status.take(),
        mark_of(&b, MARK_OWNER_STATUS),
        b.owner_status.take(),
    );
    let (placement_mark, placement) = pick_lww(
        mark_of(&a, MARK_PLACEMENT),
        a.placement.take(),
        mark_of(&b, MARK_PLACEMENT),
        b.placement.take(),
    );
    let mut claim_states_union = claim_states(&a);
    claim_states_union.extend(claim_states(&b));
    let claim_winner_state = claim_winner(&claim_states_union, None);
    let (evidence_summary_mark, evidence_summary) = pick_lww(
        mark_of(&a, MARK_EVIDENCE_SUMMARY),
        std::mem::take(&mut a.evidence.summary),
        mark_of(&b, MARK_EVIDENCE_SUMMARY),
        std::mem::take(&mut b.evidence.summary),
    );
    let (recovery_mark, recovery_ref) = pick_lww(
        mark_of(&a, MARK_RECOVERY_REF),
        a.recovery_ref.take(),
        mark_of(&b, MARK_RECOVERY_REF),
        b.recovery_ref.take(),
    );

    let mut assignees = union_list(a.assignees, b.assignees);
    let mut labels = union_list(a.labels, b.labels);
    let sessions = union_list(a.sessions, b.sessions);
    let mut commits = union_list(a.commits, b.commits);
    let evidence_commands = union_list(a.evidence.commands, b.evidence.commands);
    let evidence_artifacts = union_list(a.evidence.artifacts, b.evidence.artifacts);
    let mut links = a.links;
    for link in b.links {
        if !links.contains(&link) {
            links.push(link);
        }
    }
    let extra_stamp = |record_updated_at: u64, value: &serde_json::Value| {
        value
            .get("updated_at")
            .or_else(|| value.get("at"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(record_updated_at)
    };
    let mut extra = a.extra;
    for (key, b_value) in b.extra {
        match extra.get(&key) {
            None => {
                extra.insert(key, b_value);
            }
            Some(a_value) if a_value == &b_value => {}
            Some(a_value) => {
                let a_rank = (
                    extra_stamp(a.updated_at, a_value),
                    serde_json::to_string(a_value).unwrap_or_default(),
                );
                let b_rank = (
                    extra_stamp(b.updated_at, &b_value),
                    serde_json::to_string(&b_value).unwrap_or_default(),
                );
                if b_rank > a_rank {
                    extra.insert(key, b_value);
                }
            }
        }
    }

    // Scope is directory-authoritative (see `scan`); inside one lane these
    // agree. Newer record wins, ties broken deterministically.
    let scope_from_b = b.updated_at > a.updated_at
        || (b.updated_at == a.updated_at
            && (
                b.project.as_deref().unwrap_or(""),
                b.origin_project.as_deref().unwrap_or(""),
                b.backend.as_str(),
            ) > (
                a.project.as_deref().unwrap_or(""),
                a.origin_project.as_deref().unwrap_or(""),
                a.backend.as_str(),
            ));
    let (project, origin_project, backend) = if scope_from_b {
        (b.project, b.origin_project, b.backend)
    } else {
        (a.project, a.origin_project, a.backend)
    };

    let mut field_marks = a.field_marks;
    for (key, mark) in b.field_marks {
        field_marks
            .entry(key)
            .and_modify(|held| *held = (*held).max(mark))
            .or_insert(mark);
    }
    extra.retain(|key, _| {
        key.strip_prefix(TASK_NOTE_PREFIX)
            .is_none_or(|id| !field_marks.contains_key(&format!("{TASK_NOTE_FLUSHED_PREFIX}{id}")))
    });
    for (key, mark) in [
        (MARK_TITLE, title_mark),
        (MARK_STATUS, status_mark),
        (MARK_BODY, body_mark),
        (MARK_PRIORITY, priority_mark),
        (MARK_PARENT, parent_mark),
        (MARK_ACTIVE_FORM, active_form_mark),
        (MARK_OWNER_STATUS, owner_status_mark),
        (MARK_PLACEMENT, placement_mark),
        (MARK_EVIDENCE_SUMMARY, evidence_summary_mark),
        (MARK_RECOVERY_REF, recovery_mark),
    ] {
        field_marks
            .entry(key.to_string())
            .and_modify(|held| *held = (*held).max(mark))
            .or_insert(mark);
    }
    labels.retain(|label| !label_removed(&field_marks, label));
    assignees.retain(|id| !assignee_removed(&field_marks, id));
    commits.retain(|sha| !commit_removed(&field_marks, sha));

    let mut merged = TaskRecord {
        id: a.id,
        title,
        status,
        body,
        active_form,
        owner_status,
        placement,
        assignees,
        labels,
        priority,
        parent_id,
        project,
        origin_project,
        backend,
        claimed_by: None,
        claimed_at: None,
        claimed_by_machine: None,
        sessions,
        commits,
        recovery_ref,
        evidence: TaskEvidence {
            summary: evidence_summary,
            commands: evidence_commands,
            artifacts: evidence_artifacts,
        },
        created_at: a.created_at.min(b.created_at),
        updated_at: a.updated_at.max(b.updated_at),
        links,
        extra,
        field_marks,
    };
    install_claim(
        &mut merged,
        &claim_states_union,
        claim_winner_state.as_ref(),
    );
    merged
}

/// Union two lists into the same order whichever comes first: the longer
/// list (else the greater) keeps its order and the other's new items follow.
/// Merging local-first kept each host's own order, so hosts rewrote a hot
/// task's equivalent lists back and forth and failed each other's leases.
pub(super) fn union_list(a: Vec<String>, b: Vec<String>) -> Vec<String> {
    let (mut base, rest) = if (b.len(), &b) > (a.len(), &a) {
        (b, a)
    } else {
        (a, b)
    };
    for value in rest {
        push_unique(&mut base, value);
    }
    base
}

pub(super) fn write_cache_record(dir: &Path, record: &TaskRecord) -> Result<()> {
    let path = paths::task_record_path(dir, &record.id)?;
    anyhow::ensure!(
        cached_cloud_version(&path)?.is_none(),
        "task `{}` has a cloud-authoritative cache",
        record.id
    );
    write_cache_contents(&path, &to_file_string(record)?)
}

pub(super) fn write_cache_contents(path: &Path, contents: &str) -> Result<()> {
    let tmp = path.with_extension(format!("md.{}.tmp", std::process::id()));
    fs::write(&tmp, contents).with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("replace {}", path.display()))
}

// keep the row version in the same atomic rename as its contents.
pub(super) const CLOUD_VERSION_HEADER: &str = "# cloud-version: ";

pub(super) fn parse_cloud_version(line: &str) -> Option<u64> {
    line.strip_prefix(CLOUD_VERSION_HEADER)?.parse().ok()
}

pub(super) fn cached_cloud_version(path: &Path) -> Result<Option<u64>> {
    static MEMO: session::StampedMemo<(u64, u128), Option<u64>> = session::StampedMemo::new();
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("stat {}", path.display())),
    };
    let read = || {
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("read {}", path.display()));
            }
        };
        Ok(BufReader::new(file)
            .lines()
            .nth(1)
            .transpose()?
            .as_deref()
            .and_then(parse_cloud_version))
    };
    match task_metadata_fingerprint(&meta) {
        Some(stamp) => MEMO.get_or_read(path, stamp, read),
        None => read(),
    }
}

pub(super) fn cache_cloud_fleet_task(dir: &Path, task: &crate::fleet::FleetTask) -> Result<bool> {
    if task.version != 0 {
        let path = paths::task_record_path(dir, &task.id)?;
        if cached_cloud_version(&path)?.is_some_and(|cached| cached >= task.version) {
            return Ok(false);
        }
    }
    let existing = cached_cloud_version(&paths::task_record_path(dir, &task.id)?)?;
    cache_cloud_record(dir, &task.try_into()?)?;
    Ok(existing.is_none_or(|cached| cached < task.version))
}

/// remove a cloud-cached task file from `dir` when the task moved to another
/// lane or left the store. never removes an unpublished (unversioned) file,
/// a file newer than `max_version`, or one modified at or after `before`.
pub(super) fn evict_cloud_cache_record(
    dir: &Path,
    task_id: &str,
    max_version: Option<u64>,
    before: Option<SystemTime>,
) -> Result<bool> {
    let path = paths::task_record_path(dir, task_id)?;
    let Some(cached) = cached_cloud_version(&path)? else {
        return Ok(false);
    };
    if max_version.is_some_and(|max| cached > max) {
        return Ok(false);
    }
    let _lock = lock_task_file(dir, task_id)?;
    let Some(cached) = cached_cloud_version(&path)? else {
        return Ok(false);
    };
    if max_version.is_some_and(|max| cached > max) {
        return Ok(false);
    }
    // unflushed notes live only in this file until the old lane publishes them.
    if !read_cached_record(dir, task_id).is_ok_and(|(record, _)| !notes::has_pending(&record)) {
        return Ok(false);
    }
    if let Some(before) = before
        && fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| modified >= before)
    {
        return Ok(false);
    }
    match fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("remove {}", path.display())),
    }
}

pub(super) fn cache_cloud_record(
    dir: &Path,
    task: &crate::task_store::VersionedTask,
) -> Result<Option<TaskRecord>> {
    let crate::task_store::VersionedTask { record, version } = task;
    if *version == 0 {
        return Ok(None);
    }
    let path = paths::task_record_path(dir, &record.id)?;
    if cached_cloud_version(&path)? == Some(*version) {
        return Ok(None);
    }
    let _lock = lock_task_file(dir, &record.id)?;
    if let Some(cached) = cached_cloud_version(&path)? {
        match cached.cmp(version) {
            std::cmp::Ordering::Greater => return load_record(dir, &record.id).map(Some),
            std::cmp::Ordering::Equal => return Ok(None),
            std::cmp::Ordering::Less => {}
        }
    }
    let mut content = to_file_string(record)?;
    content.insert_str(4, &format!("{CLOUD_VERSION_HEADER}{version}\n"));
    write_cache_contents(&path, &content)?;
    Ok(None)
}

pub(super) fn read_task_blob(lane: &GitTaskLane, oid: &str) -> Result<TaskRecord> {
    if let Some(record) = parsed_task_object(oid) {
        return Ok(record);
    }
    let output = git_output(lane, &["cat-file", "-p", oid])?;
    if !output.status.success() {
        bail!("cannot read task blob {oid}");
    }
    let record = parse(&String::from_utf8(output.stdout)?)?;
    remember_task_object(oid, &record);
    Ok(record)
}

#[cfg(test)]
pub(super) fn hash_task_blob(lane: &GitTaskLane, record: &TaskRecord) -> Result<String> {
    Ok(hash_task_blobs(lane, std::slice::from_ref(record))?.remove(0))
}

pub(super) fn hash_task_blobs(lane: &GitTaskLane, records: &[TaskRecord]) -> Result<Vec<String>> {
    if records.is_empty() {
        return Ok(Vec::new());
    }
    // archive trees use canonical set order so equivalent merges share one oid.
    let stored: Vec<_> = records
        .iter()
        .map(|record| {
            if record.status.is_terminal() {
                normalized_for_compare(record.clone())
            } else {
                record.clone()
            }
        })
        .collect();
    let contents = stored
        .iter()
        .map(to_file_string)
        .collect::<Result<Vec<_>>>()?;
    let oids = write_blob_contents(lane, &contents)?;
    for (oid, record) in oids.iter().zip(&stored) {
        remember_task_object(oid, record);
    }
    Ok(oids)
}
