//! cold bootstrap: an empty derived store, refolded from durable state (`plans/orez-lite-migration.md`).
//! this is the cutover mechanism: no data migration, dual-write or backfill. session records, per-session event logs, `refs/team-machine/tasks/*` and the Git checkouts are the truth, so a from-empty rebuild is the only path.
//! it only reads: no durable source is created, deleted or rewritten, so it uses read paths the live code lacks. `session::list_records_durable` (`list_records` archives records whose socket no longer answers), [`crate::session::SlugClaim::ReadOnly`] (live enrichment claims slugs in `slugs.json`) and `tasks::scan_durable` (`project_dir_for_cwd` reconciles the Git ref lane and pushes to the remote).
//! it never prunes: a prune deletes rows outside a scan's keep set, which is safe only for a complete scan (the reconcile-authority contract in [`crate::projection`]). pruning stays with the reconcile tick.
//! it reports what it did not get: a failed read and an empty class look the same, so every failure clears [`Rebuild::complete`].
//! only messages carry a persistent cursor, so the timeline fold matters most; everything else is re-upserted every 30-second tick. machines (presence), peer projects and worktrees (federated from their owner) and the retired `summarize_available` / `summarizer_status` columns are left out by design.

use super::writer::{ProjectUpsert, SyncWriter};

/// rebuild only when the persistent derived store is empty: an ordinary restart reuses its rows as the projection floor, and replaying every archive would make startup proportional to lifetime history.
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
    /// every durable source enumerated and every projection write committed. `false` means the store holds less than the durable sources: run the rebuild again, and never treat it as the store's new floor.
    pub complete: bool,
}

/// every write is an upsert keyed like the incremental path, so a second rebuild converges rather than duplicating.
pub async fn rebuild(writer: &SyncWriter, machine_id: &str) -> Rebuild {
    // a rebuild fills only the LOCAL store. without pausing the cloud lane each write would enqueue a cloud row, shipping a deep archive ahead of live sessions; the reconcile tick seeds the cloud from the live set.
    let _cloud_paused = writer.pause_cloud_lane();
    let mut complete = true;
    crate::startup_progress::publish(
        crate::startup_progress::Phase::Rehydrating,
        Some("enumerating durable sessions".into()),
    );

    // the COMPLETE durable set, exited sessions included: the reconcile tick folds exited sessions only back to `EXITED_HISTORY_RETENTION_MS`, and reusing that filter would rebuild a recent tail and call it the history.
    let mut search_complete = true;
    let sessions = read("session enumeration", &mut search_complete, || {
        let crate::session::DurableRecords {
            mut records,
            // moved sessions stay out: the record still names the source as owner while the target publishes the same id, and publishing the stale copy would wedge the writer on an ownership refusal.
            moved: _,
            unreadable,
        } = crate::session::list_records_durable()?;
        // a record that will not parse is a hole in the durable set, so the rebuild is incomplete, but not a reason to rebuild nothing.
        for (path, error) in &unreadable {
            tracing::error!(
                "cold bootstrap: skipping unreadable session record {}: {error}",
                path.display()
            );
        }
        let unreadable = unreadable.len();
        // enrichment reads each summary and event log, minutes of work on a deep archive; publish startup progress through it too.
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
    // the refold is the heaviest part of boot and runs before the listener exists, so nothing outside can see it working.
    let mut heartbeat = Heartbeat::new();
    for (index, record) in sessions.iter().enumerate() {
        if writer.write_session_upsert(record).await {
            projected_sessions += 1;
        } else {
            complete = false;
            search_complete = false;
        }
        // a new store has an empty cursor, so this refolds each session's whole event log and advances the cursor only for a tick that committed.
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

    // the exact configured repository paths, which the project picker reads; deriving projects from session history would grow the inventory from wherever an agent ran.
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

    // `git worktree list` per project, with the durable session set so each tree carries its last activity.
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

    // read each lane from its configured authority: `tasks.store: zero` from the coordinator store, cloud lanes from their local cache without resurrecting Git refs, Git-backed lanes from canonical refs + cache.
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

/// rate-limits startup progress for the per-session loops (thousands of iterations); per-project and per-task-lane loops publish unthrottled because each iteration is a Git command announced before it starts.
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

/// run one blocking durable read off the runtime. a failed read and an empty class both produce nothing, so a failure is logged, marks the rebuild incomplete and projects no rows for that class.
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
