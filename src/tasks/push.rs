use super::*;

/// the id git gives these bytes as a blob (`git hash-object --no-filters`).
pub(super) fn git_blob_oid(content: &str) -> String {
    crate::crypto::git_blob_hash(
        content.as_bytes(),
        &aws_lc_rs::digest::SHA1_FOR_LEGACY_USE_ONLY,
    )
}

/// store immutable bytes as blobs without consulting existing objects.
pub(super) fn write_blob_contents(lane: &GitTaskLane, contents: &[String]) -> Result<Vec<String>> {
    if contents.is_empty() {
        return Ok(Vec::new());
    }
    let mut args = vec!["hash-object", "-w"];
    let output = if contents.len() == 1 {
        args.push("--stdin");
        git_input(lane, &args, contents[0].as_bytes())?
    } else {
        // immutable inputs keep concurrent cache renames out of the object
        // batch. git reads every payload in one process, without task locks.
        let temp = tempfile::tempdir().context("stage task object batch")?;
        let mut input = String::new();
        for (i, contents) in contents.iter().enumerate() {
            let path = temp.path().join(format!("{i}.md"));
            fs::write(&path, contents)?;
            // git's C quoting supports arbitrary unix path bytes, including
            // newlines or non-utf8 in the temporary directory's ancestors.
            use std::os::unix::ffi::OsStrExt;
            input.push('"');
            for byte in path.as_os_str().as_bytes() {
                input.push_str(&format!("\\{byte:03o}"));
            }
            input.push_str("\"\n");
        }
        args.extend(["--no-filters", "--stdin-paths"]);
        git_input(lane, &args, input.as_bytes())?
    };
    let oids: Vec<_> = output.lines().map(str::to_string).collect();
    anyhow::ensure!(
        oids.len() == contents.len(),
        "git task object batch returned {} ids for {} records",
        oids.len(),
        contents.len()
    );
    Ok(oids)
}

pub(super) fn write_ref_blob(lane: &GitTaskLane, record: &TaskRecord) -> Result<()> {
    update_task_storage(lane, std::slice::from_ref(record), false)
}

/// one independently leased ref and its remote observation.
pub(super) struct TaskRefPush {
    pub(super) target: String,
    pub(super) oid: String,
    pub(super) expected: String,
    pub(super) tracking: String,
}

/// a snapshot of the refs to publish and the tracking refs used for retry.
pub(super) struct TaskPushPlan {
    pub(super) updates: Vec<TaskRefPush>,
    pub(super) observed_tracking: BTreeMap<String, String>,
    /// updates beyond [`push_batch_limit`] were left for the next batch.
    pub(super) more: bool,
}

/// Build the lease-guarded push for `task_ids`, or `None` when there is no
/// remote or nothing changed. Creating an overlay also fences the archive
/// whose record (or absence) authorized that creation.
pub(super) fn task_push_plan(
    lane: &GitTaskLane,
    task_ids: &[String],
    compact: bool,
) -> Result<Option<TaskPushPlan>> {
    task_push_plan_with_live_tracking(lane, task_ids, compact, None)
}

