//! The fleet task store. Lanes retain a local read cache and compare-and-set writes
//! against the selected authority through the daemon's `/api/task-store/*` routes.

use std::collections::HashMap;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Serializer;
use serde::ser::SerializeSeq;

use crate::fleet::{
    FleetError, FleetErrorCode, FleetTask, TaskGetQuery, TaskListQuery, TaskListResponse,
    TaskPutOutcome, TaskPutRequest,
};
use crate::tasks::TaskRecord;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_ATTEMPTS: usize = 8;
/// how long a request waits out a restarting sidecar.
const RESTART_BUDGET: Duration = Duration::from_secs(90);
/// the edge caps a sealed record at 1,000,000 base64 characters.
pub(crate) const MAX_RECORD_BYTES: usize = 740_000;
/// closed tasks older than this stay out of a lane refresh.
const REFRESH_WINDOW_MS: u64 = 14 * 24 * 60 * 60 * 1000;
const REFRESH_INTERVAL: Duration = Duration::from_secs(10);
/// how often a cloud lane reconciles locally-open cached tasks against the store's
/// open set so tasks moved to another lane or closed outside the window are evicted.
const RECONCILE_INTERVAL: Duration = Duration::from_secs(5 * 60);
const REFRESH_SKEW_MS: u64 = 5 * 60 * 1000;
pub(crate) const REFRESH_STAMP: &str = ".cloud-refresh";
const RECONCILE_STAMP: &str = ".cloud-reconcile";

pub(crate) fn refresh_due(dir: &Path) -> bool {
    std::fs::metadata(dir.join(REFRESH_STAMP))
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| at.elapsed().ok())
        .is_none_or(|age| age >= REFRESH_INTERVAL)
}

pub(crate) fn uses_local_authority() -> Result<bool> {
    Ok(crate::config_engine::runtime_global_engine()?.tasks.store
        == Some(crate::config_engine::TaskStoreKind::Zero))
}

pub(crate) fn cloud_projection_allowed() -> bool {
    crate::config_engine::runtime_global_engine().is_ok_and(|engine| {
        engine.tasks.store != Some(crate::config_engine::TaskStoreKind::Zero)
            || engine
                .machines
                .get("defaults")
                .and_then(|policy| policy.cloud_writer)
                .unwrap_or(true)
    })
}

/// The fleet key of a lane whose authority is the task store.
pub(crate) fn cloud_lane_key(git_dir: &Path, remote: Option<&str>, global: bool) -> Option<String> {
    let snapshot = crate::config_engine::runtime_global_snapshot().ok()?;
    let tasks = &snapshot.engine.as_ref()?.value.tasks;
    let all = matches!(
        tasks.store,
        Some(
            crate::config_engine::TaskStoreKind::Cloud | crate::config_engine::TaskStoreKind::Zero
        )
    );
    if !all && tasks.cloud_lanes.is_empty() {
        return None;
    }
    let key = lane_key(git_dir, remote, global)?;
    (all || tasks.cloud_lanes.contains(&key)).then_some(key)
}

/// The fleet-wide name of a Git task lane: the repository its clones share, from
/// `origin` (or the task remote when there is none) without scheme, user or
/// `.git`. A clone of a local path takes that repository's name, and an SSH host
/// alias resolves to its host, so every clone of one repository shares its tasks.
/// A global lane is its task remote's repository, prefixed `global:`. `None` for
/// a lane without a remote, which stays on this machine.
type LaneKeys = Mutex<HashMap<(PathBuf, String, bool), String>>;

pub(crate) fn lane_key(git_dir: &Path, remote: Option<&str>, global: bool) -> Option<String> {
    static KEYS: OnceLock<LaneKeys> = OnceLock::new();
    let remote = remote?;
    let memo = KEYS.get_or_init(Default::default);
    let slot = (git_dir.to_path_buf(), remote.to_string(), global);
    if let Some(key) = memo.lock().expect("task lane keys").get(&slot) {
        return Some(key.clone());
    }
    let url = if global {
        remote_url(git_dir, remote)?
    } else {
        remote_url(git_dir, "origin").or_else(|| remote_url(git_dir, remote))?
    };
    let key = format!(
        "{}{}",
        if global { "global:" } else { "" },
        repository_name(&url)?
    );
    memo.lock()
        .expect("task lane keys")
        .insert(slot, key.clone());
    Some(key)
}

