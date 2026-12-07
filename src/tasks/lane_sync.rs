use super::*;

/// The one lane sync: fetch, merge, push — every network op bounded by
/// [`TASK_GIT_NETWORK_TIMEOUT`]. The mirror runs it inline; commands run it
/// in the detached worker ([`trigger_lane_sync`]); tests call it directly.
/// Fetch runs FIRST so the merge sees fresh remote state: other machines'
/// edits only exist here once they have been fetched (real incident,
/// 2026-09-15: an update pushed from primary-128 never appeared on alpha-32,
/// which kept merging remote state from the last unrelated fetch).
/// The task ids a sync line concerns, for the sync log. Fetch/merge serve
/// the lane but each sync was triggered for these ids, so a reader can tell
/// whose write is stuck.
pub(super) fn sync_scope(task_ids: &[String]) -> String {
    if task_ids.is_empty() {
        "-".to_string()
    } else {
        task_ids.join(",")
    }
}

pub(super) fn lane_sync_full(dir: &Path, lane: &GitTaskLane, task_ids: &[String]) -> Result<()> {
    // task locks are acquired inside reconciliation and released before network io.
    let Some(lane_lock) = lane_sync_turn(dir)? else {
        return Ok(());
    };
    let Some(window) = crate::windows::BackgroundWindow::try_acquire("task lane sync")? else {
        return Ok(());
    };
    // checked after the lock so a sync that waited out the operator's
    // lock-and-drain still sees a hold created before the drain.
    if dir.join(LANE_RELOCATION_HOLD_FILE).exists() || cloud_key(lane).is_some() {
        return Ok(());
    }
    // notes sync uses its own window outside the lane lock.
    let mut lane_guards = Some((lane_lock, window));
    let mut notes_sync = |converged_snapshot: Option<&LaneInputs>| {
        drop(lane_guards.take());
        sync_lane_notes(dir, lane, converged_snapshot)
            .err()
            .map(|error| format!("notes: {error:#} [{}]", sync_scope(task_ids)))
    };
    let mut errors = Vec::new();
    let mut tracking_quarantine = BTreeSet::new();
    let mut partial_failed = false;
    if let Some(remote) = lane.remote.as_deref()
        && let Err(error) = fetch_refs_throttled(lane, remote)
    {
        record_converged(dir, None);
        let prefix = lane.git_dir.join(lane.tracking_tasks_prefix(remote));
        let tracking_prefix = lane.tracking_tasks_prefix(remote);
        for line in format!("{error:#}").lines() {
            if let Some(id) = line
                .strip_prefix("error: fetching ref ")
                .and_then(|line| line.strip_suffix(" failed: reference already exists"))
                .and_then(|target| target.strip_prefix(&tracking_prefix))
                && paths::validate_task_id(id).is_ok()
            {
                tracking_quarantine.insert(id.to_string());
            }
        }
        for lock in crate::task_ref_locks::lock_paths_in_error(&lane.git_dir, &format!("{error:#}"))
        {
            if let Ok(name) = lock.strip_prefix(&prefix)
                && let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".lock"))
                && paths::validate_task_id(id).is_ok()
            {
                tracking_quarantine.insert(id.to_string());
            }
        }
        if !tracking_quarantine.is_empty() {
            // other ref locks may not appear until git retries the fetch.
            // exclude their names too; isolated reconciliation reads them
            // without deciding who owns the locks or removing them.
            if let Ok(entries) = fs::read_dir(&prefix) {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    if let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".lock"))
                        && paths::validate_task_id(id).is_ok()
                    {
                        tracking_quarantine.insert(id.to_string());
                    }
                }
            }
            // only the lane sync may use a partial fetch; claims still fetch
            // their exact ref and this pass remains incomplete.
            let include = format!("+{}", lane.fetch_refspec(remote));
            let excluded: Vec<_> = tracking_quarantine
                .iter()
                .map(|id| format!("^{}{id}", lane.task_prefix()))
                .collect();
            let mut refspecs = vec![include.as_str()];
            refspecs.extend(excluded.iter().map(String::as_str));
            if let Err(partial) = fetch_refspecs(
                lane,
                remote,
                &refspecs,
                TASK_NEGOTIATION_TIPS,
                "partial task fetch",
            ) {
                errors.push(format!("partial fetch: {partial:#}"));
                partial_failed = true;
            } else if let Err(archive) = fetch_archive_deferrable(lane, remote) {
                errors.push(format!("archive fetch: {archive:#}"));
                partial_failed = true;
            }
        } else {
            partial_failed = true;
        }
        errors.push(format!("fetch: {error:#} [{}]", sync_scope(task_ids)));
    }
    if partial_failed {
        record_baseline(dir, LANE_RETRY_FILE, None);
        if let Some(notes_error) = notes_sync(None) {
            errors.push(notes_error);
        }
        bail!("{}", errors.join("; "));
    }
    let archive_deferred = lane.remote.is_some()
        && lane_cache_dir(lane)
            .join(".archive-fetch-timed-out")
            .try_exists()?;
    let partial = !tracking_quarantine.is_empty() || archive_deferred;
    if archive_deferred {
        record_converged(dir, None);
        errors.push("archive fetch deferred; sync is limited to live tracking refs".to_string());
    }
    // the merge is a pure function of the cache files and the local and remote
    // refs. when none moved since a clean sync there is nothing to merge or
    // push, and re-parsing every task file and ref blob each 30s mirror tick
    // was most of the daemon's steady CPU on a lane with thousands of tasks.
    // taken before the merge reads anything, so a write that lands during
    // this sync moves the next fingerprint and gets its own full pass.
    let snapshot = lane_inputs(dir, lane);
    let inputs = snapshot.as_ref().map(LaneInputs::fingerprint);
    if !partial && inputs.is_some() && converged_inputs(dir) == inputs {
        if let Some(notes_error) = notes_sync(snapshot.as_ref()) {
            errors.push(notes_error);
        }
        return if errors.is_empty() {
            Ok(())
        } else {
            bail!("{}", errors.join("; "))
        };
    }
    // a pass after a clean one merges only the tasks whose inputs moved: the
    // rest sit at the fixed point that pass left. the baseline is the
    // pre-merge snapshot, so anything the merge itself or a concurrent write
    // touches differs next time and gets revisited.
    let mut scope = snapshot.as_ref().and_then(|now| {
        let before = converged_baseline(dir).or_else(|| {
            partial
                .then(|| read_baseline(dir, LANE_RETRY_FILE))
                .flatten()
        })?;
        now.changed_since(&before, lane)
    });
    if partial && let Some(scope) = scope.as_mut() {
        scope.extend(task_ids.iter().cloned());
    }
    let (mut changed, read_gap, quarantined, mut observed_live, untracked) =
        match reconcile_local_scoped_excluding(
            dir,
            lane,
            scope.as_ref(),
            &tracking_quarantine,
            partial,
        ) {
            Ok(merge) => (
                merge.changed,
                merge.read_gap,
                merge.quarantined,
                merge.observed_live,
                merge.untracked,
            ),
            Err(error) => {
                errors.push(format!("merge: {error:#} [{}]", sync_scope(task_ids)));
                if partial {
                    record_baseline(dir, LANE_RETRY_FILE, None);
                    if let Some(notes_error) = notes_sync(None) {
                        errors.push(notes_error);
                    }
                    bail!("{}", errors.join("; "));
                }
                (Vec::new(), false, Vec::new(), None, Vec::new())
            }
        };
    if read_gap && partial {
        record_baseline(dir, LANE_RETRY_FILE, None);
        errors.push("partial merge skipped an unreadable input".to_string());
        if let Some(notes_error) = notes_sync(None) {
            errors.push(notes_error);
        }
        bail!("{}", errors.join("; "));
    }
    for id in task_ids {
        if !tracking_quarantine.contains(id) {
            push_unique(&mut changed, id.clone());
        }
    }
    if !archive_deferred && let Some(observed) = observed_live.as_mut() {
        let mut selected: BTreeSet<_> = changed.iter().cloned().collect();
        for id in untracked
            .iter()
            .chain(task_ids)
            .filter(|id| !tracking_quarantine.contains(*id))
        {
            observed.entry(id.clone()).or_default();
            if selected.insert(id.clone()) {
                changed.push(id.clone());
            }
        }
    }
    // every ref pushes under its own lease: a command publishing the same
    // ref concurrently fails one of the two leases, and the converging push
    // refetches and retries instead of piling lock waits behind it.
    let push_failed = match push_refs_converging_with_live_tracking(
        dir,
        lane,
        &changed,
        false,
        observed_live.as_ref(),
    ) {
        Ok(()) => false,
        Err(error) => {
            errors.push(format!("push: {error:#} [{}]", sync_scope(&changed)));
            true
        }
    };
    if let Some(remote) = lane.remote.as_deref() {
        for id in &tracking_quarantine {
            if let Err(error) = sync_isolated_task(dir, lane, remote, id) {
                errors.push(format!("isolated task sync `{id}`: {error:#}"));
            }
        }
    }
    // quarantined refs installed nothing this pass, so the pass stays unclean
    // and the next one retries them; every other ref already pushed above.
    let quarantine_only = (!quarantined.is_empty() || !tracking_quarantine.is_empty())
        && !read_gap
        && !archive_deferred
        && errors.len() == usize::from(!tracking_quarantine.is_empty());
    if !quarantined.is_empty() {
        errors.push(format!(
            "merge quarantined {} locked ref(s), locks preserved and caches hold their updates: {} [{}]",
            quarantined.len(),
            quarantined.join("; "),
            sync_scope(&changed)
        ));
    }
    // a failed fetch or push is retried by the next full sync, and so is a
    // pass whose reads skipped an input: the skipped task is in no baseline
    // diff, so only a full pass over every input can pick it up. task
    // convergence ignores notes: a notes failure must not force a task
    // re-merge next tick.
    let clean = errors.is_empty() && !read_gap;
    // a pass whose only failure is stuck locks keeps the retry baseline
    // without the stuck tasks: dropping the whole baseline re-observed every
    // task on every pass while any lock persisted (t-mvq9u17j-1850). the
    // stuck tasks' absence from the baseline keeps them in the next pass's
    // scope, and anything else that moves differs and is revisited. the pass
    // still reports the quarantine and stays unclean.
    let retry = if quarantine_only {
        let mut excluded = quarantined.clone();
        excluded.extend(
            tracking_quarantine
                .iter()
                .map(|id| format!("{id} (tracking ref locked)")),
        );
        snapshot
            .as_ref()
            .and_then(|now| retry_baseline_without_quarantined(now, &excluded))
    } else if push_failed
        && errors.len() == 1
        && !read_gap
        && !archive_deferred
        && quarantined.is_empty()
        && tracking_quarantine.is_empty()
    {
        // the merge reached its fixed point and only the push failed (a
        // remote that refuses writes fails every pass). the tasks pushed
        // stay out of the baseline so the next pass retries just them, not
        // a full re-merge of a lane with tens of thousands of tasks.
        snapshot
            .as_ref()
            .and_then(|now| baseline_without_tasks(now, &changed))
    } else {
        None
    };
    if tracking_quarantine.is_empty() {
        record_converged(
            dir,
            if clean {
                snapshot.as_ref()
            } else {
                retry.as_ref()
            },
        );
        record_baseline(dir, LANE_RETRY_FILE, None);
    } else {
        record_converged(dir, None);
        record_baseline(dir, LANE_RETRY_FILE, retry.as_ref());
    }
    if let Some(notes_error) = notes_sync(None) {
        errors.push(notes_error);
    }
    if errors.is_empty() {
        Ok(())
    } else {
        bail!("{}", errors.join("; "))
    }
}

