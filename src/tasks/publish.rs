use super::*;

/// Trigger a lane sync without waiting for it. Skips the spawn when neither
/// a fetch is due nor ids changed; the worker re-checks the throttle so
/// concurrent triggers dedupe.
pub(super) fn trigger_lane_sync(lane: &GitTaskLane, task_ids: &[String]) {
    if cloud_key(lane).is_some() {
        return;
    }
    let held = HELD_SYNCS.with(|held| {
        let mut held = held.borrow_mut();
        let Some(lanes) = held.as_mut() else {
            return false;
        };
        let ids = lanes
            .entry(lane_cache_dir(lane))
            .or_insert_with(|| (lane.clone(), Vec::new()));
        ids.0 = lane.clone();
        for id in task_ids {
            push_unique(&mut ids.1, id.clone());
        }
        true
    });
    if held {
        return;
    }
    let want_fetch = lane
        .remote
        .as_deref()
        .is_some_and(|remote| fetch_due(lane, remote));
    if !want_fetch && task_ids.is_empty() {
        return;
    }
    let result = match IN_PROCESS_PUBLISHER.get() {
        Some(publisher) => publisher.enqueue(lane, task_ids),
        None => request_daemon_lane_sync(lane, task_ids),
    };
    if let Err(error) = result {
        append_sync_error(
            &lane_cache_dir(lane),
            &format!("sync request failed: {error:#}"),
        );
    }
}

/// Body of `POST /api/task-lane-sync`: the lane's cache directory and the
/// task ids written since the last sync.
#[derive(serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct LaneSyncRequest {
    #[schema(value_type = String)]
    pub dir: PathBuf,
    #[serde(default)]
    pub ids: Vec<String>,
}

/// A CLI process never publishes: it asks its local daemon to queue the lane
/// sync on the daemon's one per-lane queue. A write the daemon cannot be asked
/// about stays in the outbox (its ref differs from the tracking ref) and goes
/// out with the daemon's next mirror pass.
pub(super) fn request_daemon_lane_sync(lane: &GitTaskLane, task_ids: &[String]) -> Result<()> {
    // test-only spawn log: unit tests assert read-only commands request no lane
    // sync. when set, record the attempt; tests never reach a real daemon.
    #[cfg(test)]
    {
        if let Some(log) = std::env::var_os("TM_TEST_SYNC_SPAWN_LOG") {
            let line = format!("{}:{}\n", lane.git_dir.display(), task_ids.join(","));
            use std::io::Write as _;
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log)
            {
                let _ = file.write_all(line.as_bytes());
            }
        }
        return Ok(());
    }
    #[cfg(not(test))]
    {
        let request = LaneSyncRequest {
            dir: lane_cache_dir(lane),
            ids: task_ids.to_vec(),
        };
        // a fetch-due trigger from a read has no write to protect: a daemon
        // that is down or restarting is not worth a sync-log entry.
        let client = match crate::commands::federated::DaemonClient::load_without_waiting() {
            Ok(client) => client,
            Err(_) if task_ids.is_empty() => return Ok(()),
            Err(error) => return Err(error),
        };
        client.post_json_with_timeout::<_, serde_json::Value>(
            "/api/task-lane-sync",
            &request,
            Duration::from_secs(3),
        )?;
        Ok(())
    }
}

/// Queue the sync for the lane cached at `dir` on the daemon's publisher.
/// Daemon side of [`request_daemon_lane_sync`].
pub fn enqueue_lane_sync(dir: &Path, task_ids: &[String]) -> Result<()> {
    let lane =
        git_lane(dir).with_context(|| format!("{} is not a task lane cache", dir.display()))?;
    anyhow::ensure!(
        lane_cache_dir(&lane) == dir,
        "{} is not the cache of its task lane",
        dir.display()
    );
    let publisher = IN_PROCESS_PUBLISHER
        .get()
        .context("this process does not publish task lanes")?;
    publisher.enqueue(&lane, task_ids)
}

pub(super) type HeldSyncLanes = BTreeMap<PathBuf, (GitTaskLane, Vec<String>)>;

thread_local! {
    pub(super) static HELD_SYNCS: std::cell::RefCell<Option<HeldSyncLanes>> =
        const { std::cell::RefCell::new(None) };
}

/// Holds this thread's lane sync triggers until the guard drops, then fires
/// one trigger per lane carrying every written id. A multi-task update thus
/// shares one publication per lane instead of starting a sync at its first
/// write and a second at the rest. Triggers still fire when the batch stops
/// on an error, so tasks it already saved publish. Nested holds join the
/// outer one.
pub struct HeldLaneSyncs {
    pub(super) outermost: bool,
}

pub fn hold_lane_syncs() -> HeldLaneSyncs {
    let outermost = HELD_SYNCS.with(|held| {
        let mut held = held.borrow_mut();
        let outermost = held.is_none();
        if outermost {
            *held = Some(BTreeMap::new());
        }
        outermost
    });
    HeldLaneSyncs { outermost }
}

