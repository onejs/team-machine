//! Cold bootstrap: an empty derived store, refolded from durable state.
//! Slice 4 of `plans/orez-lite-migration.md`.
//!
//! **This is the cutover mechanism.** There is no data migration path and none
//! should be built: no dual-write window and no backfill-then-verify. The
//! durable sources — session records, per-session
//! event logs, `refs/team-machine/tasks/*`, and the Git checkouts themselves — are
//! the truth and are untouched by the engine swap. Slice 5 brings the SQLite
//! store up empty and runs this, so a from-empty rebuild is the only path that
//! runs at cutover and is what this module has to get right.
//!
//! Three rules the whole module is arranged around.
//!
//! **It only reads.** No durable source is created, deleted or rewritten, and
//! the test that pins it asserts every durable file is byte-identical
//! afterwards, including the slug registry. Getting there needed three read
//! paths that did not exist, because the obvious ones all write:
//!
//! - `session::list_records_durable` rather than `list_records`, which probes
//!   each live record's control socket and ARCHIVES the ones that no longer
//!   answer — moving a durable file out of the live directory as a side effect
//!   of enumerating.
//! - [`crate::session::SlugClaim::ReadOnly`] on both session enrichments.
//!   Deriving a session's title decides its slug, and the live paths claim that
//!   slug in `~/.team-machine/slugs.json`. Read-only mode resolves the alias the
//!   registry already holds instead. (`enrich_latest_summary_read_only` claimed
//!   a promoted slug despite its name; that is fixed at the source rather than
//!   worked around here.)
//! - `tasks::scan_durable` rather than `tasks::project_dir_for_cwd`, which
//!   reconciles the Git ref lane, writes the lane marker, and pushes to the
//!   configured remote. `scan_and_release_dead_claims`, which rewrites task
//!   files whose claiming session has died, is out for the same reason.
//!
//! The enrichments stay, read-only, because they are how a projected row gets
//! its title, slug, model, effort, harness session id and summary preview.
//! Dropping them would have made the rebuild read-only by making it incomplete.
//!
//! **It never prunes.** Every prune deletes the rows outside a scan's keep set,
//! which is only safe while the scan is complete — the reconcile-authority
//! contract in [`crate::projection`]. A rebuild has nothing to prune anyway
//! (the store it fills is empty), so issuing one could only ever act on a
//! partial read. Pruning stays with the reconcile tick, which is built to
//! decide whether its scan was authoritative.
//!
//! **It reports what it did not get.** A durable read that fails and a class
//! that is genuinely empty look identical from the outside, and reading the
//! first as the second is how a rebuild silently becomes an amputation. Every
//! failure clears [`Rebuild::complete`], so the caller can tell a finished
//! rebuild from one that left the store holding less than the durable sources
//! do.
//!
//! ## What a rebuild covers, and what it deliberately leaves to the next tick
//!
//! of the projected classes, only messages carry a persistent cursor, and they
//! are the only class whose loss can amputate history. everything
//! else is re-upserted from a full enumeration on every 30-second tick, so its
//! loss costs exactly one tick. that is why the timeline fold is the part of
//! this module with the most riding on it, and why three classes are absent by
//! design rather than by omission:
//!
//! - **Machines** are presence, not durable state (online, last seen, load).
//! - **Peer projects and worktrees** arrive over federation from the machine
//!   that owns them. A rebuild that invented rows for them would be guessing.
//! - **`summarize_available` / `summarizer_status`** are retired columns
//!   written as constants.

use super::writer::{ProjectUpsert, SyncWriter};