pub(super) fn task_push_plan_with_live_tracking(
    lane: &GitTaskLane,
    task_ids: &[String],
    compact: bool,
    observed_live: Option<&BTreeMap<String, String>>,
) -> Result<Option<TaskPushPlan>> {
    let Some(remote) = lane.remote.as_deref() else {
        return Ok(None);
    };
    // lock-free snapshot: a concurrent compactor moving the archive under
    // the read fails the plan's leases, and the converging push rebuilds.
    let remote_prefix = format!("{TASK_REMOTE_REF_PREFIX}{remote}/");
    let output = git_output(
        lane,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            lane.task_prefix(),
            lane.archive_ref(),
            &remote_prefix,
        ],
    )?;
    if !output.status.success() {
        bail!("cannot snapshot task push refs");
    }
    let refs: BTreeMap<_, _> = String::from_utf8(output.stdout)?
        .lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(name, oid)| (name.to_string(), oid.to_string()))
        .collect();
    let archived = if compact {
        archive_entries(lane, lane.archive_ref())?
    } else {
        BTreeMap::new()
    };
    // compaction deletes refs only together with the archive snapshot.
    let mut pending: std::collections::BTreeSet<_> = task_ids.iter().cloned().collect();
    if compact {
        pending.extend(archived.keys().cloned());
    }
    let archive_tracking = lane.tracking_archive(remote);
    if compact {
        for id in archive_entries(lane, &archive_tracking)?.into_keys() {
            if !archived.contains_key(&id)
                && refs.contains_key(&format!("{}{id}", lane.task_prefix()))
            {
                pending.insert(id);
            }
        }
    }
    let mut updates = Vec::new();
    let mut locked = BTreeSet::new();
    // an empty compacted archive clears the last reopened entry.
    let archive_oid = match refs.get(lane.archive_ref()).filter(|_| compact) {
        Some(oid) => Some(oid.clone()),
        None if compact && refs.contains_key(&archive_tracking) => {
            Some(git_input(lane, &["mktree"], b"")?)
        }
        None => None,
    };
    for id in &pending {
        let task_ref = format!("{}{id}", lane.task_prefix());
        let tracking_ref = format!("{}{id}", lane.tracking_tasks_prefix(remote));
        let local_oid = refs.get(&task_ref).cloned().unwrap_or_default();
        let expected = if let Some(observed) = observed_live {
            let Some(oid) = observed.get(id) else {
                continue;
            };
            oid.as_str()
        } else {
            refs.get(&tracking_ref)
                .map(String::as_str)
                .unwrap_or_default()
        };
        let blocked = !compact && merge_lock_path(lane, id).exists();
        if blocked {
            // A cached claim without a published individual ref cannot be
            // fenced against the archive by this per-ref lease.
            if local_oid.is_empty()
                || expected.is_empty()
                || !paths::task_record_path(&lane_cache_dir(lane), id)?.try_exists()?
            {
                continue;
            }
            locked.insert(id.clone());
        }
        if local_oid.is_empty() && (!compact || !archived.contains_key(id)) {
            continue;
        }
        if local_oid == expected && !blocked {
            continue;
        }
        updates.push(TaskRefPush {
            target: task_ref,
            oid: local_oid,
            expected: expected.to_string(),
            tracking: tracking_ref,
        });
    }
    if let Some(oid) = archive_oid {
        let expected = refs
            .get(&archive_tracking)
            .map(String::as_str)
            .unwrap_or_default();
        let local_tree = git_stdout(lane, &["rev-parse", "--verify", &format!("{oid}^{{tree}}")])?
            .context("cannot read local task archive tree")?;
        let remote_tree = if expected.is_empty() {
            None
        } else {
            Some(
                rev_parse_optional(lane, &format!("{expected}^{{tree}}"))?
                    .context("cannot read tracked task archive tree")?,
            )
        };
        if remote_tree.as_deref() != Some(&local_tree)
            || updates.iter().any(|update| update.oid.is_empty())
        {
            updates.insert(
                0,
                TaskRefPush {
                    target: lane.archive_ref().to_string(),
                    oid: archive_commit(lane, &local_tree, expected)?,
                    expected: expected.to_string(),
                    tracking: archive_tracking.clone(),
                },
            );
        }
    }
    if !compact {
        let archive_observed = refs
            .get(&archive_tracking)
            .map(String::as_str)
            .unwrap_or_default();
        let archived_remote = if !archive_observed.is_empty()
            && updates.iter().any(|update| update.expected.is_empty())
        {
            rev_parse_optional(lane, &format!("{archive_observed}^{{tree}}"))?
                .context("cannot read observed task archive")?;
            archive_entries(lane, archive_observed)?
        } else {
            BTreeMap::new()
        };
        // a claim can land before its local receipt is saved. never lease a
        // stale local record against that newer remote observation unchanged.
        // merge the exact objects from this snapshot, so a concurrent fetch
        // still invalidates the old lease instead of authorizing another owner.
        let objects = updates
            .iter()
            .flat_map(|update| {
                let id = update.target[lane.task_prefix().len()..].to_string();
                let published = if update.expected.is_empty() {
                    archived_remote.get(&id)
                } else {
                    Some(&update.expected)
                };
                std::iter::once((id.clone(), update.oid.clone()))
                    .chain(published.map(|oid| (id, oid.clone())))
            })
            .collect();
        let records: BTreeMap<_, _> = records_for_refs(lane, objects, true)?
            .into_iter()
            .map(|(_, record, oid)| (oid, record))
            .collect();
        let mut changed = Vec::new();
        let mut merged = Vec::new();
        let mut unsafe_locked = BTreeSet::new();
        let mut already_published = BTreeSet::new();
        for (index, update) in updates.iter().enumerate() {
            let local = &records[&update.oid];
            let id = &update.target[lane.task_prefix().len()..];
            let published_oid = if update.expected.is_empty() {
                archived_remote.get(id)
            } else {
                Some(&update.expected)
            };
            let Some(published_oid) = published_oid else {
                continue;
            };
            let published = &records[published_oid];
            let mut candidate = merge_records(local.clone(), published.clone());
            if locked.contains(id) {
                let dir = lane_cache_dir(lane);
                let cached = {
                    let _lock = lock_task_file(&dir, id)?;
                    load_record(&dir, id)?
                };
                candidate = merge_records(candidate, cached);
                // Publish ordinary fields only. Neither the blocked ref nor
                // the cache is a receipt for a claim or release; copy the
                // exact claim history protected by this push's remote lease.
                candidate.claimed_by.clone_from(&published.claimed_by);
                candidate
                    .claimed_by_machine
                    .clone_from(&published.claimed_by_machine);
                candidate.claimed_at = published.claimed_at;
                candidate.field_marks.retain(|key, _| {
                    key != MARK_CLAIM
                        && !key.starts_with(MARK_CLAIM_STATE)
                        && !key.starts_with(MARK_CLAIM_CURRENT)
                });
                candidate.field_marks.extend(
                    published
                        .field_marks
                        .iter()
                        .filter(|(key, _)| {
                            *key == MARK_CLAIM
                                || key.starts_with(MARK_CLAIM_STATE)
                                || key.starts_with(MARK_CLAIM_CURRENT)
                        })
                        .map(|(key, value)| (key.clone(), *value)),
                );
                if shown_claim(&candidate) != shown_claim(published)
                    || claim_states(&candidate) != claim_states(published)
                {
                    unsafe_locked.insert(index);
                    continue;
                }
            } else {
                pin_claim(&mut candidate, published);
            }
            // the remote already holds this record in another list order.
            // pushing it would only reorder the blob, and on a hot task every
            // host doing that fails every other writer's lease in turn.
            if !update.expected.is_empty() && records_converged(&candidate, published) {
                already_published.insert(index);
                continue;
            }
            if candidate != *local {
                changed.push(index);
                merged.push(candidate);
            }
        }
        // ordinary converged writes retain their objects; only stale inputs
        // need new blobs, written together rather than one git process per task.
        for (index, oid) in changed.into_iter().zip(hash_task_blobs(lane, &merged)?) {
            updates[index].oid = oid;
        }
        let mut index = 0;
        updates.retain(|update| {
            let keep = !unsafe_locked.contains(&index)
                && !already_published.contains(&index)
                && update.oid != update.expected;
            index += 1;
            keep
        });
    }
    if updates.is_empty() {
        return Ok(None);
    }
    // creations carry the archive fence and so push atomically with it; an
    // independent update never waits on that transaction. updates go first and
    // the creations follow as the next batch of the same pass.
    let defer_creations = !compact
        && updates.iter().any(|update| update.expected.is_empty())
        && updates.iter().any(|update| !update.expected.is_empty());
    if defer_creations {
        updates.retain(|update| !update.expected.is_empty());
    }
    // the archive update, when present, leads and rides the first batch.
    let limit = push_batch_limit(lane);
    let more = defer_creations || updates.len() > limit;
    updates.truncate(limit);
    if !compact && updates.iter().any(|update| update.expected.is_empty()) {
        let observed = refs
            .get(&archive_tracking)
            .map(String::as_str)
            .unwrap_or_default();
        updates.push(archive_fence(lane, remote, observed)?);
    }
    let observed_tracking = refs
        .into_iter()
        .filter_map(|(name, oid)| {
            name.strip_prefix(&remote_prefix)
                .map(|id| (id.to_string(), oid))
        })
        .collect();
    Ok(Some(TaskPushPlan {
        updates,
        observed_tracking,
        more,
    }))
}