impl Drop for HeldLaneSyncs {
    fn drop(&mut self) {
        if !self.outermost {
            return;
        }
        let held = HELD_SYNCS.with(|held| held.borrow_mut().take());
        for (lane, ids) in held.into_iter().flat_map(BTreeMap::into_values) {
            trigger_lane_sync(&lane, &ids);
        }
    }
}

/// The daemon's own publisher. Set once at daemon start: a write made in this
/// process queues its lane sync here. CLI processes never set it and ask the
/// daemon to queue theirs ([`request_daemon_lane_sync`]).
pub(super) static IN_PROCESS_PUBLISHER: OnceLock<LanePublisher> = OnceLock::new();

pub fn publish_in_process() {
    IN_PROCESS_PUBLISHER.get_or_init(LanePublisher::default);
}

/// One queue per lane: a worker thread runs while its lane has ids waiting,
/// and ids that arrive during a sync collect into the one sync that follows,
/// the same one-running-one-waiting shape the lane lock gives separate
/// processes. The queue holds no state the refs and cache do not: the lane
/// sync derives what is unpublished from them. The 30-second mirror retries
/// registered lanes, subject to successful registry persistence on restart.
#[derive(Default)]
pub(super) struct LanePublisher {
    pub(super) lanes: Mutex<BTreeMap<PathBuf, QueuedLane>>,
}

pub(super) struct QueuedLane {
    pub(super) lane: GitTaskLane,
    pub(super) ids: Vec<String>,
    // a trigger can carry no ids (a due fetch), so ids alone cannot say a sync is wanted.
    pub(super) wanted: bool,
}

/// Lanes the daemon accepted publish work or claims for, kept on disk so the
/// mirror can reconcile a checkout outside the configured project inventory.
pub(super) static PUBLISH_LANES: Mutex<Option<PublishLanes>> = Mutex::new(None);
// Bumped under the registry lock on every enqueue, including existing lanes.
pub(super) static PUBLISH_LANES_VERSION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

pub(super) struct PublishLanes {
    pub(super) path: PathBuf,
    pub(super) lanes: BTreeSet<PathBuf>,
    // a failed initial read leaves unknown on-disk obligations intact. only a
    // successful read can make the registry writable again.
    pub(super) loaded: bool,
    pub(super) read_failed: bool,
    // false after a write failed: memory is ahead of the file until a later call saves it.
    pub(super) saved: bool,
}

/// Applies `change` even when the existing registry cannot be read. In that
/// case known lanes remain available for recovery in memory, but the file is
/// never replaced until its unknown obligations can be loaded and merged.
pub(super) fn update_publish_lanes(
    change: impl FnOnce(&mut BTreeSet<PathBuf>) -> bool,
) -> Result<()> {
    let path = paths::state_dir()?.join("task-publish-lanes.json");
    let mut held = PUBLISH_LANES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if held.as_ref().is_none_or(|loaded| loaded.path != path) {
        *held = Some(PublishLanes {
            path: path.clone(),
            lanes: BTreeSet::new(),
            loaded: false,
            read_failed: false,
            saved: true,
        });
    }
    let registry = held.as_mut().expect("registry loaded above");
    if !registry.loaded {
        let read = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<BTreeSet<PathBuf>>(&bytes)
                .with_context(|| format!("parse {}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && !registry.read_failed => {
                Ok(BTreeSet::new())
            }
            Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
        };
        match read {
            Ok(lanes) => {
                registry.saved = registry.lanes.is_subset(&lanes);
                registry.lanes.extend(lanes);
                registry.loaded = true;
            }
            Err(error) => {
                registry.read_failed = true;
                tracing::warn!(
                    "task publish lane registry unreadable; new lanes held in memory only: {error:#}"
                );
            }
        }
    }
    let changed = change(&mut registry.lanes);
    if !registry.loaded || (!changed && registry.saved) {
        return Ok(());
    }
    let written = (|| -> Result<()> {
        let mut pending =
            tempfile::NamedTempFile::new_in(path.parent().expect("file has a parent"))?;
        pending.write_all(&serde_json::to_vec_pretty(&registry.lanes)?)?;
        pending.as_file().sync_all()?;
        pending
            .persist(&path)
            .with_context(|| format!("write {}", path.display()))?;
        fs::File::open(path.parent().expect("file has a parent"))?.sync_all()?;
        Ok(())
    })();
    registry.saved = written.is_ok();
    if let Err(error) = written {
        tracing::warn!("task publish lanes held in memory only: {error:#}");
    }
    Ok(())
}