fn remote_url(git_dir: &Path, remote: &str) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(git_dir)
        .args(["remote", "get-url", remote])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn repository_name(url: &str) -> Option<String> {
    let mut url = url.to_string();
    // a clone of a local checkout names whatever that checkout clones.
    for _ in 0..4 {
        let path = url.strip_prefix("file://").unwrap_or(&url);
        if !(path.starts_with('/') || path.starts_with('.') || path.starts_with('~')) {
            break;
        }
        let output = std::process::Command::new("git")
            .args(["-C", path, "remote", "get-url", "origin"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        url = String::from_utf8_lossy(&output.stdout).trim().to_string();
    }
    let ssh = !url.contains("://") || url.starts_with("ssh://");
    let normalized = normalize_url(&url);
    let (host, path) = normalized.split_once('/')?;
    let host = if ssh {
        ssh_hostname(host)
    } else {
        host.to_string()
    };
    Some(format!("{host}/{path}"))
}

/// The host an SSH alias such as `github-work` connects to, per `ssh -G`.
fn ssh_hostname(alias: &str) -> String {
    let alias = alias.split_once(':').map_or(alias, |(host, _)| host);
    std::process::Command::new("ssh")
        .args(["-G", alias])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .find_map(|line| line.strip_prefix("hostname ").map(str::to_ascii_lowercase))
        })
        .unwrap_or_else(|| alias.to_string())
}

fn normalize_url(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let rest = rest.rsplit_once('@').map_or(rest, |(_, rest)| rest);
    // scp form `host:owner/repo`; a port follows `://` forms only.
    let rest = if url.contains("://") {
        rest.to_string()
    } else {
        rest.replacen(':', "/", 1)
    };
    let rest = rest.trim_end_matches('/').trim_end_matches(".git");
    match rest.split_once('/') {
        Some((host, path)) => format!("{}/{path}", host.to_ascii_lowercase()),
        None => rest.to_ascii_lowercase(),
    }
}

/// Every write is a compare-and-set, so a request the daemon or its sidecar dropped
/// while restarting is safe to send again.
fn post<T: serde::de::DeserializeOwned>(op: &str, body: serde_json::Value) -> Result<T> {
    let started = std::time::Instant::now();
    let retry_read = op == "list" || (op == "get" && body.get("after_version").is_none());
    loop {
        let result = crate::commands::federated::DaemonClient::load_without_waiting()
            .context("the task store needs the local daemon")
            .map_err(|error| (true, error))
            .and_then(|client| {
                client
                    .post_json_with_timeout(
                        &format!("/api/task-store/{op}"),
                        &body,
                        REQUEST_TIMEOUT,
                    )
                    .map_err(|error| {
                        (
                            crate::commands::federated::service_unavailable(&error)
                                || (retry_read
                                    && error.downcast_ref::<FleetError>().is_some_and(|error| {
                                        matches!(
                                            error.code,
                                            FleetErrorCode::DeadlineExceeded
                                                | FleetErrorCode::Internal
                                        )
                                    })),
                            error,
                        )
                    })
            });
        match result {
            Ok(value) => return Ok(value),
            Err((true, _)) if started.elapsed() < RESTART_BUDGET => {
                std::thread::sleep(Duration::from_secs(2));
            }
            Err((_, error)) => return Err(error),
        }
    }
}

pub(crate) fn get(id: &str) -> Result<Option<FleetTask>> {
    get_after(id, None)
}

/// Single-shot bounded read used for recovery when local cache evidence is absent.
pub(crate) fn get_once_bounded(id: &str, timeout: Duration) -> Result<Option<FleetTask>> {
    if uses_local_authority()? && crate::federation::Network::load()?.is_none() {
        return crate::task_store_local::local_store()?.get_sync(id);
    }
    let client = crate::commands::federated::DaemonClient::load_without_waiting()
        .context("the task store needs the local daemon")?;
    client.post_json_with_timeout(
        "/api/task-store/get",
        &TaskGetQuery {
            id: id.into(),
            after_version: None,
        },
        timeout,
    )
}