pub(super) fn advance_tracking_refs(lane: &GitTaskLane, tracking: &[(String, String)]) {
    // A push that landed is also our newest remote observation. Advancing the
    // tracking refs makes the next mutation's force-with-lease precise
    // without requiring another network round-trip.
    let Ok(_refs_lock) = lock_task_refs(lane, "tracking-refs") else {
        return;
    };
    let input = tracking
        .iter()
        .map(|(name, oid)| {
            if oid.is_empty() {
                format!("delete {name}\n")
            } else {
                format!("update {name} {oid}\n")
            }
        })
        .collect::<String>();
    // best effort: an independent git writer can still contend. a later fetch
    // corrects tracking; the landed remote ref remains durable either way.
    let _ = git_input(lane, &["update-ref", "--stdin"], input.as_bytes());
}

#[derive(Debug)]
pub(super) struct TaskPushRejection {
    pub(super) message: String,
    pub(super) server_lock: bool,
    pub(super) concurrent: bool,
    pub(super) transient: bool,
}

impl std::fmt::Display for TaskPushRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TaskPushRejection {}

pub(super) fn server_ref_lock_rejection(summary: &str) -> bool {
    if !summary.contains("[remote rejected]") {
        return false;
    }
    if summary.contains("(failed")
        || summary.contains("(reference already exists)")
        || summary.ends_with("(incorrect old value provided)")
    {
        return true;
    }
    let Some((_, detail)) = summary.split_once("(cannot lock ref '") else {
        return false;
    };
    if detail.ends_with("': reference already exists)") {
        return true;
    }
    let Some((_, values)) = detail.split_once("': is at ") else {
        return false;
    };
    let Some((actual, expected)) = values
        .strip_suffix(')')
        .and_then(|v| v.split_once(" but expected "))
    else {
        return false;
    };
    matches!(actual.len(), 40 | 64)
        && actual.len() == expected.len()
        && actual != expected
        && actual
            .bytes()
            .chain(expected.bytes())
            .all(|b| b.is_ascii_hexdigit())
}

