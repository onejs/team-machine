use super::*;

/// Clones of one repository on the same machine share that machine's notes
/// ref; size retries above how many such clones sync at once.
pub(super) const MAX_NOTES_PUSH_ATTEMPTS: u32 = 8;

#[derive(Debug)]
pub(super) struct NotesPushReadOnly(String);

impl std::fmt::Display for NotesPushReadOnly {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for NotesPushReadOnly {}

/// The one notes sync: fetch into owned tracking, union-merge into the
/// writable ref, lease-push with bounded fetch-merge retry. Local git only
/// except the bounded network ops. Never force-updates [`NOTES_REF`] from the
/// network and never discards a note: the merge is `cat_sort_uniq` (union),
/// every ref install is guarded by its expected old, and a failure leaves
/// local and tracking for the next sync.
pub(super) fn sync_notes_for_lane(lane: &GitTaskLane, remote: &str) -> Result<Option<String>> {
    sync_notes_with_archive(lane, remote, None)
}

pub(super) fn sync_notes_with_archive(
    lane: &GitTaskLane,
    remote: &str,
    archive: Option<(&TaskRecord, BTreeMap<String, String>)>,
) -> Result<Option<String>> {
    // per-lane, never fleet-wide: one notes sync runs at a time in this repo.
    // held across fetch+merge+push so two syncs never interleave their
    // tracking reads and lease pushes on the same ref.
    let _notes_lock = lock_task_file_timeout(
        &lane_cache_dir(lane),
        "notes-sync",
        task_fetch_timeout().saturating_mul(MAX_NOTES_PUSH_ATTEMPTS * 2 + 1),
    )?;
    let (shard, tracking) = notes_shard(remote)?;
    let (local, remote_oid) = notes_oids(lane, &tracking)?;
    if archive.is_some() || notes_fetch_due(lane, remote) || local != remote_oid {
        fetch_notes_oneshot(lane, remote)?;
        mark_notes_fetch(lane, remote);
    }
    let archive = archive
        .map(|(record, source)| {
            reconcile_notes(lane, remote, &tracking)?;
            notes::complete_archive(lane, record, source)
                .map(|entries| (record.id.as_str(), entries))
        })
        .transpose()?;
    let archive = archive.as_ref().map(|(id, entries)| (*id, entries));
    if let Some((id, entries)) = archive {
        notes::append_git(lane, id, entries)?;
    }
    push_notes_converging(lane, remote, &shard, &tracking, archive)
}

/// Explicit notes sync for `repo`. Tests drive the same engine the lane sync
/// runs inline via [`sync_notes_for_lane`].
#[cfg(test)]
pub(crate) fn sync_notes(repo: &Path, remote: &str) -> Result<()> {
    let git_dir = git_common_dir_complete(repo)?;
    let lane = GitTaskLane {
        scope: TaskLaneScope::Project,
        git_dir,
        remote: Some(remote.to_string()),
    };
    sync_notes_for_lane(&lane, remote).map(|_| ())
}

/// One notes fetch round trip into owned tracking, bounded, unthrottled.
/// Shares tracking-ref parents with task fetches; contention retries inside
/// [`fetch_refspecs`] under its tracking lock.
pub(super) fn fetch_notes_oneshot(lane: &GitTaskLane, remote: &str) -> Result<()> {
    let fetch = format!("+{}", notes_fetch_refspec(remote));
    // the notes history hangs off one tracking tip; negotiating from every
    // task tracking ref made each round walk thousands of unrelated tips.
    let tip = format!("{}*", notes_tracking_ref(remote));
    fetch_refspecs(lane, remote, &[&fetch], &[&tip], "notes fetch")
}

pub(super) fn notes_fetch_due(lane: &GitTaskLane, remote: &str) -> bool {
    notes_fetch_marker_age(lane, remote).is_none_or(|age| age >= TASK_FETCH_INTERVAL)
}

pub(super) fn notes_fetch_marker_age(lane: &GitTaskLane, remote: &str) -> Option<Duration> {
    let modified = fs::metadata(notes_fetch_marker_path(lane, remote))
        .and_then(|meta| meta.modified())
        .ok()?;
    Some(
        SystemTime::now()
            .duration_since(modified)
            .unwrap_or(Duration::ZERO),
    )
}

pub(super) fn mark_notes_fetch(lane: &GitTaskLane, remote: &str) {
    let dir = lane_cache_dir(lane);
    let _ = fs::create_dir_all(&dir);
    let _ = fs::write(notes_fetch_marker_path(lane, remote), now_ms().to_string());
}

pub(super) fn notes_fetch_marker_path(lane: &GitTaskLane, remote: &str) -> PathBuf {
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
    lane_cache_dir(lane).join(format!(".fetch-notes-{safe}"))
}

pub(super) fn notes_oids(
    lane: &GitTaskLane,
    tracking: &str,
) -> Result<(Option<String>, Option<String>)> {
    let Some(out) = git_stdout(
        lane,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            NOTES_REF,
            tracking,
        ],
    )?
    else {
        return Ok((None, None));
    };
    let mut local = None;
    let mut remote = None;
    for line in out.lines() {
        if let Some((name, oid)) = line.split_once(' ') {
            if name == NOTES_REF {
                local = Some(oid.to_string());
            } else if name == tracking {
                remote = Some(oid.to_string());
            }
        }
    }
    Ok((local, remote))
}