/// Rebuild only when the persistent derived store is actually empty.
///
/// An ordinary daemon restart opens the same SQLite store it served before.
/// Its rows are already the projection floor, and the incremental loops repair
/// changes made while the daemon was down. Replaying every durable archive in
/// that case adds no state and makes startup proportional to lifetime history.
pub async fn rebuild_if_empty(
    writer: &SyncWriter,
    machine_id: &str,
) -> anyhow::Result<Option<Rebuild>> {
    crate::startup_progress::publish(
        crate::startup_progress::Phase::Starting,
        Some("verifying session roster floor".into()),
    );
    writer.ensure_session_roster_floor().await?;
    crate::startup_progress::publish(
        crate::startup_progress::Phase::Starting,
        Some("checking persistent session store".into()),
    );
    if writer.local_store_has_sessions().await? {
        tracing::info!("cold bootstrap skipped: persistent session store is populated");
        return Ok(None);
    }
    Ok(Some(rebuild(writer, machine_id).await))
}

/// What one cold rebuild put into the derived store.
pub struct Rebuild {
    pub sessions: usize,
    pub timelines: usize,
    pub tasks: usize,
    pub projects: usize,
    pub worktrees: usize,
    /// Every durable session was enumerated and its search-bearing header and
    /// timeline projection committed. Project, worktree, and task failures do
    /// not make the session search corpus incomplete.
    pub search_complete: bool,
    /// Every durable source enumerated, and every projection write committed.
    ///
    /// `false` means the store holds LESS than the durable sources do. The
    /// durable sources are untouched either way, so the repair is to run the
    /// rebuild again — but a caller must not treat an incomplete rebuild as the
    /// store's new floor, because that is exactly how a failed read becomes
    /// permanent history loss.
    pub complete: bool,
}