pub(crate) fn get_after(id: &str, after_version: Option<u64>) -> Result<Option<FleetTask>> {
    post(
        "get",
        serde_json::to_value(TaskGetQuery {
            id: id.into(),
            after_version,
        })?,
    )
}

/// The wait supervisor owns the deadline; keep the same cursor while a daemon
/// restart interrupts its read, including when the restart outlasts `post`'s budget.
pub(crate) fn get_for_watch(id: &str, after_version: Option<u64>) -> Result<Option<FleetTask>> {
    loop {
        match get_after(id, after_version) {
            Err(error)
                if crate::commands::federated::service_unavailable(&error)
                    || error.chain().any(|cause| {
                        cause
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                            || cause.downcast_ref::<reqwest::Error>().is_some_and(|error| {
                                error.is_connect()
                                    || error.is_timeout()
                                    || error.is_request()
                                    || error.is_body()
                            })
                    }) =>
            {
                std::thread::sleep(Duration::from_secs(2));
            }
            result => return result,
        }
    }
}

/// the paths open tasks declare, in one request to the task authority.
pub(crate) fn custody_paths() -> Result<Vec<String>> {
    post("custody-paths", serde_json::json!({}))
}

fn paginate_task_list(
    project: Option<&str>,
    since: u64,
    open: bool,
    mut fetch: impl FnMut(&TaskListQuery) -> Result<TaskListResponse>,
    visit: &mut impl FnMut(FleetTask) -> Result<()>,
) -> Result<()> {
    let mut query = TaskListQuery {
        project: project.map(str::to_owned),
        since,
        open,
        after: None,
    };
    loop {
        let page = fetch(&query)?;
        anyhow::ensure!(
            !page.more || !page.tasks.is_empty(),
            "task store list returned no continuation"
        );
        for task in page.tasks {
            anyhow::ensure!(
                query.after.as_ref().is_none_or(|after| task.id > *after),
                "task store list returned an out-of-order task: {}",
                task.id
            );
            query.after = Some(task.id.clone());
            visit(task)?;
        }
        if !page.more {
            return Ok(());
        }
    }
}

pub(crate) fn scan(
    project: Option<&str>,
    since: u64,
    open: bool,
    mut visit: impl FnMut(FleetTask) -> Result<()>,
) -> Result<()> {
    paginate_task_list(
        project,
        since,
        open,
        |query| post("list", serde_json::to_value(query)?),
        &mut visit,
    )
}

/// Read directly from the local-authority store (`tasks.store: zero`) without
/// going through this daemon's loopback HTTP listener, so pre-bind cold
/// bootstrap reaches the coordinator board before the server binds.
pub(crate) fn scan_zero_authority(
    project: Option<&str>,
    since: u64,
    open: bool,
    mut visit: impl FnMut(FleetTask) -> Result<()>,
) -> Result<()> {
    if crate::federation::Network::load()?.is_none() {
        let store = crate::task_store_local::local_store()?;
        return paginate_task_list(project, since, open, |query| store.list(query), &mut visit);
    }
    let client =
        crate::commands::federated::DaemonClient::load_paired_coordinator(Duration::from_secs(2))?;
    paginate_task_list(
        project,
        since,
        open,
        |query| client.post_json_with_timeout("/api/task-store/relay/list", query, REQUEST_TIMEOUT),
        &mut visit,
    )
}

