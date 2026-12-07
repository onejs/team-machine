//! `tm task …`, the durable, git-friendly work unit
//! (`plans/tasks-feature.md`). In a Git project, each task is stored as a
//! markdown blob behind `refs/team-machine/tasks/<id>` during edits, and in the
//! `refs/team-machine/task-archive` tree when compacted, with a cache under the
//! Git common directory. Tasks travel through Git and never dirty the source
//! worktree.
//!
//! Writes go through `crate::tasks`, the one implementation the daemon REST
//! routes also use (DRY). Task list and show read through the local daemon.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::authorization;
use crate::cli::TaskRequest;
use crate::session;
use crate::tasks::{self, TaskPatch, TaskRecord, TaskStatus};

pub fn run(request: TaskRequest) -> Result<i32> {
    let _deadline = matches!(
        &request,
        TaskRequest::Create { .. }
            | TaskRequest::Publish { .. }
            | TaskRequest::Update { .. }
            | TaskRequest::Link { .. }
            | TaskRequest::Unlink { .. }
    )
    .then(tasks::task_write_deadline);
    match request {
        TaskRequest::WatchRecord { id, dir, claimer } => {
            super::wait::watch_task_record(&id, &dir, &claimer)
        }
        TaskRequest::Board {
            lane,
            json,
            peek,
            full,
        } => tasks::board::show(&lane, json, peek, full),
        TaskRequest::Inbox { lane, session } => tasks::board::configure_inbox(lane, session),
        TaskRequest::WatchBoard {
            lane,
            reader,
            done,
            digest_ms,
        } => tasks::board::watch(&lane, &reader, done, digest_ms),
        TaskRequest::Slots(args) => crate::task_slots::run(args),
        TaskRequest::Publish { id, json } => {
            // the daemon resolves the id the same way (project lane first,
            // then global, prefixes expanded), so send the original id.
            let cwd = std::env::current_dir().context("resolve current dir")?;
            let client = crate::commands::federated::DaemonClient::load()?;
            let mut url = reqwest::Url::parse("http://localhost/api/tasks/").expect("static URL");
            url.path_segments_mut()
                .expect("base URL")
                .pop_if_empty()
                .push(&id)
                .push("publish");
            let receipt: TaskPublishReceipt =
                client.post_json(url.path(), &caller_cwd_body(&cwd)?)?;
            if json {
                println!("{}", serde_json::to_string(&receipt)?);
            } else {
                println!("published {} to {}", receipt.id, receipt.remote);
            }
            tasks::flush_task_sync_notices();
            Ok(0)
        }
        TaskRequest::CloudImport { global } => {
            anyhow::ensure!(
                !crate::task_store::uses_local_authority()?,
                "cloud task import requires the cloud task store"
            );
            let cwd = std::env::current_dir()?;
            let (imported, kept) = tasks::import_to_cloud(&cwd, global)?;
            println!(
                "imported {imported} tasks into the cloud task store; {kept} were already there"
            );
            Ok(0)
        }
        TaskRequest::CloudExport { dir, keep_days } => {
            let (path, count) = crate::task_store::export(&dir, keep_days)?;
            println!("exported {count} tasks to {}", path.display());
            Ok(0)
        }
        TaskRequest::LocalImport { snapshot } => {
            let count = crate::task_store_local::import(snapshot.as_deref())?;
            println!("initialized the local task store with {count} exported records");
            Ok(0)
        }
        TaskRequest::CloudWrites { paused, confirm } => {
            crate::commands::cloud_spend::task_writes(paused, confirm.as_deref())
        }
        TaskRequest::ArchiveClosed => {
            let cwd = std::env::current_dir()?;
            tasks::archive_closed(&cwd)?;
            Ok(0)
        }
        TaskRequest::Create {
            title,
            body,
            status,
            assignees,
            labels,
            priority,
            placement,
            parent,
            blocked_by,
            global,
            json,
        } => create(
            title, body, status, assignees, labels, priority, placement, parent, blocked_by,
            global, json,
        ),
        TaskRequest::List {
            status,
            ready,
            blocker,
            parent,
            assignee,
            labels,
            all_projects,
            all,
            global,
            limit,
            output,
            field_marks,
        } => list(
            status,
            ready,
            blocker,
            parent,
            assignee,
            labels,
            all_projects,
            all,
            global,
            limit,
            output,
            field_marks,
        ),
        TaskRequest::Show {
            id,
            json,
            all,
            full,
            no_notes,
        } => show(id, json, all, full, no_notes),
        TaskRequest::Update {
            ids,
            title,
            status,
            owner_status,
            placement,
            slot_park,
            body,
            append,
            note,
            priority,
            assignees,
            unassign,
            labels,
            remove_labels,
            parent,
            blocked_by,
            remove_blockers,
            claim,
            release,
            session,
            json,
        } => update(
            ids,
            title,
            status,
            owner_status,
            placement,
            slot_park,
            body,
            append,
            note,
            priority,
            assignees,
            unassign,
            labels,
            remove_labels,
            parent,
            blocked_by,
            remove_blockers,
            claim,
            release,
            session,
            json,
        ),
        TaskRequest::Link {
            id,
            sessions,
            commits,
            json,
        } => link(id, sessions, commits, json),
        TaskRequest::Unlink { id, commits, json } => unlink(id, commits, json),
    }
}

#[derive(serde::Deserialize, serde::Serialize)]
struct TaskPublishReceipt {
    id: String,
    remote: String,
    published: bool,
}

/// Parse a `--priority` value: a name (none/low/med/high/urgent) or 0..4.
fn parse_priority(value: &str) -> Result<u8> {
    let v = value.trim().to_ascii_lowercase();
    Ok(match v.as_str() {
        "none" | "0" => 0,
        "low" | "1" => 1,
        "med" | "medium" | "2" => 2,
        "high" | "3" => 3,
        "urgent" | "4" => 4,
        other => bail!("invalid priority `{other}` (want none|low|med|high|urgent or 0..4)"),
    })
}

fn priority_label(priority: Option<u8>) -> &'static str {
    match priority {
        Some(0) => "none",
        Some(1) => "low",
        Some(2) => "med",
        Some(3) => "high",
        Some(4) => "urgent",
        _ => "-",
    }
}

/// Resolve the acting session for `--claim`/`--link`: an explicit id/alias,
/// else the calling agent's `$TM_SESSION`.
fn resolve_session(explicit: Option<String>) -> Result<String> {
    if let Some(id) = explicit {
        return session::resolve_id(&id);
    }
    let id = authorization::current_session()
        .context("no TM_SESSION in env — run inside a wrapped session or pass --session <id>")?;
    session::resolve_id(&id)
}