/// The worker and mirror serialize network/tracking work across processes.
/// One sync runs and at most one waits behind it: the waiter reads the lane
/// only after the running sync ends, so it carries every write made before
/// it started waiting, and any further trigger has nothing to add. Without
/// the single waiter every write queued its own worker on the lane lock, and
/// the ones that outwaited the timeout logged a lock failure for a write a
/// later sync published anyway. `None` means the waiting sync carries this one.
pub(super) fn lane_sync_turn(dir: &Path) -> Result<Option<TaskFileLock>> {
    if let Some(lock) = try_lock_task_file(dir, "lane-sync")? {
        return Ok(Some(lock));
    }
    let Some(_waiting) = try_lock_task_file(dir, "lane-sync-waiter")? else {
        return Ok(None);
    };
    lock_task_file_timeout(
        dir,
        "lane-sync",
        task_fetch_timeout().saturating_mul(MAX_PUSH_ATTEMPTS * 2 + 1),
    )
    .map(Some)
}

pub(super) const NOTES_SYNC_MARKER: &str = ".notes-sync-stamp";
pub(super) const NOTES_SYNC_INTERVAL: Duration = Duration::from_secs(60);
pub(super) const NOTES_READ_ONLY_MARKER: &str = ".notes-push-read-only";
pub(super) const NOTES_READ_ONLY_RETRY: Duration = Duration::from_secs(10 * 60);