/// Write every stored task to `<dir>/tasks-<utc date>.json` and drop exports
/// older than `keep_days`. Returns the file written and how many tasks it holds.
pub(crate) fn export(dir: &Path, keep_days: u64) -> Result<(PathBuf, usize)> {
    anyhow::ensure!(
        !uses_local_authority()?,
        "cloud task export requires the cloud task store"
    );
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let path = dir.join(format!(
        "tasks-{}.json",
        chrono::Utc::now().format("%Y-%m-%d")
    ));
    let mut tmp = tempfile::NamedTempFile::new_in(dir)
        .with_context(|| format!("create export in {}", dir.display()))?;
    let mut output = BufWriter::new(tmp.as_file_mut());
    let mut serializer = serde_json::Serializer::new(&mut output);
    let mut records = serializer.serialize_seq(None)?;
    let mut count = 0;
    scan(None, 0, false, |task| {
        records.serialize_element(&task)?;
        count += 1;
        Ok(())
    })?;
    records.end()?;
    output.flush()?;
    drop(output);
    tmp.persist(&path)
        .with_context(|| format!("replace {}", path.display()))?;
    let keep = Duration::from_secs(keep_days * 24 * 60 * 60);
    for entry in std::fs::read_dir(dir)?.flatten() {
        let expired = entry.file_name().to_string_lossy().starts_with("tasks-")
            && entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|at| at.elapsed().ok())
                .is_some_and(|age| age > keep);
        if expired {
            std::fs::remove_file(entry.path())
                .with_context(|| format!("remove {}", entry.path().display()))?;
        }
    }
    Ok((path, count))
}

pub(crate) fn put(request: &TaskPutRequest) -> Result<TaskPutOutcome> {
    post("put", serde_json::to_value(request)?)
}

pub(crate) struct VersionedTask {
    pub record: TaskRecord,
    pub version: u64,
}

impl TryFrom<&FleetTask> for VersionedTask {
    type Error = anyhow::Error;

    fn try_from(task: &FleetTask) -> Result<Self> {
        let record = crate::tasks::parse(&task.record)?;
        anyhow::ensure!(record.id == task.id, "cloud task row has a mismatched id");
        Ok(Self {
            record,
            version: task.version,
        })
    }
}

fn put_request(project: &str, base_version: u64, record: &TaskRecord) -> Result<TaskPutRequest> {
    Ok(TaskPutRequest {
        id: record.id.clone(),
        project: project.to_string(),
        base_version,
        status: record.status.as_str().to_string(),
        claimed_by: record.claimed_by.clone(),
        updated_at: record.updated_at,
        record: {
            let text = crate::tasks::to_file_string(record)?;
            anyhow::ensure!(
                text.len() <= MAX_RECORD_BYTES,
                "task `{}` is {} KB, over the cloud task store's {} KB limit",
                record.id,
                text.len() / 1024,
                MAX_RECORD_BYTES / 1024
            );
            text
        },
    })
}

/// Create a task row, returning the stored row and whether it was created.
pub(crate) fn create(project: &str, record: TaskRecord) -> Result<(VersionedTask, bool)> {
    match put(&put_request(project, 0, &record)?)? {
        TaskPutOutcome::Committed { task_version } => Ok((
            VersionedTask {
                record,
                version: task_version,
            },
            true,
        )),
        TaskPutOutcome::Conflict { current } => {
            let current = match current {
                Some(task) => task,
                None => get(&record.id)?
                    .with_context(|| format!("task `{}` conflicted but has no row", record.id))?,
            };
            anyhow::ensure!(
                current.project == project,
                "task `{}` belongs to lane `{}`",
                record.id,
                current.project
            );
            Ok((VersionedTask::try_from(&current)?, false))
        }
    }
}

/// Place an imported task under `project`, keeping whichever copy changed last and
/// its timestamp. Returns whether it wrote.
pub(crate) fn import(
    project: &str,
    record: &TaskRecord,
    preserve_archive: impl Fn(&str, &TaskRecord) -> Result<()>,
) -> Result<bool> {
    for _ in 0..MAX_ATTEMPTS {
        let outcome = match get(&record.id)? {
            None => put(&put_request(project, 0, record)?)?,
            Some(task) => {
                let stored = crate::tasks::parse(&task.record)?;
                let keep = stored.updated_at > record.updated_at
                    || (stored.updated_at == record.updated_at && task.project == project);
                if keep {
                    if task.project == project {
                        return Ok(false);
                    }
                    preserve_archive(&task.project, &stored)?;
                }
                put(&put_request(
                    project,
                    task.version,
                    if keep { &stored } else { record },
                )?)?
            }
        };
        if let TaskPutOutcome::Committed { .. } = outcome {
            return Ok(true);
        }
    }
    bail!(
        "task `{}` changed under {MAX_ATTEMPTS} consecutive imports; retry",
        record.id
    )
}