/// Sync registered lanes outside the inventory and keep any with claims for
/// the lease sweep. Forget lanes once publication and claim cleanup have settled.
pub(crate) fn sync_registered_publish_lanes(
    covered: &std::collections::HashSet<PathBuf>,
) -> Vec<PathBuf> {
    let mut registered = BTreeSet::new();
    let mut version = 0;
    if let Err(error) = update_publish_lanes(|lanes| {
        registered = lanes.clone();
        version = PUBLISH_LANES_VERSION.load(std::sync::atomic::Ordering::Relaxed);
        false
    }) {
        tracing::warn!("task publish lane registry unreadable: {error:#}");
        return Vec::new();
    }
    let mut done = Vec::new();
    let mut claim_lanes = Vec::new();
    for dir in registered {
        // the inventory already syncs and sweeps this lane. keep its
        // registration in case it leaves the inventory with work outstanding.
        if covered.contains(&dir) {
            continue;
        }
        // for a lane outside the inventory, a failed pass can leave a
        // write only in the cache (a quarantined ref lock, a merge error),
        // which the ref-only pending check below cannot see: forgetting the
        // lane then strands that write until the lane's next write.
        //
        // Ok alone does not mean a pass ran: lane_sync_full also returns Ok
        // when it coalesces behind a waiting sync or a relocation hold keeps
        // the lane, and a pass with a read gap returns Ok while recording no
        // convergence. Only a recorded convergence over the lane's current
        // inputs proves everything in the cache was merged and pushed. A
        // clean pass records its pre-merge inputs, so a pass that changed
        // something needs one more to converge.
        let lane = git_lane(&dir);
        let cloud = lane.as_ref().and_then(cloud_key);
        if let Some(key) = cloud.as_deref() {
            refresh_cloud_lane(&dir, key, true);
        }
        let git = lane.filter(|lane| lane.remote.is_some() && cloud.is_none());
        let synced = git.as_ref().is_none_or(|lane| {
            let mut converged = false;
            for _ in 0..2 {
                let result = lane_sync_full(&dir, lane, &[]);
                let ok = result.is_ok();
                finish_lane_sync(&dir, result);
                converged = ok
                    && lane_inputs(&dir, lane)
                        .is_some_and(|now| converged_inputs(&dir) == Some(now.fingerprint()));
                if converged || !ok {
                    break;
                }
            }
            converged
        });
        if mirror_scan_has_claims(&dir) {
            claim_lanes.push(dir);
        } else if synced
            && git.as_ref().is_none_or(|lane| {
                unpublished_task_refs(lane).is_ok_and(|pending| pending.is_empty())
            })
        {
            done.push(dir);
        }
    }
    if done.is_empty() {
        return claim_lanes;
    }
    if let Err(error) = update_publish_lanes(|lanes| {
        if PUBLISH_LANES_VERSION.load(std::sync::atomic::Ordering::Relaxed) != version {
            return false;
        }
        done.iter()
            .fold(false, |changed, dir| lanes.remove(dir) | changed)
    }) {
        tracing::warn!("task publish lane registry not updated: {error:#}");
    }
    claim_lanes
}

impl LanePublisher {
    pub(super) fn enqueue(&'static self, lane: &GitTaskLane, task_ids: &[String]) -> Result<()> {
        let dir = lane_cache_dir(lane);
        // an unreadable registry must not stop the publish it only backs up.
        if lane.remote.is_some()
            && let Err(error) = update_publish_lanes(|lanes| {
                PUBLISH_LANES_VERSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                lanes.insert(dir.clone())
            })
        {
            tracing::warn!("task publish lane not registered: {error:#}");
        }
        let mut lanes = self
            .lanes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(queued) = lanes.get_mut(&dir) {
            // A later write can observe a changed remote while the previous
            // pass is running. Its follow-up must use the current lane.
            queued.lane = lane.clone();
            for id in task_ids {
                push_unique(&mut queued.ids, id.clone());
            }
            queued.wanted = true;
            return Ok(());
        }
        lanes.insert(
            dir.clone(),
            QueuedLane {
                lane: lane.clone(),
                ids: task_ids.to_vec(),
                wanted: true,
            },
        );
        let spawned = std::thread::Builder::new()
            .name("task-publisher".into())
            .spawn(move || self.run(&dir));
        if let Err(error) = spawned {
            lanes.remove(&lane_cache_dir(lane));
            return Err(error).context("spawn task publisher thread");
        }
        Ok(())
    }

    pub(super) fn run(&self, dir: &Path) {
        loop {
            let (lane, ids) = {
                let mut lanes = self
                    .lanes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(queued) = lanes.get_mut(dir) else {
                    return;
                };
                if !queued.wanted {
                    lanes.remove(dir);
                    return;
                }
                queued.wanted = false;
                (queued.lane.clone(), std::mem::take(&mut queued.ids))
            };
            task_sync_worker_in(lane.scope, &lane.git_dir, lane.remote.as_deref(), &ids);
        }
    }
}

/// Publication state of one task derived from a single local ref snapshot,
/// never a network call. `MatchesTracking` means the cached record and local
/// ref agree with the remote-tracking ref last fetched; it is not a live
/// remote acknowledgement (only `publish_acked` establishes that).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PublicationState {
    /// The lane has no remote, so no other machine can discover the task.
    LocalOnly,
    /// Not known to match the remote-tracking ref. Unknown inspection also
    /// reads as queued so a snapshot failure never suppresses the note.
    Queued,
    MatchesTracking,
}