/// returns the exact union installed locally and the remote tip it was built on.
pub(super) fn reconcile_notes(
    lane: &GitTaskLane,
    remote: &str,
    own_tracking: &str,
) -> Result<(Option<String>, Option<String>)> {
    let pattern = format!("{}*", notes_tracking_ref(remote));
    let refs = git_input(
        lane,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            &pattern,
        ],
        b"",
    )?;
    let mut own = None;
    let mut tips = BTreeSet::new();
    for (name, oid) in refs.lines().filter_map(|line| line.split_once(' ')) {
        if name == own_tracking {
            own = Some(oid);
        } else {
            tips.insert(oid);
        }
    }
    let mut unmerged = Vec::new();
    for tip in tips {
        // the previous publication already retained the archives it merged.
        if let Some(own) = own
            && notes_ancestor(lane, tip, own)?
        {
            continue;
        }
        unmerged.push(tip);
    }
    for _ in 0..MAX_NOTES_PUSH_ATTEMPTS {
        let old = rev_parse_optional(lane, NOTES_REF)?;
        let mut local = old.clone();
        for tip in own.into_iter().chain(unmerged.iter().copied()) {
            local = Some(match local {
                Some(oid) => merge_notes_tip(lane, oid, tip)?,
                None => tip.to_owned(),
            });
        }
        if let Some(oid) = local.as_deref()
            && local != old
            && !git_output(
                lane,
                &["update-ref", NOTES_REF, oid, old.as_deref().unwrap_or("")],
            )?
            .status
            .success()
        {
            continue;
        }
        return Ok((local, own.map(str::to_owned)));
    }
    bail!("notes merge did not converge")
}

fn notes_ancestor(lane: &GitTaskLane, base: &str, tip: &str) -> Result<bool> {
    Ok(base == tip
        || git_output(lane, &["merge-base", "--is-ancestor", base, tip])?
            .status
            .success())
}

fn merge_notes_tip(lane: &GitTaskLane, local: String, incoming: &str) -> Result<String> {
    if local == incoming {
        return Ok(local);
    }
    let fast_forward = if notes_ancestor(lane, incoming, &local)? {
        Some((incoming, local.as_str()))
    } else if notes_ancestor(lane, &local, incoming)? {
        Some((local.as_str(), incoming))
    } else {
        None
    };
    if let Some((old, new)) = fast_forward
        && !notes::archive_entries_removed(lane, old, new)?
    {
        return Ok(new.to_owned());
    }

    let (store, isolated) = isolated_notes_lane(lane, &local)?;
    let merge = || {
        git_input(
            &isolated,
            &[
                "notes",
                "--ref=team-machine",
                "merge",
                "-s",
                "cat_sort_uniq",
                incoming,
            ],
            b"",
        )?;
        rev_parse_optional(&isolated, NOTES_REF)?.context("notes merge produced no ref")
    };
    if fast_forward.is_none() {
        let merged = merge()?;
        if !notes::archive_entries_removed(lane, &local, &merged)?
            && !notes::archive_entries_removed(lane, incoming, &merged)?
        {
            return Ok(merged);
        }
        git_input(&isolated, &["update-ref", NOTES_REF, &local], b"")?;
    }
    // a git notes writer can commit a stale tree with the current tip as its
    // parent. merge both snapshots from an empty base to preserve their contents.
    fs::write(
        store.path().join("shallow"),
        format!("{local}\n{incoming}\n"),
    )?;
    merge()
}

/// Lease-push the notes ref, refetching and re-merging on rejection so a
/// burst of racing writers converges instead of one of them losing. A writer
/// landing mid-push stays local on this pass and rides the next attempt: the
/// push names an explicit oid, never a moving ref, so it cannot sweep a note
/// it never read.
fn isolated_notes_push_lane(
    lane: &GitTaskLane,
    remote: &str,
    local_oid: &str,
    tracking: &str,
    tracking_oid: &str,
) -> Result<(tempfile::TempDir, GitTaskLane, String)> {
    let (temporary, isolated) = isolated_notes_lane(lane, local_oid)?;
    if !tracking_oid.is_empty() {
        let set_tracking = git_output(&isolated, &["update-ref", tracking, tracking_oid])?;
        anyhow::ensure!(
            set_tracking.status.success(),
            "stage tracking notes ref for push: {}",
            String::from_utf8_lossy(&set_tracking.stderr).trim()
        );
    }
    let push_remote = git_stdout(
        lane,
        &["config", "--get", &format!("remote.{remote}.pushurl")],
    )?
    .or(git_stdout(
        lane,
        &["config", "--get", &format!("remote.{remote}.url")],
    )?)
    .filter(|url| !url.starts_with('/') && !url.contains("://") && !url.contains(':'))
    .map(|rel| {
        lane.git_dir
            .parent()
            .unwrap_or(&lane.git_dir)
            .join(rel)
            .to_string_lossy()
            .into_owned()
    })
    .unwrap_or_else(|| remote.to_string());
    Ok((temporary, isolated, push_remote))
}