/// Read, change and compare-and-set one task until a write lands on the version it
/// read. `cached` supplies a task this lane holds that the store has not seen, which
/// the first write publishes. Version zero is an unchanged, unpublished record. The
/// change receives the current lane and can select a destination for the write.
/// the stored task and its lane are returned together.
pub(crate) fn mutate(
    project: &str,
    task_id: &str,
    cached: impl Fn() -> Result<TaskRecord>,
    mut change: impl FnMut(&str, &mut TaskRecord) -> Result<(bool, Option<String>)>,
) -> Result<(VersionedTask, String)> {
    for _ in 0..MAX_ATTEMPTS {
        let (base_version, held, mut record) = match get(task_id)? {
            Some(task) => (
                task.version,
                task.project,
                crate::tasks::parse(&task.record)?,
            ),
            None => (0, project.to_string(), cached()?),
        };
        let (changed, destination) = change(&held, &mut record)?;
        let lane = destination.unwrap_or_else(|| held.clone());
        if !changed && lane == held {
            let unchanged = VersionedTask {
                record,
                version: base_version,
            };
            return Ok((unchanged, held));
        }
        record.updated_at = crate::session::now_ms();
        match put(&put_request(&lane, base_version, &record)?)? {
            TaskPutOutcome::Committed { task_version } => {
                let stored = VersionedTask {
                    record,
                    version: task_version,
                };
                return Ok((stored, lane));
            }
            TaskPutOutcome::Conflict { .. } => continue,
        }
    }
    bail!("task `{task_id}` changed under {MAX_ATTEMPTS} consecutive writes; retry")
}

/// Bring a lane cache up to the store: open tasks and anything touched in the last
/// two weeks, or since shortly before the previous refresh once there was one.
/// Periodically runs a full open-set pass and invokes `reconcile_stale` with the
/// scan start time and every task id returned so stale/moved cache files are evicted.
pub(crate) fn refresh(
    dir: &Path,
    project: &str,
    mut write: impl FnMut(&FleetTask) -> Result<()>,
    mut reconcile_stale: impl FnMut(
        std::time::SystemTime,
        &std::collections::HashSet<String>,
    ) -> Result<()>,
) -> Result<()> {
    let stamp = dir.join(REFRESH_STAMP);
    let reconcile_stamp = dir.join(RECONCILE_STAMP);
    let last = std::fs::metadata(&stamp)
        .and_then(|meta| meta.modified())
        .ok();
    let reconcile = last.is_none()
        || std::fs::metadata(&reconcile_stamp)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|at| at.elapsed().ok())
            .is_none_or(|age| age >= RECONCILE_INTERVAL);
    let started = std::time::SystemTime::now();
    let window = crate::session::now_ms().saturating_sub(REFRESH_WINDOW_MS);
    // the margin covers writer clock skew between machines.
    let since = last
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|at| (at.as_millis() as u64).saturating_sub(REFRESH_SKEW_MS))
        .map_or(window, |at| at.max(window));
    let mut seen = reconcile.then(std::collections::HashSet::new);
    scan(Some(project), since, reconcile, |task| {
        if let Some(seen) = &mut seen {
            seen.insert(task.id.clone());
        }
        write(&task)
    })?;
    std::fs::File::create(&stamp)
        .and_then(|file| file.set_modified(started))
        .with_context(|| format!("stamp {}", stamp.display()))?;
    if let Some(seen) = &seen {
        reconcile_stale(started, seen)?;
        std::fs::File::create(&reconcile_stamp)
            .and_then(|file| file.set_modified(started))
            .with_context(|| format!("stamp {}", reconcile_stamp.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn remote_urls_name_one_lane() {
        for url in [
            "git@github.com:Org/tasks.git",
            "https://github.com/Org/tasks",
            "ssh://git@GitHub.com/Org/tasks.git",
            "https://token@github.com/Org/tasks.git/",
        ] {
            assert_eq!(super::normalize_url(url), "github.com/Org/tasks", "{url}");
        }
    }
}