pub fn task_publication_state(dir: &Path, task_id: &str) -> PublicationState {
    // git_lane_for_write separates a plain file lane (Ok(None)) from a Git
    // cache whose marker is missing, unreadable or malformed (Err): the latter
    // is unknown, never "no remote", so it reads as queued.
    let lane = match git_lane_for_write(dir) {
        Ok(Some(lane)) => lane,
        Ok(None) => return PublicationState::LocalOnly,
        Err(_) => return PublicationState::Queued,
    };
    let Some(remote) = lane.remote.as_deref() else {
        return PublicationState::LocalOnly;
    };
    // a cloud write returns only after the store accepted it.
    if cloud_key(&lane).is_some() {
        return PublicationState::MatchesTracking;
    }
    let pending = || -> Result<bool> {
        let cached = load_record(dir, task_id)?;
        let target = format!("{}{task_id}", lane.task_prefix());
        let tracking = format!("{}{task_id}", lane.tracking_tasks_prefix(remote));
        // exact refs keep a single receipt independent of the lane's size.
        let refs = task_ref_snapshot(&lane, &[target.clone(), tracking.clone()])?;
        let Some(local) = refs.get(&target) else {
            return Ok(true);
        };
        let Some(remote) = refs.get(&tracking) else {
            return Ok(true);
        };
        // a leased publication behind a lock converges the cache with origin
        // while the local ref stays stale: origin already holds this exact
        // content, so nothing is pending. the per-ref lease keeps landed
        // content merged into later remote states, and any newer cached edit
        // or claim still differs and stays pending below.
        if records_converged(&cached, &read_task_blob(&lane, remote)?) {
            return Ok(false);
        }
        let local_record = read_task_blob(&lane, local)?;
        if !records_converged(&cached, &local_record) {
            return Ok(true);
        }
        Ok(local != remote && !records_converged(&local_record, &read_task_blob(&lane, remote)?))
    };
    if pending().unwrap_or(true) {
        PublicationState::Queued
    } else {
        PublicationState::MatchesTracking
    }
}

/// Whether `task_id`'s local ref is still unpublished: the outbox state
/// behind an honest `Queued` report. A lane without a remote has nothing to
/// publish, so it is not pending.
pub fn task_publication_pending(dir: &Path, task_id: &str) -> bool {
    task_publication_state(dir, task_id) == PublicationState::Queued
}

/// Publication receipt for a CLI mutation: push the named task refs now, bounded
/// by the git network timeout, and fail unless the origin takes them. Ordinary
/// sync stays detached; this only answers "did my write reach origin". The
/// local write is never rolled back, so a failure leaves the ref in the outbox
/// for the detached sync to retry.
pub fn publish_acked(dir: &Path, task_ids: &[String]) -> Result<()> {
    let Some(lane) = git_lane_for_write(dir)?.filter(|lane| cloud_key(lane).is_none()) else {
        return Ok(());
    };
    let Some(remote) = lane.remote.as_deref() else {
        return Ok(());
    };
    publish_refs_acked(dir, &lane, remote, task_ids)
}

pub(super) fn publish_refs_acked(
    dir: &Path,
    lane: &GitTaskLane,
    remote: &str,
    task_ids: &[String],
) -> Result<()> {
    // a prior foreground deadline may have left only the cache updated.
    // a receipt must include that record, never merely push its older ref.
    let records = task_ids
        .iter()
        .map(|id| load_record_for_read(dir, id))
        .collect::<Result<Vec<_>>>()?;
    update_task_storage(lane, &records, false)?;
    // lock-free: the converging push leases every ref, so a lane sync
    // pushing the same ref fails one lease and retries instead of waiting.
    push_refs_converging(dir, lane, task_ids, false).with_context(|| {
        format!(
            "{} saved locally but not published to {remote}; the sync keeps retrying",
            task_ids.join(", ")
        )
    })
}

/// an explicit publication receipt requires a remote; local-only saves cannot
/// establish that another machine can discover the task.
pub fn publish(dir: &Path, task_id: &str) -> Result<String> {
    let lane = git_lane_for_write(dir)?
        .context("this task lane is machine-local and cannot publish to other machines")?;
    let remote = lane
        .remote
        .as_deref()
        .context("this task lane has no configured remote to publish to")?;
    if let Some(key) = cloud_key(&lane) {
        return Ok(format!("the cloud task store ({key})"));
    }
    publish_refs_acked(dir, &lane, remote, &[task_id.to_string()])?;
    Ok(remote.to_string())
}

pub(super) fn spawn_archive_worker(cwd: &Path, log: &Path) -> Result<()> {
    let exe = std::env::current_exe().context("locate the tm binary")?;
    let mut command = Command::new(exe);
    command.args(["task", "archive-closed"]).current_dir(cwd);
    // the worker has no terminal; its last failure stays readable here.
    let log = fs::File::create(log).with_context(|| format!("open {}", log.display()))?;
    spawn_detached(command, "task archive", Stdio::from(log))
}

pub(super) fn spawn_detached(mut command: Command, what: &str, stderr: Stdio) -> Result<()> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr);
    // Independent lifetime: session teardown must not eat an in-flight sync
    // whose whole purpose is outliving the command that triggered it, and
    // `entrypoint()` detaches into its own session so `spawn()` can use
    // `posix_spawn` instead of `fork` inside the daemon.
    crate::process_env::mark_detached(&mut command);
    let child = command
        .spawn()
        .with_context(|| format!("spawn detached {what}"))?;
    crate::reaper::reap_detached(child);
    Ok(())
}