/// Explicit transient server failures, distinct from lease races and policy
/// rejections: GitHub reports a failed backend write as
/// `[remote rejected] (Internal Server Error)`, and a push the server cannot
/// read back as `[remote rejected] (missing necessary objects)` (the client
/// correctly omits advertised objects, so this string always means the server
/// advertised what it could not read: replication lag or a backend read
/// failure, never a client staging gap, which fails locally instead). The
/// push did not land (a landed write verifies by oid before this
/// classification), so a verified lease-guarded retry is safe: attempts are
/// capped and each rechecks the remote first. A server whose storage fails
/// mid-receive (GitHub: `remote unpack failed: unable to rename temporary pack
/// file`, seen 2026-11-11 and 2026-11-15 on builder-64) answers every ref
/// `(unpacker error)`, or reports only the unpack failure on stderr (see
/// [`remote_storage_failed`]). Other 5xx wordings stay permanent until one is
/// observed.
pub(super) fn transient_server_rejection(summary: &str) -> bool {
    if !summary.contains("[remote rejected]") {
        return false;
    }
    summary.contains("Internal Server Error")
        || summary.contains("(missing necessary objects)")
        || summary.contains("(unpacker error)")
}

/// the server could not store the pushed objects or update the ref, so nothing
/// landed and the same push may be retried: git prints `error: remote unpack
/// failed: <reason>` (some servers send no per-ref line after it), GitHub's
/// pre-receive answers `GH009: Git LFS object integrity could not be checked`
/// from a replica missing a pack, and a ref update that fails after the hooks
/// passed reports `[remote rejected] ... (failed)`.
pub(crate) fn remote_storage_failed(stderr: &str) -> bool {
    stderr.contains("remote unpack failed")
        || stderr.contains("GH009")
        || stderr
            .lines()
            .any(|line| line.contains("[remote rejected]") && line.trim_end().ends_with("(failed)"))
}

/// run one local git writer on piped stdin under the local kill deadline.
/// callers feed at most a pipe buffer of input or a consumer that drains it
/// as it reads, so writing before waiting cannot deadlock.
pub(super) fn git_pipe(
    lane: &GitTaskLane,
    args: &[&str],
    input: &[u8],
    objects: Option<&Path>,
) -> Result<std::process::Output> {
    let mut command = crate::git::command();
    command
        .arg(format!("--git-dir={}", lane.git_dir.display()))
        .args(args)
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(objects) = objects {
        command.env("GIT_OBJECT_DIRECTORY", objects);
    }
    let (mut child, deadline) =
        crate::session_resources::spawn_with_kill_deadline(&mut command, TASK_GIT_LOCAL_TIMEOUT)
            .with_context(|| format!("run git {args:?}"))?;
    let mut stdin = child.stdin.take().context("git stdin")?;
    // a killed or failed git closes the pipe early; its status reports why.
    let written = stdin.write_all(input);
    drop(stdin);
    let output = child
        .wait_with_output()
        .with_context(|| format!("wait for git {args:?}"))?;
    if deadline.disarm() {
        return Err(git_timeout(format!("git {args:?}"), TASK_GIT_LOCAL_TIMEOUT));
    }
    if output.status.success() {
        written.with_context(|| format!("feed git {args:?}"))?;
    }
    Ok(output)
}