pub(super) fn notes_sync_interval() -> Duration {
    let digest = crate::crypto::sha256(notes::machine_tag().as_bytes());
    let stagger_ms = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 20_000;
    NOTES_SYNC_INTERVAL + Duration::from_millis(u64::from(stagger_ms))
}

pub(super) fn notes_sync_due(dir: &Path) -> bool {
    file_age(&dir.join(NOTES_SYNC_MARKER)).is_none_or(|age| age >= notes_sync_interval())
        && file_age(&dir.join(NOTES_READ_ONLY_MARKER))
            .is_none_or(|age| age >= NOTES_READ_ONLY_RETRY)
}

pub(super) fn sync_lane_notes(
    dir: &Path,
    lane: &GitTaskLane,
    inputs: Option<&LaneInputs>,
) -> Result<()> {
    let Some(remote) = lane.remote.as_deref() else {
        return Ok(());
    };
    if crate::windows::quiet_active() || !notes_sync_due(dir) {
        return Ok(());
    }
    let Some(_turn) = notes_sync_turn(dir)? else {
        return Ok(());
    };
    if dir.join(LANE_RELOCATION_HOLD_FILE).exists() || !notes_sync_due(dir) {
        return Ok(());
    }
    let Some(_window) = crate::windows::BackgroundWindow::try_acquire("commit notes sync")? else {
        return Ok(());
    };
    let result = notes::flush(dir, lane, remote, inputs).and_then(|synced| {
        if !synced && lane.scope == TaskLaneScope::Project {
            sync_notes_for_lane(lane, remote)?;
        }
        Ok(())
    });
    match &result {
        Ok(()) => mark_notes_sync(dir),
        Err(error) if error.is::<NotesPushReadOnly>() => {
            let _ = fs::write(dir.join(NOTES_READ_ONLY_MARKER), b"");
        }
        Err(_) => {}
    }
    result
}