/// Detached sync worker body (`tm _task-sync`): fetch + merge + push through
/// the one engine, maintaining the log the next command surfaces. Exit 0/1.
#[cfg(test)]
pub fn task_sync_worker(git_dir: &Path, remote: Option<&str>, task_ids: &[String]) -> i32 {
    task_sync_worker_in(TaskLaneScope::Project, git_dir, remote, task_ids)
}

pub fn task_sync_worker_in(
    scope: TaskLaneScope,
    git_dir: &Path,
    remote: Option<&str>,
    task_ids: &[String],
) -> i32 {
    let lane = GitTaskLane {
        scope,
        git_dir: git_dir.to_path_buf(),
        remote: remote.map(str::to_string),
    };
    let dir = lane_cache_dir(&lane);
    let result =
        ensure_lane_marker(&dir, &lane).and_then(|()| lane_sync_full(&dir, &lane, task_ids));
    let code = if result.is_ok() { 0 } else { 1 };
    if let Err(error) = &result {
        crate::tm_eprintln!("task sync failed: {error:#}");
    }
    finish_lane_sync(&dir, result);
    code
}

/// Maintain the sync log after a lane sync, shared by the worker and the
/// mirror: success clears past errors only after publication is observed;
/// failure appends.
pub(super) fn finish_lane_sync(dir: &Path, result: Result<()>) {
    match result {
        Ok(()) => clear_sync_errors(dir),
        Err(error) => append_sync_error(dir, &format!("{error:#}")),
    }
}

/// Repository snapshot for sync-error bookkeeping, fenced by the relocation
/// hold: no git runs while the hold exists, and the snapshot holds the lane
/// lock across the hold re-check and the read, so the operator's
/// hold-then-drain either lands before the re-check (seen here, no git) or
/// waits out the read (never concurrent with the relocation). `None` means
/// unknown: callers preserve error state.
pub(super) fn hold_fenced_unpublished_refs(
    dir: &Path,
) -> Option<BTreeMap<String, (String, String)>> {
    if dir.join(LANE_RELOCATION_HOLD_FILE).exists() {
        return None;
    }
    let _lane_lock = try_lock_task_file(dir, "lane-sync").ok()??;
    if dir.join(LANE_RELOCATION_HOLD_FILE).exists() {
        return None;
    }
    git_lane(dir).and_then(|lane| unpublished_task_refs(&lane).ok())
}

pub(super) fn clear_sync_errors(dir: &Path) {
    let log = fs::read(dir.join(GIT_SYNC_ERROR_LOG)).ok();
    let errors = fs::read(dir.join(GIT_SYNC_PENDING_ERRORS)).ok();
    if log.as_ref().is_none_or(Vec::is_empty) && errors.is_none() {
        return;
    }
    // a coalesced worker returns success without doing a sync. read gaps can
    // also leave refs pending after a successful pass. neither proves that
    // the earlier failed publication reached the remote. unknown stays pending.
    let Some(pending) = hold_fenced_unpublished_refs(dir) else {
        return;
    };
    if !pending.is_empty() {
        return;
    }
    let Ok(_lock) = lock_task_file(dir, "sync-errors") else {
        return;
    };
    // git runs outside the log lock. preserve a failure recorded while the
    // publication snapshot was being read, even if that snapshot was clean.
    if fs::read(dir.join(GIT_SYNC_ERROR_LOG)).ok() != log
        || fs::read(dir.join(GIT_SYNC_PENDING_ERRORS)).ok() != errors
    {
        return;
    }
    let _ = fs::write(dir.join(GIT_SYNC_ERROR_LOG), "");
    let _ = fs::remove_file(dir.join(GIT_SYNC_PENDING_ERRORS));
}

/// Lanes this process touched, waiting for their sync notices to be
/// flushed after the command's own output. Capped: the daemon resolves lanes
/// on request paths that never flush, and an unbounded set would grow with
/// the lane count.
pub(super) static PENDING_SYNC_DIRS: OnceLock<Mutex<std::collections::HashSet<PathBuf>>> =
    OnceLock::new();
/// Local prepare failures (lane setup/merge), likewise deferred. Capped.
pub(super) static PENDING_SYNC_LOCAL_ERRORS: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
pub(super) const MAX_PENDING_SYNC_DIRS: usize = 64;
pub(super) const MAX_PENDING_SYNC_LOCAL_ERRORS: usize = 8;

pub(crate) fn note_sync_dir(dir: &Path) {
    let pending = PENDING_SYNC_DIRS.get_or_init(Default::default);
    let Ok(mut guard) = pending.lock() else {
        return;
    };
    if guard.len() < MAX_PENDING_SYNC_DIRS {
        guard.insert(dir.to_path_buf());
    }
}

pub(super) fn note_sync_local_error(message: String) {
    let pending = PENDING_SYNC_LOCAL_ERRORS.get_or_init(Default::default);
    let Ok(mut guard) = pending.lock() else {
        return;
    };
    if guard.len() < MAX_PENDING_SYNC_LOCAL_ERRORS {
        guard.push(message);
    }
}