/// a throwaway object store holding only the blobs `plan` publishes, built
/// from one pack-objects and one index-pack however many refs the plan
/// carries: a spawn per blob made a few hundred refs outlast the publication
/// budget on a loaded host, and the push then never landed.
pub(super) fn blob_only_store(
    lane: &GitTaskLane,
    plan: &TaskPushPlan,
) -> Result<tempfile::TempDir> {
    let store = tempfile::tempdir().context("create private push object store")?;
    std::fs::create_dir(store.path().join("pack")).context("create private push pack dir")?;
    let oids: String = plan
        .updates
        .iter()
        .filter(|update| !update.oid.is_empty())
        .map(|update| format!("{}\n", update.oid))
        .collect();
    if oids.is_empty() {
        return Ok(store);
    }
    // no revision walk: with no --revs, pack-objects packs exactly the listed objects.
    let pack = git_pipe(
        lane,
        &["pack-objects", "--stdout", "-q"],
        oids.as_bytes(),
        None,
    )?;
    if !pack.status.success() {
        bail!(
            "cannot read task blobs for push: {}",
            String::from_utf8_lossy(&pack.stderr).trim()
        );
    }
    let indexed = git_pipe(
        lane,
        &["index-pack", "--stdin"],
        &pack.stdout,
        Some(store.path()),
    )?;
    if !indexed.status.success() {
        bail!(
            "cannot stage task blobs for push: {}",
            String::from_utf8_lossy(&indexed.stderr).trim()
        );
    }
    Ok(store)
}

pub(super) fn push_plan(lane: &GitTaskLane, plan: &TaskPushPlan) -> Result<()> {
    push_plan_with_objects(lane, plan, None)
}

pub(super) fn push_plan_with_objects(
    lane: &GitTaskLane,
    plan: &TaskPushPlan,
    objects: Option<&Path>,
) -> Result<()> {
    let remote = lane.remote.as_deref().context("task push has no remote")?;
    // only archive publication and its deletions need a shared transaction.
    let atomic = plan
        .updates
        .iter()
        .any(|update| update.target == lane.archive_ref());
    // a blob-only push packs against every advertised ref the lane store
    // holds, and the lane shares a store with a repository whose history
    // makes that walk take minutes on a loaded disk (studio: 60-220s for a
    // one-blob push). a private store with just these blobs has nothing to
    // walk, so the push takes one round trip. staging is local work and runs
    // before the publication budget starts, so it never spends the network window.
    let private = (objects.is_none() && !atomic)
        .then(|| blob_only_store(lane, plan))
        .transpose()?;
    // never `--quiet`: it drops the per-ref porcelain lines of a push that
    // succeeds, and every landed write then paid an ls-remote to prove it.
    let mut args = vec![
        "push".to_string(),
        "--no-verify".to_string(),
        "--porcelain".to_string(),
    ];
    if atomic {
        args.push("--atomic".to_string());
    }
    args.push(remote.to_string());
    for update in &plan.updates {
        args.push(format!(
            "--force-with-lease={}:{}",
            update.target, update.expected
        ));
        args.push(format!("{}:{}", update.oid, update.target));
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    // the publication budget covers the network push alone: recording the
    // landed refs and the verification below are separate steps, and a push
    // that finished near the bound must still advance its tracking refs.
    let sent = plan.updates.len();
    let started = Instant::now();
    let pushed = {
        // receive-pack advertises every ref on the remote before any object
        // moves (a no-op push to a 170k-ref origin took 4.8s idle), so the
        // fixed cost of even a one-ref push stretches with load like a fetch.
        let budget = task_fetch_timeout();
        let _publication = TaskWriteDeadline::fresh(budget);
        git_output_timeout_objects(
            lane,
            &args,
            budget,
            objects.or_else(|| private.as_ref().map(tempfile::TempDir::path)),
        )
    };
    let limit = push_batch_limit(lane);
    let timed_out = pushed.as_ref().err().is_some_and(is_git_timeout);
    if pushed.is_ok() || timed_out {
        record_push_batch(
            lane,
            next_push_batch(limit, sent, started.elapsed(), timed_out),
        );
    }
    let output = pushed.with_context(|| {
        format!("push of {sent} task refs failed (batches now carry {limit} refs at most)")
    })?;
    // porcelain results are authoritative per ref, even when another ref
    // rejects and Git exits unsuccessfully. missing results remain unproven.
    let results: BTreeMap<_, _> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            let flag = fields.next()?;
            let (_, target) = fields.next()?.split_once(':')?;
            let summary = fields.next()?;
            Some((target.to_string(), (flag.to_string(), summary.to_string())))
        })
        .collect();
    let mut landed = Vec::new();
    let mut rejected = Vec::new();
    let missing = std::sync::Arc::<str>::from(format!(
        "push returned no per-ref result: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    ));
    for update in &plan.updates {
        match results.get(&update.target) {
            Some((flag, _))
                if matches!(flag.as_str(), " " | "=" | "*" | "+" | "-")
                    && (!atomic || output.status.success()) =>
            {
                landed.push((update.tracking.clone(), update.oid.clone()));
            }
            Some((_, summary)) => {
                let error = std::sync::Arc::<str>::from(format!(
                    "push rejected for {}: {summary}",
                    update.target
                ));
                rejected.push((update, error));
            }
            None => rejected.push((update, missing.clone())),
        }
    }
    if objects.is_none() {
        advance_tracking_refs(lane, &landed);
    }
    if rejected.is_empty() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let atomic_server_lock = atomic
        && rejected.iter().any(|(update, _)| {
            results.get(&update.target).is_some_and(|(_, summary)| {
                summary == "[remote rejected] (atomic transaction failed)"
            }) && stderr.lines().any(|line| {
                line.contains(&format!("cannot lock ref '{}':", update.target))
                    && (line.contains("File exists")
                        || (line.contains(" is at ") && line.contains(" but expected ")))
            })
        });
    // a writer may have landed our exact target after advertisement. verify
    // the remote itself, not tracking refs another local fetch can change.
    let mut args = vec!["ls-remote", "--refs", remote];
    args.extend(rejected.iter().map(|(update, _)| update.target.as_str()));
    let output = {
        let _verification = TaskWriteDeadline::fresh(TASK_GIT_NETWORK_TIMEOUT);
        match git_output_timeout(lane, &args, TASK_GIT_NETWORK_TIMEOUT) {
            Err(error) if is_git_timeout(&error) => return Err(error),
            output => output,
        }
    };
    if let Ok(output) = output
        && output.status.success()
    {
        let refs: BTreeMap<_, _> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(oid, name)| (name.to_string(), oid.to_string()))
            .collect();
        let landed: Vec<_> = rejected
            .iter()
            .filter(|(update, _)| {
                refs.get(&update.target)
                    .map(String::as_str)
                    .unwrap_or_default()
                    == update.oid
            })
            .map(|(update, _)| (update.tracking.clone(), update.oid.clone()))
            .collect();
        if objects.is_none() {
            advance_tracking_refs(lane, &landed);
        }
        rejected.retain(|(update, _)| {
            refs.get(&update.target)
                .map(String::as_str)
                .unwrap_or_default()
                != update.oid
        });
        if rejected.is_empty() {
            return Ok(());
        }
    }
    // preserve every pending ref's result: the first rejection may be a
    // lease race while a later one is a transient server lock. files-backed
    // git reports lock-file collisions as "reference already exists".
    Err(TaskPushRejection {
        server_lock: atomic_server_lock
            || rejected.iter().any(|(update, _)| {
                results
                    .get(&update.target)
                    .is_some_and(|(_, summary)| server_ref_lock_rejection(summary))
            }),
        // a server that could not store the pack lost no race, whatever it reports per ref.
        concurrent: !remote_storage_failed(&stderr)
            && rejected.iter().any(|(update, _)| {
                results.get(&update.target).is_some_and(|(_, summary)| {
                    server_ref_lock_rejection(summary) || summary == "[rejected] (stale info)"
                })
            })
            && rejected.iter().all(|(update, _)| {
                results.get(&update.target).is_some_and(|(_, summary)| {
                    server_ref_lock_rejection(summary)
                        || summary == "[rejected] (stale info)"
                        || (atomic && summary == "[rejected] (atomic push failed)")
                })
            }),
        transient: remote_storage_failed(&stderr)
            || rejected.iter().any(|(update, _)| {
                results
                    .get(&update.target)
                    .is_some_and(|(_, summary)| transient_server_rejection(summary))
            }),
        message: {
            let summary = rejected
                .iter()
                .map(|(_, error)| error.as_ref())
                .collect::<Vec<_>>()
                .join("; ");
            let detail = stderr.trim();
            if detail.is_empty() {
                summary
            } else {
                format!("{summary}: {detail}")
            }
        },
    }
    .into())
}