pub(super) fn mark_notes_sync(dir: &Path) {
    let _ = fs::create_dir_all(dir);
    let _ = fs::write(dir.join(NOTES_SYNC_MARKER), now_ms().to_string());
}

pub(super) fn notes_sync_turn(dir: &Path) -> Result<Option<TaskFileLock>> {
    if let Some(lock) = try_lock_task_file(dir, "notes-turn")? {
        return Ok(Some(lock));
    }
    let Some(_waiting) = try_lock_task_file(dir, "notes-turn-waiter")? else {
        return Ok(None);
    };
    lock_task_file_timeout(
        dir,
        "notes-turn",
        task_fetch_timeout().saturating_mul(MAX_NOTES_PUSH_ATTEMPTS * 2 + 1),
    )
    .map(Some)
}

/// The inputs fingerprint of the lane's last clean full sync, on disk so every
/// process on this machine shares it: a CLI read whose lane has not moved
/// since then skips the merge instead of parsing every task file. The
/// fingerprint is the file's first line; the inputs themselves follow.
pub(super) fn converged_inputs(dir: &Path) -> Option<u64> {
    baseline_fingerprint(&dir.join(LANE_CONVERGED_FILE))
}

pub(super) fn baseline_fingerprint(path: &Path) -> Option<u64> {
    let file = fs::File::open(path).ok()?;
    let mut line = String::new();
    BufReader::new(file).read_line(&mut line).ok()?;
    line.trim().parse().ok()
}

/// The inputs of the lane's last clean full sync, so any process (the daemon
/// mirror, a detached sync worker, a CLI command) merges only the tasks whose
/// inputs moved since. Each worker and command is a fresh process, so an
/// in-memory baseline left them all re-merging every task in the lane.
pub(super) fn converged_baseline(dir: &Path) -> Option<LaneInputs> {
    read_baseline(dir, LANE_CONVERGED_FILE)
}

pub(super) fn read_baseline(dir: &Path, name: &str) -> Option<LaneInputs> {
    let text = fs::read_to_string(dir.join(name)).ok()?;
    let mut lines = text.lines();
    let fingerprint: u64 = lines.next()?.parse().ok()?;
    let mut inputs = LaneInputs {
        files: BTreeMap::new(),
        refs: BTreeMap::new(),
    };
    for line in lines {
        match line.split('\t').collect::<Vec<_>>()[..] {
            ["f", name, identity, nanos] => {
                inputs.files.insert(
                    name.to_string(),
                    (identity.parse().ok()?, nanos.parse().ok()?),
                );
            }
            ["r", name, oid] => {
                inputs.refs.insert(name.to_string(), oid.to_string());
            }
            _ => return None,
        }
    }
    (inputs.fingerprint() == fingerprint).then_some(inputs)
}

pub(super) fn record_converged(dir: &Path, inputs: Option<&LaneInputs>) {
    record_baseline(dir, LANE_CONVERGED_FILE, inputs);
}

pub(super) fn record_baseline(dir: &Path, name: &str, inputs: Option<&LaneInputs>) {
    use std::fmt::Write as _;
    let path = dir.join(name);
    let Some(inputs) = inputs else {
        let _ = fs::remove_file(path);
        return;
    };
    // a lane whose pass keeps failing records the same baseline every pass;
    // rewriting megabytes of identical text each time is pure waste.
    if baseline_fingerprint(&path) == Some(inputs.fingerprint()) {
        return;
    }
    let mut text = format!("{}\n", inputs.fingerprint());
    for (name, (identity, nanos)) in &inputs.files {
        let _ = writeln!(text, "f\t{name}\t{identity}\t{nanos}");
    }
    for (name, oid) in &inputs.refs {
        let _ = writeln!(text, "r\t{name}\t{oid}");
    }
    let staged = dir.join(format!(
        "{name}.{}.{:x}",
        std::process::id(),
        rand::random::<u32>()
    ));
    if fs::write(&staged, text).is_err() || fs::rename(&staged, &path).is_err() {
        let _ = fs::remove_file(staged);
        let _ = fs::remove_file(path);
    }
}