/// warn only for task refs still unpublished across sync failures or for
/// the configured age. old log entries alone cannot establish a stuck write.
/// stderr keeps command json output parseable.
pub(super) fn sync_warning_for_dir(dir: &Path) -> Option<String> {
    let (count, latest) = sync_error_summary(dir)?;
    let errors = unpublished_task_errors(dir);
    let warning_age_ms = crate::config_engine::runtime_global_snapshot()
        .ok()
        .and_then(|snapshot| snapshot.engine.as_ref()?.value.tasks.unpublished_warning_ms);
    let now = now_ms();
    let should_warn = |error: &UnpublishedTaskError| {
        error.consecutive_failures >= 2
            || warning_age_ms.is_some_and(|age| now.saturating_sub(error.first_failed_at) >= age)
    };
    if !errors.values().any(should_warn) {
        return None;
    }
    let pending = unpublished_task_refs(&git_lane(dir)?).ok()?;
    let stuck: Vec<_> = errors
        .iter()
        .filter(|(target, error)| {
            pending
                .get(*target)
                .is_some_and(|(_, expected)| expected != &error.local_oid)
                && should_warn(error)
        })
        .map(|(target, _)| target.as_str())
        .collect();
    if stuck.is_empty() {
        return None;
    }
    // a lane whose tracking refs went missing lists every task here; name a
    // few and count the rest so the warning stays one readable line.
    const NAMED: usize = 3;
    const LATEST_CHARS: usize = 300;
    let mut named = stuck
        .iter()
        .take(NAMED)
        .map(|target| target.strip_prefix(TASK_REF_PREFIX).unwrap_or(target))
        .collect::<Vec<_>>()
        .join(", ");
    if stuck.len() > NAMED {
        named.push_str(&format!(" and {} more", stuck.len() - NAMED));
    }
    let latest = match latest.char_indices().nth(LATEST_CHARS) {
        Some((end, _)) => format!("{}…", &latest[..end]),
        None => latest,
    };
    Some(format!(
        "Team Machine: {} task ref(s) remain unpublished: {named}; task sync has {count} error(s); latest: {latest} (see {})",
        stuck.len(),
        dir.join(GIT_SYNC_ERROR_LOG).display()
    ))
}

/// Flush every deferred sync notice — local prepare failures, then one
/// warning per lane with errors. Commands call this AFTER printing their own
/// result, so sync trouble about other tasks lands after (never ahead of)
/// the command's output. Flushes stdout first: on a pipe stdout is
/// block-buffered while stderr is not, so without the flush a warning could
/// still overtake the result line in a merged stream.
pub fn flush_task_sync_notices() {
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
    let locals = PENDING_SYNC_LOCAL_ERRORS
        .get_or_init(Default::default)
        .lock()
        .map(|mut guard| std::mem::take(&mut *guard))
        .unwrap_or_default();
    for message in locals {
        eprintln!("Team Machine: {message}");
    }
    let dirs = PENDING_SYNC_DIRS
        .get_or_init(Default::default)
        .lock()
        .map(|mut guard| std::mem::take(&mut *guard))
        .unwrap_or_default();
    if dirs.is_empty() {
        return;
    }
    static WARNED: OnceLock<Mutex<Option<(u64, u64)>>> = OnceLock::new();
    let mut warned = WARNED
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for dir in dirs {
        let Some(message) = sync_warning_for_dir(&dir) else {
            continue;
        };
        let fingerprint = sync_error_fingerprint(&dir);
        if *warned == Some(fingerprint) {
            continue;
        }
        *warned = Some(fingerprint);
        eprintln!("{message}");
    }
}

/// How fresh the lane behind `dir` is: the age of the last fetch of remote
/// task state, or that it was never fetched. `None` when the lane has no
/// remote (plain-file lane or Git without one) — local data is all there is.
/// Reads print this after their result so a list/show says what its data
/// covers instead of silently serving last-fetched state.
pub fn sync_freshness_note(dir: &Path) -> Option<String> {
    let lane = git_lane(dir)?;
    let remote = lane.remote.as_deref()?;
    if cloud_key(&lane).is_some() {
        return match file_age(&dir.join(crate::task_store::REFRESH_STAMP)) {
            Some(age) if age < Duration::from_secs(60) => None,
            Some(age) => Some(format!(
                "Team Machine: task data {} old (last refreshed from Zero)",
                humane_age(age)
            )),
            None => Some("Team Machine: the initial task refresh from Zero is pending".into()),
        };
    }
    Some(match full_fetch_marker_age(&lane, remote) {
        Some(age) => format!(
            "Team Machine: task data {} old (last fetched from {remote})",
            humane_age(age)
        ),
        None => format!("Team Machine: no complete task fetch recorded from {remote}"),
    })
}