/// How many lease-guarded push attempts one converging push makes before it
/// reports the failure for the next sync to retry. Each attempt after the
/// first refreshes remote state and merges before pushing with a lease on
/// the fetched value, so a burst of racing writers converges instead of one
/// of them losing.
pub(super) const MAX_PUSH_ATTEMPTS: u32 = 3;
/// most ref updates one push carries. thousands of updates in one push outlast
/// the network bound on a loaded host or remote link, so the push never lands
/// and a backlog never shrinks; batches each land and the next one follows
/// until nothing is left. a push costs a few seconds fixed plus tens of
/// milliseconds per ref on an idle host, and several times that under load, so
/// the size in use adapts per lane ([`next_push_batch`]) and this is its ceiling.
pub(super) const PUSH_BATCH: usize = 400;
/// smallest batch the adaptive size shrinks to; a lane this slow still moves.
pub(super) const PUSH_BATCH_MIN: usize = 8;
/// the lane's current batch size, kept beside its sync state so it survives a
/// killed push and the next process.
pub(super) const PUSH_BATCH_FILE: &str = ".push-batch";

pub(super) fn push_batch_limit(lane: &GitTaskLane) -> usize {
    fs::read_to_string(lane_cache_dir(lane).join(PUSH_BATCH_FILE))
        .ok()
        .and_then(|text| text.trim().parse::<usize>().ok())
        .map_or(PUSH_BATCH, |size| size.clamp(PUSH_BATCH_MIN, PUSH_BATCH))
}

