use super::*;

/// The session holding `record` that a claim by `session_id` must not take
/// over: any non-terminal holder other than the claimant and the session
/// handing the task over (a spawner passing on its own claim).
pub fn foreign_holder<'a>(
    record: &'a TaskRecord,
    session_id: &str,
    handed_by: Option<&str>,
) -> Option<&'a str> {
    record
        .claimed_by
        .as_deref()
        .filter(|holder| *holder != session_id && Some(*holder) != handed_by)
        .filter(|_| !record.status.is_terminal())
}

/// claims a task for `session_id`: sets `claimed_by`/`claimed_at`, adds it to provenance `sessions` and moves `open` -> `in_progress`; idempotent per session. serves explicit claims and spawn's handoff. refuses a task another session holds, under the writer lock, so simultaneous claims cannot both win; a dead holder's claim is released by the liveness sweep, never taken over here. on a lane with a remote the claim is published before it is reported.
pub fn claim_unheld(
    dir: &Path,
    task_id: &str,
    session_id: &str,
    handed_by: Option<&str>,
) -> Result<TaskRecord> {
    claim_with_patch(
        dir,
        task_id,
        session_id,
        handed_by,
        TaskPatch::default(),
        false,
    )
}

/// publish the field patch and claim as one candidate; a refused claim saves neither.
pub fn claim_with_patch(
    dir: &Path,
    task_id: &str,
    session_id: &str,
    handed_by: Option<&str>,
    patch: TaskPatch,
    release: bool,
) -> Result<TaskRecord> {
    claim_with_patch_when(dir, task_id, session_id, handed_by, patch, release, &|_| {
        Ok(())
    })
}

pub(crate) fn claim_series(
    dir: &Path,
    task_id: &str,
    fence: &crate::task_slots::SeriesFence,
    worker: &session::SessionRecord,
    slug: &str,
) -> Result<TaskRecord> {
    claim_with_patch_when(
        dir,
        task_id,
        &worker.id,
        None,
        TaskPatch {
            add_assignees: vec![slug.to_string()],
            ..Default::default()
        },
        false,
        &|record| fence.check_at_claim(dir, record, worker, slug),
    )
}

pub(crate) fn claim_with_patch_when(
    dir: &Path,
    task_id: &str,
    session_id: &str,
    handed_by: Option<&str>,
    patch: TaskPatch,
    release: bool,
    precondition: &dyn Fn(&TaskRecord) -> Result<()>,
) -> Result<TaskRecord> {
    let _deadline = task_write_deadline();
    let _graph_lock = (patch.parent_id.is_some()
        || !patch.add_blockers.is_empty()
        || !patch.remove_blockers.is_empty())
    .then(|| lock_task_file(dir, "dependency-graph"))
    .transpose()?;
    let machine = holder_machine(session_id);
    if let Some(lane) = writable_task_lane(dir)?
        && lane.remote.is_some()
        && cloud_key(&lane).is_none()
    {
        let record = if patch.request.is_some() {
            request_published(
                dir,
                &lane,
                task_id,
                patch,
                release,
                Some((session_id, handed_by)),
                precondition,
            )?
        } else {
            claim_published(
                dir,
                &lane,
                task_id,
                (session_id, handed_by),
                patch,
                release,
                precondition,
            )?
        };
        register_claim_lane(dir);
        return Ok(record);
    }
    let mut closed = false;
    let patch_request = patch.request.clone();
    let record = mutate_record(dir, task_id, |record| {
        precondition(record)?;
        if update_already_applied(record, patch.request.as_ref())? {
            ensure_replayed_claim_held(record, session_id, patch.request.as_ref())?;
            return Ok(false);
        }
        closed = apply_patch_to_record(dir, task_id, record, patch.clone())?;
        if release {
            revert_claim_in_place(record);
        }
        refuse_foreign_holder(record, task_id, session_id, handed_by)?;
        claim_in_place(record, session_id, machine.clone());
        if let Some(request) = patch_request.as_ref() {
            bind_receipt_claim(record, request);
        }
        Ok(true)
    })?;
    register_claim_lane(dir);
    finish_task_patch(&record, closed);
    Ok(record)
}

pub(super) fn register_claim_lane(dir: &Path) {
    if IN_PROCESS_PUBLISHER.get().is_some()
        && let Err(error) = update_publish_lanes(|lanes| {
            PUBLISH_LANES_VERSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            lanes.insert(dir.to_path_buf())
        })
    {
        tracing::warn!("task claim lane not registered: {error:#}");
    }
}

pub(super) fn refuse_foreign_holder(
    record: &TaskRecord,
    task_id: &str,
    session_id: &str,
    handed_by: Option<&str>,
) -> Result<()> {
    if let Some(holder) = foreign_holder(record, session_id, handed_by) {
        return Err(TaskHeldElsewhere(format!(
            "task `{task_id}` is claimed by {holder}; ask it to release (tm task update {task_id} --release) or pick another task"
        ))
        .into());
    }
    Ok(())
}

/// a claim refused because another live session holds the task, as opposed to
/// a publication that timed out or lost races.
#[derive(Debug)]
pub(super) struct TaskHeldElsewhere(String);

impl std::fmt::Display for TaskHeldElsewhere {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TaskHeldElsewhere {}

pub fn is_held_elsewhere(error: &anyhow::Error) -> bool {
    error.downcast_ref::<TaskHeldElsewhere>().is_some()
}

/// the remote task ref is the one authority two machines share: the claim is checked against a fresh fetch and pushed with a lease on the fetched ref, and reaches the local cache only after the remote accepts. a lost lease means another writer landed first, so the loop refetches and rechecks the holder: the first claim to land wins and later claimants get the refusal.
pub(super) fn claim_published(
    dir: &Path,
    lane: &GitTaskLane,
    task_id: &str,
    (session_id, handed_by): (&str, Option<&str>),
    patch: TaskPatch,
    release: bool,
    precondition: &dyn Fn(&TaskRecord) -> Result<()>,
) -> Result<TaskRecord> {
    let remote = lane.remote.as_deref().expect("remote claim lane");
    let machine = holder_machine(session_id);
    let target = format!("{}{task_id}", lane.task_prefix());
    let tracking = format!("{}{task_id}", lane.tracking_tasks_prefix(remote));
    // lock-free: the lease serializes claims across machines, so a concurrent claimant fails the push and refetches instead of queueing behind a lock held across the network.
    let mut lost = None;
    let mut snapshot = {
        let _fetch = TaskWriteDeadline::fresh(TASK_GIT_NETWORK_TIMEOUT);
        read_isolated_task_snapshot(lane, remote, task_id, true).with_context(|| {
                format!("claim of `{task_id}` not made: cannot fetch its current state from {remote}; nothing was published, so this session does not own it; retry")
        })?
    };
    for attempt in 0..=MAX_PUSH_ATTEMPTS {
        let may_push = attempt < MAX_PUSH_ATTEMPTS;
        let _prepare = TaskWriteDeadline::fresh(task_write_timeout());
        // merge only the requested task: unrelated cache writers must not
        // delay claim confirmation after its targeted fetch.
        let merged = load_merged_record_with_snapshot(dir, task_id, Some(&snapshot.remote))
            .with_context(|| format!("claim `{task_id}` local preparation: read merged task"))?
            .with_context(|| format!("task `{task_id}` does not exist in this task lane"))?;
        let MergedTaskWithLease {
            record: current,
            live_oid: expected,
            archive_oid: archive,
            ..
        } = merged;
        let current = store_published_cache(dir, task_id, current)
            .with_context(|| format!("claim `{task_id}` local preparation: reconcile cache"))?;
        precondition(&current)?;
        let mut claimed = current.clone();
        let closed = apply_patch_to_record(dir, task_id, &mut claimed, patch.clone())?;
        if release {
            revert_claim_in_place(&mut claimed);
        }
        refuse_foreign_holder(&claimed, task_id, session_id, handed_by)?;
        if !may_push {
            break;
        }
        claim_in_place(&mut claimed, session_id, machine.clone());
        claimed.updated_at = now_ms();
        // publish the merged form the cache will hold (merging fills every
        // field mark), so storing the accepted claim leaves nothing to push.
        let mut merged = merge_records(current.clone(), claimed.clone());
        pin_claim(&mut merged, &current);
        let claimed = merged;
        let objects = snapshot.store.path().join("objects");
        let oid = isolated_task_blob(lane, &objects, &claimed)
            .with_context(|| format!("claim `{task_id}` local preparation: write claim object"))?;
        let updates = vec![
            TaskRefPush {
                target: target.clone(),
                oid,
                expected: expected.clone(),
                tracking: tracking.clone(),
            },
            isolated_archive_fence(lane, remote, &objects, &archive)?,
        ];
        let plan = TaskPushPlan {
            updates,
            observed_tracking: BTreeMap::new(),
            more: false,
        };
        // confirmation shares the publication budget; a collision must not
        // buy another network deadline for this attempt.
        let _publication = TaskWriteDeadline::fresh(TASK_GIT_NETWORK_TIMEOUT);
        let accepted = match push_plan_with_objects(lane, &plan, Some(&objects)) {
            Ok(()) => claimed,
            Err(error)
                if is_git_timeout(&error)
                    || error
                        .downcast_ref::<TaskPushRejection>()
                        .is_some_and(|rejection| {
                            rejection.concurrent || rejection.transient || rejection.server_lock
                        }) =>
            {
                let timed_out = is_git_timeout(&error);
                // a lost push receipt can still mean this exact claim landed.
                // confirmation needs its own network budget after that timeout.
                let _verification =
                    timed_out.then(|| TaskWriteDeadline::fresh(TASK_GIT_NETWORK_TIMEOUT));
                let next = read_isolated_task_snapshot(
                    lane,
                    remote,
                    task_id,
                    attempt + 1 < MAX_PUSH_ATTEMPTS,
                )
                .with_context(|| {
                    format!("ownership of `{task_id}` unconfirmed after claim publication; {remote} may have accepted the claim; refresh the task before retrying")
                })?;
                let observed = next.live_record.clone();
                snapshot = next;
                let _confirmation = TaskWriteDeadline::fresh(task_write_timeout());
                let Some(observed) = observed else {
                    if timed_out {
                        return Err(error).with_context(|| {
                            format!("ownership of `{task_id}` unconfirmed: the push receipt timed out; {remote} may have accepted the claim; refresh the task before retrying")
                        });
                    }
                    lost = Some(error);
                    continue;
                };
                // an equivalent canonical write can change the blob oid. bind
                // its receipt to this exact claim and all requested changes.
                let same_claim = observed.id == claimed.id
                    && observed.claimed_by == claimed.claimed_by
                    && observed.claimed_at == claimed.claimed_at
                    && observed.claimed_by_machine == claimed.claimed_by_machine
                    && mark_of(&observed, MARK_CLAIM) == mark_of(&claimed, MARK_CLAIM);
                if same_claim
                    && records_converged(&observed, &merge_records(observed.clone(), claimed))
                {
                    observed
                } else if timed_out {
                    return Err(error).with_context(|| {
                        format!("ownership of `{task_id}` unconfirmed: the push receipt timed out; {remote} may have accepted the claim; refresh the task before retrying")
                    });
                } else {
                    lost = Some(error);
                    continue;
                }
            }
            Err(error) => {
                return Err(error).context(format!("cannot publish the claim of `{task_id}`"));
            }
        };
        let _receipt = TaskWriteDeadline::fresh(task_write_timeout());
        let record = store_published(dir, task_id, accepted).with_context(|| {
            format!(
                "{remote} accepted the claim of `{task_id}`, but saving its local receipt failed"
            )
        })?;
        finish_task_patch(&record, closed);
        return Ok(record);
    }
    let lost = lost.expect("claim loop ran zero attempts");
    let raced = lost
        .downcast_ref::<TaskPushRejection>()
        .is_some_and(|rejection| rejection.concurrent);
    if raced {
        Err(lost).with_context(|| {
            format!("the claim of `{task_id}` lost {MAX_PUSH_ATTEMPTS} races with other writers")
        })
    } else {
        Err(lost).with_context(|| {
            format!(
                "the claim of `{task_id}` publication failed after {MAX_PUSH_ATTEMPTS} attempts"
            )
        })
    }
}

/// what origin holds for one task right after a targeted fetch.
pub(super) struct RemoteTask {
    /// the live ref merged with its archive entry; `None` when origin has neither.
    pub(super) record: Option<TaskRecord>,
    /// the live ref oid a push leases; empty when origin has no live ref.
    pub(super) live: String,
    /// the archive oid observed; empty when origin has no archive.
    pub(super) archive: String,
}

pub(super) struct IsolatedTaskSnapshot {
    pub(super) remote: RemoteTask,
    pub(super) live_record: Option<TaskRecord>,
    pub(super) store: tempfile::TempDir,
}

pub(super) fn reuse_complete_archive(
    lane: &GitTaskLane,
    objects: &Path,
    archive: &str,
) -> Result<bool> {
    if archive.is_empty() {
        return Ok(false);
    }
    let Some(common_objects) = git_stdout(
        lane,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ],
    )?
    else {
        return Ok(false);
    };
    if common_objects.contains('\n') || common_objects.contains('\r') {
        return Ok(false);
    }
    let alternates = objects.join("info/alternates");
    fs::write(&alternates, format!("{common_objects}\n"))?;
    let tree = format!("{archive}^{{tree}}");
    let closure = git_output_timeout_objects(
        lane,
        &[
            "rev-list",
            "--objects",
            "--no-walk",
            "--missing=print",
            &tree,
        ],
        TASK_GIT_LOCAL_TIMEOUT,
        Some(objects),
    )?;
    let complete = closure.status.success()
        && !closure
            .stdout
            .split(|byte| *byte == b'\n')
            .any(|line| line.starts_with(b"?"));
    if !complete {
        fs::remove_file(alternates)?;
    }
    Ok(complete)
}