/// the retry baseline for a pass whose only failure is stuck ref locks: the
/// snapshot without the quarantined tasks' file and ref inputs. their absence
/// keeps the next pass's scope on them, while every other task sits at the
/// fixed point this pass left. `None` keeps the full-pass behavior: an entry
/// that does not parse never narrows the retry.
pub(super) fn retry_baseline_without_quarantined(
    snapshot: &LaneInputs,
    quarantined: &[String],
) -> Option<LaneInputs> {
    let mut ids = Vec::new();
    for entry in quarantined {
        let id = entry.split_once(" (")?.0;
        paths::validate_task_id(id).ok()?;
        ids.push(id.to_string());
    }
    baseline_without_tasks(snapshot, &ids)
}

/// the snapshot minus the named tasks' file and ref inputs, so the next pass's
/// scope includes them. `None` when a task has no live input to remove (an
/// archived task): its absence would not bring it back into scope.
pub(super) fn baseline_without_tasks(snapshot: &LaneInputs, ids: &[String]) -> Option<LaneInputs> {
    if ids.is_empty() {
        return None;
    }
    let mut baseline = snapshot.clone();
    for id in ids {
        let before = baseline.files.len() + baseline.refs.len();
        baseline.files.remove(&format!("{id}.md"));
        baseline
            .refs
            .retain(|name, _| ref_task_id(name) != Some(id.as_str()));
        if baseline.files.len() + baseline.refs.len() == before {
            return None;
        }
    }
    Some(baseline)
}

/// What a lane merge reads: each task file's name, size and mtime, and every
/// local and remote-tracking task ref with its object id. A stat per file and
/// one `for-each-ref`, against a read and a parse of every file and blob.
/// A file's identity is [`task_file_fingerprint`], as in the parse cache a full
/// merge reads through. every cache write lands by rename, so a record that
/// keeps its length and lands in the same mtime tick as the one before (coarse
/// timestamps on Linux) still moves the inode and ctime. recorded convergence
/// decides whether recovery forgets a lane with a cache-only write, so a
/// size-and-mtime identity would read that write as already merged.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct LaneInputs {
    pub(super) files: BTreeMap<String, (u64, u128)>,
    pub(super) refs: BTreeMap<String, String>,
}

impl LaneInputs {
    pub(super) fn fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.files.hash(&mut hasher);
        self.refs.hash(&mut hasher);
        hasher.finish()
    }

    /// the task ids whose inputs differ from `earlier`, or `None` when a
    /// change cannot be pinned to tasks, which needs the full merge. a moved
    /// archive ref pins to the entries its tree diff names: any machine's
    /// compaction moves the shared archive, and a full merge of every task
    /// on each of those moves cost seconds per session stop.
    pub(super) fn changed_since(
        &self,
        earlier: &LaneInputs,
        lane: &GitTaskLane,
    ) -> Option<BTreeSet<String>> {
        let mut ids = BTreeSet::new();
        for (name, now) in &self.files {
            if earlier.files.get(name) != Some(now) {
                ids.insert(name.strip_suffix(".md")?.to_string());
            }
        }
        for name in earlier
            .files
            .keys()
            .filter(|name| !self.files.contains_key(*name))
        {
            ids.insert(name.strip_suffix(".md")?.to_string());
        }
        for (name, now) in &self.refs {
            let before = earlier.refs.get(name);
            if before == Some(now) {
                continue;
            }
            if let Some(id) = ref_task_id(name) {
                ids.insert(id.to_string());
                continue;
            }
            let before = before?;
            let diff = git_output(lane, &["diff-tree", "-z", "--name-only", before, now]).ok()?;
            if !diff.status.success() {
                return None;
            }
            for entry in diff
                .stdout
                .split(|byte| *byte == 0)
                .filter(|entry| !entry.is_empty())
            {
                let id = std::str::from_utf8(entry).ok()?.strip_suffix(".md")?;
                paths::validate_task_id(id).ok()?;
                ids.insert(id.to_string());
            }
        }
        for name in earlier
            .refs
            .keys()
            .filter(|name| !self.refs.contains_key(*name))
        {
            if is_notes_tracking_ref(name) {
                continue;
            }
            ids.insert(ref_task_id(name)?.to_string());
        }
        Some(ids)
    }
}

/// the task id of a per-task local or remote-tracking ref name.
pub(super) fn ref_task_id(name: &str) -> Option<&str> {
    let id = name
        .strip_prefix(TASK_REF_PREFIX)
        .or_else(|| name.strip_prefix(GLOBAL_TASK_REF_PREFIX))
        .or_else(|| {
            name.strip_prefix(TASK_REMOTE_REF_PREFIX)
                .and_then(|rest| {
                    rest.split_once("/tasks/")
                        .or_else(|| rest.split_once("/global-tasks/"))
                })
                .map(|(_, id)| id)
        })?;
    (!id.contains('/') && paths::validate_task_id(id).is_ok()).then_some(id)
}