pub(super) fn record_push_batch(lane: &GitTaskLane, size: usize) {
    // best effort: a lost write only repeats the old size next pass.
    let _ = fs::write(lane_cache_dir(lane).join(PUSH_BATCH_FILE), size.to_string());
}

/// The batch size after a push of `sent` refs that took `elapsed` against the
/// network budget. A kill halves what was sent: its refs may have landed, the
/// rest are not lost, only retried smaller. A push past half the budget eases
/// down, and a full batch under a quarter of it doubles back toward the ceiling.
pub(super) fn next_push_batch(
    limit: usize,
    sent: usize,
    elapsed: Duration,
    timed_out: bool,
) -> usize {
    let size = if timed_out {
        sent / 2
    } else if elapsed > TASK_GIT_NETWORK_TIMEOUT / 2 {
        sent * 3 / 4
    } else if sent >= limit && elapsed < TASK_GIT_NETWORK_TIMEOUT / 4 {
        limit * 2
    } else {
        limit
    };
    size.clamp(PUSH_BATCH_MIN, PUSH_BATCH)
}

/// refresh and merge before retrying a lease race or server ref lock.
/// server locks can clear without moving tracking refs; unreachable remotes
/// and failures whose own refs did not move fail fast. successful refs leave
/// the next plan independently, except for atomic archive publication.
pub(super) fn push_refs_converging(
    dir: &Path,
    lane: &GitTaskLane,
    task_ids: &[String],
    compact: bool,
) -> Result<()> {
    // network attempts have their own bounds; their elapsed time must not
    // exhaust a caller's local write deadline before a retry or receipt.
    let _caller_deadline = TaskWriteDeadline(WRITE_DEADLINE.replace(None));
    push_refs_converging_with_live_tracking(dir, lane, task_ids, compact, None)
}