fn isolated_notes_lane(
    lane: &GitTaskLane,
    local_oid: &str,
) -> Result<(tempfile::TempDir, GitTaskLane)> {
    let temporary = tempfile::tempdir().context("create isolated notes repository")?;
    fs::create_dir(temporary.path().join("refs"))?;
    fs::write(temporary.path().join("HEAD"), "ref: refs/heads/unused\n")?;
    fs::copy(lane.git_dir.join("config"), temporary.path().join("config"))?;
    std::os::unix::fs::symlink(
        lane.git_dir.join("objects"),
        temporary.path().join("objects"),
    )?;
    let isolated = GitTaskLane {
        git_dir: temporary.path().to_path_buf(),
        remote: lane.remote.clone(),
        scope: lane.scope,
    };
    git_input(&isolated, &["update-ref", NOTES_REF, local_oid], b"")?;
    Ok((temporary, isolated))
}

fn push_notes_converging(
    lane: &GitTaskLane,
    remote: &str,
    shard: &str,
    tracking: &str,
    archive: Option<(&str, &BTreeMap<String, String>)>,
) -> Result<Option<String>> {
    let mut last_error: Option<anyhow::Error> = None;
    let mut attempts = 0;
    for attempt in 1..=MAX_NOTES_PUSH_ATTEMPTS {
        attempts = attempt;
        let (local, tracking_oid) = reconcile_notes(lane, remote, tracking)?;
        if let Some((id, entries)) = archive {
            let oid = local
                .as_deref()
                .context("task archive produced no notes ref")?;
            notes::verify_archive(lane, oid, id, entries)?;
        }
        if local == tracking_oid {
            return Ok(local);
        }
        let local_oid = local.context("notes reconciliation lost its local ref")?;
        let tracking_oid = tracking_oid.unwrap_or_default();
        let lease = format!("--force-with-lease={shard}:{tracking_oid}");
        let refspec = format!("{local_oid}:{shard}");
        let (_store, isolated, push_remote) =
            isolated_notes_push_lane(lane, remote, &local_oid, tracking, &tracking_oid)?;
        let objects = lane.git_dir.join("objects");
        let output = git_output_timeout_objects(
            &isolated,
            &[
                "-c",
                "gc.auto=0",
                "-c",
                "maintenance.auto=false",
                "push",
                // the status table abbreviates every advertised ref against
                // the shared store (13s of CPU per push in one repository); a
                // rejection still prints it for the reason match below.
                "-q",
                "--no-verify",
                &push_remote,
                &lease,
                &refspec,
            ],
            TASK_GIT_NETWORK_TIMEOUT,
            Some(&objects),
        )?;
        if output.status.success() {
            advance_notes_tracking(lane, tracking, &local_oid);
            return Ok(Some(local_oid));
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let push_error = format!("notes push rejected: {}", stderr.trim());
        if stderr.contains("The key you are authenticating with has been marked as read only.") {
            return Err(NotesPushReadOnly(push_error).into());
        }
        let definite_ref_rejection = stderr.contains("(stale info)")
            || stderr.contains("(fetch first)")
            || stderr.contains("cannot lock ref")
            || stderr.contains("(non-fast-forward)");
        // a writer may have landed our exact target after advertisement when transport failed.
        let landed = !definite_ref_rejection
            && git_output_timeout(
                lane,
                &["ls-remote", "--refs", remote, shard],
                TASK_GIT_NETWORK_TIMEOUT,
            )
            .ok()
            .filter(|output| output.status.success())
            .and_then(|output| {
                String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .find_map(|line| line.split_once('\t').map(|(oid, _)| oid.to_string()))
            })
            .is_some_and(|remote_oid| remote_oid == local_oid);
        if landed {
            advance_notes_tracking(lane, tracking, &local_oid);
            return Ok(Some(local_oid));
        }
        last_error = Some(anyhow::anyhow!(push_error));
        if attempt == MAX_NOTES_PUSH_ATTEMPTS {
            break;
        }
        ref_transaction_backoff(attempt.min(4));
        if fetch_notes_oneshot(lane, remote).is_err() {
            break;
        }
        mark_notes_fetch(lane, remote);
    }
    let error = last_error.expect("notes push loop ran zero attempts");
    if attempts > 1 {
        Err(error).with_context(|| format!("notes push failed after {attempts} attempts"))
    } else {
        Err(error)
    }
}

/// A push that landed is also our newest remote observation. Advancing the
/// tracking ref makes the next push's lease precise without another fetch.
/// Best effort under git's own ref locking; the next fetch corrects a skip.
fn advance_notes_tracking(lane: &GitTaskLane, tracking: &str, oid: &str) {
    let Ok(_refs_lock) = lock_task_refs(lane, "tracking-refs") else {
        return;
    };
    let _ = git_output(lane, &["update-ref", tracking, oid]);
}