pub(super) fn is_notes_tracking_ref(name: &str) -> bool {
    name.starts_with(TASK_REMOTE_REF_PREFIX)
        && name
            .rsplit('/')
            .next()
            .is_some_and(|leaf| leaf.starts_with(NOTES_TRACKING_SUFFIX))
        && ref_task_id(name).is_none()
}

/// list every ref a lane fingerprint and snapshot depend on: its task refs,
/// its archive and their tracking copies.
pub(super) fn lane_ref_scan(lane: &GitTaskLane) -> Result<std::process::Output> {
    let tracking = lane.tracking_scan_prefixes();
    let mut args = vec![
        "for-each-ref",
        "--format=%(refname) %(objectname)",
        lane.task_prefix(),
        lane.archive_ref(),
    ];
    args.extend(tracking.iter().map(String::as_str));
    git_output(lane, &args)
}

pub(super) fn lane_inputs(dir: &Path, lane: &GitTaskLane) -> Option<LaneInputs> {
    let mut files = BTreeMap::new();
    for (name, file) in md_listing_stamped(dir).ok()?.files.iter() {
        files.insert(name.to_str()?.to_string(), file.fingerprint?);
    }
    let refs = lane_ref_scan(lane)
        .ok()
        .filter(|output| output.status.success())?;
    let refs = String::from_utf8(refs.stdout)
        .ok()?
        .lines()
        .filter_map(|line| line.split_once(' '))
        .filter(|(name, _)| !is_notes_tracking_ref(name))
        .map(|(name, oid)| (name.to_string(), oid.to_string()))
        .collect();
    Some(LaneInputs { files, refs })
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct DependencyLaneStamp(DependencyLaneStampKind);

impl DependencyLaneStamp {
    pub(crate) fn reads_cloud_cache(&self) -> bool {
        matches!(self.0, DependencyLaneStampKind::Cloud(..))
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum DependencyLaneStampKind {
    Files(DependencyFileStamp),
    Cloud(Vec<u8>, (u64, u128), String, DependencyFileStamp),
    Git(Vec<u8>, (u64, u128), LaneInputs),
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum DependencyFileStamp {
    Quiet(DirStamp),
    Listing(Arc<CachedListing>),
}

pub(super) fn dependency_file_stamp(dir: &Path) -> Option<DependencyFileStamp> {
    if let Some(stamp) = task_dir_stamp(dir) {
        return Some(DependencyFileStamp::Quiet(stamp));
    }
    let listing = md_listing_stamped(dir).ok()?;
    listing
        .files
        .values()
        .all(|file| file.fingerprint.is_some())
        .then_some(DependencyFileStamp::Listing(listing))
}

pub(crate) fn dependency_lane_stamp(
    dir: &Path,
    git_root: Option<&Path>,
) -> Option<DependencyLaneStamp> {
    if let Some(git_root) = git_root {
        let marker = fs::read(dir.join(GIT_LANE_MARKER)).ok()?;
        let lane: GitTaskLane = serde_json::from_slice(&marker).ok()?;
        if git_common_dir_complete(git_root).ok()? != lane.git_dir {
            return None;
        }
        let config = task_file_fingerprint(&lane.git_dir.join("config"))?;
        if let Some(key) = cloud_key(&lane) {
            refresh_cloud_lane(dir, &key, false);
            return Some(DependencyLaneStamp(DependencyLaneStampKind::Cloud(
                marker,
                config,
                key,
                dependency_file_stamp(dir)?,
            )));
        }
        return Some(DependencyLaneStamp(DependencyLaneStampKind::Git(
            marker,
            config,
            lane_inputs(dir, &lane)?,
        )));
    }
    Some(DependencyLaneStamp(DependencyLaneStampKind::Files(
        dependency_file_stamp(dir)?,
    )))
}

pub(crate) fn project_read_dir(cwd: &Path) -> (PathBuf, bool) {
    let (dir, lane) = lane_target(cwd);
    (dir, lane.is_some())
}

/// Fetch task refs when the throttle window is due; skip (Ok) inside it, so
/// ten concurrent triggers still fetch at most once a window.
pub(super) fn fetch_refs_throttled(lane: &GitTaskLane, remote: &str) -> Result<()> {
    if !fetch_due(lane, remote) {
        return Ok(());
    }
    fetch_task_refspec(lane, remote, &format!("+{}", lane.fetch_refspec(remote)))?;
    if fetch_archive_deferrable(lane, remote)? {
        mark_fetch(lane, remote);
    } else {
        mark_fetch_attempt(lane, remote);
    }
    Ok(())
}

/// One fetch round trip, bounded, unthrottled.
pub(super) fn fetch_refs_oneshot(lane: &GitTaskLane, remote: &str) -> Result<()> {
    let fetch = format!("+{}", lane.fetch_refspec(remote));
    fetch_task_refspec(lane, remote, &fetch)?;
    fetch_archive(lane, remote)
}

/// a claim or lookup needs its task, not the shared archive: the archive is a
/// tree with no commit history, so every change to it resends all archived
/// tasks (11k blobs, 19 MB) and one slow transfer failed the claim. only a
/// task with no remote ref can live in the archive. the wildcard also
/// succeeds before a new task has a remote ref.
pub(super) fn fetch_task_refs(lane: &GitTaskLane, remote: &str, task_id: &str) -> Result<()> {
    paths::validate_task_id(task_id)?;
    let tracking = format!("{}{task_id}", lane.tracking_tasks_prefix(remote));
    let fetch = format!("+{}{task_id}*:{tracking}*", lane.task_prefix(),);
    fetch_task_refspec(lane, remote, &fetch)?;
    if git_stdout(lane, &["rev-parse", "--verify", "--quiet", &tracking])?.is_some() {
        return Ok(());
    }
    fetch_archive(lane, remote)
}

/// `--no-tags`: tag auto-following is pure waste on a task refspec.
pub(super) fn fetch_task_refspec(lane: &GitTaskLane, remote: &str, fetch: &str) -> Result<()> {
    fetch_refspecs(lane, remote, &[fetch], TASK_NEGOTIATION_TIPS, "fetch")
}

pub(super) const TASK_NEGOTIATION_TIPS: &[&str] =
    &["refs/team-machine/*", "refs/notes/team-machine*"];

pub(super) fn fetch_archive(lane: &GitTaskLane, remote: &str) -> Result<()> {
    let archive_fetch = format!("+{}", lane.archive_fetch_refspec(remote));
    fetch_refspecs(
        lane,
        remote,
        &[&archive_fetch],
        TASK_NEGOTIATION_TIPS,
        "archive fetch",
    )
}

/// the mirror's archive fetch must not hold task convergence hostage: a host
/// under I/O load can need longer than the deadline for a changed archive,
/// and each killed attempt restarted the whole transfer every tick for
/// minutes. a timeout waits out [`TASK_ARCHIVE_RETRY_INTERVAL`] before the
/// next attempt; any other failure still propagates.
pub(super) fn fetch_archive_deferrable(lane: &GitTaskLane, remote: &str) -> Result<bool> {
    let marker = lane_cache_dir(lane).join(".archive-fetch-timed-out");
    if file_age(&marker).is_some_and(|age| age < TASK_ARCHIVE_RETRY_INTERVAL) {
        return Ok(false);
    }
    match fetch_archive(lane, remote) {
        Err(error) if is_git_timeout(&error) => {
            eprintln!("Team Machine: task archive fetch deferred: {error:#}");
            fs::write(&marker, now_ms().to_string())
                .context("cannot record deferred task archive fetch")?;
            Ok(false)
        }
        result => {
            let _ = fs::remove_file(&marker);
            result.map(|()| true)
        }
    }
}

/// a fetch from a promisor remote always keeps its own pack, even for one
/// blob: one repository reached 11k packs in three days and every object lookup
/// (`cat-file --batch-check`) then outlasted the 60s task git deadline.
/// task objects are tiny, so fetch them as plain objects (loose when few).
pub(super) fn unfiltered_fetch_config(remote: &str) -> (String, String) {
    (
        format!("remote.{remote}.promisor=false"),
        format!("remote.{remote}.partialclonefilter="),
    )
}

/// serialize fetches with tracking advancement across both task scopes.
/// confirmed missing objects and independent git ref contention share the
/// bounded repair loop; timeouts and unreachable remotes fail immediately.
pub(super) fn fetch_refspecs(
    lane: &GitTaskLane,
    remote: &str,
    refspecs: &[&str],
    negotiation_tips: &[&str],
    what: &str,
) -> Result<()> {
    let refs_lock = lock_task_refs(lane, "tracking-refs")?;
    restore_missing_task_blobs(lane)?;
    // refspecs limit the remote advertisement, not local connectivity walks
    // or negotiation. exclude unrelated refs (including HEAD) from both:
    // CI refs can retain the entire source tree and have no task ancestors.
    // keep lane refs visible so missing task objects still fail and heal.
    let (no_promisor, no_filter) = unfiltered_fetch_config(remote);
    let mut args = vec![
        "-c",
        &no_promisor,
        "-c",
        &no_filter,
        "-c",
        "protocol.version=2",
        "-c",
        "fetch.hideRefs=refs/",
        "-c",
        "fetch.hideRefs=HEAD",
        "-c",
        "fetch.hideRefs=!refs/team-machine/",
        "-c",
        "fetch.hideRefs=!refs/notes/team-machine",
        "fetch",
        "--quiet",
        "--no-tags",
        "--prune",
        "--no-prune-tags",
        "--no-auto-maintenance",
        "--no-write-commit-graph",
        "--no-recurse-submodules",
        "--no-write-fetch-head",
        "--refmap=",
    ];
    let tips: Vec<String> = negotiation_tips
        .iter()
        .map(|tip| format!("--negotiation-tip={tip}"))
        .collect();
    args.extend(tips.iter().map(String::as_str));
    args.push(remote);
    args.extend(refspecs.iter().copied());
    let mut last = None;
    for _ in 0..FETCH_CONTENTION_ATTEMPTS {
        let output = git_output_timeout(lane, &args, task_fetch_timeout())?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if remove_missing_tracking_ref(lane, &stderr)? {
            last = Some(stderr);
            continue;
        }
        if !fetch_ref_lock_contention(&stderr) {
            bail!("{what} failed: {stderr}");
        }
        // a killed fetch strands one lock per ref it was updating. remove
        // only provably abandoned ones (pre-boot or past the stale bound with
        // no live holder under the tracking-refs lock), then retry; live
        // writers keep theirs and bounded retries cover independent git writers.
        crate::task_ref_locks::recover_all(&lane.git_dir, &stderr);
        crate::task_ref_locks::recover_dead_writer(&lane.git_dir, &stderr, &refs_lock);
        last = Some(stderr);
    }
    Err(anyhow::anyhow!(
        "{what} failed: {}",
        last.expect("fetch loop ran zero attempts")
    ))
}

// A canonical ref is durable state, so never delete it to make fetch work.
// Any dangling task ref also fails every plain `git fetch` sharing this store,
// so heal before fetching: restore only blobs whose exact bytes are cached.
pub(super) fn restore_missing_task_blobs(lane: &GitTaskLane) -> Result<()> {
    let Some(listing) = git_stdout(
        lane,
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            lane.task_prefix(),
        ],
    )?
    else {
        return Ok(());
    };
    let refs: Vec<(&str, &str)> = listing
        .lines()
        .filter_map(|line| line.split_once(' '))
        .filter_map(|(oid, name)| {
            let id = name.strip_prefix(lane.task_prefix())?;
            (!id.contains('/') && paths::validate_task_id(id).is_ok()).then_some((oid, id))
        })
        .collect();
    if refs.is_empty() {
        return Ok(());
    }
    let input: String = refs.iter().map(|(oid, _)| format!("{oid}\n")).collect();
    let checked = git_input(lane, &["cat-file", "--batch-check"], input.as_bytes())?;
    for ((oid, id), status) in refs.iter().zip(checked.lines()) {
        if status != format!("{oid} missing") {
            continue;
        }
        let path = paths::task_record_path(&lane_cache_dir(lane), id)?;
        let Ok(content) = fs::read_to_string(path) else {
            continue;
        };
        if git_blob_oid(&content) != *oid {
            continue;
        }
        let restored = git_input(lane, &["hash-object", "-w", "--stdin"], content.as_bytes())?;
        anyhow::ensure!(restored == *oid, "restored task blob differs from {oid}");
        eprintln!("Team Machine: restored missing task blob {oid} from its exact cached copy");
    }
    Ok(())
}

// tracking refs are disposable remote observations. confirm that the object
// is missing and compare-and-delete only the pointer git rejected.
pub(super) fn remove_missing_tracking_ref(lane: &GitTaskLane, stderr: &str) -> Result<bool> {
    let Some(target) = stderr.lines().find_map(|line| {
        line.strip_prefix("fatal: bad object ")
            .filter(|target| target.starts_with(TASK_REMOTE_REF_PREFIX))
    }) else {
        return Ok(false);
    };
    let Some(oid) = git_stdout(lane, &["rev-parse", "--verify", target])? else {
        return Ok(true);
    };
    let object = git_input(
        lane,
        &["cat-file", "--batch-check"],
        format!("{oid}\n").as_bytes(),
    )?;
    if object != format!("{oid} missing") {
        // another writer restored the object after the failed fetch.
        return Ok(true);
    }
    let removed = git_output(lane, &["update-ref", "-d", target, &oid])?;
    if !removed.status.success() {
        bail!(
            "cannot remove missing-object tracking ref {target}: {}",
            String::from_utf8_lossy(&removed.stderr).trim()
        );
    }
    eprintln!("Team Machine: removed missing-object task tracking ref {target}; refetching");
    Ok(true)
}

/// fetch ref-lock diagnostics differ across git ref backends. only collisions
/// on this lane's tracking refs join the bounded lock-repair loop.
pub(super) fn fetch_ref_lock_contention(stderr: &str) -> bool {
    stderr.contains("cannot lock ref")
        || stderr.lines().any(|line| {
            line.strip_prefix("error: fetching ref ")
                .and_then(|line| line.strip_suffix(" failed: reference already exists"))
                .is_some_and(|target| target.starts_with(TASK_REMOTE_REF_PREFIX))
        })
}