pub(super) fn read_remote_task_snapshot(
    lane: &GitTaskLane,
    remote: &str,
    task_id: &str,
) -> Result<RemoteTask> {
    Ok(read_isolated_task_snapshot(lane, remote, task_id, false)?.remote)
}

pub(super) fn read_isolated_task_snapshot(
    lane: &GitTaskLane,
    remote: &str,
    task_id: &str,
    archive_for_push: bool,
) -> Result<IsolatedTaskSnapshot> {
    paths::validate_task_id(task_id)?;
    let store = tempfile::tempdir().context("create task snapshot object store")?;
    let objects = store.path().join("objects");
    fs::create_dir_all(objects.join("pack"))?;
    fs::create_dir_all(objects.join("info"))?;
    let live_ref = format!("{}{task_id}", lane.task_prefix());
    let archive_ref = lane.archive_ref();
    let listing = git_output_timeout_objects(
        lane,
        &["ls-remote", "--refs", remote, &live_ref, archive_ref],
        TASK_GIT_NETWORK_TIMEOUT,
        Some(&objects),
    )?;
    anyhow::ensure!(
        listing.status.success(),
        "list task snapshot: {}",
        String::from_utf8_lossy(&listing.stderr).trim()
    );
    let listing = std::str::from_utf8(&listing.stdout).context("decode task snapshot refs")?;
    let mut live = String::new();
    let mut archive = String::new();
    for line in listing.lines() {
        let (oid, name) = line.split_once('\t').context("invalid task snapshot ref")?;
        let target = if name == live_ref {
            &mut live
        } else if name == archive_ref {
            &mut archive
        } else {
            continue;
        };
        anyhow::ensure!(
            target.is_empty()
                && matches!(oid.len(), 40 | 64)
                && oid.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid task snapshot object id"
        );
        *target = oid.to_string();
    }
    // a parentless archive fence needs every tree blob when git packs the push.
    let (promisor, filter) = if archive_for_push {
        unfiltered_fetch_config(remote)
    } else {
        (
            format!("remote.{remote}.promisor=true"),
            format!("remote.{remote}.partialclonefilter=blob:none"),
        )
    };
    let fetch = |oids: &[&str]| -> Result<()> {
        if oids.is_empty() {
            return Ok(());
        }
        let mut args = vec![
            "-c",
            promisor.as_str(),
            "-c",
            filter.as_str(),
            "-c",
            "fetch.hideRefs=refs/",
            "-c",
            "fetch.hideRefs=HEAD",
            "-c",
            "fetch.hideRefs=worktrees/",
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-auto-maintenance",
            "--no-write-fetch-head",
            "--refmap=",
        ];
        if !archive_for_push {
            args.push("--filter=blob:none");
        }
        args.push(remote);
        args.extend_from_slice(oids);
        let output = git_output_timeout_objects(lane, &args, task_fetch_timeout(), Some(&objects))?;
        anyhow::ensure!(
            output.status.success(),
            "fetch task snapshot: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(())
    };
    let archive_cached = reuse_complete_archive(lane, &objects, &archive)?;
    fetch(
        &[
            live.as_str(),
            if archive_cached { "" } else { archive.as_str() },
        ]
        .into_iter()
        .filter(|oid| !oid.is_empty())
        .collect::<Vec<_>>(),
    )?;
    let read_blob = |oid: &str| -> Result<TaskRecord> {
        let output = git_output_timeout_objects(
            lane,
            &["cat-file", "blob", oid],
            TASK_GIT_LOCAL_TIMEOUT,
            Some(&objects),
        )?;
        anyhow::ensure!(
            output.status.success(),
            "read task snapshot blob: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        let record = parse(std::str::from_utf8(&output.stdout).context("decode task snapshot")?)?;
        anyhow::ensure!(
            record.id == task_id,
            "task snapshot has a different identity"
        );
        Ok(record)
    };
    let live_record = if live.is_empty() {
        None
    } else {
        Some(read_blob(&live)?)
    };
    let mut record = live_record.clone();
    if !archive.is_empty() {
        let path = format!("{task_id}.md");
        let output = git_output_timeout_objects(
            lane,
            &["ls-tree", &archive, "--", &path],
            TASK_GIT_LOCAL_TIMEOUT,
            Some(&objects),
        )?;
        anyhow::ensure!(
            output.status.success(),
            "inspect task snapshot archive: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        let entry = std::str::from_utf8(&output.stdout).context("decode task snapshot archive")?;
        if !entry.is_empty() {
            let (header, entry_path) = entry
                .trim_end_matches('\n')
                .split_once('\t')
                .context("invalid task snapshot archive entry")?;
            let mut fields = header.split_whitespace();
            let mode = fields.next();
            let kind = fields.next();
            let oid = fields
                .next()
                .context("missing task snapshot archive object")?;
            anyhow::ensure!(
                entry_path == path
                    && mode == Some("100644")
                    && kind == Some("blob")
                    && fields.next().is_none()
                    && matches!(oid.len(), 40 | 64)
                    && oid.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid task snapshot archive entry"
            );
            if !archive_cached {
                fetch(&[oid])?;
            }
            let archived = read_blob(oid)?;
            record = Some(match record {
                Some(live_record) => {
                    let mut merged = merge_records(live_record.clone(), archived);
                    pin_claim(&mut merged, &live_record);
                    merged
                }
                None => archived,
            });
        }
    }
    Ok(IsolatedTaskSnapshot {
        remote: RemoteTask {
            record,
            live,
            archive,
        },
        live_record,
        store,
    })
}

pub(super) fn isolated_git_input(
    lane: &GitTaskLane,
    objects: &Path,
    args: &[&str],
    input: &[u8],
) -> Result<String> {
    let output = git_pipe(lane, args, input, Some(objects))?;
    anyhow::ensure!(
        output.status.success(),
        "private task git operation failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(std::str::from_utf8(&output.stdout)?.trim().to_string())
}

pub(super) fn isolated_task_blob(
    lane: &GitTaskLane,
    objects: &Path,
    record: &TaskRecord,
) -> Result<String> {
    let stored = if record.status.is_terminal() {
        normalized_for_compare(record.clone())
    } else {
        record.clone()
    };
    isolated_git_input(
        lane,
        objects,
        &["hash-object", "-w", "--stdin"],
        to_file_string(&stored)?.as_bytes(),
    )
}

pub(super) fn isolated_archive_fence(
    lane: &GitTaskLane,
    remote: &str,
    objects: &Path,
    observed: &str,
) -> Result<TaskRefPush> {
    let tree = if observed.is_empty() {
        isolated_git_input(lane, objects, &["mktree"], b"")?
    } else {
        isolated_git_input(
            lane,
            objects,
            &["rev-parse", "--verify", &format!("{observed}^{{tree}}")],
            b"",
        )?
    };
    let parent = archive_parent(lane, Some(objects), observed, &tree)?;
    let commit = archive_commit_content(&tree, parent.as_deref());
    Ok(TaskRefPush {
        target: lane.archive_ref().to_string(),
        oid: isolated_git_input(
            lane,
            objects,
            &["hash-object", "-t", "commit", "-w", "--stdin"],
            commit.as_bytes(),
        )?,
        expected: observed.to_string(),
        tracking: lane.tracking_archive(remote),
    })
}

pub(super) fn sync_isolated_task(
    dir: &Path,
    lane: &GitTaskLane,
    remote: &str,
    task_id: &str,
) -> Result<()> {
    let mut last = None;
    for _ in 0..MAX_PUSH_ATTEMPTS {
        let snapshot = read_isolated_task_snapshot(lane, remote, task_id, true)?;
        let Some(merged) = load_merged_record_with_snapshot(dir, task_id, Some(&snapshot.remote))?
        else {
            return Ok(());
        };
        if snapshot
            .remote
            .record
            .as_ref()
            .is_none_or(|remote| !records_converged(remote, &merged.record))
        {
            let objects = snapshot.store.path().join("objects");
            let plan = TaskPushPlan {
                updates: vec![
                    TaskRefPush {
                        target: format!("{}{task_id}", lane.task_prefix()),
                        oid: isolated_task_blob(lane, &objects, &merged.record)?,
                        expected: snapshot.remote.live.clone(),
                        tracking: format!("{}{task_id}", lane.tracking_tasks_prefix(remote)),
                    },
                    isolated_archive_fence(lane, remote, &objects, &snapshot.remote.archive)?,
                ],
                observed_tracking: BTreeMap::new(),
                more: false,
            };
            if let Err(error) = push_plan_with_objects(lane, &plan, Some(&objects)) {
                if is_git_timeout(&error)
                    || error
                        .downcast_ref::<TaskPushRejection>()
                        .is_some_and(|rejection| {
                            rejection.concurrent || rejection.transient || rejection.server_lock
                        })
                {
                    last = Some(error);
                    continue;
                }
                return Err(error);
            }
        }
        {
            let _lock = lock_task_file(dir, task_id)?;
            if !paths::task_record_path(dir, task_id)?.try_exists()? {
                write_cache_record(dir, &merged.record)?;
            }
        }
        store_published(dir, task_id, merged.record)?;
        return Ok(());
    }
    Err(last.expect("isolated sync loop ran zero attempts")).with_context(|| {
        format!("isolated sync of `{task_id}` failed after {MAX_PUSH_ATTEMPTS} attempts")
    })
}

pub(super) fn archive_fence(
    lane: &GitTaskLane,
    remote: &str,
    observed: &str,
) -> Result<TaskRefPush> {
    let tree = if observed.is_empty() {
        git_input(lane, &["mktree"], b"")?
    } else {
        git_stdout(
            lane,
            &["rev-parse", "--verify", &format!("{observed}^{{tree}}")],
        )?
        .context("cannot read observed task archive tree")?
    };
    Ok(TaskRefPush {
        target: lane.archive_ref().to_string(),
        oid: archive_commit(lane, &tree, observed)?,
        expected: observed.to_string(),
        tracking: lane.tracking_archive(remote),
    })
}

/// a new archive commit parented on the commit the push leases gives the thin pack an edge: git excludes an advertised commit's tree only for the parent of a pushed commit, so a parentless commit made every archive push resend all the archive's blobs (63 MB for 23k tasks) and a server that could not store that pack failed the push.
pub(super) fn archive_commit(lane: &GitTaskLane, tree: &str, observed: &str) -> Result<String> {
    let parent = archive_parent(lane, None, observed, tree)?;
    let commit = archive_commit_content(tree, parent.as_deref());
    git_input(
        lane,
        &["hash-object", "-t", "commit", "-w", "--stdin"],
        commit.as_bytes(),
    )
}

/// the parent of a new archive commit over `tree`, replacing `observed`. a
/// fence keeps the observed tree, so it shares the observed commit's own
/// parent when that carries the same tree: the edge is as good and the
/// archive's history grows only when its tree changes, not once per fence.
pub(super) fn archive_parent(
    lane: &GitTaskLane,
    objects: Option<&Path>,
    observed: &str,
    tree: &str,
) -> Result<Option<String>> {
    let resolve = |rev: String| -> Result<Option<String>> {
        let output = git_pipe(
            lane,
            &["rev-parse", "--verify", "--quiet", &rev],
            b"",
            objects,
        )?;
        Ok(output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string()))
    };
    if observed.is_empty() || resolve(format!("{observed}^{{commit}}"))?.is_none() {
        return Ok(None);
    }
    if resolve(format!("{observed}^{{tree}}"))?.as_deref() == Some(tree)
        && let Some(grandparent) = resolve(format!("{observed}^"))?
        && resolve(format!("{grandparent}^{{tree}}"))?.as_deref() == Some(tree)
    {
        return Ok(Some(grandparent));
    }
    Ok(Some(observed.to_string()))
}

pub(super) fn archive_commit_content(tree: &str, parent: Option<&str>) -> String {
    let timestamp = now_ms() / 1000;
    let parent = parent.map_or_else(String::new, |parent| format!("parent {parent}\n"));
    // a no-op refspec is omitted by git and cannot fence a concurrent update.
    format!(
        "tree {tree}\n{parent}author Team Machine <tasks@localhost> {timestamp} +0000\ncommitter Team Machine <tasks@localhost> {timestamp} +0000\n\n{:032x}\n",
        rand::random::<u128>()
    )
}

/// an object name that may be absent: exit 1 is absence, anything else is a
/// failure that must not read as "origin has nothing".
pub(super) fn rev_parse_optional(lane: &GitTaskLane, name: &str) -> Result<Option<String>> {
    let output = git_output(lane, &["rev-parse", "--verify", "--quiet", name])?;
    match output.status.code() {
        Some(0) => Ok(Some(
            String::from_utf8_lossy(&output.stdout).trim().to_string(),
        )),
        Some(1) => Ok(None),
        _ => bail!(
            "read {name}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    }
}

#[cfg(test)]
pub(super) fn read_remote_task(
    lane: &GitTaskLane,
    remote: &str,
    task_id: &str,
) -> Result<RemoteTask> {
    let live = rev_parse_optional(
        lane,
        &format!("{}{task_id}", lane.tracking_tasks_prefix(remote)),
    )?
    .unwrap_or_default();
    let archive = rev_parse_optional(lane, &lane.tracking_archive(remote))?.unwrap_or_default();
    let mut record = (!live.is_empty())
        .then(|| read_task_blob(lane, &live))
        .transpose()?;
    if !archive.is_empty()
        && let Some(entry) = rev_parse_optional(lane, &format!("{archive}:{task_id}.md"))?
    {
        let archived = read_task_blob(lane, &entry)?;
        record = Some(match record {
            Some(live_record) => {
                let mut merged = merge_records(live_record.clone(), archived);
                pin_claim(&mut merged, &live_record);
                merged
            }
            None => archived,
        });
    }
    Ok(RemoteTask {
        record,
        live,
        archive,
    })
}

/// an update carrying a request on a lane with a remote, accepted by origin or not at all. the candidate is built from what origin holds after a fresh fetch, never the local cache or ref, and pushed with a lease on that live ref, so exactly one of any set of racing attempts lands. the receipt rides in the same blob as the mutation. nothing reaches the local cache or ref before origin accepts; the accepted state then merges with local writes made meanwhile, which stay local for the ordinary sync.
/// a rejected, lost or timed-out push refetches and checks the request against origin: the same fingerprint means it already landed, a different fingerprint refuses the reused id, no receipt means retry the lease on the new state. origin stays authoritative even when a push reply was lost.
/// the atomic push also leases the observed archive, so a compaction or older writer changing it fails the push.
/// guarantees hold only among writers running this code: a binary without it publishes request-less writes origin cannot tell from a different request, and a receipt it pruned cannot be recovered.
pub(super) fn request_published(
    dir: &Path,
    lane: &GitTaskLane,
    task_id: &str,
    patch: TaskPatch,
    release: bool,
    claim: Option<(&str, Option<&str>)>,
    precondition: &dyn Fn(&TaskRecord) -> Result<()>,
) -> Result<TaskRecord> {
    let _deadline = task_write_deadline();
    let request = patch.request.clone().expect("requested update");
    let remote = lane.remote.as_deref().expect("remote request lane");
    let machine = claim.and_then(|(session_id, _)| holder_machine(session_id));
    let target = format!("{}{task_id}", lane.task_prefix());
    let tracking = format!("{}{task_id}", lane.tracking_tasks_prefix(remote));
    // a rejection that retrying the same observation cannot fix ends the loop.
    let mut lost: Option<(anyhow::Error, Option<(String, String)>)> = None;
    for attempt in 0..=MAX_PUSH_ATTEMPTS {
        // the final snapshot confirms the receipt without building another push.
        let may_push = attempt < MAX_PUSH_ATTEMPTS;
        let snapshot = {
            let _fetch = TaskWriteDeadline::fresh(TASK_GIT_NETWORK_TIMEOUT);
            read_isolated_task_snapshot(lane, remote, task_id, may_push).with_context(|| {
                if attempt > 0 {
                    format!("update `{}` of `{task_id}` unconfirmed: cannot fetch its state from {remote} to learn whether a push landed; retry with the same request id", request.id)
                } else {
                    format!("update `{}` of `{task_id}` not made: cannot fetch its current state from {remote}; nothing was changed; retry with the same request id", request.id)
                }
            })?
        };
        let _prepare = TaskWriteDeadline::fresh(task_write_timeout());
        let observed = RemoteTask {
            record: snapshot.remote.record.clone(),
            live: snapshot.remote.live.clone(),
            archive: snapshot.remote.archive.clone(),
        };
        if lost.as_ref().and_then(|(_, key)| key.as_ref())
            == Some(&(observed.live.clone(), observed.archive.clone()))
        {
            let (error, _) = lost.take().expect("rejection recorded");
            return Err(error).with_context(|| {
                format!("{remote} refused update `{}` of `{task_id}`", request.id)
            });
        }
        // an unpublished task exists only here, so no replica can hold its
        // receipt: its local record is the base and the push creates the ref.
        let published = observed.record.is_some();
        if let Some(record) = observed.record.as_ref() {
            // a replica that only knows the task from origin has no cache file
            // for the accepted state to merge into.
            let _lock = lock_task_file(dir, task_id)?;
            if !paths::task_record_path(dir, task_id)?.try_exists()? {
                write_cache_record(dir, record)?;
            }
        }
        let base = match observed.record {
            Some(base) => base,
            None if !may_push => break,
            None => load_merged_record_with_snapshot(dir, task_id, Some(&snapshot.remote))?
                .map(|merged| merged.record)
                .with_context(|| format!("task `{task_id}` does not exist in this task lane"))?,
        };
        precondition(&base)?;
        let applied = update_already_applied(&base, Some(&request))?;
        if applied && published {
            if claim.is_some() {
                ensure_replayed_claim_held(&base, claim.map_or("", |c| c.0), Some(&request))?;
            }
            let _receipt = TaskWriteDeadline::fresh(task_write_timeout());
            return store_published(dir, task_id, base);
        }
        if !may_push {
            break;
        }
        let mut closed = false;
        let mut candidate = base.clone();
        if !applied {
            closed = apply_patch_to_record(dir, task_id, &mut candidate, patch.clone())?;
            if release {
                revert_claim_in_place(&mut candidate);
            }
            if let Some((session_id, handed_by)) = claim {
                refuse_foreign_holder(&candidate, task_id, session_id, handed_by)?;
                claim_in_place(&mut candidate, session_id, machine.clone());
                bind_receipt_claim(&mut candidate, &request);
            }
            candidate.updated_at = now_ms();
        }
        // publish the merged form the cache will hold, so storing the
        // accepted write leaves nothing to push.
        let mut accepted = merge_records(base.clone(), candidate.clone());
        pin_claim(&mut accepted, &base);
        anyhow::ensure!(
            shown_claim(&accepted) == shown_claim(&candidate),
            "update `{}` of `{task_id}` would not keep the claim state it took; nothing was published",
            request.id
        );
        let objects = snapshot.store.path().join("objects");
        let oid = isolated_task_blob(lane, &objects, &accepted)?;
        let updates = vec![
            TaskRefPush {
                target: target.clone(),
                oid,
                expected: observed.live.clone(),
                tracking: tracking.clone(),
            },
            isolated_archive_fence(lane, remote, &objects, &observed.archive)?,
        ];
        let plan = TaskPushPlan {
            updates,
            observed_tracking: BTreeMap::new(),
            more: false,
        };
        let _publication = TaskWriteDeadline::fresh(TASK_GIT_NETWORK_TIMEOUT);
        match push_plan_with_objects(lane, &plan, Some(&objects)) {
            Ok(()) => {
                let _receipt = TaskWriteDeadline::fresh(task_write_timeout());
                let record = store_published(dir, task_id, accepted).with_context(|| {
                    format!("{remote} accepted update `{}` of `{task_id}`, but saving its local receipt failed", request.id)
                })?;
                finish_task_patch(&record, closed);
                return Ok(record);
            }
            Err(error) => {
                let same_state = Some((observed.live, observed.archive));
                let key = match error.downcast_ref::<TaskPushRejection>() {
                    Some(rejection) if rejection.transient || rejection.server_lock => None,
                    Some(_) => same_state,
                    None if is_git_timeout(&error) => None,
                    None => {
                        return Err(error).context(format!(
                            "cannot publish update `{}` of `{task_id}`; retry with the same request id",
                            request.id
                        ));
                    }
                };
                lost = Some((error, key));
            }
        }
    }
    let (error, _) = lost.expect("request loop ran zero attempts");
    Err(error).with_context(|| {
        format!(
            "update `{}` of `{task_id}` unconfirmed after {MAX_PUSH_ATTEMPTS} attempts; {remote} may have accepted it; retry with the same request id",
            request.id
        )
    })
}

/// complete ownership census through the lane's live-input index. unchanged,
/// unowned task bodies need no reread; changed inputs still receive strict reads.
/// only owned tasks are materialized for the transfer's normal writer path.
pub(super) fn ownership_lane_records(
    dir: &Path,
    lane: &GitTaskLane,
    filter: &TaskFilter,
) -> Result<Vec<TaskRecord>> {
    // an unchanged oid does not establish that its object still exists. check
    // every source, including unowned tasks, before trusting indexed summaries.
    let mut prefixes = vec![lane.task_prefix().to_string()];
    if let Some(remote) = lane.remote.as_deref() {
        prefixes.push(lane.tracking_tasks_prefix(remote));
    }
    let mut objects = BTreeSet::new();
    for prefix in prefixes {
        let output = git_output(
            lane,
            &["for-each-ref", "--format=%(refname) %(objectname)", &prefix],
        )?;
        anyhow::ensure!(output.status.success(), "ownership task ref listing failed");
        for line in String::from_utf8(output.stdout)?.lines() {
            let (name, oid) = line
                .split_once(' ')
                .context("malformed ownership task ref")?;
            let id = name
                .strip_prefix(&prefix)
                .context("unexpected ownership task ref")?;
            paths::validate_task_id(id)?;
            anyhow::ensure!(!id.contains('/'), "invalid ownership task ref");
            objects.insert(oid.to_string());
        }
        objects.extend(archive_entries(lane, &archive_ref_for_prefix(&prefix))?.into_values());
    }
    if !objects.is_empty() {
        let input = objects
            .iter()
            .map(|oid| format!("{oid}\n"))
            .collect::<String>();
        let check = || {
            git_input(
                lane,
                &["cat-file", "--batch-check=%(objectname) %(objecttype)"],
                input.as_bytes(),
            )
        };
        let mut output = check()?;
        if fetch_promised_task_blobs(lane, &output)? {
            output = check()?;
        }
        anyhow::ensure!(
            output.lines().count() == objects.len()
                && output.lines().all(|line| line.ends_with(" blob")),
            "ownership task sources include a missing or non-blob object"
        );
    }
    let reader = format!("ownership:{}", lane.remote.as_deref().unwrap_or(""));
    indexed_read(
        lane,
        &reader,
        filter,
        || lane_input_hashes(dir, lane),
        |only| {
            let TaskLaneObservations {
                mut records,
                local_records,
                remote_records,
                ..
            } = observe_local_lane_with(dir, lane, only, true)?;
            for (id, record) in &mut records {
                if let Some(published) = remote_records.get(id).or_else(|| local_records.get(id)) {
                    pin_claim(record, published);
                }
            }
            Ok((records.into_values().collect(), false))
        },
    )
}

/// all non-terminal tasks claimed by or assigned to the session in every configured project and the global lane, with their writable directories. launch and final transfer share the strict indexed read so settlement does not repeat full body scans; unknown inputs refuse the transfer. ordinary stops use the bounded census in [`active_ownership_for_stop`].
pub(crate) fn active_ownership_for_session(
    cwd: &Path,
    session_id: &str,
) -> Result<Vec<(PathBuf, TaskRecord)>> {
    let filter = TaskFilter {
        include_terminal: false,
        assignees: vec![session_id.to_string()],
        ..TaskFilter::everything()
    };
    let census_started = std::time::Instant::now();
    let global = global_tasks_dir()?;
    let mut covered = vec![global.clone()];
    let mut owned: Vec<_> = scan_complete_matching(&global, None, &filter)?
        .into_iter()
        .map(|record| (global.clone(), record))
        .collect();
    let global_ms = census_started.elapsed().as_millis();
    let mut roots = vec![cwd.to_path_buf()];
    for project in crate::projects::configured_projects_present(None)? {
        roots.push(PathBuf::from(
            project.git_root.as_deref().unwrap_or(&project.cwd),
        ));
    }
    let projects_ms = census_started.elapsed().as_millis() - global_ms;
    let mut targets = Vec::new();
    for root in roots {
        let (dir, lane) = lane_target(&root);
        if covered.contains(&dir) {
            continue;
        }
        covered.push(dir.clone());
        targets.push((root, dir, lane));
    }
    // each root reads its own git objects, so the reads overlap.
    let reads = std::thread::scope(|scope| {
        let handles: Vec<_> = targets
            .iter()
            .map(|(root, dir, lane)| {
                let filter = &filter;
                scope.spawn(move || -> Result<(String, Vec<TaskRecord>)> {
                    let root_started = std::time::Instant::now();
                    let records = if let Some(lane) = lane {
                        ensure_lane_marker(dir, lane)?;
                        if let Some(key) = cloud_key(lane) {
                            // the cloud holds these tasks, so git refs have nothing to add.
                            cloud_records_for_read(dir, lane, &key, None, filter)?
                        } else {
                            let records = ownership_lane_records(dir, lane, filter)?;
                            for record in &records {
                                anyhow::ensure!(
                                    materialize_lookup_task(dir, &record.id)?,
                                    "ownership task `{}` disappeared during census",
                                    record.id
                                );
                            }
                            records
                        }
                    } else {
                        scan_complete_matching(dir, None, filter)?
                    };
                    let timing = format!(
                        "{}={}",
                        root.file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("?"),
                        root_started.elapsed().as_millis()
                    );
                    Ok((timing, records))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("ownership census thread panicked"))
            .collect::<Result<Vec<_>>>()
    })?;
    let mut root_ms = Vec::new();
    for ((_, dir, _), (timing, records)) in targets.iter().zip(reads) {
        root_ms.push(timing);
        owned.extend(records.into_iter().map(|record| (dir.clone(), record)));
    }
    tracing::info!(
        session = session_id,
        global_ms,
        projects_ms,
        roots = root_ms.join(" "),
        elapsed_ms = census_started.elapsed().as_millis(),
        "ownership census phases",
    );
    Ok(owned)
}

/// [`active_ownership_for_session`] for an ordinary stop.
/// the global lane and the session's own project stay a complete read, so a task there still refuses the stop. other configured projects answer from their task cache files and never read git objects (`git cat-file --batch` on an unrelated checkout on a slow volume timed out for a minute before the stop returned). an unreadable cache is named and skipped. a git timeout on the own project falls back to its cache, and a project git cannot read at all is skipped the same way, so a stalled checkout cannot fail the stop (it surfaced as a 502 for federated stops).
pub(crate) fn active_ownership_for_stop(
    cwd: &Path,
    session_id: &str,
) -> Result<Vec<(PathBuf, TaskRecord)>> {
    let holds = |record: &TaskRecord| {
        !record.status.is_terminal()
            && (record.claimed_by.as_deref() == Some(session_id)
                || record.assignees.iter().any(|held| held == session_id))
    };
    let mut roots = vec![cwd.to_path_buf()];
    // a stop must not depend on every configured project being readable: the own project is roots[0] and an authoritative read, others are cache-first and skipped with a note when unreadable. succession keeps the strict indexed census above: unknown inventory must hold a transfer.
    let configured =
        crate::config_engine::runtime_global_project_roots().context("load configured projects")?;
    for configured_root in configured {
        let path = PathBuf::from(crate::paths::expand_home(
            &configured_root.to_string_lossy(),
        ));
        let canonical = match fs::canonicalize(&path) {
            Ok(path) if path.is_dir() => path,
            Ok(_) => {
                crate::tm_eprintln!(
                    "skipping configured project {}: not a directory",
                    path.display()
                );
                continue;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                crate::tm_eprintln!("skipping configured project {}: {error}", path.display());
                continue;
            }
        };
        if let Some(root) = crate::scope::git_toplevel(&canonical) {
            roots.push(root);
        } else {
            crate::tm_eprintln!(
                "skipping configured project {}: no Git checkout",
                path.display()
            );
        }
    }
    let mut dirs = vec![global_tasks_dir()?];
    let mut covered_caches = dirs.clone();
    // tasks already taken from a foreign cache. those dirs are not scanned
    // again below, and they are not git-object reads.
    let mut cached = Vec::new();
    for (index, root) in roots.iter().enumerate() {
        let mut snapshot = None;
        if index > 0 {
            match foreign_cache_ownership(root, &holds, session_id, &covered_caches) {
                Ok(ForeignCache::Held(hits)) => {
                    let cache = hits
                        .first()
                        .map(|(dir, _)| dir.clone())
                        .unwrap_or_else(|| project_cache_dir_for_root(root));
                    if !covered_caches.contains(&cache) {
                        covered_caches.push(cache);
                    }
                    cached.extend(hits);
                    continue;
                }
                // the cache cannot vouch for this project, so it takes the
                // authoritative read below.
                Ok(ForeignCache::Stale(read)) => snapshot = Some(read),
                Err(error) => {
                    crate::tm_eprintln!(
                        "skipping tasks in {} during stop: {error:#}",
                        root.display()
                    );
                    continue;
                }
            }
        }
        let (project, lane) = lane_target(root);
        if dirs.contains(&project) {
            continue;
        }
        if let Some(lane) = lane {
            // other projects are observed read-only first: only a lane that
            // holds this session's work is prepared for the writes to come,
            // so an idle project costs no reconcile or sync worker.
            if index > 0
                && !scan_durable_with(&lane.git_dir, None, None, Some(session_id), snapshot)?
                    .iter()
                    .any(&holds)
            {
                continue;
            }
            let read = read_owned_lane_bounded(&project, &lane, STOP_LANE_READ_BUDGET);
            if let Err(error) = read {
                // the speed bound may only use a cache whose entry for every
                // ref'd task matches the ref; anything else takes the
                // authoritative read.
                if is_git_timeout(&error)
                    && cache_matches_task_refs(
                        &lane,
                        &scan_files_listed_cached(&project, true, &Cell::new(false))?,
                    )?
                {
                    crate::tm_eprintln!(
                        "task git read in {} timed out; using its task cache and continuing ({error:#})",
                        root.display()
                    );
                } else if is_git_timeout(&error) {
                    read_owned_lane(&project, &lane)?;
                } else {
                    return Err(error);
                }
            }
        }
        if !covered_caches.contains(&project) {
            covered_caches.push(project.clone());
        }
        dirs.push(project);
    }
    let mut owned = cached;
    for dir in dirs {
        let mut held = scan_files_stamped_open(&dir, &holds)?;
        held.sort_by(TaskRecord::cmp_newest_first);
        owned.extend(held.into_iter().map(|record| (dir.clone(), record)));
    }
    Ok(owned)
}

/// how long a stop waits on its own project's git read before continuing from the task cache: a healthy read takes milliseconds, and a project on a wedged volume otherwise held every stop for the full local kill deadline, twice (the guard reruns after a successor transfer).
pub(super) const STOP_LANE_READ_BUDGET: Duration = Duration::from_secs(5);

/// [`read_owned_lane`] that stops waiting after `budget` and reports a git
/// timeout. the abandoned read finishes or is killed by its own deadline.
pub(super) fn read_owned_lane_bounded(
    project: &Path,
    lane: &GitTaskLane,
    budget: Duration,
) -> Result<()> {
    let (send, receive) = std::sync::mpsc::channel();
    let (project_owned, lane_owned) = (project.to_path_buf(), lane.clone());
    std::thread::spawn(move || {
        let _ = send.send(read_owned_lane(&project_owned, &lane_owned));
    });
    match receive.recv_timeout(budget) {
        Ok(result) => result,
        Err(_) => Err(git_timeout(
            format!("git task read in {}", lane.git_dir.display()),
            budget,
        )),
    }
}

pub(super) fn read_owned_lane(project: &Path, lane: &GitTaskLane) -> Result<()> {
    verify_task_refs(lane, lane.task_prefix())?;
    // inspect before reconciliation can rewrite a malformed cache file;
    // a converged lane skips the merge, and the census scan below is
    // then the only read of the same files.
    prepare_git_lane_checked(project, lane, |snapshot| {
        verify_cache_files(project, snapshot)
    })
}

pub(super) fn verify_cache_files(dir: &Path, snapshot: Option<&LaneInputs>) -> Result<()> {
    match snapshot {
        Some(inputs) => scan_inputs_files(dir, inputs, &|_| false, &|_| false).map(drop),
        None => {
            scan_files_listed_matching(dir, true, None, &Cell::new(false), &|_| false, &|_| false)
                .map(drop)
        }
    }
}

/// [`scan_files_with`] over the files a [`LaneInputs`] snapshot already
/// stat-ed, so a caller holding one reads every task file through the parse
/// cache without listing or stat-ing the directory again.
pub(super) fn scan_inputs_files(
    dir: &Path,
    inputs: &LaneInputs,
    keep_cached: &dyn Fn(&CachedTask) -> bool,
    keep: &dyn Fn(&TaskRecord) -> bool,
) -> Result<Vec<TaskRecord>> {
    let mut candidates = Vec::with_capacity(inputs.files.len());
    let mut fingerprints = Vec::with_capacity(inputs.files.len());
    for (name, &fingerprint) in &inputs.files {
        if matches!(name.as_str(), "INDEX.md" | "TASKS.md") {
            continue;
        }
        candidates.push(dir.join(name));
        fingerprints.push(Some(fingerprint));
    }
    scan_fingerprinted_files(
        candidates,
        fingerprints,
        true,
        &Cell::new(false),
        keep_cached,
        keep,
    )
}

/// Whether the cache views `cached` match the lane's task refs: for every
/// ref'd task the cache holds the same owner (claim and assignees), status and
/// revision as the ref's record. A missing or different entry means the cache
/// is absent or stale and could hide a claim or a transfer. Reads only the
/// ref'd blobs; no fetch, merge or cache write.
pub(super) fn cache_matches_task_refs(
    lane: &GitTaskLane,
    cached: &[CachedTaskEntry],
) -> Result<bool> {
    let cached: std::collections::HashMap<_, _> = cached
        .iter()
        .map(|(_, _, entry)| (entry.id(), entry))
        .collect();
    let mut refs: Vec<(String, String)> = task_ref_oids(lane)?.into_iter().collect();
    // a blob the object cache already parsed compares in place, uncloned
    let mut stale = false;
    if let Ok(objects) = task_object_cache().read() {
        refs.retain(|(id, oid)| match objects.get(oid) {
            Some(entry) if entry.id() == id => {
                stale |= !cached
                    .get(id.as_str())
                    .is_some_and(|local| entry.matches_owner_view(local));
                false
            }
            _ => true,
        });
    }
    if stale {
        return Ok(false);
    }
    for (id, record, _) in shared_records_for_refs(lane, refs, true, &Cell::new(false))? {
        if !cached
            .get(id.as_str())
            .is_some_and(|local| local.matches_record_owner_view(&record))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Open tasks in another configured project's cache. No git object read:
/// the cache directory is resolved, then its task files are parsed. A
/// directory the own-project pass already covers contributes nothing.
pub(super) fn foreign_cache_ownership(
    root: &Path,
    holds: &impl Fn(&TaskRecord) -> bool,
    owner: &str,
    covered: &[PathBuf],
) -> Result<ForeignCache> {
    let git_dir = git_common_dir_complete(root);
    let cache = git_dir
        .as_ref()
        .map(|git_dir| git_dir.join("team-machine").join("tasks"))
        .unwrap_or_else(|_| paths::tasks_dir(root));
    if covered.iter().any(|dir| dir == &cache) {
        return Ok(ForeignCache::Held(Vec::new()));
    }
    let entries = if cache.is_dir() {
        scan_files_listed_cached(&cache, true, &Cell::new(false))?
    } else {
        Vec::new()
    };
    let lane = GitTaskLane {
        scope: TaskLaneScope::Project,
        git_dir: git_dir?,
        remote: None,
    };
    if !cache_matches_task_refs(&lane, &entries)? {
        let mut mentioned = Vec::new();
        for (path, fingerprint, entry) in entries {
            if !entry.mentions_owner(owner) {
                continue;
            }
            match entry {
                CachedTask::Full(record) => mentioned.push(record),
                CachedTask::Terminal(_) => {
                    if let Some(record) = read_task_file_uncached(
                        &path,
                        fingerprint,
                        true,
                        &Cell::new(false),
                        &|_| true,
                    )? {
                        mentioned.push(record);
                    }
                }
            }
        }
        return Ok(ForeignCache::Stale(CacheSnapshot {
            owner: owner.to_string(),
            mentioned,
        }));
    }
    let mut held: Vec<_> = entries
        .into_iter()
        .filter_map(|(_, _, entry)| match entry {
            CachedTask::Full(record) if holds(&record) => Some(record),
            _ => None,
        })
        .collect();
    held.sort_by(|a, b| a.cmp_newest_first(b));
    Ok(ForeignCache::Held(
        held.into_iter()
            .map(|record| (cache.clone(), Arc::unwrap_or_clone(record)))
            .collect(),
    ))
}

/// What a foreign project's cache answers for an ordinary stop.
pub(super) enum ForeignCache {
    /// the cache matches its refs: these are the open tasks it holds.
    Held(Vec<(PathBuf, TaskRecord)>),
    /// the cache cannot vouch for the project; its strict read is kept for the
    /// authoritative merge.
    Stale(CacheSnapshot),
}

#[derive(Debug, Clone)]
pub(crate) struct ClaimTransfer {
    pub dir: PathBuf,
    pub(super) before: TaskRecord,
    pub(super) after: TaskRecord,
}

/// move a still-active predecessor claim in place and return its undo receipt.
pub(super) fn claim_transfer_in_place(
    record: &mut TaskRecord,
    dir: &Path,
    predecessor: &str,
    successor: &str,
) -> Result<ClaimTransfer> {
    if record.status.is_terminal() || record.claimed_by.as_deref() != Some(predecessor) {
        bail!(
            "task `{}` no longer has an active claim by `{predecessor}`",
            record.id
        );
    }
    let before = record.clone();
    claim_in_place(record, successor, holder_machine(successor));
    Ok(ClaimTransfer {
        dir: dir.to_path_buf(),
        before,
        after: record.clone(),
    })
}

/// move a task's claim and/or assignment from the predecessor to the successor
/// in ONE writer mutation, so a crash cannot leave the task half moved. each
/// kind moves only when requested: an assigned-only task never becomes a claim.
/// a durable succession checks current ownership so replay can pass an already
/// moved task, or a task whose owner changed after the census.
pub(crate) fn transfer_ownership(
    dir: &Path,
    observed: &TaskRecord,
    predecessor: &str,
    successor: &str,
    succession: Option<&str>,
    claims: &mut Vec<ClaimTransfer>,
    assignees: &mut Vec<AssigneeTransfer>,
) -> Result<bool> {
    let mut receipts = (None, None);
    let result = mutate_record(dir, &observed.id, |record| {
        receipts = (None, None);
        let source = if succession.is_some() {
            if record.status.is_terminal() {
                return Ok(false);
            }
            &*record
        } else {
            observed
        };
        let claimed = source.claimed_by.as_deref() == Some(predecessor);
        let assigned = source.assignees.iter().any(|held| held == predecessor);
        let claim = if claimed {
            Some(claim_transfer_in_place(
                record,
                dir,
                predecessor,
                successor,
            )?)
        } else {
            None
        };
        let assignee = if assigned {
            assignee_transfer_in_place(record, dir, predecessor, successor)?
        } else {
            None
        };
        // The proof is part of the same task write as the transfer. Its key
        // identifies the exact ownership marks, so later writes cannot be
        // mistaken for this succession, even if they name the same holder.
        if let Some(succession) = succession {
            if claim.is_some() {
                let key = succession_claim_key(record, predecessor, successor, succession);
                record.field_marks.insert(key, 1);
            }
            if let Some(ref transfer) = assignee {
                let key = succession_assignee_key(record, predecessor, successor, succession);
                record
                    .field_marks
                    .insert(key, if transfer.successor_preexisting { 2 } else { 1 });
            }
        }
        receipts = (claim, assignee);
        Ok(receipts.0.is_some() || receipts.1.is_some())
    });
    // a write can fail after applying. keep receipts for the last attempt,
    // including an unconfirmed write, but drop earlier CAS conflicts.
    let moved = receipts.0.is_some() || receipts.1.is_some();
    claims.extend(receipts.0);
    assignees.extend(receipts.1);
    result.map(|_| moved)
}

pub(super) fn succession_claim_key(
    record: &TaskRecord,
    predecessor: &str,
    successor: &str,
    succession: &str,
) -> String {
    let state = (
        &record.id,
        predecessor,
        successor,
        succession,
        recorded_current(record).map(|state| state.id.0),
        record.claimed_at,
        &record.claimed_by_machine,
        mark_of(record, MARK_CLAIM),
    );
    format!(
        "succession_claim:{}",
        crate::federation::sha256_hex(&serde_json::to_vec(&state).expect("claim state serializes"))
    )
}

pub(super) fn succession_assignee_key(
    record: &TaskRecord,
    predecessor: &str,
    successor: &str,
    succession: &str,
) -> String {
    let marks: Vec<_> = [
        format!("{MARK_ASSIGNED}{predecessor}"),
        format!("{MARK_UNASSIGNED}{predecessor}"),
        format!("{MARK_ASSIGNED}{successor}"),
        format!("{MARK_UNASSIGNED}{successor}"),
    ]
    .iter()
    .map(|key| record.field_marks.get(key).copied())
    .collect();
    let prefixes = [
        format!("assignment_event:{predecessor}:"),
        format!("assignment_event:{successor}:"),
    ];
    let events: Vec<_> = record
        .field_marks
        .keys()
        .filter(|key| prefixes.iter().any(|prefix| key.starts_with(prefix)))
        .collect();
    let state = (
        &record.id,
        predecessor,
        successor,
        succession,
        marks,
        events,
    );
    format!(
        "succession_assignment:{}",
        crate::federation::sha256_hex(
            &serde_json::to_vec(&state).expect("assignment state serializes")
        )
    )
}

/// Undo only ownership still bearing this succession's durable task marks.
pub(crate) fn restore_succession_ownership(
    dir: &Path,
    id: &str,
    predecessor: &str,
    successor: &str,
    succession: &str,
) -> Result<bool> {
    let mut restored = false;
    mutate_record(dir, id, |record| {
        if record.status.is_terminal() {
            return Ok(false);
        }
        let claim = record.claimed_by.as_deref() == Some(successor)
            && record.field_marks.contains_key(&succession_claim_key(
                record,
                predecessor,
                successor,
                succession,
            ));
        let assignment = if !record.assignees.iter().any(|id| id == predecessor)
            && record.assignees.iter().any(|id| id == successor)
        {
            record
                .field_marks
                .get(&succession_assignee_key(
                    record,
                    predecessor,
                    successor,
                    succession,
                ))
                .copied()
        } else {
            None
        };
        if claim {
            claim_in_place(record, predecessor, holder_machine(predecessor));
        }
        if let Some(preexisting) = assignment {
            if preexisting == 1 {
                stamp_mark(record, &format!("{MARK_UNASSIGNED}{successor}"));
                record.assignees.retain(|id| id != successor);
            }
            stamp_mark(record, &format!("{MARK_ASSIGNED}{predecessor}"));
            push_unique(&mut record.assignees, predecessor.to_string());
        }
        restored = claim || assignment.is_some();
        Ok(restored)
    })?;
    Ok(restored)
}

/// undo only this transfer's claim. concurrent ownership, status, body and
/// provenance changes belong to their writer and are preserved.
pub(crate) fn rollback_claim_transfer(transfer: &ClaimTransfer) -> Result<()> {
    mutate_record(&transfer.dir, &transfer.after.id, |record| {
        if record.claimed_by != transfer.after.claimed_by
            || record.claimed_at != transfer.after.claimed_at
            || record.claimed_by_machine != transfer.after.claimed_by_machine
            || mark_of(record, MARK_CLAIM) != mark_of(&transfer.after, MARK_CLAIM)
        {
            return Ok(false);
        }
        write_claim_state(
            record,
            transfer.before.claimed_by.clone(),
            transfer.before.claimed_by_machine.clone(),
            |_| transfer.before.claimed_at,
        );
        if record.status == transfer.after.status
            && mark_of(record, MARK_STATUS) == mark_of(&transfer.after, MARK_STATUS)
            && transfer.before.status != transfer.after.status
        {
            record.status = transfer.before.status;
            stamp_mark(record, MARK_STATUS);
        }
        Ok(true)
    })?;
    Ok(())
}

#[derive(Debug, Clone)]
pub(crate) struct AssigneeTransfer {
    pub dir: PathBuf,
    pub(super) predecessor: String,
    pub(super) successor: String,
    pub(super) after: TaskRecord,
    pub(super) successor_preexisting: bool,
}

/// move a still-active predecessor assignment in place. preserves claim
/// fields, status, holds and provenance. `None` when nothing moves.
pub(super) fn assignee_transfer_in_place(
    record: &mut TaskRecord,
    dir: &Path,
    predecessor: &str,
    successor: &str,
) -> Result<Option<AssigneeTransfer>> {
    if predecessor == successor {
        return Ok(None);
    }
    if record.status.is_terminal() || !record.assignees.iter().any(|held| held == predecessor) {
        bail!(
            "task `{}` no longer has an active assignment for `{predecessor}`",
            record.id
        );
    }
    let successor_preexisting = record.assignees.iter().any(|held| held == successor);
    stamp_mark(record, &format!("{MARK_UNASSIGNED}{predecessor}"));
    record.assignees.retain(|held| held != predecessor);
    if !successor_preexisting {
        stamp_mark(record, &format!("{MARK_ASSIGNED}{successor}"));
        push_unique(&mut record.assignees, successor.to_string());
    }
    Ok(Some(AssigneeTransfer {
        dir: dir.to_path_buf(),
        predecessor: predecessor.to_string(),
        successor: successor.to_string(),
        after: record.clone(),
        successor_preexisting,
    }))
}

/// undo only this transfer's assignment. concurrent ownership, status, body
/// and provenance changes belong to their writer and are preserved.
pub(crate) fn rollback_assignee_transfer(transfer: &AssigneeTransfer) -> Result<()> {
    mutate_record(&transfer.dir, &transfer.after.id, |record| {
        let unassigned = format!("{MARK_UNASSIGNED}{}", transfer.predecessor);
        if record
            .assignees
            .iter()
            .any(|held| held == &transfer.predecessor)
            || mark_of(record, &unassigned) != mark_of(&transfer.after, &unassigned)
        {
            return Ok(false);
        }
        if !transfer.successor_preexisting {
            let assigned = format!("{MARK_ASSIGNED}{}", transfer.successor);
            if !record
                .assignees
                .iter()
                .any(|held| held == &transfer.successor)
                || mark_of(record, &assigned) != mark_of(&transfer.after, &assigned)
            {
                return Ok(false);
            }
            stamp_mark(record, &format!("{MARK_UNASSIGNED}{}", transfer.successor));
            record.assignees.retain(|held| held != &transfer.successor);
        }
        stamp_mark(record, &format!("{MARK_ASSIGNED}{}", transfer.predecessor));
        push_unique(&mut record.assignees, transfer.predecessor.clone());
        Ok(true)
    })?;
    Ok(())
}

pub(super) fn claim_in_place(record: &mut TaskRecord, session_id: &str, machine: Option<String>) {
    write_claim_state(record, Some(session_id.to_string()), machine, Some);
    push_unique(&mut record.sessions, session_id.to_string());
    if record.status == TaskStatus::Open {
        record.status = TaskStatus::InProgress;
        stamp_mark(record, MARK_STATUS);
    }
}

/// Attribute a claim to its holder's machine: the holder session record's
/// owner when this machine knows the session (a local record outranks the id
/// prefix, which a moved session keeps), else the fleet's prefix map for a
/// foreign holder, else `None` — legacy/unresolvable ids degrade to the
/// pre-attribution sweep rules instead of failing the claim.
pub(super) fn holder_machine(session_id: &str) -> Option<String> {
    if let Ok(record) = session::load_record(session_id) {
        if let Some(owner) = record.machine_id {
            return Some(owner);
        }
        return crate::machine::this_machine_id();
    }
    session::owner_machine_for_session_id(session_id)
}

/// Release a task's claim: drop the holder, stamp and machine and revert
/// `in_progress` → `open`. `blocked`/`done`/`canceled` are left as set (an
/// explicit state a released session had already moved it to).
pub fn release(dir: &Path, task_id: &str) -> Result<TaskRecord> {
    release_with_patch(dir, task_id, TaskPatch::default())
}

/// Link a session to a task as provenance (adds to `sessions`). Does not claim.
pub fn link_session(dir: &Path, task_id: &str, session_id: &str) -> Result<TaskRecord> {
    mutate_record(dir, task_id, |record| {
        push_unique(&mut record.sessions, session_id.to_string());
        Ok(true)
    })
}

/// Attach a commit sha to a task's provenance (used by the attribution hook /
/// reconcile). Idempotent. Stamps the link so a later relink beats an older
/// unlink tombstone on merge. Only a full object id is stored: an abbreviation
/// is ambiguous outside the repository that resolved it.
pub fn link_commit(dir: &Path, task_id: &str, sha: &str) -> Result<TaskRecord> {
    let sha = sha.trim();
    if !is_full_commit_sha(sha) {
        bail!(
            "commit links require a full hexadecimal SHA; resolve abbreviations and revisions such as HEAD in the source checkout first"
        );
    }
    mutate_record(dir, task_id, |record| {
        stamp_mark(record, &format!("{MARK_COMMIT_LINKED}{sha}"));
        push_unique(&mut record.commits, sha.to_string());
        Ok(true)
    })
}

/// Remove an erroneous commit sha from a task's provenance, stamping a
/// tombstone so a stale replica that still lists it cannot bring it back on
/// merge. Full IDs can be tombstoned before they arrive. Abbreviations must
/// uniquely match a linked ID, including legacy abbreviated links.
pub fn unlink_commit(dir: &Path, task_id: &str, sha: &str) -> Result<TaskRecord> {
    let sha = sha.trim();
    if !is_commit_sha(sha) {
        bail!(
            "commit unlinks require a hexadecimal SHA; resolve revisions such as HEAD in the source checkout first"
        );
    }
    mutate_record(dir, task_id, |record| {
        let sha = if is_full_commit_sha(sha) {
            sha.to_string()
        } else {
            let mut matches = record.commits.iter().filter(|held| {
                held.get(..sha.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(sha))
            });
            let matched = matches
                .next()
                .with_context(|| format!("no linked commit matches `{sha}`"))?;
            if matches.next().is_some() {
                bail!("multiple linked commits match `{sha}`");
            }
            matched.clone()
        };
        stamp_mark(record, &format!("{MARK_COMMIT_UNLINKED}{sha}"));
        record.commits.retain(|held| held != &sha);
        Ok(true)
    })
}

/// portable object ids may refer to commits not present in the task's repository.
/// unlinking accepts unique abbreviations and legacy abbreviated links.
pub fn is_commit_sha(value: &str) -> bool {
    (7..=64).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// a full sha1 or sha256 object id.
pub fn is_full_commit_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// releases `task_id`'s claim only when `expected_session` still holds it, under the task writer lock; used by the liveness sweep and by spawn startup cleanup for a session that failed before its first prompt. a claim that already moved on is left alone.
pub(crate) fn release_if_claimed_by(
    dir: &Path,
    task_id: &str,
    expected_session: &str,
) -> Result<TaskRecord> {
    mutate_record(dir, task_id, |record| {
        if record.claimed_by.as_deref() != Some(expected_session) {
            return Ok(false);
        }
        revert_claim_in_place(record);
        Ok(true)
    })
}

/// Tri-state liveness of a claim holder, judged from this machine's session
/// store. `Unknown` — no local record — is NOT death: session ids are
/// machine-namespaced, so an unknown holder is a session on another machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HolderLiveness {
    /// Control socket reachable: the holder is working.
    Live,
    /// A local record exists but its socket is dead. Carries the record's
    /// owner machine, which outranks the id prefix a moved session keeps.
    Dead { machine_id: Option<String> },
    /// No local record at all: a foreign session, or a local one whose
    /// records are gone.
    Unknown,
}

/// Liveness predicate the daemon uses: control-socket reachability for known
/// sessions (the same rule `list`/GUI/federation use), `Unknown` for ids with
/// no local record.
pub fn holder_liveness(session_id: &str) -> HolderLiveness {
    match session::load_record(session_id) {
        Ok(record) if session::is_record_live(&record) => HolderLiveness::Live,
        Ok(record) => HolderLiveness::Dead {
            machine_id: record.machine_id.clone(),
        },
        Err(_) => HolderLiveness::Unknown,
    }
}

/// The pure lease decision: does this sweep release the claim? Live holders
/// always keep it. A dead local record releases only its own machine's
/// sessions — a foreign-owned record is a stale copy whose home machine owns
/// the verdict. Unknown holders keep the claim unless their attributed
/// machine was revoked from the fleet, the one positive "that machine is
/// gone" signal (an offline machine stays enrolled, so its claims survive).
pub(super) fn claim_should_release(
    claimed_by_machine: Option<&str>,
    holder: &HolderLiveness,
    self_machine: Option<&str>,
    machine_revoked: &dyn Fn(&str) -> bool,
) -> bool {
    match holder {
        HolderLiveness::Live => false,
        HolderLiveness::Dead { machine_id } => match machine_id.as_deref() {
            // records that predate machine ids are local: nothing foreign
            // ever lands in this machine's session store.
            None => true,
            Some(owner) if Some(owner) == self_machine => true,
            Some(owner) => machine_revoked(owner),
        },
        HolderLiveness::Unknown => match claimed_by_machine {
            Some(holder_machine) if Some(holder_machine) != self_machine => {
                machine_revoked(holder_machine)
            }
            _ => false,
        },
    }
}

#[derive(Clone)]
pub(crate) struct MirrorEntry {
    pub(crate) path: PathBuf,
    pub(crate) fingerprint: Option<(u64, u128)>,
    pub(crate) project: Option<Arc<str>>,
    pub(super) task: CachedTask,
}

impl MirrorEntry {
    pub(crate) fn id(&self) -> &str {
        self.task.id()
    }

    pub(crate) fn status(&self) -> TaskStatus {
        self.task.status()
    }

    pub(crate) fn updated_at(&self) -> u64 {
        self.task.updated_at()
    }

    pub(crate) fn parent_id(&self) -> Option<&str> {
        self.task.parent_id()
    }

    pub(crate) fn claimed_by(&self) -> Option<&str> {
        self.task.claimed_by()
    }

    pub(crate) fn claimed_by_machine(&self) -> Option<&str> {
        self.task.claimed_by_machine()
    }

    pub(crate) fn has_slot_rule(&self) -> bool {
        self.task.has_slot_rule()
    }

    pub(crate) fn blockers(&self) -> Vec<String> {
        self.task.blockers()
    }

    pub(crate) fn from_record(record: Arc<TaskRecord>, project: Option<Arc<str>>) -> Self {
        Self {
            path: PathBuf::new(),
            fingerprint: None,
            project,
            task: CachedTask::Full(record),
        }
    }

    pub(crate) fn is_cloud_authority(&self) -> bool {
        self.task.is_cloud_authority(self.project.as_deref())
    }

    pub(crate) fn as_full(&self) -> Option<&Arc<TaskRecord>> {
        match &self.task {
            CachedTask::Full(record) => Some(record),
            CachedTask::Terminal(_) => None,
        }
    }

    pub(crate) fn cmp_newest_first(&self, other: &Self) -> std::cmp::Ordering {
        other
            .updated_at()
            .cmp(&self.updated_at())
            .then_with(|| self.id().cmp(other.id()))
    }

    /// Materializes a full `TaskRecord` for this entry: O(1) `Arc::clone` for
    /// open tasks, or an on-demand file parse for terminal tasks without
    /// retaining the full record in the static cache.
    pub(crate) fn materialize(&self) -> Result<Arc<TaskRecord>> {
        if let CachedTask::Full(record) = &self.task {
            return Ok(Arc::clone(record));
        }
        let Some(record) = read_task_file_uncached(
            &self.path,
            self.fingerprint,
            false,
            &Cell::new(false),
            &|_| true,
        )?
        else {
            bail!(
                "task file {} vanished during mirror projection",
                self.path.display()
            );
        };
        if let Some(project) = self.project.as_deref()
            && record.project.as_deref() != Some(project)
        {
            let mut copy = Arc::unwrap_or_clone(record);
            copy.project = Some(project.to_string());
            return Ok(Arc::new(copy));
        }
        Ok(record)
    }
}

/// Scans `dir` into compact `MirrorEntry` records (full for open tasks, compact
/// summaries for terminal tasks), reusing `PARSED_TASKS` without re-reading or
/// re-parsing unchanged closed task files.
pub(crate) fn scan_complete_entries(dir: &Path, project: Option<&str>) -> Result<Vec<MirrorEntry>> {
    let project_arc: Option<Arc<str>> = project.map(Arc::from);
    Ok(scan_files_listed_cached(dir, true, &Cell::new(false))?
        .into_iter()
        .map(|(path, fingerprint, task)| MirrorEntry {
            path,
            fingerprint,
            project: project_arc.clone(),
            task,
        })
        .collect())
}

/// scans `dir` and auto-releases claims the lease no longer covers, writing reverted files back; returns the reconciled entry set (full records for open tasks, compact summaries for terminal tasks) which the daemon projects to Zero.
pub(crate) fn scan_and_release_dead_claims_entries(
    dir: &Path,
    project: Option<&str>,
    holder: &dyn Fn(&str) -> HolderLiveness,
    self_machine: Option<&str>,
    machine_revoked: &dyn Fn(&str) -> bool,
) -> std::sync::Arc<Vec<MirrorEntry>> {
    let scan = mirror_scan(dir, project);
    let mut records = scan.records.clone();
    // the scan is shared with the mirror's next unchanged tick, so only a
    // release copies it.
    for &index in &scan.claimed {
        let entry = &records[index];
        let claimer = entry.claimed_by().expect("indexed claim");
        let claimed_by_machine = entry.claimed_by_machine();
        if !claim_should_release(
            claimed_by_machine,
            &holder(claimer),
            self_machine,
            machine_revoked,
        ) {
            continue;
        }
        let Ok(_custody) = crate::launch_attempt::lock_session_custody(claimer) else {
            continue;
        };
        if crate::launch_attempt::session_resume_pending(claimer).unwrap_or(true)
            || !claim_should_release(
                claimed_by_machine,
                &holder(claimer),
                self_machine,
                machine_revoked,
            )
        {
            continue;
        }
        let recorded = (
            entry.claimed_by().map(str::to_string),
            entry.claimed_by_machine().map(str::to_string),
        );
        let id = entry.id().to_string();
        match mutate_record(dir, &id, |current| {
            let current_claim = (
                current.claimed_by.clone(),
                current.claimed_by_machine.clone(),
            );
            if current_claim != recorded {
                return Ok(false);
            }
            revert_claim_in_place(current);
            Ok(true)
        }) {
            Ok(mut updated) => {
                if let Some(project) = project {
                    updated.project = Some(project.to_string());
                }
                let slot = &mut std::sync::Arc::make_mut(&mut records)[index];
                slot.fingerprint = task_file_fingerprint(&slot.path);
                slot.task = CachedTask::from_record(Arc::new(updated));
            }
            Err(error) => {
                tracing::warn!(task = %id, holder = %claimer, "release exited holder: {error:#}")
            }
        }
    }
    records
}

/// check for in-place edits that leave the directory's mtime alone.
pub(super) const MIRROR_RESCAN: Duration = Duration::from_secs(300);

/// reuse the projection when a lane's bookkeeping changes its directory
/// mtime without changing task files.
pub(super) struct MirrorScanMemo {
    modified: Option<SystemTime>,
    project: Option<String>,
    pub(super) verified_at: Instant,
    files: Arc<ListedTaskFiles>,
    scan: Arc<MirrorScan>,
    stamped: std::collections::HashMap<String, (Arc<TaskRecord>, Arc<TaskRecord>)>,
}

pub(super) struct MirrorScan {
    pub(super) records: Arc<Vec<MirrorEntry>>,
    claimed: Vec<usize>,
}

pub(super) fn mirror_scan_cache()
-> &'static Mutex<std::collections::HashMap<PathBuf, MirrorScanMemo>> {
    static LAST: OnceLock<Mutex<std::collections::HashMap<PathBuf, MirrorScanMemo>>> =
        OnceLock::new();
    LAST.get_or_init(Default::default)
}

/// check whether any task in `dir` holds a claim without disturbing an existing
/// project-stamped mirror scan for `dir`: replacing `Some(project)` with `None`
/// discards the stamped cache and forces the mirror to re-clone and re-hash
/// every unchanged task on the next call.
pub(super) fn mirror_scan_has_claims(dir: &Path) -> bool {
    let project = mirror_scan_cache()
        .lock()
        .ok()
        .and_then(|guard| guard.get(dir).and_then(|seen| seen.project.clone()));
    !mirror_scan(dir, project.as_deref()).claimed.is_empty()
}

pub(super) fn mirror_scan(dir: &Path, project: Option<&str>) -> Arc<MirrorScan> {
    let modified = fs::metadata(dir).and_then(|meta| meta.modified()).ok();
    let mut memo = mirror_scan_cache()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let previous = memo.get_mut(dir);
    let repair = previous
        .as_ref()
        .is_some_and(|seen| seen.verified_at.elapsed() >= MIRROR_RESCAN);
    if !repair
        && modified.is_some()
        && let Some(seen) = previous.as_ref()
        && seen.modified == modified
        && seen.project.as_deref() == project
    {
        return seen.scan.clone();
    }
    let Ok(listing) = md_listing(dir, repair) else {
        memo.remove(dir);
        return Arc::new(MirrorScan {
            records: Arc::new(Vec::new()),
            claimed: Vec::new(),
        });
    };
    let verified_at = previous
        .as_ref()
        .filter(|_| !repair)
        .map_or_else(Instant::now, |seen| seen.verified_at);
    if let Some(seen) = previous
        && seen.project.as_deref() == project
        && Arc::ptr_eq(&seen.files, &listing.files)
    {
        seen.modified = modified;
        seen.verified_at = verified_at;
        return seen.scan.clone();
    }
    let mut previous = memo
        .remove(dir)
        .filter(|seen| seen.project.as_deref() == project)
        .map(|seen| seen.stamped)
        .unwrap_or_default();
    let mut stamped = std::collections::HashMap::new();
    let project_arc: Option<Arc<str>> = project.map(Arc::from);
    let mut records: Vec<MirrorEntry> =
        scan_task_listing_cached(&listing, false, &Cell::new(false))
            .unwrap_or_default()
            .into_iter()
            .map(|(path, fingerprint, mut task)| {
                if let (Some(project), CachedTask::Full(record)) = (project, &mut task)
                    && record.project.as_deref() != Some(project)
                {
                    let copy = match previous.remove(&record.id) {
                        Some((source, copy)) if Arc::ptr_eq(&source, record) => copy,
                        _ => {
                            let mut copy = TaskRecord::clone(record);
                            copy.project = Some(project.to_string());
                            Arc::new(copy)
                        }
                    };
                    stamped.insert(
                        copy.id.clone(),
                        (std::mem::replace(record, copy.clone()), copy),
                    );
                }
                MirrorEntry {
                    path,
                    fingerprint,
                    project: project_arc.clone(),
                    task,
                }
            })
            .collect();
    records.sort_by(MirrorEntry::cmp_newest_first);
    let claimed = records
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| entry.claimed_by().is_some().then_some(index))
        .collect();
    let scan = Arc::new(MirrorScan {
        records: Arc::new(records),
        claimed,
    });
    memo.insert(
        dir.to_path_buf(),
        MirrorScanMemo {
            modified,
            project: project.map(str::to_string),
            verified_at,
            files: Arc::clone(&listing.files),
            scan: scan.clone(),
            stamped,
        },
    );
    scan
}