/// Rebuild the derived store from durable state.
///
/// Safe to run against a store that already holds rows: every write is an
/// upsert keyed by the same id the incremental path uses, so a second rebuild
/// converges on the same state rather than duplicating it.
pub async fn rebuild(writer: &SyncWriter, machine_id: &str) -> Rebuild {
    // A rebuild fills the LOCAL store, and only the local store. Every write
    // below would otherwise also enqueue a cloud row, so a boot on a machine
    // with a deep archive shipped the whole archive: 2929 durable sessions
    // produced a 159MB outbox in one boot on alpha-24, and the one live session
    // its owner was reading on their phone was queued behind history for 2928
    // sessions nobody had open. The cloud is seeded from the live set instead,
    // by the reconcile tick two seconds later.
    let _cloud_paused = writer.pause_cloud_lane();
    let mut complete = true;
    crate::startup_progress::publish(
        crate::startup_progress::Phase::Rehydrating,
        Some("enumerating durable sessions".into()),
    );

    // ── sessions and their timelines ────────────────────────────────────────
    //
    // The COMPLETE durable set: every scope, exited as well as live. The
    // reconcile tick mirrors the live set and folds exited sessions only when
    // the cloud outbox is configured, and then only back to
    // `EXITED_HISTORY_RETENTION_MS`. Reusing that filter here would rebuild a
    // recent tail and call it the history.
    let mut search_complete = true;
    let sessions = read("session enumeration", &mut search_complete, || {
        let crate::session::DurableRecords {
            mut records,
            // moved sessions stay out of the projection: the record still
            // names the source as its owner while the target publishes the
            // same id as its own, and publishing the stale copy would wedge
            // the writer on an ownership refusal.
            moved: _,
            unreadable,
        } = crate::session::list_records_durable()?;
        // A record that will not parse is a hole in the durable set, so the
        // rebuild is not complete. It is not a reason to rebuild NOTHING, which
        // is what propagating the error out of here used to do: one 0-byte file
        // took every session and every timeline with it.
        for (path, error) in &unreadable {
            tracing::error!(
                "cold bootstrap: skipping unreadable session record {}: {error}",
                path.display()
            );
        }
        let unreadable = unreadable.len();
        // enrichment reads each session's summary and event log, so this is
        // already minutes of work on a machine with a deep archive — long
        // before the projection loop below that most people picture as "the
        // slow part". Publish through it too; an unobserved phase is exactly
        // as dangerous as a fixed deadline, just harder to notice.
        let total = records.len();
        let mut heartbeat = Heartbeat::new();
        for (index, record) in records.iter_mut().enumerate() {
            crate::session::enrich_latest_summary_read_only(record);
            crate::session::enrich_session_list_from_events_read_only(record);
            heartbeat.tick(|| format!("reading {}/{total} session records", index + 1));
        }
        Ok((records, unreadable))
    })
    .await
    .unwrap_or_default();
    let (sessions, unreadable_records) = sessions;
    if unreadable_records > 0 {
        search_complete = false;
    }
    complete &= search_complete;

    let mut projected_sessions = 0;
    let mut timelines = 0;
    // The refold below is the heaviest part of a boot and the one that grows
    // with the machine's history, all of it before the listener exists, so
    // nothing outside can see it working.
    let mut heartbeat = Heartbeat::new();
    for (index, record) in sessions.iter().enumerate() {
        if writer.write_session_upsert(record).await {
            projected_sessions += 1;
        } else {
            complete = false;
            search_complete = false;
        }
        // A store that was just created has an empty cursor, so this refolds
        // each session's whole event log rather than a tail, and advances the
        // cursor only for a tick that committed.
        if writer.mirror_session_timeline(record, true).await {
            timelines += 1;
        } else {
            complete = false;
            search_complete = false;
        }
        if matches!(record.state, crate::state::State::Exited) {
            writer.forget_session_mirror(&record.id).await;
        }
        heartbeat.tick(|| format!("{}/{} sessions", index + 1, sessions.len()));
    }

    // ── projects ────────────────────────────────────────────────────────────
    //
    // The exact configured repository paths, which are what the project picker
    // reads and therefore what the store has to agree with. Deriving projects
    // from session history instead would grow the inventory from wherever an
    // agent happened to run.
    let owner = machine_id.to_string();
    let projects = read("configured project inventory", &mut complete, move || {
        crate::startup_progress::publish(
            crate::startup_progress::Phase::Rehydrating,
            Some("reading configured projects".into()),
        );
        crate::projects::configured_projects_complete(Some(&owner))
    })
    .await
    .unwrap_or_default();

    let mut projected_projects = 0;
    for project in &projects {
        let landed = writer
            .write_project_upsert(ProjectUpsert {
                project_id: &project.project_id,
                color_slot: project.color_slot,
                machine_id: project.machine_id.as_deref().unwrap_or(machine_id),
                name: &project.name,
                cwd: &project.cwd,
                git_root: project.git_root.as_deref(),
                root_commit: project.root_commit.as_deref(),
                branch: project.branch.as_deref(),
                head: project.head.as_deref(),
                scope: &project.scope,
            })
            .await;
        if landed {
            projected_projects += 1;
        } else {
            complete = false;
        }
    }

    // ── worktrees ───────────────────────────────────────────────────────────
    //
    // `git worktree list` per project, with the durable session set so each
    // tree carries its last activity.
    let roots = task_lane_roots(&projects);
    let walk = projects.clone();
    let attribution = sessions.clone();
    let worktrees = read("worktree enumeration", &mut complete, move || {
        let mut out = Vec::new();
        // one `git worktree list` per project, so a machine with many
        // repositories spends real time here with nothing else to show for it.
        for (index, project) in walk.iter().enumerate() {
            crate::startup_progress::publish(
                crate::startup_progress::Phase::Rehydrating,
                Some(format!("{}/{} project worktrees", index + 1, walk.len())),
            );
            out.extend(crate::worktrees::list_for_project_complete(
                project,
                &attribution,
                false,
            )?);
        }
        Ok(out)
    })
    .await
    .unwrap_or_default();

    let mut projected_worktrees = 0;
    for worktree in &worktrees {
        if writer.write_worktree_upsert(worktree).await {
            projected_worktrees += 1;
        } else {
            complete = false;
        }
    }

    // ── tasks ───────────────────────────────────────────────────────────────
    //
    // Read each lane from its configured authority (`tasks.store: zero` from
    // the coordinator task store, cloud lanes from their local cache without
    // resurrecting Git refs, and Git-backed lanes from canonical refs + cache).
    let tasks = read("task enumeration", &mut complete, move || {
        let mut out: Vec<crate::tasks::TaskRecord> = Vec::new();
        for (index, (root, project_id)) in roots.iter().enumerate() {
            crate::startup_progress::publish(
                crate::startup_progress::Phase::Rehydrating,
                Some(format!("{}/{} task lanes", index + 1, roots.len())),
            );
            out.extend(crate::tasks::scan_durable(
                std::path::Path::new(root),
                Some(project_id),
            )?);
        }
        out.extend(crate::tasks::scan_durable_global()?);
        Ok(out)
    })
    .await
    .unwrap_or_default();

    let mut projected_tasks = 0;
    for task in &tasks {
        if writer.write_task_upsert(task, Some(machine_id)).await {
            projected_tasks += 1;
        } else {
            complete = false;
        }
    }

    let report = Rebuild {
        sessions: projected_sessions,
        timelines,
        tasks: projected_tasks,
        projects: projected_projects,
        worktrees: projected_worktrees,
        search_complete,
        complete,
    };
    tracing::info!(
        "cold bootstrap: {} sessions, {} timelines, {} projects, {} worktrees, {} tasks{}",
        report.sessions,
        report.timelines,
        report.projects,
        report.worktrees,
        report.tasks,
        if report.complete {
            ""
        } else {
            " — INCOMPLETE, the store holds less than the durable sources"
        }
    );
    report
}