/// Queue a fetch for a read lane whose remote state is stale. CLI reads start
/// no sync of their own (concurrent readers once contended on the lane's refs),
/// and the mirror visits only inventory projects and lanes a write registered,
/// so a lane that is only read, like a long-lived lander checkout, would never
/// refresh. The daemon's per-lane publisher queue runs one fetch at a time and
/// the fetch window dedupes the rest.
pub fn refresh_stale_lane(dir: &Path) {
    let Some(lane) = git_lane(dir) else {
        return;
    };
    if cloud_key(&lane).is_some() {
        return;
    }
    let Some(remote) = lane.remote.as_deref() else {
        return;
    };
    if !fetch_due(&lane, remote) {
        return;
    }
    if let Some(publisher) = IN_PROCESS_PUBLISHER.get()
        && let Err(error) = publisher.enqueue(&lane, &[])
    {
        tracing::warn!("task lane refresh not queued: {error:#}");
    }
}

pub(super) fn humane_age(age: Duration) -> String {
    let secs = age.as_secs();
    if secs < 90 {
        return format!("{secs}s");
    }
    let mins = secs / 60;
    if mins < 90 {
        return format!("{mins}m");
    }
    let hours = mins / 60;
    if hours < 48 {
        return format!("{hours}h");
    }
    format!("{}d", hours / 24)
}

/// warn once per change for persistently unpublished refs in the daemon
/// mirror. commands defer through [`flush_task_sync_notices`] so their own
/// output prints first.
pub(super) fn warn_sync_errors(dir: &Path) {
    if let Some(message) = sync_warning_for_dir(dir) {
        static WARNED: OnceLock<Mutex<Option<(u64, u64)>>> = OnceLock::new();
        let mut warned = WARNED
            .get_or_init(|| Mutex::new(None))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let fingerprint = sync_error_fingerprint(dir);
        if *warned == Some(fingerprint) {
            return;
        }
        *warned = Some(fingerprint);
        eprintln!("{message}");
    }
}

/// (error count, latest line) when the sync log is non-empty.
pub(super) fn sync_error_summary(dir: &Path) -> Option<(usize, String)> {
    let content = fs::read_to_string(dir.join(GIT_SYNC_ERROR_LOG)).ok()?;
    let mut lines = content.lines().filter(|line| !line.trim().is_empty());
    let mut latest = lines.next()?.to_string();
    let mut count = 1;
    for line in lines {
        count += 1;
        latest = line.to_string();
    }
    Some((count, latest))
}

/// (mtime, length) fingerprint so each process warns once per log change.
pub(super) fn sync_error_fingerprint(dir: &Path) -> (u64, u64) {
    fs::metadata(dir.join(GIT_SYNC_ERROR_LOG))
        .ok()
        .map(|meta| {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map(|age| age.as_secs())
                .unwrap_or(0);
            (mtime, meta.len())
        })
        .unwrap_or((0, 0))
}

/// Whether the lane's fetched remote state is stale. The marker lives in the
/// lane so every process shares one throttle window.
pub(super) fn fetch_due(lane: &GitTaskLane, remote: &str) -> bool {
    fetch_marker_age(lane, remote).is_none_or(|age| age >= TASK_FETCH_INTERVAL)
}

/// Age of the lane's last fetch marker, `None` when it was never written. A
/// volume with coarse timestamps can date a just-written marker past the
/// clock; that marker is fresh, not missing.
pub(super) fn fetch_marker_age(lane: &GitTaskLane, remote: &str) -> Option<Duration> {
    file_age(&fetch_marker_path(lane, remote))
}

pub(super) fn full_fetch_marker_age(lane: &GitTaskLane, remote: &str) -> Option<Duration> {
    file_age(&full_fetch_marker_path(lane, remote))
}

/// Age of `path`'s last write, `None` when it does not exist.
pub(super) fn file_age(path: &Path) -> Option<Duration> {
    let modified = fs::metadata(path).and_then(|meta| meta.modified()).ok()?;
    Some(
        SystemTime::now()
            .duration_since(modified)
            .unwrap_or(Duration::ZERO),
    )
}

pub(super) fn mark_fetch_attempt(lane: &GitTaskLane, remote: &str) {
    let dir = lane_cache_dir(lane);
    let _ = fs::create_dir_all(&dir);
    let _ = fs::write(fetch_marker_path(lane, remote), now_ms().to_string());
}

pub(super) fn mark_fetch(lane: &GitTaskLane, remote: &str) {
    mark_fetch_attempt(lane, remote);
    let _ = fs::write(full_fetch_marker_path(lane, remote), now_ms().to_string());
}

pub(super) fn full_fetch_marker_path(lane: &GitTaskLane, remote: &str) -> PathBuf {
    let mut path = fetch_marker_path(lane, remote).into_os_string();
    path.push(".complete");
    path.into()
}

pub(super) fn fetch_marker_path(lane: &GitTaskLane, remote: &str) -> PathBuf {
    let safe: String = remote
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    lane_cache_dir(lane).join(format!(".fetch-{safe}"))
}