pub(super) fn push_refs_converging_with_live_tracking(
    dir: &Path,
    lane: &GitTaskLane,
    task_ids: &[String],
    compact: bool,
    observed_live: Option<&BTreeMap<String, String>>,
) -> Result<()> {
    // a compaction batch returns after one push; the caller releases the lane
    // lock and runs the next.
    if compact {
        return push_batch_converging(
            dir,
            lane,
            &mut task_ids.to_vec(),
            true,
            &mut None,
            observed_live,
        );
    }
    // a backlog goes out in bounded batches, each under its own budget. a
    // batch the server rejects is dropped from this pass so one stuck ref
    // never starves the refs behind it; the first rejection is reported and
    // the next sync retries it. any other failure (timeout, unreachable
    // remote) would repeat for every batch and ends the pass.
    let mut pending = task_ids.to_vec();
    let mut first_error = None;
    loop {
        let mut batch = None;
        if let Err(error) =
            push_batch_converging(dir, lane, &mut pending, false, &mut batch, observed_live)
        {
            let rejected = error.downcast_ref::<TaskPushRejection>().is_some();
            first_error.get_or_insert(error);
            if !rejected {
                break;
            }
        }
        let Some(batch) = batch else { break };
        pending.retain(|id| !batch.attempted.contains(id));
        if !batch.more {
            break;
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// the ids a batch's last plan attempted, so the caller moves past them.
pub(super) struct PushedBatch {
    pub(super) attempted: Vec<String>,
    pub(super) more: bool,
}

pub(super) fn plan_task_ids(lane: &GitTaskLane, plan: &TaskPushPlan) -> Vec<String> {
    plan.updates
        .iter()
        .filter_map(|update| update.target.strip_prefix(lane.task_prefix()))
        .map(str::to_string)
        .collect()
}

/// one lease-guarded batch with its bounded fetch-merge retries. `batch`
/// stays `None` when nothing was left to push.
pub(super) fn push_batch_converging(
    dir: &Path,
    lane: &GitTaskLane,
    pending: &mut Vec<String>,
    compact: bool,
    batch: &mut Option<PushedBatch>,
    observed_live: Option<&BTreeMap<String, String>>,
) -> Result<()> {
    let mut last: Option<anyhow::Error> = None;
    let mut attempts = 0;
    let mut attempt = 0;
    while attempt < MAX_PUSH_ATTEMPTS {
        attempt += 1;
        attempts = attempt;
        if compact {
            compact_task_storage(dir, lane)?;
        }
        let Some(plan) = task_push_plan_with_live_tracking(lane, pending, compact, observed_live)?
        else {
            return Ok(());
        };
        *batch = Some(PushedBatch {
            attempted: plan_task_ids(lane, &plan),
            more: plan.more,
        });
        match push_plan(lane, &plan) {
            Ok(()) => return Ok(()),
            Err(error) if observed_live.is_some() => return Err(error),
            Err(error) if is_git_timeout(&error) => return Err(error),
            Err(error) => {
                // a server that failed to store the push lost no race and moved
                // no ref, so only a bounded retry (not a tracking change) proves it.
                let server_lock = error
                    .downcast_ref::<TaskPushRejection>()
                    .is_some_and(|rejection| rejection.server_lock || rejection.transient);
                last = Some(error);
                let Some(remote) = lane.remote.as_deref() else {
                    break;
                };
                if attempt == MAX_PUSH_ATTEMPTS {
                    break;
                }
                // refresh only this plan's refs. a whole-lane fetch plus the
                // archive outlasted the deadline on a loaded host, so its lease
                // never refreshed and every pass lost the same race. a refresh
                // failure means the remote is unreachable; report the push error.
                if fetch_plan_refs(lane, remote, &plan).is_err() {
                    break;
                }
                // compare with the push snapshot: an external fetch can move
                // tracking refs while the rejected push is still running.
                // only the attempted refs' leases matter: an unrelated task
                // landing elsewhere moves tracking without changing what a
                // retry would push, so retrying would fail the same way.
                if !server_lock && !tracking_moved_for_plan(lane, remote, &plan) {
                    break;
                }
                let retry_scope =
                    (!compact).then(|| plan_task_ids(lane, &plan).into_iter().collect());
                match reconcile_local_scoped_excluding(
                    dir,
                    lane,
                    retry_scope.as_ref(),
                    &BTreeSet::new(),
                    false,
                ) {
                    Ok(merged) => {
                        for id in merged.changed {
                            push_unique(pending, id);
                        }
                    }
                    Err(error) => {
                        let prior = last.take().expect("push loop ran zero attempts");
                        return Err(error).with_context(|| {
                            format!("merge before push retry (push also failed: {prior:#})")
                        });
                    }
                }
            }
        }
    }
    let last = last.expect("push loop ran zero attempts");
    if attempts > 1 {
        Err(last).with_context(|| format!("push failed after {attempts} attempts"))
    } else {
        Err(last)
    }
}

/// One bounded fetch of just the refs `plan` pushed, into their tracking refs.
/// The wildcard also succeeds for a ref the remote does not hold yet.
pub(super) fn fetch_plan_refs(lane: &GitTaskLane, remote: &str, plan: &TaskPushPlan) -> Result<()> {
    let refspecs: BTreeSet<String> = plan
        .updates
        .iter()
        .map(|update| format!("+{}*:{}*", update.target, update.tracking))
        .collect();
    let refspecs: Vec<&str> = refspecs.iter().map(String::as_str).collect();
    fetch_refspecs(
        lane,
        remote,
        &refspecs,
        TASK_NEGOTIATION_TIPS,
        "push retry fetch",
    )
}

/// Current tracking ref oids for `remote`, without parsing blobs: the retry
/// gate compares these across a refresh fetch.
pub(super) fn tracking_oid_map(lane: &GitTaskLane, remote: &str) -> BTreeMap<String, String> {
    let prefix = format!("{TASK_REMOTE_REF_PREFIX}{remote}/");
    let Ok(output) = git_output(
        lane,
        &["for-each-ref", "--format=%(refname) %(objectname)", &prefix],
    ) else {
        return BTreeMap::new();
    };
    if !output.status.success() {
        return BTreeMap::new();
    }
    let mut map = BTreeMap::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some((name, oid)) = line.split_once(' ')
            && let Some(id) = name.strip_prefix(&prefix)
        {
            map.insert(id.to_string(), oid.to_string());
        }
    }
    map
}

/// Whether the refresh fetch moved tracking for a ref this push attempted.
/// An unrelated task landing elsewhere in the lane is not actionable for
/// the failed refs — their leases are unchanged — while a moved lease, a
/// landed-but-timed-out push, and a partially landed batch all move an
/// attempted ref's tracking and earn a retry.
pub(super) fn tracking_moved_for_plan(
    lane: &GitTaskLane,
    remote: &str,
    plan: &TaskPushPlan,
) -> bool {
    let prefix = format!("{TASK_REMOTE_REF_PREFIX}{remote}/");
    let current = tracking_oid_map(lane, remote);
    plan.updates.iter().any(|update| {
        let key = update
            .tracking
            .strip_prefix(&prefix)
            .unwrap_or(update.tracking.as_str());
        current.get(key) != plan.observed_tracking.get(key)
    })
}