/// Rate-limits startup progress for the loops that run per session. Those are
/// thousands of iterations long, so publishing on every one would turn a boot's
/// only observable signal into thousands of tiny file writes; publishing on a
/// clock keeps it to a few per second while still proving the boot is working.
/// The smaller per-project and per-task-lane loops publish unthrottled on
/// purpose: each of those iterations is a Git command that can take a long time
/// on its own, so it needs to be announced before it starts, not after.
struct Heartbeat(std::time::Instant);

impl Heartbeat {
    fn new() -> Self {
        Heartbeat(std::time::Instant::now())
    }

    fn tick(&mut self, detail: impl FnOnce() -> String) {
        if self.0.elapsed() < std::time::Duration::from_millis(250) {
            return;
        }
        crate::startup_progress::publish(
            crate::startup_progress::Phase::Rehydrating,
            Some(detail()),
        );
        self.0 = std::time::Instant::now();
    }
}

/// Each project's Git root (or its cwd when it has none), paired with its
/// project id and deduplicated: several checkouts of one repository share one
/// task lane, and scanning it twice would project every task twice.
fn task_lane_roots(projects: &[crate::projects::ProjectRecord]) -> Vec<(String, String)> {
    let mut seen = std::collections::HashSet::new();
    projects
        .iter()
        .map(|project| {
            (
                project
                    .git_root
                    .clone()
                    .unwrap_or_else(|| project.cwd.clone()),
                project.project_id.clone(),
            )
        })
        .filter(|(root, _)| seen.insert(root.clone()))
        .collect()
}

/// Run one blocking durable read off the runtime.
///
/// A read that failed and a class that is genuinely empty both produce nothing,
/// so this never lets the first pass as the second: the failure is logged, the
/// rebuild is marked incomplete, and the caller projects no rows for that class
/// rather than an empty truth.
async fn read<T: Send + 'static>(
    label: &str,
    complete: &mut bool,
    durable: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> Option<T> {
    match tokio::task::spawn_blocking(durable).await {
        Ok(Ok(value)) => Some(value),
        Ok(Err(error)) => {
            tracing::error!("cold bootstrap: {label} failed: {error:#}");
            *complete = false;
            None
        }
        Err(error) => {
            tracing::error!("cold bootstrap: {label} panicked: {error}");
            *complete = false;
            None
        }
    }
}