/// current unpublished task refs, using one local ref snapshot and no network.
pub(super) fn unpublished_task_refs(
    lane: &GitTaskLane,
) -> Result<BTreeMap<String, (String, String)>> {
    let Some(remote) = lane.remote.as_deref() else {
        return Ok(BTreeMap::new());
    };
    let tracking_prefix = lane.tracking_tasks_prefix(remote);
    let output = git_output(
        lane,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            lane.task_prefix(),
            &tracking_prefix,
        ],
    )?;
    if !output.status.success() {
        bail!("cannot snapshot unpublished task refs");
    }
    let refs: BTreeMap<_, _> = String::from_utf8(output.stdout)?
        .lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(name, oid)| (name.to_string(), oid.to_string()))
        .collect();
    let mut pending: BTreeMap<_, _> = refs
        .iter()
        .filter_map(|(target, oid)| {
            let id = target.strip_prefix(lane.task_prefix())?;
            let expected = refs
                .get(&format!("{tracking_prefix}{id}"))
                .cloned()
                .unwrap_or_default();
            (oid != &expected).then(|| (target.clone(), (oid.clone(), expected)))
        })
        .collect();
    // a closed task leaves its per-task tracking ref once the remote archive
    // holds it, so the fetched archive is part of the remote observation, as
    // in the sync engine's `remote_records`. only the tracking archive counts:
    // the local archive is this lane's own claim. a missing or unreadable
    // archive observes nothing and the ref stays pending.
    let archived = if pending.is_empty() {
        BTreeMap::new()
    } else {
        archive_entries(lane, &lane.tracking_archive(remote)).unwrap_or_default()
    };
    let observed_remote = |target: &str, tracked: &str| -> Vec<String> {
        let id = &target[lane.task_prefix().len()..];
        [Some(tracked), archived.get(id).map(String::as_str)]
            .into_iter()
            .flatten()
            .filter(|oid| !oid.is_empty())
            .map(str::to_string)
            .collect()
    };
    let objects = pending
        .iter()
        .flat_map(|(target, (local, tracked))| {
            let id = target.strip_prefix(lane.task_prefix()).unwrap();
            std::iter::once(local.clone())
                .chain(observed_remote(target, tracked))
                .map(move |oid| (id.to_string(), oid))
        })
        .collect();
    let records: BTreeMap<_, _> = records_for_refs(lane, objects, false)?
        .into_iter()
        .map(|(id, record, oid)| ((id, oid), record))
        .collect();
    // different serialized blobs can already agree under the sync engine's
    // effective-clock and set equality. unreadable observations stay pending.
    pending.retain(|target, (local, tracked)| {
        let id = target.strip_prefix(lane.task_prefix()).unwrap();
        let remote = observed_remote(target, tracked);
        let mut merged = BTreeMap::new();
        for oid in &remote {
            match records.get(&(id.to_string(), oid.clone())) {
                Some(record) => merge_into(&mut merged, record.clone()),
                None => return true,
            }
        }
        !records
            .get(&(id.to_string(), local.clone()))
            .zip(merged.get(id))
            .is_some_and(|(local, remote)| records_converged(local, remote))
    });
    Ok(pending)
}

pub(super) fn unpublished_task_errors(dir: &Path) -> BTreeMap<String, UnpublishedTaskError> {
    fs::read(dir.join(GIT_SYNC_PENDING_ERRORS))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub(super) fn append_sync_error(dir: &Path, line: &str) {
    // snapshot the unpublished refs before the lock: the snapshot runs git,
    // fenced by the relocation hold and the lane lock, and the lock guards
    // the log files only. two appenders interleaving snapshot and write
    // last-writer-win the advisory JSON (a failure count may lag by a tick);
    // the appended log line is the durable record and is always written.
    let pending = hold_fenced_unpublished_refs(dir);
    let Ok(_lock) = lock_task_file(dir, "sync-errors") else {
        return;
    };
    if let Some(pending) = pending {
        let mut previous = unpublished_task_errors(dir);
        let errors: BTreeMap<_, _> = pending
            .into_iter()
            .map(|(target, (oid, expected))| {
                let mut error = previous
                    .remove(&target)
                    .filter(|error| error.local_oid != expected)
                    .unwrap_or(UnpublishedTaskError {
                        first_failed_at: now_ms(),
                        consecutive_failures: 0,
                        local_oid: String::new(),
                    });
                error.consecutive_failures = error.consecutive_failures.saturating_add(1);
                error.local_oid = oid;
                (target, error)
            })
            .collect();
        if let Ok(bytes) = serde_json::to_vec(&errors) {
            let path = dir.join(GIT_SYNC_PENDING_ERRORS);
            let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
            if fs::write(&tmp, bytes).is_ok() {
                let _ = fs::rename(tmp, path);
            }
        }
    }
    let single_line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some(mut file) = sync_error_log_file(dir) {
        let _ = writeln!(file, "{} {single_line}", now_ms());
    }
}

/// The lane's sync log, append-mode with a size cap. Best effort throughout:
/// logging must never fail a write.
pub(super) fn sync_error_log_file(dir: &Path) -> Option<File> {
    let _ = fs::create_dir_all(dir);
    let path = dir.join(GIT_SYNC_ERROR_LOG);
    if fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0) > GIT_SYNC_ERROR_LOG_MAX_BYTES {
        let _ = fs::write(&path, "");
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .ok()
}