/// slots launch a series at its `effort:` label, so an unknown level is refused
/// here rather than stopping that lane's launches later.
fn check_effort_labels(labels: &[String]) -> Result<()> {
    let levels: Vec<&str> = labels
        .iter()
        .filter_map(|label| label.trim().strip_prefix("effort:"))
        .collect();
    if levels.is_empty() {
        return Ok(());
    }
    let cwd = std::env::current_dir().context("resolve current dir")?;
    let snapshot = crate::config_engine::runtime_snapshot(&cwd)?;
    let Some(engine) = snapshot
        .engine
        .as_ref()
        .filter(|e| !e.value.effort_levels.is_empty())
    else {
        return Ok(());
    };
    for level in levels {
        engine
            .value
            .validate_effort_level(level)
            .map_err(|err| anyhow::anyhow!("label `effort:{level}`: {err}"))?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn create(
    title: String,
    body: Option<String>,
    status: Option<String>,
    assignees: Vec<String>,
    labels: Vec<String>,
    priority: Option<String>,
    placement: Option<String>,
    parent: Option<String>,
    blocked_by: Vec<String>,
    global: bool,
    json: bool,
) -> Result<i32> {
    check_effort_labels(&labels)?;
    let status = status.as_deref().map(TaskStatus::parse).transpose()?;
    let priority = priority.as_deref().map(parse_priority).transpose()?;
    let cwd = std::env::current_dir().context("resolve current dir")?;
    let dir = if global {
        crate::tasks::global_tasks_dir()?
    } else {
        tasks::project_dir_for_create(&cwd, parent.as_deref())?
    };
    // a project create carries the caller's cwd the way updates and links
    // do, byte-encoded on unix when it is not utf-8; a global create sends
    // no caller directory.
    let mut request = if global {
        serde_json::json!({})
    } else {
        caller_cwd_body(&cwd)?
    };
    let id = tasks::new_task_id();
    request["request_id"] = serde_json::json!(id);
    request["global"] = serde_json::json!(global);
    request["title"] = serde_json::json!(title);
    request["body"] = serde_json::json!(body);
    request["status"] = serde_json::json!(status.map(TaskStatus::as_str));
    request["assignees"] = serde_json::json!(assignees);
    request["labels"] = serde_json::json!(labels);
    request["priority"] = serde_json::json!(priority);
    request["placement"] = serde_json::json!(placement);
    request["blocked_by"] = serde_json::json!(blocked_by);
    request["parent_id"] = serde_json::json!(parent);
    request["receipt"] = serde_json::json!(true);
    request["creator_origin"] = serde_json::json!(
        std::env::var("TM_SCHEDULED_COMMAND_ID")
            .ok()
            .filter(|id| !id.trim().is_empty())
            .map(|id| format!("schedule:{id}"))
            .unwrap_or_else(|| "command:tm task create".to_string())
    );
    let response: LinkResponse = crate::commands::federated::DaemonClient::load()?
        .post_json_idempotent("/api/tasks", &request)
        .map_err(|error| {
            if super::federated::daemon_rejected_before_write(&error) {
                error.context("nothing was created")
            } else {
                error.context(format!(
                    "task create request {id} is unconfirmed; check `tm task show {id}` before retrying"
                ))
            }
        })?;
    let (response, publication) = match response {
        LinkResponse::Receipt { task, publication } => (task, Some(publication)),
        // a daemon that predates receipts ignores the opt-in
        LinkResponse::Legacy(task) => (task, None),
    };
    let mut record = response.record;
    record.body = response.body;
    if json {
        println!("{}", serde_json::to_string_pretty(&record.to_json()?)?);
    } else {
        println!("created {} — {}", record.id, record.title);
    }
    // the lane is already resolved locally, so an unknown or missing receipt
    // reads its refs there as before.
    if publication_pending(publication.as_ref(), || {
        tasks::task_publication_pending(&dir, &record.id)
    }) {
        print_queued_note(&record.id);
    }
    // Own output first: sync notices (other tasks' push/fetch trouble) flush
    // to stderr only after the `created` line above.
    tasks::flush_task_sync_notices();
    Ok(0)
}

/// one lane `tm task list` reads.
#[derive(Clone)]
enum ListRead {
    /// the current directory's project, read the way a command reads its own lane.
    Current(PathBuf, String),
    /// a configured project's lane.
    Other(PathBuf, crate::projects::ProjectRecord),
    Global(PathBuf),
}

impl ListRead {
    fn label(&self) -> String {
        match self {
            ListRead::Current(cwd, _) => cwd.display().to_string(),
            ListRead::Other(dir, _) | ListRead::Global(dir) => dir.display().to_string(),
        }
    }

    /// the lane's directory and the tasks `filter` keeps.
    fn records(&self, filter: &tasks::TaskFilter) -> Result<(PathBuf, Vec<TaskRecord>)> {
        match self {
            ListRead::Current(cwd, project_id) => {
                tasks::project_records_for_read(cwd, Some(project_id), filter)
            }
            ListRead::Other(dir, project) => {
                Ok((dir.clone(), project_lane_records(project, filter)?))
            }
            ListRead::Global(dir) => Ok((
                dir.clone(),
                tasks::scan_complete_matching(dir, None, filter)?,
            )),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn list(
    status: Option<String>,
    ready: bool,
    blocker: Option<String>,
    parent: Option<String>,
    assignee: Option<String>,
    labels: Vec<String>,
    all_projects: bool,
    all: bool,
    global: bool,
    limit: Option<usize>,
    output: crate::cli::TaskListOutput,
    field_marks: bool,
) -> Result<i32> {
    let filter = tasks::TaskFilter {
        status: status.as_deref().map(TaskStatus::parse).transpose()?,
        include_terminal: all,
        assignees: assignee.into_iter().collect(),
        labels,
        parent_ids: parent.into_iter().collect(),
        bodies: output == crate::cli::TaskListOutput::JsonWithBodies,
        ..tasks::TaskFilter::everything()
    };
    let cwd = if global {
        PathBuf::new()
    } else {
        std::env::current_dir()?
    };
    let mut url = reqwest::Url::parse("http://localhost/api/tasks").expect("static URL");
    {
        let mut query = url.query_pairs_mut();
        if let Some(cwd) = cwd.to_str() {
            query.append_pair("cwd", cwd);
        } else {
            #[cfg(unix)]
            {
                use base64::Engine as _;
                use std::os::unix::ffi::OsStrExt;
                query.append_pair(
                    "cwd_bytes",
                    &base64::engine::general_purpose::URL_SAFE_NO_PAD
                        .encode(cwd.as_os_str().as_bytes()),
                );
            }
            #[cfg(not(unix))]
            bail!("current directory is not valid UTF-8");
        }
        query.append_pair("all_projects", &all_projects.to_string());
        query.append_pair("all", &all.to_string());
        query.append_pair("global", &global.to_string());
        query.append_pair("bodies", &filter.bodies.to_string());
        query.append_pair("field_marks", &field_marks.to_string());
        query.append_pair(
            "other_project_count",
            &(output == crate::cli::TaskListOutput::Text && (global || !all_projects)).to_string(),
        );
        query.append_pair("labels", &serde_json::to_string(&filter.labels)?);
        if let Some(status) = filter.status {
            query.append_pair("status", status.as_str());
        }
        if let Some(assignee) = filter.assignees.first() {
            query.append_pair("assignee", assignee);
        }
        if let Some(parent) = filter.parent_ids.first() {
            query.append_pair("parent_id", parent);
        }
    }
    let path = format!("{}?{}", url.path(), url.query().expect("task query"));
    if output != crate::cli::TaskListOutput::Text {
        let mut listing = request_task_list::<serde_json::Value>(&path)?;
        // a partial listing must never print an array: `[]` reads as an empty
        // queue to a caller that ignores stderr. stdout stays empty and the
        // exit code says the answer is incomplete.
        if listing.partial {
            return Ok(1);
        }
        listing.tasks.retain(|task| {
            (!ready || task["status"] == "open")
                && blocker.as_ref().is_none_or(|id| {
                    task["blocked_by"]
                        .as_array()
                        .is_some_and(|edges| edges.iter().any(|edge| edge.as_str() == Some(id)))
                })
        });
        if let Some(limit) = limit.filter(|limit| *limit > 0) {
            listing.tasks.truncate(limit);
        }
        println!("{}", serde_json::to_string_pretty(&listing.tasks)?);
        emit_freshness(&listing.freshness);
        tasks::flush_task_sync_notices();
        return Ok(0);
    }
    let mut listing = request_task_list::<ListTask>(&path)?;
    listing.tasks.retain(|task| {
        (!ready || task.status == TaskStatus::Open)
            && blocker
                .as_ref()
                .is_none_or(|id| task.blocked_by.contains(id))
    });
    let tasks = &listing.tasks;
    let partial = listing.partial;
    if global {
        println!("task lane: global");
    } else if all_projects {
        println!("task lanes: current + configured projects + global");
    } else {
        println!("task lanes: current project + global (other projects are not searched)");
    }
    if tasks.is_empty() {
        println!("no tasks");
        // --global reads as "everywhere" but is the global lane only;
        // say where matching project tasks are instead of a bare empty list.
        if let Some(elsewhere) = listing.other_project_count
            && elsewhere > 0
        {
            println!("{elsewhere} matching in other project lanes; add --all-projects");
        }
        emit_freshness(&listing.freshness);
        tasks::flush_task_sync_notices();
        return Ok(i32::from(partial));
    }
    let total = tasks.len();
    let shown = match limit.unwrap_or(30) {
        0 => total,
        limit => total.min(limit),
    };
    let ended = ended_holders(&tasks[..shown]);
    for t in &tasks[..shown] {
        let claim = t
            .claimed_by
            .as_deref()
            .map(|c| format!(" @{c}"))
            .unwrap_or_default();
        let project = if all_projects {
            format!(" [{}]", t.project.as_deref().unwrap_or("global"))
        } else {
            String::new()
        };
        let gone = task_ended_holders(t, &ended);
        let gone = if gone.is_empty() {
            String::new()
        } else {
            format!(" [ended: {}]", gone.join(", "))
        };
        println!(
            "{:<20} {:<12} {:<7} {}{}{}{}",
            t.id,
            t.status.as_str(),
            priority_label(t.priority),
            t.title,
            claim,
            gone,
            project
        );
    }
    if shown < total {
        let mut by_status = std::collections::BTreeMap::new();
        for t in tasks {
            *by_status.entry(t.status.as_str()).or_insert(0usize) += 1;
        }
        let counts: Vec<String> = by_status
            .iter()
            .map(|(status, count)| format!("{count} {status}"))
            .collect();
        println!(
            "showing the {shown} most recently updated of {total} tasks ({}); -n 0 for every task, --status/--label/--assignee to narrow, or pipe to sed -n",
            counts.join(", ")
        );
    }
    emit_freshness(&listing.freshness);
    tasks::flush_task_sync_notices();
    Ok(i32::from(partial))
}

#[derive(serde::Deserialize)]
struct ListTask {
    id: String,
    title: String,
    status: TaskStatus,
    priority: Option<u8>,
    project: Option<String>,
    claimed_by: Option<String>,
    #[serde(default)]
    assignees: Vec<String>,
    #[serde(default)]
    blocked_by: Vec<String>,
}

#[derive(serde::Deserialize)]
struct ListResponse<T = serde_json::Value> {
    tasks: Vec<T>,
    directories: Vec<PathBuf>,
    other_project_count: Option<usize>,
    partial: bool,
    errors: Vec<ListError>,
    freshness: Vec<ListFreshness>,
}

fn request_task_list<T: serde::de::DeserializeOwned + Send>(path: &str) -> Result<ListResponse<T>> {
    let listing: ListResponse<T> = std::thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::channel();
        scope.spawn(move || {
            let result = crate::commands::federated::DaemonClient::load()
                .and_then(|client| client.get_json(path));
            let _ = tx.send(result);
        });
        let started = Instant::now();
        let mut interval = LANE_READ_NOTE_AFTER;
        loop {
            match rx.recv_timeout(interval) {
                Ok(result) => break result,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    eprintln!(
                        "Team Machine: waiting for daemon task list after {}s; the daemon or a task lane may be slow",
                        started.elapsed().as_secs()
                    );
                    interval = LANE_READ_NOTE_AFTER * 3;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    break Err(anyhow::anyhow!("daemon task list request failed"));
                }
            }
        }
    })?;
    for error in &listing.errors {
        eprintln!(
            "Team Machine: task lane {} unavailable: {}; listing the other lanes",
            error.lane, error.reason
        );
    }
    for dir in &listing.directories {
        tasks::note_sync_dir(dir);
    }
    Ok(listing)
}

#[derive(serde::Deserialize)]
struct ListError {
    lane: String,
    reason: String,
}

#[derive(serde::Deserialize)]
struct ListFreshness {
    directory: PathBuf,
    note: String,
}

/// The ordered lane reads used by the daemon list endpoint.
pub(crate) struct TaskListing {
    pub tasks: Vec<TaskRecord>,
    pub dirs: Vec<PathBuf>,
    pub errors: Vec<(String, String)>,
}

pub(crate) fn count_other_project_tasks(
    dirs: &[PathBuf],
    filter: tasks::TaskFilter,
) -> Result<usize> {
    let others = tasks::configured_project_lanes()?
        .into_iter()
        .filter(|(dir, _)| !dirs.contains(dir))
        .collect();
    Ok(read_lanes_bounded(
        others,
        filter,
        tasks::lane_read_deadline(),
        |(dir, _), filter| Ok(tasks::count_matching(dir, filter)),
    )
    .into_iter()
    .filter_map(|(_, count)| count.ok())
    .sum())
}

pub(crate) fn read_task_list(
    cwd: &Path,
    all_projects: bool,
    global: bool,
    filter: tasks::TaskFilter,
) -> Result<TaskListing> {
    let reads = list_reads(cwd, all_projects, global)?;
    // a blocked or open status is derived from blockers below, so the lanes
    // only drop what that derivation cannot change. every other lane task stays
    // in its parse cache instead of being copied for each listing.
    let candidates = tasks::TaskFilter {
        status: filter
            .status
            .filter(|status| !matches!(status, TaskStatus::Open | TaskStatus::Blocked)),
        ..filter.clone()
    };
    let (mut tasks, dirs, mut errors) = read_listing_lanes(&reads, candidates.clone());
    // each lane filtered with `candidates` before `merge_copies`, so a stale
    // copy in one lane can survive while a newer closed or relabeled copy in
    // another lane was dropped. re-read those candidate ids unfiltered across
    // the same lanes so `merge_copies` folds every copy before `filter.keep`.
    if reads.len() >= 2 && !tasks.is_empty() && !candidates.keeps_everything() {
        let ids: std::collections::BTreeSet<String> =
            tasks.iter().map(|task| task.id.clone()).collect();
        let lookup = tasks::TaskFilter {
            bodies: filter.bodies,
            ids: Some(std::sync::Arc::new(ids)),
            ..tasks::TaskFilter::everything()
        };
        let (merged, _, lookup_errors) = read_listing_lanes(&reads, lookup);
        tasks = merged;
        for error in lookup_errors {
            if !errors.iter().any(|(lane, _)| *lane == error.0) {
                errors.push(error);
            }
        }
    }
    let known: std::collections::HashSet<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
    let outside: std::collections::BTreeSet<String> = tasks
        .iter()
        .filter(|task| !task.status.is_terminal())
        .flat_map(|task| task.blockers())
        .filter(|id| !known.contains(id.as_str()))
        .collect();
    let mut terminal = std::collections::BTreeSet::new();
    if !outside.is_empty() {
        let lookup = tasks::TaskFilter {
            bodies: false,
            ids: Some(std::sync::Arc::new(outside)),
            ..tasks::TaskFilter::everything()
        };
        let (blockers, _, lookup_errors) = read_listing_lanes(&reads, lookup);
        terminal.extend(
            blockers
                .into_iter()
                .filter(|task| task.status.is_terminal())
                .map(|task| task.id),
        );
        for error in lookup_errors {
            if !errors.iter().any(|(lane, _)| *lane == error.0) {
                errors.push(error);
            }
        }
    }
    tasks::dependency_statuses_with(&mut tasks, &terminal);
    tasks.retain(|task| filter.keep(task));
    tasks.sort_by(|a, b| {
        a.queue_cmp(b)
            .then(b.updated_at.cmp(&a.updated_at))
            .then(a.id.cmp(&b.id))
    });

    Ok(TaskListing {
        tasks,
        dirs,
        errors,
    })
}

type ListingLanes = (Vec<TaskRecord>, Vec<PathBuf>, Vec<(String, String)>);

fn read_listing_lanes(reads: &[ListRead], filter: tasks::TaskFilter) -> ListingLanes {
    let read = read_lanes_bounded(
        reads.to_vec(),
        filter,
        tasks::lane_read_deadline(),
        |read, filter| read.records(filter),
    );
    let mut tasks: Vec<TaskRecord> = Vec::new();
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut errors = Vec::new();
    for (label, result) in read {
        let (dir, records) = match result {
            Ok(read) => read,
            Err(reason) => {
                errors.push((label, reason));
                continue;
            }
        };
        if dirs.contains(&dir) {
            continue;
        }
        tasks.extend(records);
        dirs.push(dir);
    }
    (tasks::merge_copies(tasks), dirs, errors)
}

fn list_reads(cwd: &Path, all_projects: bool, global: bool) -> Result<Vec<ListRead>> {
    // every lane read goes through one parallel pass, so the command costs its
    // slowest lane and any lane that lingers is named on stderr.
    let mut reads: Vec<ListRead> = Vec::new();
    if !global {
        let current = crate::projects::ProjectRecord::derive(cwd, None);
        let mut seen = vec![tasks::project_cache_dir_for_root(Path::new(
            current.git_root.as_deref().unwrap_or(&current.cwd),
        ))];
        reads.push(ListRead::Current(cwd.to_path_buf(), current.project_id));
        if all_projects {
            for project in crate::projects::configured_projects_present(None)? {
                let root = Path::new(project.git_root.as_deref().unwrap_or(&project.cwd));
                let dir = tasks::project_cache_dir_for_root(root);
                if seen.contains(&dir) {
                    continue;
                }
                seen.push(dir.clone());
                reads.push(ListRead::Other(dir, project));
            }
        }
    }
    let global_dir = crate::tasks::global_tasks_dir()?;
    reads.push(ListRead::Global(global_dir));
    Ok(reads)
}

struct DependencyLane {
    records: Vec<std::sync::Arc<TaskRecord>>,
    project: Option<String>,
    by_id: std::collections::HashMap<String, Vec<usize>>,
    reverse: std::collections::HashMap<String, Vec<usize>>,
}

impl DependencyLane {
    fn new(records: Vec<std::sync::Arc<TaskRecord>>, project: Option<String>) -> Self {
        let mut by_id = std::collections::HashMap::<String, Vec<usize>>::new();
        let mut reverse = std::collections::HashMap::<String, Vec<usize>>::new();
        for (index, record) in records.iter().enumerate() {
            by_id.entry(record.id.clone()).or_default().push(index);
            for blocker in record.blockers() {
                reverse.entry(blocker).or_default().push(index);
            }
        }
        Self {
            records,
            project,
            by_id,
            reverse,
        }
    }
}

impl ListRead {
    fn dependency_lane(
        &self,
        filter: &tasks::TaskFilter,
    ) -> Result<(PathBuf, std::sync::Arc<DependencyLane>)> {
        type Snapshot = Option<(tasks::DependencyLaneStamp, std::sync::Arc<DependencyLane>)>;
        type Cache = std::collections::HashMap<
            (u8, PathBuf, String),
            std::sync::Arc<std::sync::Mutex<Snapshot>>,
        >;
        static CACHE: std::sync::OnceLock<std::sync::Mutex<Cache>> = std::sync::OnceLock::new();
        // keyed by the lane, not the caller's directory: every worktree of a
        // project reads the same lane and must share one snapshot of it.
        let (key, dir, git_root) = match self {
            ListRead::Current(cwd, project) => {
                let (dir, git) = tasks::project_read_dir(cwd);
                (
                    (0, dir.clone(), project.clone()),
                    dir,
                    git.then_some(cwd.as_path()),
                )
            }
            ListRead::Other(dir, project) => (
                (1, dir.clone(), project.project_id.clone()),
                dir.clone(),
                project.git_root.as_deref().map(Path::new),
            ),
            ListRead::Global(dir) => ((2, dir.clone(), String::new()), dir.clone(), None),
        };
        let slot = {
            let mut cache = CACHE
                .get_or_init(Default::default)
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if cache.len() >= 64 && !cache.contains_key(&key) {
                cache.clear();
            }
            cache.entry(key).or_default().clone()
        };
        // serialize cold reads of the same lane so a burst shares one rebuild.
        let mut cached = slot.lock().unwrap_or_else(|e| e.into_inner());
        let stamp = tasks::dependency_lane_stamp(&dir, git_root);
        if let Some((seen, snapshot)) = cached.as_ref()
            && stamp.as_ref() == Some(seen)
        {
            return Ok((dir, snapshot.clone()));
        }
        let project = match self {
            ListRead::Current(_, project) => Some(project.clone()),
            ListRead::Other(_, project) => Some(project.project_id.clone()),
            ListRead::Global(_) => None,
        };
        let (actual_dir, records) = if stamp
            .as_ref()
            .is_some_and(tasks::DependencyLaneStamp::reads_cloud_cache)
            || git_root.is_none()
        {
            let records = tasks::scan_complete_shared(&dir, filter)?;
            (dir, records)
        } else {
            let (dir, records) = self.records(filter)?;
            (dir, records.into_iter().map(std::sync::Arc::new).collect())
        };
        let snapshot = std::sync::Arc::new(DependencyLane::new(records, project));
        *cached = stamp.map(|stamp| (stamp, snapshot.clone()));
        Ok((actual_dir, snapshot))
    }
}

pub(crate) fn read_task_dependencies(cwd: &Path, record: &TaskRecord) -> Result<Vec<TaskRecord>> {
    let reads = list_reads(cwd, true, false)?;
    let filter = tasks::TaskFilter {
        bodies: false,
        ..tasks::TaskFilter::everything()
    };
    let reads = read_lanes_bounded(
        reads,
        filter,
        tasks::lane_read_deadline(),
        |read, filter| read.dependency_lane(filter),
    );
    let mut lanes = Vec::new();
    let mut dirs = Vec::new();
    let mut errors = Vec::new();
    for (label, result) in reads {
        match result {
            Ok((dir, lane)) if !dirs.contains(&dir) => {
                dirs.push(dir);
                lanes.push(lane);
            }
            Ok(_) => {}
            Err(reason) => errors.push(format!("{label}: {reason}")),
        }
    }
    anyhow::ensure!(
        errors.is_empty(),
        "task dependency snapshot is incomplete: {}",
        errors.join("; ")
    );
    Ok(select_task_dependencies(&lanes, record))
}

fn select_task_dependencies(
    lanes: &[std::sync::Arc<DependencyLane>],
    record: &TaskRecord,
) -> Vec<TaskRecord> {
    let mut wanted: std::collections::BTreeSet<String> = record.blockers().into_iter().collect();
    wanted.insert(record.id.clone());
    for lane in lanes {
        if let Some(indices) = lane.reverse.get(&record.id) {
            wanted.extend(indices.iter().map(|&i| lane.records[i].id.clone()));
        }
    }
    let mut status_inputs = wanted.clone();
    for lane in lanes {
        for id in &wanted {
            if let Some(indices) = lane.by_id.get(id) {
                for &index in indices {
                    status_inputs.extend(lane.records[index].blockers());
                }
            }
        }
    }
    let mut records = Vec::new();
    for lane in lanes {
        let mut indices: Vec<usize> = status_inputs
            .iter()
            .filter_map(|id| lane.by_id.get(id))
            .flatten()
            .copied()
            .collect();
        indices.sort_unstable();
        records.extend(indices.into_iter().map(|i| {
            let mut record = TaskRecord::clone(&lane.records[i]);
            if lane.project.is_some() {
                record.project.clone_from(&lane.project);
            }
            record
        }));
    }
    let mut records = tasks::merge_copies(records);
    tasks::dependency_statuses(&mut records);
    records.retain(|task| wanted.contains(&task.id));
    records.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
    records
}

/// a configured project's tasks `filter` keeps, from canonical refs merged
/// with its cache, read-only; a wiped or never-run cache must not read as
/// absent tasks. a Git lane answers a filtered read from its read index.
fn project_lane_records(
    project: &crate::projects::ProjectRecord,
    filter: &tasks::TaskFilter,
) -> Result<Vec<TaskRecord>> {
    let root = Path::new(project.git_root.as_deref().unwrap_or(&project.cwd));
    if project.git_root.is_some() {
        tasks::scan_durable_matching(root, Some(&project.project_id), filter)
    } else {
        tasks::scan_complete_matching(
            &tasks::project_cache_dir_for_root(root),
            Some(&project.project_id),
            filter,
        )
    }
}

/// one place assignments live: the global store or a project's task lane.
#[derive(Clone)]
enum TaskLane {
    Global(PathBuf),
    Project(crate::projects::ProjectRecord),
}

impl TaskLane {
    fn dir(&self) -> PathBuf {
        match self {
            TaskLane::Global(dir) => dir.clone(),
            TaskLane::Project(project) => tasks::project_cache_dir_for_root(Path::new(
                project.git_root.as_deref().unwrap_or(&project.cwd),
            )),
        }
    }

    /// this lane's copies of the named tasks, whatever their state.
    fn records_with_ids(
        &self,
        ids: &std::collections::BTreeSet<String>,
    ) -> Result<Vec<TaskRecord>> {
        match self {
            TaskLane::Project(project) if project.git_root.is_some() => {
                let root = Path::new(project.git_root.as_deref().unwrap_or(&project.cwd));
                tasks::scan_durable_ids(root, Some(&project.project_id), ids)
            }
            _ => self.records_matching(&tasks::TaskFilter {
                ids: Some(std::sync::Arc::new(ids.clone())),
                ..tasks::TaskFilter::everything()
            }),
        }
    }

    fn records_matching(&self, filter: &tasks::TaskFilter) -> Result<Vec<TaskRecord>> {
        match self {
            TaskLane::Global(dir) => tasks::scan_complete_matching(dir, None, filter),
            TaskLane::Project(project) => project_lane_records(project, filter),
        }
    }
}

/// every configured lane plus a worker's launch project, each once.
fn task_lanes(cwd: &Path, tolerate_unreadable: bool) -> Result<Vec<TaskLane>> {
    let global = crate::tasks::global_tasks_dir()?;
    let own = crate::projects::ProjectRecord::derive(cwd, None);
    // skipping an unreadable project is only for other projects: when Git
    // rejects the checkout the session sits in, its own lane would read as an
    // empty cache and hide the tasks it holds.
    if tolerate_unreadable && own.git_root.is_none() && crate::scope::in_git_project(cwd) {
        anyhow::bail!(
            "git rejected the checkout {} this session works in, so its tasks cannot be read; fix git there (ownership, safe.directory, mount) and finish again; nothing was finished",
            cwd.display()
        );
    }
    let mut projects = vec![own];
    projects.extend(if tolerate_unreadable {
        crate::projects::configured_projects_reachable(None)?
    } else {
        crate::projects::configured_projects_present(None)?
    });
    let mut seen = std::collections::BTreeSet::from([global.clone()]);
    let mut lanes = vec![TaskLane::Global(global)];
    for project in projects {
        let lane = TaskLane::Project(project);
        if seen.insert(lane.dir()) {
            lanes.push(lane);
        }
    }
    Ok(lanes)
}

/// open tasks claimed by or assigned to any of `holders` (ids or slugs), across
/// every lane a session in `cwd` reads. an unreadable project is skipped.
pub(crate) fn open_tasks_held_by_any(holders: Vec<String>, cwd: &Path) -> Result<Vec<TaskRecord>> {
    open_tasks_held_by_in(
        &tasks::TaskFilter {
            include_terminal: false,
            assignees: holders,
            bodies: false,
            ..tasks::TaskFilter::everything()
        },
        &task_lanes(cwd, true)?,
        true,
        0,
        Duration::ZERO,
        |_| true,
        || {},
    )
}

/// open work still held at finish, or whose last claim was released by this
/// session. an outstanding claim gets the settle window to clear.
pub(crate) fn open_tasks_for_finish(
    record: &crate::session::SessionRecord,
    check_steps: bool,
) -> Result<Vec<TaskRecord>> {
    let lanes = task_lanes(Path::new(&record.cwd), true)?;
    // a series keeps its slug assignment and session history when its lease is released.
    let holds = held_tasks_filter(&record.id, check_steps);
    let mut candidates = holds.clone();
    candidates.released_by = Some(record.id.clone());
    let slot_slug = record
        .slug
        .as_deref()
        .filter(|_| check_steps && record.parent_id.is_some());
    if let Some(slug) = slot_slug {
        candidates.assignees.push(slug.to_owned());
    }
    let mut held = open_tasks_held_by_in(
        &candidates,
        &lanes,
        true,
        HELD_SETTLE_ATTEMPTS,
        HELD_SETTLE_INTERVAL,
        |task| !task.status.is_terminal() && task.claimed_by.as_deref() == Some(record.id.as_str()),
        || {},
    )?;
    if check_steps {
        check_finish_steps(record, &lanes, &held, slot_slug)?;
    }
    held.retain(|task| {
        !task.status.is_terminal()
            && (holds.keep(task) || tasks::released_claim_of(task, &record.id))
    });
    Ok(held)
}

fn check_finish_steps(
    record: &crate::session::SessionRecord,
    lanes: &[TaskLane],
    held: &[TaskRecord],
    slot_slug: Option<&str>,
) -> Result<()> {
    let parent_ids: Vec<String> = held
        .iter()
        .filter(|task| {
            task.status != TaskStatus::Canceled
                && match task.claimed_by.as_deref() {
                    Some(holder) => holder == record.id.as_str(),
                    None => slot_slug.is_some_and(|slug| {
                        task.assignees.as_slice() == [slug] && task.sessions.contains(&record.id)
                    }),
                }
        })
        .map(|task| task.id.clone())
        .collect();
    if parent_ids.is_empty() {
        return Ok(());
    }
    let children = tasks::TaskFilter {
        parent_ids,
        bodies: false,
        ..tasks::TaskFilter::everything()
    };
    let copies = read_held_lanes(
        lanes,
        true,
        &children,
        tasks::lane_read_deadline(),
        TaskLane::records_matching,
    )?;
    let mut steps = tasks::merge_copies(copies.into_iter().flatten());
    let blockers: std::collections::BTreeSet<_> = steps
        .iter()
        .filter(|task| !task.status.is_terminal())
        .flat_map(TaskRecord::blockers)
        .collect();
    if !blockers.is_empty() {
        let terminal = reread_held(lanes, true, &tasks::TaskFilter::everything(), &blockers)?
            .into_iter()
            .filter(|task| task.status.is_terminal())
            .map(|task| task.id)
            .collect();
        tasks::dependency_statuses_with(&mut steps, &terminal);
    }
    let remaining: Vec<_> = steps
        .iter()
        .filter(|task| {
            matches!(task.status, TaskStatus::Open | TaskStatus::InProgress)
                && task
                    .claimed_by
                    .as_ref()
                    .is_none_or(|holder| holder == &record.id)
                && (task.assignees.is_empty()
                    || task.assignees.iter().any(|assignee| {
                        assignee == &record.id || Some(assignee) == record.slug.as_ref()
                    }))
        })
        .map(|task| format!("  {}  {}", task.id, task.title))
        .collect();
    anyhow::ensure!(
        remaining.is_empty(),
        "open child steps remain on your work:\n{}\nClaim and complete these steps, then run `tm finish` again. Nothing was finished.",
        remaining.join("\n")
    );
    Ok(())
}

fn held_tasks_filter(session: &str, include_terminal: bool) -> tasks::TaskFilter {
    tasks::TaskFilter {
        include_terminal,
        assignees: vec![session.to_string()],
        ..tasks::TaskFilter::everything()
    }
}

/// how many times the finish guard re-reads still-held tasks before refusing:
/// a concurrent local release lands in the cache mid-scan, so the first pass
/// can be stale (t-mvpku1h7-1c170).
const HELD_SETTLE_ATTEMPTS: u32 = 4;

/// pause between settle re-reads, bounding the extra wait on a genuine hold.
const HELD_SETTLE_INTERVAL: Duration = Duration::from_secs(1);

fn open_tasks_held_by_in(
    holds: &tasks::TaskFilter,
    lanes: &[TaskLane],
    tolerate_unreadable: bool,
    settle_attempts: u32,
    settle_interval: Duration,
    refuses: impl Fn(&TaskRecord) -> bool,
    mut on_settle_pass: impl FnMut(),
) -> Result<Vec<TaskRecord>> {
    let held = read_held_lanes(
        lanes,
        tolerate_unreadable,
        holds,
        tasks::lane_read_deadline(),
        TaskLane::records_matching,
    )?;
    let held: Vec<TaskRecord> = held.into_iter().flatten().collect();
    if held.is_empty() {
        return Ok(held);
    }
    // a lane's copy of a task can trail the release the session recorded in
    // another lane's copy (a peer launch materializes the spawner's task in
    // the worker's project, and each copy then takes its own writes). a task
    // is held only when its copies, folded together, still hold it.
    let mut held = if lanes.len() < 2 {
        held
    } else {
        let ids: std::collections::BTreeSet<String> =
            held.iter().map(|task| task.id.clone()).collect();
        reread_held(lanes, tolerate_unreadable, holds, &ids)?
    };
    // a concurrent local release lands in the cache while finish scans, so a
    // still-held id is re-read before it refuses: only a hold that survives
    // the window is real.
    for _ in 0..settle_attempts {
        if !held.iter().any(&refuses) {
            return Ok(held);
        }
        on_settle_pass();
        std::thread::sleep(settle_interval);
        let ids: std::collections::BTreeSet<String> =
            held.iter().map(|task| task.id.clone()).collect();
        held = reread_held(lanes, tolerate_unreadable, holds, &ids)?;
    }
    Ok(held)
}

/// re-read the named tasks in every lane and keep the ones still held: the
/// copies are folded again, so a release that landed since the last read
/// clears the hold instead of refusing on it.
fn reread_held(
    lanes: &[TaskLane],
    tolerate_unreadable: bool,
    holds: &tasks::TaskFilter,
    ids: &std::collections::BTreeSet<String>,
) -> Result<Vec<TaskRecord>> {
    let ids = std::sync::Arc::new(ids.clone());
    let copies = read_held_lanes(
        lanes,
        tolerate_unreadable,
        holds,
        tasks::lane_read_deadline(),
        move |lane, _| lane.records_with_ids(&ids),
    )?;
    Ok(tasks::merge_copies(copies.into_iter().flatten())
        .into_iter()
        .filter(|task| holds.keep(task))
        .collect())
}

/// how long a lane read runs before a note names the lanes still being read.
const LANE_READ_NOTE_AFTER: Duration = Duration::from_secs(3);

impl LaneLabel for TaskLane {
    fn lane_label(&self) -> String {
        self.dir().display().to_string()
    }
}

/// read every lane for the finish guard. a finishing session reads each
/// configured project, and one project whose Git is slow or wedged (for example, when it has
/// thousands of packs) held every other session's finish for minutes
/// and then failed it. a bounded read waits [`tasks::lane_read_deadline`] per lane
/// and refuses unknown ownership; a strict read waits for every lane.
fn read_held_lanes<T: Send + 'static>(
    lanes: &[TaskLane],
    tolerate_unreadable: bool,
    holds: &tasks::TaskFilter,
    deadline: Duration,
    read: impl Fn(&TaskLane, &tasks::TaskFilter) -> Result<Vec<T>> + Send + Sync + 'static,
) -> Result<Vec<Vec<T>>> {
    if !tolerate_unreadable {
        return read_lanes_in_parallel(lanes, TaskLane::lane_label, |lane| read(lane, holds));
    }
    let mut out = Vec::new();
    for (label, result) in read_lanes_bounded(lanes.to_vec(), holds.clone(), deadline, read) {
        out.push(result.map_err(|reason| {
            anyhow::anyhow!(
                "cannot establish task ownership from lane {label}: {reason}; nothing was finished"
            )
        })?);
    }
    Ok(out)
}

/// something a bounded lane read can name in a note.
trait LaneLabel {
    fn lane_label(&self) -> String;
}

impl LaneLabel for ListRead {
    fn lane_label(&self) -> String {
        self.label()
    }
}

impl LaneLabel for (PathBuf, Option<String>) {
    fn lane_label(&self) -> String {
        self.0.display().to_string()
    }
}

/// read every lane at once on detached threads, results in lane order. a lane that
/// misses the deadline (a dead volume, a hung git) returns an error naming the
/// wait instead of holding the whole listing; its thread is abandoned and ends
/// with the process. reads take no lane-sync lock.
fn read_lanes_bounded<I, T, F>(
    items: Vec<I>,
    filter: tasks::TaskFilter,
    deadline: Duration,
    read: F,
) -> Vec<(String, std::result::Result<T, String>)>
where
    I: LaneLabel + Send + Sync + 'static,
    T: Send + 'static,
    F: Fn(&I, &tasks::TaskFilter) -> Result<T> + Send + Sync + 'static,
{
    let read = std::sync::Arc::new(read);
    let filter = std::sync::Arc::new(filter);
    let labels: Vec<String> = items.iter().map(LaneLabel::lane_label).collect();
    let started = Instant::now();
    let reader_pid = std::process::id();
    let progress: Vec<_> = (0..items.len())
        .map(|_| {
            std::sync::Arc::new(std::sync::Mutex::new(tasks::LaneReadProgress {
                phase: tasks::LaneReadPhase::Starting,
                advanced_at: started,
            }))
        })
        .collect();
    let (tx, rx) = std::sync::mpsc::channel::<(usize, Result<T>)>();
    for (index, item) in items.into_iter().enumerate() {
        let (tx, read, filter) = (tx.clone(), read.clone(), filter.clone());
        let progress = progress[index].clone();
        std::thread::spawn(move || {
            tasks::LANE_READ_PROGRESS.with(|slot| *slot.borrow_mut() = Some(progress));
            let _ = tx.send((index, read(&item, &filter)));
        });
    }
    drop(tx);
    let mut results: Vec<Option<std::result::Result<T, String>>> =
        (0..labels.len()).map(|_| None).collect();
    let mut pending = labels.len();
    let mut next_note = started + LANE_READ_NOTE_AFTER;
    while pending > 0 {
        let mut wake = next_note;
        for (result, progress) in results.iter().zip(&progress) {
            if result.is_none() {
                wake = wake.min(progress.lock().unwrap().advanced_at + deadline);
            }
        }
        match rx.recv_timeout(wake.saturating_duration_since(Instant::now())) {
            Ok((index, result)) if results[index].is_none() => {
                results[index] = Some(result.map_err(|error| format!("{error:#}")));
                pending -= 1;
            }
            Ok(_) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                for (result, progress) in results.iter_mut().zip(&progress) {
                    if result.is_some() {
                        continue;
                    }
                    let progress = progress.lock().unwrap();
                    let idle = progress.advanced_at.elapsed();
                    if idle >= deadline {
                        *result = Some(Err(format!(
                            "no answer within {}s; reader PID {reader_pid}; last phase: {}; no lane read progress for {}s",
                            deadline.as_secs(),
                            progress.phase.name(),
                            idle.as_secs()
                        )));
                        pending -= 1;
                    }
                }
                if pending > 0 && Instant::now() >= next_note {
                    let names: Vec<_> = (0..labels.len())
                        .filter(|&i| results[i].is_none())
                        .map(|i| {
                            format!(
                                "{} ({})",
                                labels[i],
                                progress[i].lock().unwrap().phase.name()
                            )
                        })
                        .collect();
                    eprintln!(
                        "Team Machine: reader PID {reader_pid} still reading task lanes after {}s: {}",
                        started.elapsed().as_secs(),
                        names.join(", ")
                    );
                    next_note = Instant::now() + LANE_READ_NOTE_AFTER * 3;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    labels
        .into_iter()
        .zip(results)
        .zip(progress)
        .map(|((label, result), progress)| {
            let result = result.unwrap_or_else(|| {
                Err(format!(
                    "reader PID {reader_pid} exited without an answer; last phase: {}",
                    progress.lock().unwrap().phase.name()
                ))
            });
            (label, result)
        })
        .collect()
}

/// read every lane at once, results in lane order. a lane costs a pass over
/// all of its tasks, so reading lanes one after another made a command's wall
/// time the sum of every configured project; this makes it the slowest lane.
/// a read that outlasts [`LANE_READ_NOTE_AFTER`] names the lanes still running
/// on stderr every interval, so a slow disk or git shows which lane it is
/// waiting on instead of silence. no deadline is added: the lane reads keep
/// their own git bounds.
fn read_lanes_in_parallel<I: Sync, T: Send>(
    items: &[I],
    label: impl Fn(&I) -> String + Sync,
    read: impl Fn(&I) -> Result<T> + Sync,
) -> Result<Vec<T>> {
    let (done_tx, done_rx) = std::sync::mpsc::channel::<usize>();
    let started = Instant::now();
    let results = std::thread::scope(|scope| {
        let handles: Vec<_> = items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let done_tx = done_tx.clone();
                let read = &read;
                scope.spawn(move || {
                    let result = read(item);
                    let _ = done_tx.send(index);
                    result
                })
            })
            .collect();
        drop(done_tx);
        let mut pending: std::collections::BTreeSet<usize> = (0..items.len()).collect();
        let mut next_note = started + LANE_READ_NOTE_AFTER;
        while !pending.is_empty() {
            match done_rx.recv_timeout(next_note.saturating_duration_since(Instant::now())) {
                Ok(index) => {
                    pending.remove(&index);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    let names: Vec<_> = pending.iter().map(|&i| label(&items[i])).collect();
                    eprintln!(
                        "Team Machine: still reading task lanes after {}s: {}",
                        started.elapsed().as_secs(),
                        names.join(", ")
                    );
                    next_note = Instant::now() + LANE_READ_NOTE_AFTER * 3;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        handles
            .into_iter()
            .map(|handle| handle.join())
            .collect::<Vec<_>>()
    });
    results
        .into_iter()
        .map(|result| result.unwrap_or_else(|_| bail!("task lane read panicked")))
        .collect()
}

/// how long a lane's holder set answers background maintenance before the
/// lane is read again.
const HOLDER_MEMO_TTL: Duration = Duration::from_secs(20);

/// whether the session holds an open assignment, for background maintenance
/// that asks once per idle session on every pass. a lane read costs a stat and
/// a parse per task file plus git ref scans, so each lane keeps its set of
/// holders for [`HOLDER_MEMO_TTL`]; a pass over many sessions reads each lane
/// once instead of once per session. an assignment made inside the window is
/// seen on the next pass. command paths use [`open_tasks_held_by`], which
/// always reads fresh.
pub(crate) fn holds_open_task_recent(session: &str, cwd: &Path) -> Result<bool> {
    type Holders = std::collections::HashSet<String>;
    type Memo = (Instant, std::sync::Arc<Holders>);
    static MEMO: OnceLock<Mutex<std::collections::HashMap<PathBuf, Memo>>> = OnceLock::new();
    // the lock spans the read so concurrent passes share one scan.
    let mut memo = MEMO
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for lane in task_lanes(cwd, false)? {
        let dir = lane.dir();
        let holders = match memo.get(&dir) {
            Some((at, holders)) if at.elapsed() < HOLDER_MEMO_TTL => holders.clone(),
            _ => {
                // holders need status, assignees, claims, labels and owner
                // status, all of which the lane read index keeps, so only
                // changed tasks are merged instead of every task in the lane.
                let open = lane.records_matching(&tasks::TaskFilter {
                    include_terminal: false,
                    bodies: false,
                    ..tasks::TaskFilter::everything()
                })?;
                let holders: Holders = open
                    .into_iter()
                    .flat_map(|task| {
                        task.assignees
                            .into_iter()
                            .chain(task.claimed_by)
                            .collect::<Vec<_>>()
                    })
                    .collect();
                let holders = std::sync::Arc::new(holders);
                memo.insert(dir, (Instant::now(), holders.clone()));
                holders
            }
        };
        if holders.contains(session) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The open tasks' assignees and claimants that are sessions which have ended,
/// so an orphaned task reads as orphaned instead of owned (t-mv2s2dfv: a
/// validator task sat open for hours under an exited owner). Liveness comes
/// from the one fleet snapshot `tm list --all` reads. A session counts as ended
/// only when its owner machine's projection is complete and does not show it
/// live; an unreadable fleet or a stale owner proves nothing, so it is left out.
fn ended_holders(tasks: &[ListTask]) -> std::collections::BTreeSet<String> {
    let candidates: std::collections::BTreeSet<&str> = tasks
        .iter()
        .filter(|task| !task.status.is_terminal())
        .flat_map(|task| {
            task.assignees
                .iter()
                .map(String::as_str)
                .chain(task.claimed_by.as_deref())
        })
        .filter(|id| crate::session_id::is_canonical(id))
        .collect();
    if candidates.is_empty() {
        return Default::default();
    }
    let Some(snapshot) =
        fleet_snapshot_within(ENDED_HOLDER_BUDGET, crate::fleet::MAX_SESSIONS_PER_MACHINE)
    else {
        eprintln!(
            "Team Machine: ended-holder check skipped: fleet snapshot unavailable within {}s; listing shows local task records only",
            ENDED_HOLDER_BUDGET.as_secs()
        );
        return Default::default();
    };
    // only the live record is read. an archived-record lookup walks every
    // archive scope per holder (thousands of stats each), which made a cold
    // `task list` spend seconds proving legacy holders ended. a holder with
    // no live record and no owner prefix proves nothing and stays unflagged.
    ended_from_snapshot(&snapshot, candidates, |id| {
        crate::session_move::moved_owner(id)
            .or_else(|| {
                session::load_live_record(id)
                    .ok()
                    .and_then(|row| row.machine_id)
            })
            .or_else(|| session::owner_machine_for_session_id(id))
    })
}

/// how long the human listing waits for the fleet snapshot behind its
/// ended-holder note. The note is advisory, so a daemon that is restarting,
/// wedged or holding the request must not hold the listing of local records.
const ENDED_HOLDER_BUDGET: Duration = Duration::from_secs(3);

/// the fleet snapshot, or `None` when the daemon does not answer in `budget`.
/// The whole lookup (daemon discovery, restart wait, request) runs off-thread
/// so no stage can outlast the budget; an abandoned lookup ends with the process.
pub(crate) struct PendingFleetSnapshot {
    started: std::time::Instant,
    budget: Duration,
    rx: std::sync::mpsc::Receiver<Option<serde_json::Value>>,
}

impl PendingFleetSnapshot {
    pub(crate) fn recv(self) -> Option<serde_json::Value> {
        let remaining = self.budget.saturating_sub(self.started.elapsed());
        self.rx.recv_timeout(remaining).ok().flatten()
    }
}

pub(crate) fn start_fleet_sessions_within(budget: Duration) -> PendingFleetSnapshot {
    start_fleet_snapshot_within(budget, 0, false)
}

pub(crate) fn fleet_snapshot_within(
    budget: Duration,
    recent_exited: usize,
) -> Option<serde_json::Value> {
    start_fleet_snapshot_within(budget, recent_exited, true).recv()
}

fn start_fleet_snapshot_within(
    budget: Duration,
    recent_exited: usize,
    include_machines: bool,
) -> PendingFleetSnapshot {
    let started = std::time::Instant::now();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = if crate::cloud_outbox::reads_fleet_projection() {
            crate::commands::federated::DaemonClient::load().and_then(|client| {
                client.get_json_with_timeout::<serde_json::Value>(
                    "/api/fleet/snapshot?ended=false&kind=all",
                    budget,
                )
            })
        } else {
            crate::commands::federated::DaemonClient::load_fleet().and_then(|client| {
                std::thread::scope(|scope| {
                    let machines = include_machines.then(|| {
                        scope.spawn(|| {
                            client.get_json_with_timeout::<Vec<serde_json::Value>>(
                                "/api/machines",
                                budget,
                            )
                        })
                    });
                    // an unbounded ended read lingers on the coordinator after the caller exits.
                    let sessions = client.get_json_with_timeout::<Vec<serde_json::Value>>(
                        &format!(
                            "/api/sessions?all=true&ended=false&recent_exited={recent_exited}&kind=all",
                        ),
                        budget,
                    );
                    let machines = machines
                        .map(|handle| {
                            handle.join().unwrap_or_else(|_| Err(anyhow::anyhow!("machine query failed")))
                        })
                        .transpose()?;
                    let mut snapshot = serde_json::json!({
                        "truncated": true,
                        "sessions": sessions?,
                    });
                    if let Some(machines) = machines {
                        let fleet_machines: Vec<_> = machines.iter().map(|machine| {
                            serde_json::json!({
                                "machine_id": machine.get("machine_id"),
                                "state": machine.get("projection_state")
                                    .and_then(serde_json::Value::as_str)
                                    .unwrap_or("missing"),
                            })
                        }).collect();
                        snapshot["fleet"] = serde_json::json!({ "machines": fleet_machines });
                    }
                    Ok(snapshot)
                })
            })
        };
        if started.elapsed() <= budget {
            let _ = tx.send(result.ok());
        }
    });
    PendingFleetSnapshot {
        started,
        budget,
        rx,
    }
}

fn ended_from_snapshot<'a>(
    snapshot: &serde_json::Value,
    candidates: impl IntoIterator<Item = &'a str>,
    owner_of: impl Fn(&str) -> Option<String>,
) -> std::collections::BTreeSet<String> {
    let rows = |key: &str| {
        snapshot
            .pointer(key)
            .and_then(serde_json::Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
    };
    let sessions: std::collections::HashMap<&str, &serde_json::Value> = rows("/sessions")
        .iter()
        .rev()
        .filter_map(|row| Some((row.get("id")?.as_str()?, row)))
        .collect();
    let live: std::collections::HashSet<&str> = rows("/sessions")
        .iter()
        .filter(|row| row.get("live").and_then(serde_json::Value::as_bool) == Some(true))
        .filter_map(|row| row.get("id")?.as_str())
        .collect();
    let complete: std::collections::HashSet<&str> = rows("/fleet/machines")
        .iter()
        .filter(|row| row.get("state").and_then(serde_json::Value::as_str) == Some("complete"))
        .filter_map(|row| row.get("machine_id")?.as_str())
        .collect();
    // machine completeness says the replica is caught up, not that the session
    // window held every row: a truncated (or unreadable) window omits sessions
    // it never listed, so only a listed, not-live row proves an end then.
    let whole_window = snapshot
        .get("truncated")
        .and_then(serde_json::Value::as_bool)
        == Some(false);
    candidates
        .into_iter()
        .filter(|id| !live.contains(id))
        .filter(|id| {
            let listed = sessions.get(id);
            if let Some(row) = listed
                && row
                    .pointer("/liveness/projection_complete")
                    .and_then(serde_json::Value::as_bool)
                    == Some(true)
            {
                return row
                    .pointer("/liveness/state")
                    .and_then(serde_json::Value::as_str)
                    == Some("dead");
            }
            if listed.is_none() && !whole_window {
                return false;
            }
            match listed.and_then(|row| row.get("machine_id")?.as_str()) {
                Some(owner) => complete.contains(owner),
                None => owner_of(id).is_some_and(|owner| complete.contains(owner.as_str())),
            }
        })
        .map(str::to_string)
        .collect()
}

fn task_ended_holders(task: &ListTask, ended: &std::collections::BTreeSet<String>) -> Vec<String> {
    let mut gone: Vec<String> = task
        .assignees
        .iter()
        .map(String::as_str)
        .chain(task.claimed_by.as_deref())
        .filter(|id| ended.contains(*id))
        .map(str::to_string)
        .collect();
    gone.dedup();
    gone
}

/// Say how fresh the listed data is (stderr, after the rows): the project
/// lane's last fetch age, so a list never silently serves stale state.
fn emit_freshness(freshness: &[ListFreshness]) {
    for item in freshness {
        use std::io::Write as _;
        let _ = std::io::stdout().flush();
        eprintln!("{}: {}", item.directory.display(), item.note);
    }
}

/// a finished worker's result lives on its session record, so the task shows it
/// after the worker exits instead of leaving leads to chase the session.
/// sessions on other machines or already pruned print nothing.
fn print_session_outcome(session: &str) {
    let Ok(record) = crate::session::load_record(session) else {
        return;
    };
    let Some(finished) = record.finished_at_ms else {
        return;
    };
    println!(
        "  {session}: finished {}",
        crate::timeutil::format_timestamp_utc(finished)
    );
    if let Some(result) = record.finish_result.as_deref().map(str::trim)
        && !result.is_empty()
    {
        for line in result.lines().take(6) {
            println!("    {line}");
        }
    }
}

/// whether the commit is reachable from origin/main in this checkout; `None`
/// when the commit or ref is unknown here.
fn commit_on_origin_main(cwd: &std::path::Path, commit: &str) -> Option<bool> {
    let status = std::process::Command::new("git")
        .args(["merge-base", "--is-ancestor", commit, "origin/main"])
        .current_dir(cwd)
        // a commit linked from another repository is absent here; in a partial
        // clone git would fetch it from the promisor for ~35s, then fail.
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .ok()?;
    match status.code()? {
        0 => Some(true),
        1 => Some(false),
        _ => None,
    }
}

/// Ancestry of every linked commit in one git pass instead of one
/// `merge-base` process per commit: `rev-list --not <tip>` prints exactly
/// the inputs that are not reachable from the tip, so an input absent from
/// the output is on main. A failed batch (bad sha, unreadable graph) falls
/// back to one `merge-base` per commit, keeping the old exact answers.
fn commits_on_origin_main(
    cwd: &std::path::Path,
    commits: &[String],
) -> std::collections::HashMap<String, Option<bool>> {
    use std::io::Write as _;
    let mut out = std::collections::HashMap::new();
    if commits.is_empty() {
        return out;
    }
    let tip = std::process::Command::new("git")
        .args(["rev-parse", "--verify", "origin/main"])
        .current_dir(cwd)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|tip| !tip.is_empty());
    let Some(tip) = tip else {
        for commit in commits {
            out.insert(commit.clone(), None);
        }
        return out;
    };
    let child = std::process::Command::new("git")
        .args(["rev-list", "--stdin", "--not", &tip])
        .current_dir(cwd)
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok();
    let mut batch_ok = false;
    let mut off_main = std::collections::HashSet::new();
    if let Some(mut child) = child {
        let mut wrote = true;
        if let Some(stdin) = child.stdin.take() {
            let mut stdin = stdin;
            for commit in commits {
                if stdin.write_all(commit.as_bytes()).is_err() || stdin.write_all(b"\n").is_err() {
                    wrote = false;
                    break;
                }
            }
            drop(stdin);
        }
        if wrote
            && let Ok(result) = child.wait_with_output()
            && result.status.success()
        {
            batch_ok = true;
            off_main = String::from_utf8_lossy(&result.stdout)
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect();
        }
    }
    if batch_ok {
        for commit in commits {
            // rev-list prints full lowercase shas, so only full shas can be
            // decided by set membership in its output; legacy abbreviated
            // commit links resolve through merge-base.
            let on_main = if tasks::is_full_commit_sha(commit) {
                Some(!off_main.contains(&commit.to_ascii_lowercase()))
            } else {
                commit_on_origin_main(cwd, commit)
            };
            out.insert(commit.clone(), on_main);
        }
        return out;
    }
    for commit in commits {
        out.insert(commit.clone(), commit_on_origin_main(cwd, commit));
    }
    out
}

/// How a linked commit relates to origin/main, following an authoritative
/// landing rewrite when the authored object itself is no longer an ancestor.
/// An unreadable or missing identity keeps the plain answer; it never invents
/// membership.
enum LandingStatus {
    Unknown,
    NotOnMain,
    OnMain,
    /// the authored commit is retained off-main while its mapped rewrite is
    /// on main. the original sha stays the stored provenance.
    MappedOnMain {
        landed: String,
        kind: String,
    },
}

fn landing_status(cwd: &std::path::Path, commit: &str, on_main: Option<bool>) -> LandingStatus {
    // resolve_original only answers when the mapped landing sits behind the
    // tip, so a positive here is membership, not a guess. identity upgrades a
    // definite non-ancestor only; an unknown ref stays unknown, exactly as
    // before (in particular a checkout without origin/main prints no claim).
    match on_main {
        Some(true) => LandingStatus::OnMain,
        Some(false) => match crate::source_identity::resolve_original(cwd, commit) {
            Some(identity) => LandingStatus::MappedOnMain {
                landed: identity.landed,
                kind: identity.kind,
            },
            None => LandingStatus::NotOnMain,
        },
        None => LandingStatus::Unknown,
    }
}

#[derive(serde::Deserialize)]
struct ShowTask {
    #[serde(flatten)]
    record: TaskRecord,
    body: String,
}

/// Publication state a daemon reports for a write it applied. Only a
/// publish acknowledgement establishes remote acceptance; none of these does.
#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum PublicationState {
    LocalOnly,
    Queued,
    MatchesTracking,
    #[serde(other)]
    Unknown,
}

#[derive(serde::Deserialize)]
struct PublicationReceipt {
    id: String,
    state: PublicationState,
}

/// `POST /api/task-updates`: the receipt shape when the daemon honors the
/// opt-in, else the bare record list of an older daemon.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum UpdateResponse {
    Receipt {
        tasks: Vec<ShowTask>,
        publications: Vec<PublicationReceipt>,
    },
    Legacy(Vec<ShowTask>),
}

/// `POST /api/tasks/{id}/link` and `POST /api/tasks`, same two shapes.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum LinkResponse {
    Receipt {
        task: ShowTask,
        publication: PublicationReceipt,
    },
    Legacy(ShowTask),
}

#[derive(serde::Deserialize)]
struct ShowResponse {
    task: ShowTask,
    directory: PathBuf,
    freshness: Option<String>,
    blockers: Vec<tasks::BlockerRow>,
    blocks: Vec<TaskRecord>,
    #[serde(default)]
    notes: Vec<tasks::TaskNote>,
    missing_notes: Option<tasks::MissingTaskNotes>,
}

const SHOW_LINE_CHARS: usize = 300;
const SHOW_SECTION_BYTES: usize = 4096;

// bounds one text section: long lines are cut and the section stops at the byte cap.
fn bounded_text(text: &str) -> String {
    let mut out = String::new();
    let mut shortened = 0usize;
    let total = text.lines().count();
    for (index, line) in text.lines().enumerate() {
        let line = match line.char_indices().nth(SHOW_LINE_CHARS) {
            Some((cut, _)) => {
                shortened += 1;
                format!("{}...", &line[..cut])
            }
            None => line.to_string(),
        };
        if out.len() + line.len() + 1 > SHOW_SECTION_BYTES {
            return format!(
                "{out}[{} more line(s) omitted; use --full for the complete text]",
                total - index
            );
        }
        out.push_str(&line);
        out.push('\n');
    }
    if shortened > 0 {
        out.push_str(&format!(
            "[{shortened} line(s) shortened; use --full for the complete text]"
        ));
    }
    out.trim_end().to_string()
}

fn show(id: String, json: bool, all: bool, full: bool, no_notes: bool) -> Result<i32> {
    let all = all || full;
    let cwd = std::env::current_dir().context("resolve current dir")?;
    let mut url = reqwest::Url::parse("http://localhost/api/tasks/").expect("static URL");
    {
        let mut segments = url.path_segments_mut().expect("base URL");
        segments.pop_if_empty().push(&id);
    }
    {
        let mut query = url.query_pairs_mut();
        if !no_notes {
            query.append_pair("notes", "true");
        }
        if let Some(cwd) = cwd.to_str() {
            query.append_pair("cwd", cwd);
        } else {
            #[cfg(unix)]
            {
                use base64::Engine as _;
                use std::os::unix::ffi::OsStrExt;
                query.append_pair(
                    "cwd_bytes",
                    &base64::engine::general_purpose::URL_SAFE_NO_PAD
                        .encode(cwd.as_os_str().as_bytes()),
                );
            }
            #[cfg(not(unix))]
            bail!("current directory is not valid UTF-8");
        }
    }
    let path = format!("{}?{}", url.path(), url.query().expect("task query"));
    let response: ShowResponse =
        crate::commands::federated::DaemonClient::load()?.get_json(&path)?;
    let mut record = response.task.record;
    record.body = response.task.body;
    let blocks = response.blocks;
    let blocker_rows = response.blockers;
    let missing_notes = response.missing_notes;
    let notes: Vec<_> = response.notes.into_iter().map(|note| note.text).collect();
    let notes = if all {
        &notes[..]
    } else {
        &notes[notes.len().saturating_sub(5)..]
    };
    let freshness = || {
        if let Some(note) = &response.freshness {
            use std::io::Write as _;
            let _ = std::io::stdout().flush();
            eprintln!("{}: {note}", response.directory.display());
        }
    };
    let usage = crate::commands::usage::linked_sessions(&record.sessions);
    if json {
        let mut value = record.to_json()?;
        value["blockers"] = serde_json::to_value(&blocker_rows)?;
        value["blocks"] = serde_json::to_value(&blocks)?;
        value["ready"] = serde_json::json!(record.status == TaskStatus::Open);
        value["usage"] = serde_json::to_value(&usage)?;
        if !no_notes {
            value["notes"] = serde_json::to_value(notes)?;
            if let Some(missing) = &missing_notes {
                value["missing_notes"] = serde_json::to_value(missing)?;
            }
        }
        println!("{}", serde_json::to_string_pretty(&value)?);
        freshness();
        tasks::flush_task_sync_notices();
        return Ok(0);
    }
    println!("{}  [{}]", record.title, record.status.as_str());
    if let Some(missing) = &missing_notes {
        println!("Incomplete task notes. {missing}.");
    }
    println!("id:        {}", record.id);
    println!("ready:     {}", record.status == TaskStatus::Open);
    for blocker in &blocker_rows {
        println!(
            "blocked by: {} [{}] {}",
            blocker.id,
            blocker.status.map_or("missing", |status| status.as_str()),
            blocker.title.as_deref().unwrap_or_default()
        );
    }
    for task in &blocks {
        println!(
            "blocks:     {} [{}] {}",
            task.id,
            task.status.as_str(),
            task.title
        );
    }
    println!(
        "tokens:    {} fresh input + {} output, {} cached input ({} metered, {} unmetered sessions)",
        usage.total.fresh_input_tokens,
        usage.total.output_tokens,
        usage.total.cached_input_tokens,
        usage.metered_sessions,
        usage.unmetered_sessions.len()
    );
    println!("priority:  {}", priority_label(record.priority));
    if !record.assignees.is_empty() {
        println!("assignees: {}", record.assignees.join(", "));
    }
    if !record.labels.is_empty() {
        println!("labels:    {}", record.labels.join(", "));
    }
    if let Some(claimed) = &record.claimed_by {
        println!("claimed:   {claimed}");
    }
    if let Some(slots) = crate::task_slots::summary_for_task_show(&record) {
        println!("slots:     {slots}");
    }
    if !record.sessions.is_empty() {
        println!("sessions:  {}", record.sessions.join(", "));
        for session in &record.sessions {
            print_session_outcome(session);
        }
    }
    if !record.commits.is_empty() {
        println!("commits:   {}", record.commits.join(", "));
        // one git pass for every linked commit, not one process each.
        let membership = commits_on_origin_main(&cwd, &record.commits);
        for commit in &record.commits {
            match landing_status(&cwd, commit, membership.get(commit).copied().flatten()) {
                LandingStatus::OnMain => println!("  {commit}: on origin/main"),
                LandingStatus::MappedOnMain { landed, kind } => println!(
                    "  {commit}: on origin/main (landed as {} via {kind})",
                    landed.chars().take(12).collect::<String>()
                ),
                LandingStatus::NotOnMain => println!("  {commit}: not on origin/main"),
                LandingStatus::Unknown => {}
            }
        }
    }
    if let Some(rref) = &record.recovery_ref {
        println!("recovery:  {rref}");
    }
    if let Some(af) = &record.active_form {
        let age =
            crate::events::now_ms().saturating_sub(crate::tasks::active_form_written_at(&record));
        println!("doing:     {af} ({} ago)", super::format_age(age));
    }
    if let Some(placement) = &record.placement {
        println!("placement: {placement}");
    }
    if let Some(report) = &record.owner_status {
        println!(
            "owner:     {} ({})",
            report.display(),
            crate::timeutil::format_timestamp_utc(report.updated_at)
        );
    }
    let body = record.body.trim();
    if !body.is_empty() {
        println!(
            "\n{}",
            if full {
                body.to_string()
            } else {
                bounded_text(body)
            }
        );
    }
    if !notes.is_empty() {
        let rendered: Vec<String> = notes.iter().map(|note| note.to_string()).collect();
        let rendered = rendered.join("\n\n");
        println!(
            "\nnotes:\n\n{}",
            if full {
                rendered
            } else {
                bounded_text(&rendered)
            }
        );
    }
    freshness();
    tasks::flush_task_sync_notices();
    Ok(0)
}

#[allow(clippy::too_many_arguments)]
fn update(
    ids: Vec<String>,
    title: Option<String>,
    status: Option<String>,
    owner_status: Option<String>,
    placement: Option<String>,
    slot_park: Option<String>,
    body: Option<String>,
    append: Option<String>,
    note: Option<String>,
    priority: Option<String>,
    assignees: Vec<String>,
    unassign: Vec<String>,
    labels: Vec<String>,
    remove_labels: Vec<String>,
    parent: Option<String>,
    blocked_by: Vec<String>,
    remove_blockers: Vec<String>,
    claim: bool,
    release: bool,
    session: Option<String>,
    json: bool,
) -> Result<i32> {
    let status = status.as_deref().map(TaskStatus::parse).transpose()?;
    let priority = priority.as_deref().map(parse_priority).transpose()?;
    if body.is_some() && append.is_some() {
        bail!("pass either --body (replace) or --append (add a paragraph), not both");
    }
    if claim && ids.len() > 1 {
        bail!("claim one task at a time");
    }
    check_effort_labels(&labels)?;
    // Fail fast on a bad owner line before anything mutates, with the same
    // message the record path would report.
    if let Some(report) = owner_status.as_deref() {
        let _ = tasks::OwnerReport::parse(report)?;
    }
    let cwd = std::env::current_dir().context("resolve current dir")?;
    // the daemon resolves and authorizes every id before it writes any, so a
    // typo'd or repeated id fails before a half-applied batch exists.
    // claims obtain a remote lease receipt before saving. all other edits
    // return once durable; the lane worker publishes their saved outbox.
    let patch = TaskPatch {
        title,
        status,
        owner_status,
        placement,
        slot_park,
        body,
        append_body: append,
        note,
        note_author: None,
        editor: None,
        priority,
        add_assignees: assignees,
        remove_assignees: unassign,
        add_labels: labels,
        remove_labels,
        parent_id: parent,
        add_blockers: blocked_by,
        remove_blockers,
        queue_order: None,
        request: None,
    };
    let actor = claim
        .then(|| resolve_session(session))
        .transpose()?
        .unwrap_or_default();
    let has_note = patch.note.is_some();
    let daemon_pid = crate::serve::ServeInfo::load().ok().map(|info| info.pid);
    let client = crate::commands::federated::DaemonClient::load()?;
    let mut body = caller_cwd_body(&cwd)?;
    body["ids"] = serde_json::json!(ids);
    body["title"] = serde_json::json!(patch.title);
    body["status"] = serde_json::json!(patch.status.map(TaskStatus::as_str));
    body["owner_status"] = serde_json::json!(patch.owner_status);
    body["placement"] = serde_json::json!(patch.placement);
    if let Some(park) = &patch.slot_park {
        body["slot_park"] = serde_json::json!(park);
    }
    body["body"] = serde_json::json!(patch.body);
    body["append"] = serde_json::json!(patch.append_body);
    body["note"] = serde_json::json!(patch.note);
    body["priority"] = serde_json::json!(patch.priority);
    body["assignees"] = serde_json::json!(patch.add_assignees);
    body["unassign"] = serde_json::json!(patch.remove_assignees);
    body["labels"] = serde_json::json!(patch.add_labels);
    body["remove_labels"] = serde_json::json!(patch.remove_labels);
    body["parent_id"] = serde_json::json!(patch.parent_id);
    body["blocked_by"] = serde_json::json!(patch.add_blockers);
    body["remove_blockers"] = serde_json::json!(patch.remove_blockers);
    body["claim"] = serde_json::json!(claim.then_some(&actor));
    body["release"] = serde_json::json!(release);
    body["receipt"] = serde_json::json!(true);
    let endpoint = if has_note {
        "/api/task-notes"
    } else {
        "/api/task-updates"
    };
    let response = post_task_update(&client, endpoint, &body, daemon_pid)?;
    let (responses, publications) = match response {
        UpdateResponse::Receipt {
            tasks,
            publications,
        } => (tasks, publications),
        // a daemon that predates receipts ignores the opt-in
        UpdateResponse::Legacy(tasks) => (tasks, Vec::new()),
    };
    let records: Vec<_> = responses
        .into_iter()
        .map(|response| {
            let mut record = response.record;
            record.body = response.body;
            record
        })
        .collect();
    if records.len() == 1 {
        let record = &records[0];
        if json {
            println!("{}", serde_json::to_string_pretty(&record.to_json()?)?);
        } else {
            println!(
                "updated {} — {} [{}]",
                record.id,
                record.title,
                record.status.as_str()
            );
        }
    } else if json {
        let rows = records
            .iter()
            .map(TaskRecord::to_json)
            .collect::<serde_json::Result<Vec<_>>>()?;
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else {
        for record in &records {
            println!(
                "updated {} — {} [{}]",
                record.id,
                record.title,
                record.status.as_str()
            );
        }
    }
    if !claim {
        for record in &records {
            let receipt = publications.iter().find(|receipt| receipt.id == record.id);
            report_queued_publication(&cwd, &record.id, receipt);
            if !release {
                report_retained_claim(record, &patch);
            }
        }
    }
    tasks::flush_task_sync_notices();
    Ok(0)
}

fn post_task_update(
    client: &crate::commands::federated::DaemonClient,
    endpoint: &str,
    body: &serde_json::Value,
    daemon_pid: Option<u32>,
) -> Result<UpdateResponse> {
    let response = client.post_json(endpoint, &body).or_else(|error| {
        if endpoint != "/api/task-notes"
            || !crate::commands::federated::missing_route_policy(&error, "POST", endpoint)
        {
            return Err(error);
        }
        let Some(daemon_pid) = daemon_pid else {
            return Err(error);
        };
        let replaced = || {
            crate::serve::ServeInfo::load()
                .ok()
                .is_some_and(|info| info.pid != daemon_pid)
        };
        if !crate::commands::daemon::wait_until(
            || replaced() || crate::daemon_restart::requester_pid().is_some(),
            Duration::from_secs(5),
        ) {
            return Err(error);
        }
        eprintln!("waiting for the deploying daemon to accept task notes");
        if !crate::commands::daemon::wait_until(
            || replaced() || crate::daemon_restart::requester_pid().is_none(),
            Duration::from_secs(600),
        ) || !replaced()
        {
            return Err(error.context("daemon deployment did not replace the task-note server"));
        }
        crate::commands::federated::DaemonClient::load()?.post_json(endpoint, &body)
    })?;
    Ok(response)
}

/// an assignment and a claim are separate holds: changing assignees never
/// moves the claim, and `tm finish` keeps refusing on the holder until its
/// claim is released. say so on stderr when an assignee edit leaves a claim
/// with a session that is no longer assigned.
fn report_retained_claim(record: &TaskRecord, patch: &TaskPatch) {
    if patch.add_assignees.is_empty() && patch.remove_assignees.is_empty() {
        return;
    }
    let Some(holder) = record.claimed_by.as_deref() else {
        return;
    };
    if record.assignees.iter().any(|id| id == holder) {
        return;
    }
    eprintln!(
        "Team Machine: assignees updated on {id}, but the claim stays with {holder}; an assignee change does not transfer it. \
         release it with `tm task update {id} --release` only once {holder}'s work is handed off",
        id = record.id
    );
}

fn report_queued_publication(cwd: &Path, id: &str, receipt: Option<&PublicationReceipt>) {
    // an unreadable snapshot reads as queued.
    let pending = publication_pending(receipt, || {
        tasks::locate_for_read(cwd, id)
            .map(|(dir, id)| tasks::task_publication_pending(&dir, &id))
            .unwrap_or(true)
    });
    if pending {
        print_queued_note(id);
    }
}

/// stdout keeps its result shape; a queued write never claims remote
/// acceptance. no receipt, or a state this client does not know, is unknown:
/// `inspect` reads the local refs as before.
fn publication_pending(
    receipt: Option<&PublicationReceipt>,
    inspect: impl FnOnce() -> bool,
) -> bool {
    match receipt.map(|receipt| &receipt.state) {
        Some(PublicationState::Queued) => true,
        Some(PublicationState::LocalOnly | PublicationState::MatchesTracking) => false,
        Some(PublicationState::Unknown) | None => inspect(),
    }
}

fn print_queued_note(id: &str) {
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
    // every edit returns before its publish, so the line must not read as
    // a failure: agents filed a working sync as a defect from "will retry".
    eprintln!("Team Machine: {id} saved; the lane sync publishes it in the background");
}

/// `--session` and `--commit` are both repeatable: one task routinely covers a
/// worker plus its reviewer, and a fix plus its follow-up, and splitting that
/// into N invocations re-reads and rewrites the record N times.
fn link(id: String, sessions: Vec<String>, commits: Vec<String>, json: bool) -> Result<i32> {
    if sessions.is_empty() && commits.is_empty() {
        bail!("link needs --session <id> and/or --commit <sha>");
    }
    let cwd = std::env::current_dir().context("resolve current dir")?;
    let client = crate::commands::federated::DaemonClient::load()?;
    // the daemon resolves the id in the caller's lane; only the last request
    // asks for a receipt, since it reports the state after every write. after
    // the first write the canonical id pins the rest, so a task created
    // mid-loop under the same prefix cannot divert or strand them.
    let mut target = id;
    let total = commits.len() + sessions.len();
    let mut sent = 0;
    let mut last = None;
    for commit in &commits {
        // resolve in the caller's checkout, whose HEAD may differ from the
        // primary checkout sharing this task lane.
        let sha = resolve_commit_link(&cwd, commit)?;
        sent += 1;
        let (record, receipt) =
            link_task_via_daemon(&client, &cwd, &target, "commits", &sha, sent == total)?;
        target = record.id.clone();
        last = Some((record, receipt));
    }
    // resolve sessions AFTER commits so a bad session id doesn't lose a commit
    // link.
    for requested in &sessions {
        let sid = session::resolve_id(requested)?;
        sent += 1;
        let (record, receipt) =
            link_task_via_daemon(&client, &cwd, &target, "sessions", &sid, sent == total)?;
        target = record.id.clone();
        last = Some((record, receipt));
    }
    let (record, receipt) = last.context("link needs --session <id> and/or --commit <sha>")?;
    // provenance does not transfer ownership; its durable write already
    // scheduled the same detached sync as an ordinary metadata update.
    if json {
        println!("{}", serde_json::to_string_pretty(&record.to_json()?)?);
    } else {
        println!(
            "linked {} (sessions: {})",
            record.id,
            record.sessions.join(", ")
        );
    }
    report_queued_publication(&cwd, &record.id, receipt.as_ref());
    tasks::flush_task_sync_notices();
    Ok(0)
}

/// `--commit` is repeatable: one correction can drop several bad SHAs at
/// once. Abbreviations are resolved against the task's linked commits, not git.
fn unlink(id: String, commits: Vec<String>, json: bool) -> Result<i32> {
    if commits.is_empty() {
        bail!("unlink needs --commit <sha>");
    }
    let cwd = std::env::current_dir().context("resolve current dir")?;
    let client = crate::commands::federated::DaemonClient::load()?;
    // after the first write the canonical id pins the rest, so a task created
    // mid-loop under the same prefix cannot divert or strand them.
    let mut target = id;
    let mut last = None;
    for (index, commit) in commits.iter().enumerate() {
        let (record, receipt) = link_task_via_daemon(
            &client,
            &cwd,
            &target,
            "unlink_commits",
            commit,
            index + 1 == commits.len(),
        )?;
        target = record.id.clone();
        last = Some((record, receipt));
    }
    let (record, receipt) = last.context("unlink needs --commit <sha>")?;
    // provenance does not transfer ownership; its durable write already
    // scheduled the same detached sync as an ordinary metadata update.
    if json {
        println!("{}", serde_json::to_string_pretty(&record.to_json()?)?);
    } else {
        println!(
            "unlinked {} (commits: {})",
            record.id,
            record.commits.join(", ")
        );
    }
    report_queued_publication(&cwd, &record.id, receipt.as_ref());
    tasks::flush_task_sync_notices();
    Ok(0)
}

fn link_task_via_daemon(
    client: &crate::commands::federated::DaemonClient,
    cwd: &Path,
    id: &str,
    field: &str,
    value: &str,
    receipt: bool,
) -> Result<(TaskRecord, Option<PublicationReceipt>)> {
    let mut body = caller_cwd_body(cwd)?;
    body[field] = serde_json::json!([value]);
    if receipt {
        body["receipt"] = serde_json::json!(true);
    }
    let mut url = reqwest::Url::parse("http://localhost/api/tasks/").expect("static URL");
    url.path_segments_mut()
        .expect("base URL")
        .pop_if_empty()
        .push(id)
        .push("link");
    let (response, publication) = match client.post_json(url.path(), &body)? {
        LinkResponse::Receipt { task, publication } => (task, Some(publication)),
        // a daemon that predates receipts ignores the opt-in
        LinkResponse::Legacy(task) => (task, None),
    };
    let mut record = response.record;
    record.body = response.body;
    Ok((record, publication))
}

fn caller_cwd_body(cwd: &Path) -> Result<serde_json::Value> {
    let mut body = serde_json::json!({});
    if let Some(cwd) = cwd.to_str() {
        body["cwd"] = serde_json::json!(cwd);
    } else {
        #[cfg(unix)]
        {
            use base64::Engine as _;
            use std::os::unix::ffi::OsStrExt;
            body["cwd_bytes"] = serde_json::json!(
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(cwd.as_os_str().as_bytes())
            );
        }
        #[cfg(not(unix))]
        bail!("current directory is not valid UTF-8");
    }
    Ok(body)
}

fn resolve_commit_link(cwd: &Path, reference: &str) -> Result<String> {
    let reference = reference.trim();
    if tasks::is_full_commit_sha(reference) {
        // stored provenance stays the exact authored sha: logical identity
        // never rewrites what a task links, membership follows it separately.
        return Ok(reference.to_string());
    }
    let mut command = std::process::Command::new("git");
    command
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--verify", "--end-of-options"])
        .arg(format!("{reference}^{{commit}}"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let output =
        crate::session_resources::run_command_with_timeout(command, tasks::TASK_GIT_LOCAL_TIMEOUT)
            .context("resolve task commit in the source checkout")?;
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !output.status.success() || !tasks::is_full_commit_sha(&sha) {
        bail!(
            "cannot resolve task commit `{reference}` in {}: {}",
            cwd.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(sha)
}

#[cfg(test)]
mod tests {
    use super::{ended_from_snapshot, resolve_commit_link};

    #[test]
    fn finish_ownership_read_handles_index_writer_contention_and_refuses_a_blocked_read() {
        use super::{TaskLane, held_tasks_filter, read_held_lanes};
        use crate::{projects::ProjectRecord, tasks};
        use std::time::Duration;

        if crate::test_env::run_in_isolated_process() {
            return;
        }
        let (_guard, _home) = crate::test_env::EnvGuard::isolated_home();
        let repo = tempfile::tempdir().unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(repo.path())
                .status()
                .unwrap()
                .success()
        );
        tasks::git_task_fixture(repo.path());
        let lane = TaskLane::Project(ProjectRecord::derive(repo.path(), None));
        let dir = lane.dir();
        let write = |id: &str, status: &str, assignees: &[&str], claim: Option<&str>| {
            let record = serde_json::from_value(serde_json::json!({
                "id": id, "title": id, "status": status, "assignees": assignees,
                "claimed_by": claim, "created_at": 1, "updated_at": 1
            }))
            .unwrap();
            std::fs::write(
                dir.join(format!("{id}.md")),
                tasks::to_file_string(&record).unwrap(),
            )
            .unwrap();
        };
        write("t-assigned", "open", &["worker"], None);
        write("t-claimed", "done", &[], Some("worker"));
        write("t-unrelated", "done", &["another-worker"], None);
        let lanes = [lane];
        let filter = held_tasks_filter("worker", true);
        let held_ids = || {
            let mut ids: Vec<_> = read_held_lanes(
                &lanes,
                true,
                &filter,
                Duration::from_secs(10),
                TaskLane::records_matching,
            )
            .unwrap()
            .into_iter()
            .flatten()
            .map(|task| task.id)
            .collect();
            ids.sort();
            ids
        };
        assert_eq!(held_ids(), ["t-assigned", "t-claimed"]);
        let writer =
            rusqlite::Connection::open(dir.with_file_name("task-read-index-durable.sqlite"))
                .unwrap();
        let journal_mode = |pragma| {
            writer
                .query_row(pragma, [], |row| row.get::<_, String>(0))
                .unwrap()
        };
        assert_eq!(journal_mode("PRAGMA journal_mode"), "wal");
        writer
            .execute_batch("BEGIN IMMEDIATE; UPDATE entry SET inputs = 0;")
            .unwrap();
        write("t-new", "open", &["worker"], None);
        assert_eq!(held_ids(), ["t-assigned", "t-claimed", "t-new"]);
        writer.execute_batch("ROLLBACK").unwrap();

        assert_eq!(journal_mode("PRAGMA journal_mode=DELETE"), "delete");
        writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let deadline = Duration::from_millis(400);
        let error = read_held_lanes(&lanes, true, &filter, deadline, move |lane, filter| {
            let result = lane.records_matching(filter);
            let _ = done_tx.send(());
            result
        })
        .unwrap_err()
        .to_string();
        writer.execute_batch("ROLLBACK").unwrap();
        done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(error.contains("cannot establish task ownership"), "{error}");
        assert!(error.contains("checking read index stamp"), "{error}");
        assert!(
            error.contains(&format!("reader PID {}", std::process::id())),
            "{error}"
        );
        assert!(error.contains("nothing was finished"), "{error}");
    }

    #[test]
    fn listing_derives_blocked_from_blockers_it_does_not_return() {
        if crate::test_env::run_in_isolated_process() {
            return;
        }
        let (_guard, _home) = crate::test_env::EnvGuard::isolated_home();
        let dir = crate::tasks::global_tasks_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let task = |id: &str, status: &str, labels: &[&str], blockers: &[&str]| {
            let mut task: crate::tasks::TaskRecord = serde_json::from_value(serde_json::json!({
                "id": id, "title": id, "status": status, "labels": labels,
                "created_at": 1, "updated_at": 1
            }))
            .unwrap();
            for blocker in blockers {
                task.field_marks
                    .insert(format!("blocker_added:{blocker}"), 1);
            }
            crate::tasks::write_record(&dir, &task).unwrap();
        };
        task("t-done", "done", &[], &[]);
        task("t-open", "open", &[], &[]);
        task("t-freed", "blocked", &["x"], &["t-done"]);
        task("t-held", "open", &["x"], &["t-open"]);
        task("t-dangling", "open", &["x"], &["t-gone"]);
        let list = |status: Option<crate::tasks::TaskStatus>| {
            let filter = crate::tasks::TaskFilter {
                status,
                include_terminal: false,
                labels: vec!["x".into()],
                bodies: false,
                ..crate::tasks::TaskFilter::everything()
            };
            let mut got: Vec<_> =
                super::read_task_list(std::path::Path::new("/"), false, true, filter)
                    .unwrap()
                    .tasks
                    .into_iter()
                    .map(|task| (task.id, task.status.as_str().to_string()))
                    .collect();
            got.sort();
            got
        };
        let pair = |id: &str, status: &str| (id.to_string(), status.to_string());
        assert_eq!(
            list(None),
            vec![
                pair("t-dangling", "blocked"),
                pair("t-freed", "open"),
                pair("t-held", "blocked"),
            ]
        );
        assert_eq!(
            list(Some(crate::tasks::TaskStatus::Open)),
            vec![pair("t-freed", "open")]
        );
    }

    #[test]
    fn read_task_list_merges_closed_copy_across_lanes_before_filtering() {
        if crate::test_env::run_in_isolated_process() {
            return;
        }
        let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
        let project_root = home.path().join("proj");
        std::fs::create_dir_all(&project_root).unwrap();
        let project_dir = crate::tasks::project_cache_dir_for_root(&project_root);
        let global_dir = crate::tasks::global_tasks_dir().unwrap();
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::create_dir_all(&global_dir).unwrap();

        let write = |dir: &std::path::Path, id: &str, status: &str, updated_at: u64, mark: u64| {
            let mut task: crate::tasks::TaskRecord = serde_json::from_value(serde_json::json!({
                "id": id,
                "title": id,
                "status": status,
                "labels": ["tm-defect"],
                "created_at": 1,
                "updated_at": updated_at
            }))
            .unwrap();
            if mark > 0 {
                task.field_marks.insert("status".into(), mark);
            }
            crate::tasks::write_record(dir, &task).unwrap();
        };
        // stale open copy in the project lane, newer canceled copy in the global lane.
        write(&project_dir, "t-moved", "open", 100, 0);
        write(&global_dir, "t-moved", "canceled", 200, 200);
        // genuinely open task in the project lane must stay visible.
        write(&project_dir, "t-still-open", "open", 150, 0);

        let filter = crate::tasks::TaskFilter {
            include_terminal: false,
            labels: vec!["tm-defect".into()],
            bodies: false,
            ..crate::tasks::TaskFilter::everything()
        };
        let ids: Vec<String> = super::read_task_list(&project_root, false, false, filter)
            .unwrap()
            .tasks
            .into_iter()
            .map(|task| task.id)
            .collect();
        assert_eq!(ids, vec!["t-still-open"]);
    }

    #[test]
    fn task_note_survives_daemon_replacement() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        if crate::test_env::run_in_isolated_process() {
            return;
        }
        let (mut guard, _home) = crate::test_env::EnvGuard::isolated_home();
        guard.remove_var("TM_SESSION");
        guard.remove_var("TM_TOKEN");
        let old = TcpListener::bind("127.0.0.1:0").unwrap();
        let new = TcpListener::bind("127.0.0.1:0").unwrap();
        let info_path = crate::paths::serve_info_path().unwrap();
        let info = |pid, addr| crate::serve::ServeInfo {
            pid,
            addr,
            token: None,
            isolated: false,
        };
        std::fs::write(
            &info_path,
            serde_json::to_vec(&info(
                std::process::id(),
                old.local_addr().unwrap().to_string(),
            ))
            .unwrap(),
        )
        .unwrap();
        let _restart = crate::daemon_restart::RestartGuard::acquire().unwrap();
        let new_info = serde_json::to_vec(&info(
            std::process::id() + 1,
            new.local_addr().unwrap().to_string(),
        ))
        .unwrap();
        let read_body = |stream: &mut std::net::TcpStream, mut request: Vec<u8>| {
            let start = request.windows(4).position(|s| s == b"\r\n\r\n").unwrap() + 4;
            let headers = String::from_utf8_lossy(&request[..start]).to_ascii_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            while request.len() < start + length {
                let mut chunk = [0; 1024];
                let count = stream.read(&mut chunk).unwrap();
                assert_ne!(count, 0);
                request.extend_from_slice(&chunk[..count]);
            }
            serde_json::from_slice::<serde_json::Value>(&request[start..start + length]).unwrap()
        };
        let server = std::thread::spawn(move || {
            let (mut first, request) =
                crate::test_loopback::accept_http_request(&old, "POST /api/task-notes ");
            let first_body = read_body(&mut first, request);
            drop(old);
            let refusal =
                r#"{"error":"route authorization policy is missing for POST /api/task-notes"}"#;
            write!(first, "HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{refusal}", refusal.len()).unwrap();
            drop(first);
            std::thread::sleep(std::time::Duration::from_millis(300));
            std::fs::write(info_path, new_info).unwrap();
            let (mut second, request) =
                crate::test_loopback::accept_http_request(&new, "POST /api/task-notes ");
            let second_body = read_body(&mut second, request);
            write!(
                second,
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]"
            )
            .unwrap();
            (first_body, second_body)
        });
        let client = crate::commands::federated::DaemonClient::load().unwrap();
        let body = serde_json::json!({"ids": ["t-example"], "note": "keep this note", "owner_status": "working: example"});
        assert!(matches!(
            super::post_task_update(&client, "/api/task-notes", &body, Some(std::process::id()))
                .unwrap(),
            super::UpdateResponse::Legacy(_)
        ));
        let (first, second) = server.join().unwrap();
        assert_eq!(first, body);
        assert_eq!(second, body);
    }

    #[test]
    fn refused_remote_does_not_block_durable_batch_update() {
        if crate::test_env::run_in_isolated_process() {
            return;
        }
        let (_guard, _home) = crate::test_env::EnvGuard::isolated_home();
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        let remote = temp.path().join("remote.git");
        std::fs::create_dir(&repo).unwrap();
        let git = |cwd: &std::path::Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(cwd)
                .args([
                    "-c",
                    "user.name=fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "-c",
                    "core.hooksPath=/dev/null",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&repo, &["init", "-q"]);
        git(&repo, &["commit", "--allow-empty", "-qm", "fixture"]);
        git(
            temp.path(),
            &["init", "-q", "--bare", remote.to_str().unwrap()],
        );
        git(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(
            &remote,
            &[
                "config",
                "core.hooksPath",
                remote.join("hooks").to_str().unwrap(),
            ],
        );
        crate::tasks::git_task_fixture(&repo);
        let dir = crate::tasks::project_dir_for_cwd(&repo);
        let mut ids = Vec::new();
        for n in 0..2 {
            let task = crate::tasks::create(
                &dir,
                None,
                crate::tasks::TaskPatch {
                    title: Some(format!("refused {n}")),
                    add_assignees: vec!["p9old".into()],
                    ..Default::default()
                },
            )
            .unwrap();
            ids.push(task.id);
        }
        crate::tasks::publish_acked(&dir, &ids).unwrap();
        let hook = remote.join("hooks/pre-receive");
        std::fs::write(&hook, "#!/bin/sh\ncat >/dev/null\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        for id in &ids {
            crate::tasks::apply_patch(
                &dir,
                id,
                crate::tasks::TaskPatch {
                    add_assignees: vec!["p9new".into()],
                    remove_assignees: vec!["p9old".into()],
                    ..Default::default()
                },
            )
            .expect("ordinary updates return after the durable local save");
        }
        let error = crate::tasks::publish_acked(&dir, &ids)
            .expect_err("the background publication must retain the refusal");
        assert!(format!("{error:#}").contains("not published"), "{error:#}");
        for id in &ids {
            let stored = crate::tasks::load_record(&dir, id).unwrap();
            assert_eq!(
                stored.assignees,
                ["p9new"],
                "the refused batch stays durable locally for the outbox"
            );
            assert!(crate::tasks::task_publication_pending(&dir, id));
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(&remote)
                .args(["show", &format!("refs/team-machine/tasks/{id}")])
                .output()
                .unwrap();
            assert!(output.status.success());
            let published =
                crate::tasks::parse(&String::from_utf8(output.stdout).unwrap()).unwrap();
            assert_eq!(
                published.assignees,
                ["p9old"],
                "a refused publication never lands on the remote"
            );
        }
    }

    #[test]
    fn fleet_ownership_requires_a_complete_owner_or_explicit_live_evidence() {
        {
            let snapshot = serde_json::json!({
                "truncated": false,
                "fleet": {"machines": [
                    {"machine_id": "mc-a", "state": "complete"},
                    {"machine_id": "mc-b", "state": "stale"},
                ]},
                "sessions": [
                    {"id": "p1", "machine_id": "mc-a", "live": true},
                    {"id": "p2", "machine_id": "mc-a", "live": false},
                    {"id": "p4", "machine_id": "mc-b", "live": false},
                ],
            });
            let owner = |id: &str| match id {
                "p3" => Some("mc-a".to_string()),
                "p5" => Some("mc-b".to_string()),
                _ => None,
            };
            let ended = ended_from_snapshot(&snapshot, ["p1", "p2", "p3", "p4", "p5", "p6"], owner);
            assert_eq!(
                ended.into_iter().collect::<Vec<_>>(),
                ["p2", "p3"],
                "live p1 stays; p4/p5 sit on a stale owner and p6 has no known owner, so neither proves an end"
            );

            // a truncated window omits sessions it never listed: a known complete
            // owner no longer proves p3 ended, while listed rows still decide.
            let truncated = serde_json::json!({
                "truncated": true,
                "fleet": snapshot["fleet"].clone(),
                "sessions": snapshot["sessions"].clone(),
            });
            let ended =
                ended_from_snapshot(&truncated, ["p1", "p2", "p3", "p4", "p5", "p6"], owner);
            assert_eq!(
                ended.into_iter().collect::<Vec<_>>(),
                ["p2"],
                "omitted p3 stays unknown on a truncated window; listed not-live p2 still ends"
            );
            let mut unflagged = snapshot.clone();
            unflagged.as_object_mut().unwrap().remove("truncated");
            let ended =
                ended_from_snapshot(&unflagged, ["p1", "p2", "p3", "p4", "p5", "p6"], owner);
            assert_eq!(
                ended.into_iter().collect::<Vec<_>>(),
                ["p2"],
                "a snapshot without the truncated flag cannot show omitted p3 gone"
            );
            let mut malformed = snapshot.clone();
            malformed["truncated"] = serde_json::json!("false");
            let ended =
                ended_from_snapshot(&malformed, ["p1", "p2", "p3", "p4", "p5", "p6"], owner);
            assert_eq!(
                ended.into_iter().collect::<Vec<_>>(),
                ["p2"],
                "a non-boolean truncated flag is not an explicit false"
            );
        }

        {
            use std::io::Write;
            let _home = crate::machine::TempStateHome::new();
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind fixture");
            std::fs::write(
                crate::paths::serve_info_path().expect("serve.info path"),
                serde_json::to_vec(&crate::serve::ServeInfo {
                    pid: std::process::id(),
                    addr: listener.local_addr().expect("fixture addr").to_string(),
                    token: None,
                    isolated: false,
                })
                .expect("serve.info json"),
            )
            .expect("write serve.info");
            std::thread::spawn(move || {
                let machine_request = "GET /api/machines ";
                let session_request = format!(
                    "GET /api/sessions?all=true&ended=false&recent_exited={}&kind=all ",
                    crate::fleet::MAX_SESSIONS_PER_MACHINE
                );
                let (first, request) = crate::test_loopback::accept_http_request_matching(
                    &listener,
                    &[machine_request, &session_request],
                );
                // both requests must be in flight before either response arrives.
                let (machines_stream, sessions_stream) =
                    if request.starts_with(machine_request.as_bytes()) {
                        let (second, _) =
                            crate::test_loopback::accept_http_request(&listener, &session_request);
                        (first, second)
                    } else {
                        let (second, _) =
                            crate::test_loopback::accept_http_request(&listener, machine_request);
                        (second, first)
                    };
                let write_response =
                    |mut stream: std::net::TcpStream, payload: serde_json::Value| {
                        let bytes = serde_json::to_vec(&payload).unwrap();
                        write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                ).unwrap();
                        stream.write_all(&bytes).unwrap();
                    };
                write_response(
                    machines_stream,
                    serde_json::json!([
                        {
                            "machine_id": "mc-peer",
                            "online": true,
                            "projection_state": null,
                        }
                    ]),
                );
                write_response(
                    sessions_stream,
                    serde_json::json!([
                        {
                            "id": "p-live",
                            "machine_id": "mc-peer",
                            "live": true,
                            "liveness": {
                                "state": "live",
                                "projection_complete": true,
                            }
                        },
                        {
                            "id": "p-dead",
                            "machine_id": "mc-peer",
                            "live": false,
                            "liveness": {
                                "state": "dead",
                                "projection_complete": true,
                            }
                        },
                        {
                            "id": "p-stale-dead",
                            "machine_id": "mc-peer",
                            "live": false,
                            "liveness": {
                                "state": "dead",
                                "projection_complete": false,
                            }
                        },
                        {
                            "id": "p-mirrored-offline",
                            "machine_id": "mc-peer",
                            "live": false,
                            "liveness": null,
                        }
                    ]),
                );
            });

            let snapshot = super::fleet_snapshot_within(
                std::time::Duration::from_secs(3),
                crate::fleet::MAX_SESSIONS_PER_MACHINE,
            )
            .expect("cloud-off snapshot");
            assert_eq!(
                snapshot
                    .get("truncated")
                    .and_then(serde_json::Value::as_bool),
                Some(true),
                "separate /api/machines and /api/sessions reads are never an untruncated complete window"
            );
            assert_eq!(
                snapshot
                    .pointer("/fleet/machines/0/state")
                    .and_then(serde_json::Value::as_str),
                Some("missing"),
                "an online peer without a projection_state stays missing rather than synthesized complete"
            );
            let ended = ended_from_snapshot(
                &snapshot,
                [
                    "p-live",
                    "p-dead",
                    "p-stale-dead",
                    "p-mirrored-offline",
                    "p-omitted",
                ],
                |id| {
                    (id == "p-omitted" || id == "p-mirrored-offline").then(|| "mc-peer".to_string())
                },
            );
            assert_eq!(
                ended.into_iter().collect::<Vec<_>>(),
                ["p-dead"],
                "omitted holder and unprobed mirrored offline row stay unknown; explicit complete dead row resolves ended; live and incomplete rows do not"
            );
        }
    }

    #[test]
    fn task_commit_revision_uses_caller_worktree_and_stays_immutable() {
        let temp = tempfile::tempdir().unwrap();
        let primary = temp.path().join("primary");
        let worktree = temp.path().join("caller");
        std::fs::create_dir(&primary).unwrap();
        let git = |cwd: &std::path::Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(cwd)
                .args([
                    "-c",
                    "user.name=fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.hooksPath=/dev/null",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        git(&primary, &["init", "-q", "-b", "main"]);
        std::fs::write(primary.join("base.txt"), "base\n").unwrap();
        git(&primary, &["add", "base.txt"]);
        git(&primary, &["commit", "-qm", "base"]);
        let primary_sha = git(&primary, &["rev-parse", "HEAD"]);
        git(
            &primary,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "caller",
                worktree.to_str().unwrap(),
            ],
        );
        std::fs::write(worktree.join("own.txt"), "first\n").unwrap();
        git(&worktree, &["add", "own.txt"]);
        git(&worktree, &["commit", "-qm", "caller first"]);
        let first_sha = resolve_commit_link(&worktree, "HEAD").unwrap();
        assert_ne!(first_sha, primary_sha);
        assert_eq!(first_sha, git(&worktree, &["rev-parse", "HEAD"]));
        assert_eq!(resolve_commit_link(&worktree, "main").unwrap(), primary_sha);
        let task_dir = temp.path().join("tasks");
        let task = crate::tasks::create(
            &task_dir,
            None,
            crate::tasks::TaskPatch {
                title: Some("caller commit".into()),
                ..Default::default()
            },
        )
        .unwrap();
        crate::tasks::link_commit(&task_dir, &task.id, &first_sha).unwrap();
        std::fs::write(worktree.join("own.txt"), "second\n").unwrap();
        git(&worktree, &["add", "own.txt"]);
        git(&worktree, &["commit", "-qm", "caller second"]);
        assert_ne!(resolve_commit_link(&worktree, "HEAD").unwrap(), first_sha);
        assert_eq!(resolve_commit_link(&worktree, "HEAD~1").unwrap(), first_sha);
        assert_eq!(
            crate::tasks::load_record(&task_dir, &task.id)
                .unwrap()
                .commits,
            [first_sha.clone()]
        );
        assert!(resolve_commit_link(&worktree, "missing-reference").is_err());
        assert!(resolve_commit_link(&worktree, "HEAD^{tree}").is_err());
        assert!(resolve_commit_link(&worktree, "--all").is_err());
        // an abbreviation resolves to the full id, or fails where it names nothing.
        assert_eq!(
            resolve_commit_link(&worktree, &first_sha[..10]).unwrap(),
            first_sha
        );
        assert!(resolve_commit_link(temp.path(), "deadbeef").is_err());
    }
}
