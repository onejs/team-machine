//! `tm wait` and `tm session wake`: detach a slow command, sleep for its whole deadline in one call, and get woken early when it finishes (codex cannot end a turn on command, and polling costs a full inference each time). a supervisor process owns the command, enforces the deadline and wakes the session.

use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::harness::Harness;
use crate::session;

/// a wait with no deadline is indistinguishable from a wedged agent.
const DEFAULT_TIMEOUT_MS: u64 = 30 * 60 * 1000;
/// `clock.sleep` refuses more than 12h.
const MAX_TIMEOUT_MS: u64 = 12 * 60 * 60 * 1000;
const DEFAULT_TAIL_LINES: usize = 10;
const DEFAULT_LIST_JOBS: usize = 30;
const DEFAULT_TAIL_BYTES: u64 = 8 * 1024;
const COMMAND_PREVIEW_CHARS: usize = 512;
/// one output line in a tail, so a base64 payload cannot fill the window.
const TAIL_LINE_CHARS: usize = 512;
const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// a wall-clock jump this long between polls means the machine slept or the supervisor was stopped.
const SUSPENSION_GAP_MS: u64 = 60_000;
const WATCHER_ACTOR_ENV: [(&str, &str); 2] = [
    ("TM_SESSION", "TM_WAIT_CALLER_SESSION"),
    ("TM_TOKEN", "TM_WAIT_CALLER_TOKEN"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitRequest {
    Start {
        command: String,
        pid: Option<u32>,
        route_execution_target: Option<bool>,
        timeout: Option<String>,
        wall_timeout: Option<String>,
        label: Option<String>,
        session: Option<String>,
        reply: bool,
        own_command: bool,
        rearm_on_reboot: bool,
        json: bool,
    },
    Status {
        job: String,
        full: bool,
        json: bool,
    },
    Cancel {
        job: String,
        json: bool,
    },
    Transfer {
        job: String,
        session: String,
        json: bool,
    },
    List {
        json: bool,
        session: Option<String>,
        all: bool,
        full: bool,
    },
    Supervise {
        job: String,
    },
    ProcessExit {
        pid: u32,
        timeout_ms: Option<u64>,
    },
    Open {
        session: String,
    },
}

#[derive(clap::Args, Debug, Clone, PartialEq, Eq)]
pub struct WakeRequest {
    #[arg(value_name = "SESSION", help = "Session to wake")]
    pub session: String,
    #[arg(
        short = 'm',
        long = "message",
        value_name = "TEXT",
        help = "What to tell the session on wake"
    )]
    pub message: String,
    #[arg(
        long = "in",
        value_name = "DURATION",
        help = "Wake after this long instead of now (max 12h)"
    )]
    pub delay: Option<String>,
    #[arg(long, help = "Emit the result as JSON")]
    pub json: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitState {
    Running,
    Finished,
    TimedOut,
    Failed,
    Lost,
    Cancelled,
}

impl WaitState {
    fn as_str(self) -> &'static str {
        match self {
            WaitState::Running => "running",
            WaitState::Finished => "finished",
            WaitState::TimedOut => "timed-out",
            WaitState::Failed => "failed",
            WaitState::Lost => "lost",
            WaitState::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitRecovery {
    Watch { armer: Option<String> },
    LocalProcess,
    Reminder { due_at_ms: u64 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaitJob {
    pub id: String,
    pub command: String,
    pub cwd: String,
    pub label: Option<String>,
    /// what to say on wake; `tm session wake --in` sets it so a scheduled wake delivers the written text instead of a report about a `sleep`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// the session to wake; `None` outside a wrapped session.
    pub session: Option<String>,
    pub started_at_ms: u64,
    pub timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_timeout_ms: Option<u64>,
    pub state: WaitState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// kernel start time of `pid`, read at spawn: a pid whose start time no longer matches was recycled and is never signalled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid_started_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor_started_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor_armed_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<u64>,
    /// exactly what the daemon said about the wake. a mid-turn send that reaches the composer but cannot be confirmed is neither success nor failure, so only the real line can tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_bytes: Option<u64>,
    #[serde(default)]
    pub wake_pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<WaitRecovery>,
    /// when the watcher last reported progress (touched `TM_WAIT_PROGRESS`). progress restarts the deadline, so `--timeout` means "this long with nothing happening" for such a watcher.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_at_ms: Option<u64>,
    /// when the watcher last wrote `healthy <detail>` to `TM_WAIT_OBSERVED`. never restarts the deadline; two healthy expiries may rearm while stuck ones may not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_ms: Option<u64>,
    /// bounded so a chatty watcher cannot bloat the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_summary: Option<String>,
    // raw peer commands keep their original parent so cancellation can reconcile handoffs after the old client exits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) remote_commands: Vec<WaitedRemoteCommand>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WaitedRemoteCommand {
    id: String,
    parent_at_launch: String,
}

impl WaitJob {
    fn deadline_ms(&self) -> u64 {
        let base = self
            .progress_at_ms
            .map_or(self.started_at_ms, |at| at.max(self.started_at_ms));
        let deadline = base.saturating_add(self.timeout_ms);
        self.wall_timeout_ms.map_or(deadline, |cap| {
            deadline.min(self.started_at_ms.saturating_add(cap))
        })
    }

    fn renewed(&self) -> bool {
        self.progress_at_ms.is_some()
    }

    fn elapsed_ms(&self, now_ms: u64) -> u64 {
        self.finished_at_ms
            .unwrap_or(now_ms)
            .saturating_sub(self.started_at_ms)
    }
}

fn jobs_dir() -> Result<PathBuf> {
    let dir = crate::paths::state_dir()?.join("waits");
    fs::create_dir_all(&dir)
        .with_context(|| format!("create wait job directory {}", dir.display()))?;
    Ok(dir)
}

/// settled records move out of `waits/` so hot active-wait scans stay small.
fn finished_dir() -> Result<PathBuf> {
    let dir = jobs_dir()?.join("finished");
    fs::create_dir_all(&dir)
        .with_context(|| format!("create finished wait job directory {}", dir.display()))?;
    Ok(dir)
}

fn record_path(id: &str) -> Result<PathBuf> {
    Ok(record_path_in(&jobs_dir()?, id))
}

fn finished_record_path(id: &str) -> Result<PathBuf> {
    Ok(record_path_in(&finished_dir()?, id))
}

fn record_path_in(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.json"))
}

const REPLY_WATCHER_SCRIPT: &str = "agent-reply.ts";
const LEGACY_REPLY_WATCHER_SCRIPT: &str = "watch-agent-reply.sh";
const TASK_WATCHER_SCRIPT: &str = "git-task.ts";

pub(crate) fn file_contains_watcher_command(file: &str, pattern: &str) -> String {
    let script = include_str!("../../scripts/watch/file.ts");
    let (_, body) = script.split_once('\n').expect("file watcher shebang");
    crate::commands::spawn::shell_words(&[
        "bun".into(),
        "--no-env-file".into(),
        "-e".into(),
        format!("process.argv.splice(1, 0, 'file.ts');\n{body}"),
        "--".into(),
        file.into(),
        pattern.into(),
    ])
}

pub(crate) fn reply_watcher_command(sessions: &[String]) -> Result<String> {
    for session in sessions {
        if session.is_empty()
            || !session
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@'))
        {
            bail!("--reply takes session ids or slugs, got `{session}`");
        }
    }
    let script = checkout_script("scripts/watch", REPLY_WATCHER_SCRIPT)?;
    let targets = sessions
        .iter()
        .map(|session| {
            let resolved = crate::session::resolve_id(session).unwrap_or_else(|_| session.clone());
            crate::succession::current_or_self(&resolved)
        })
        .collect::<Vec<_>>()
        .join(" ");
    Ok(format!("bun '{script}' {targets}"))
}

pub(crate) fn task_watcher_command(task: &str) -> Result<String> {
    if task.is_empty() || !task.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        bail!("--task takes a task id, got `{task}`");
    }
    let cwd = std::env::current_dir().context("read current directory")?;
    let (dir, task) = crate::tasks::locate_for_read(&cwd, task)?;
    let record = crate::tasks::load_record_for_read(&dir, &task)?;
    anyhow::ensure!(
        record.status != crate::tasks::TaskStatus::Open
            || record.claimed_by.is_some()
            || !record.assignees.is_empty(),
        "task {task} is open with no claim or assignee, so nothing will finish it: do it yourself, \
         or assign it (`tm task update {task} --assignee <session>`) and then wait"
    );
    if crate::tasks::cloud_lane(&dir).is_some() || crate::tasks::task_lane_is_machine_local(&dir) {
        let exe = crate::activity::shell_quote(&std::env::current_exe()?.to_string_lossy());
        let dir =
            crate::activity::shell_quote(dir.to_str().context("task lane path is not Unicode")?);
        let claimer = crate::activity::shell_quote(record.claimed_by.as_deref().unwrap_or(""));
        return Ok(format!("{exe} task watch-record -- {task} {dir} {claimer}"));
    }
    let (repo, _) = crate::tasks::lane_repo_for_cwd(&cwd, &task)?;
    task_watcher_command_in(&task, &repo, record.claimed_by.as_deref())
}

pub(crate) fn watch_task_record(id: &str, dir: &Path, claimer: &str) -> Result<i32> {
    use crate::tasks::{self, TaskStatus};
    use notify::{RecursiveMode, Watcher};

    let project = tasks::cloud_lane(dir);
    let local_watch = if project.is_none() {
        anyhow::ensure!(tasks::task_lane_is_machine_local(dir), "task lane uses Git");
        let (signal, changed) = std::sync::mpsc::sync_channel(1);
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if event.is_err()
                    || event.is_ok_and(|event| {
                        !matches!(event.kind, notify::EventKind::Access(_))
                            && event
                                .paths
                                .iter()
                                .any(|path| path.extension().is_some_and(|ext| ext == "md"))
                    })
                {
                    let _ = signal.try_send(());
                }
            })?;
        watcher.watch(dir, RecursiveMode::NonRecursive)?;
        Some((watcher, changed))
    } else {
        None
    };
    let read = |id: &str, after: Option<u64>| -> Result<Option<(tasks::TaskRecord, Option<u64>)>> {
        let Some(project) = project.as_deref() else {
            return Ok(Some((tasks::load_record(dir, id)?, None)));
        };
        match crate::task_store::get_for_watch(id, after)? {
            Some(task) => {
                anyhow::ensure!(
                    task.project == project,
                    "task `{id}` moved to lane `{}`",
                    task.project
                );
                anyhow::ensure!(
                    task.version > after.unwrap_or(0),
                    "task `{id}` returned an unchanged version"
                );
                let task = crate::task_store::VersionedTask::try_from(&task)?;
                Ok(Some((task.record, Some(task.version))))
            }
            None if after.is_some() => Ok(None),
            None => Ok(Some((tasks::load_frozen_record(dir, id)?, None))),
        }
    };
    let mut after = None;
    let mut previous_status = None;
    let mut previous_claimer = (!claimer.is_empty()).then(|| claimer.to_owned());
    loop {
        let Some((record, version)) = read(id, after)? else {
            continue;
        };
        after = version;
        let mut status = record.status;
        let blockers = record.blockers();
        if !status.is_terminal() && !blockers.is_empty() {
            let mut records = vec![record.clone()];
            for id in blockers {
                let (blocker, _) =
                    read(&id, None)?.context("unversioned task read returned no task")?;
                records.push(blocker);
            }
            tasks::dependency_statuses(&mut records);
            status = records[0].status;
        }
        if previous_status != Some(status) {
            println!("{id}: {}", status.as_str());
            previous_status = Some(status);
        }
        match status {
            TaskStatus::Done | TaskStatus::Blocked => {
                println!(
                    "{}",
                    serde_json::json!({
                        "task": id, "status": status, "commits": record.commits,
                    })
                );
                return Ok(0);
            }
            TaskStatus::Canceled => bail!("task canceled without completing the condition"),
            _ => {}
        }
        if record.claimed_by.is_none()
            && let Some(released_by) = previous_claimer
        {
            println!(
                "{}",
                serde_json::json!({
                    "task": id, "status": status, "released_by": released_by,
                })
            );
            return Ok(0);
        }
        previous_claimer = record.claimed_by;
        if let Some((_, changed)) = &local_watch {
            changed.recv().context("task file watch stopped")?;
        }
    }
}

pub(crate) fn board_watcher_command(
    lane: &str,
    session: Option<&str>,
    done: Option<usize>,
    digest: &str,
    timeout: &mut Option<String>,
    wall_timeout: Option<&str>,
) -> Result<String> {
    let (_, lane) = crate::tasks::locate_for_read(&std::env::current_dir()?, lane)?;
    let reader = crate::tasks::board::reader(session)?;
    let digest_ms = crate::timeutil::parse_duration_ms(digest)?;
    let mut limit = match timeout.as_deref() {
        Some(value) => resolve_timeout(Some(value), "--timeout")?,
        None => MAX_TIMEOUT_MS,
    };
    if wall_timeout.is_some() {
        limit = limit.min(resolve_timeout(wall_timeout, "--wall-timeout")?);
    }
    anyhow::ensure!(done != Some(0), "--done must be positive");
    anyhow::ensure!(
        digest_ms > 0 && digest_ms.saturating_add(2_000) <= limit,
        "--digest must be positive and end at least two seconds before the wait deadline"
    );
    timeout.get_or_insert_with(|| format!("{}s", limit / 1_000));
    let done = done.unwrap_or(0);
    let exe = crate::activity::shell_quote(&std::env::current_exe()?.to_string_lossy());
    let lane = crate::activity::shell_quote(&lane);
    let reader = crate::activity::shell_quote(&reader);
    Ok(format!(
        "{exe} task watch-board {lane} {reader} {done} {digest_ms}"
    ))
}

fn task_watcher_command_in(task: &str, repo: &Path, claimer: Option<&str>) -> Result<String> {
    let script = checkout_script("scripts/watch", TASK_WATCHER_SCRIPT)?;
    let repo = repo.display().to_string();
    if repo.contains('\'') {
        bail!("the task lane path {repo} contains a quote");
    }
    let claimer = crate::activity::shell_quote(claimer.unwrap_or(""));
    Ok(format!(
        "'{script}' {task} --repo '{repo}' --initial-claimer {claimer}"
    ))
}

pub(crate) fn process_watcher_command(pid: u32) -> Result<String> {
    if pid == 0 || pid > i32::MAX as u32 {
        bail!("--pid needs a positive process id");
    }
    let executable = std::env::current_exe()?
        .display()
        .to_string()
        .replace('\'', "'\\''");
    Ok(format!("'{executable}' wait --process-exit {pid}"))
}

/// a watcher script from the checkout this binary was built into, so a wait works from any repo.
fn checkout_script(directory: &str, name: &str) -> Result<String> {
    let exe = std::env::current_exe()
        .and_then(fs::canonicalize)
        .context("locate the running tm binary")?;
    let script = exe
        .ancestors()
        .map(|dir| dir.join(directory).join(name))
        .find(|script| script.is_file())
        .with_context(|| {
            format!(
                "no {directory}/{name} above {}; tm runs from its checkout's .deploy/tm, \
                 so this checkout is missing the watcher",
                exe.display()
            )
        })?;
    let script = script.display().to_string();
    if script.contains('\'') {
        bail!("the watcher path {script} contains a quote");
    }
    Ok(script)
}

fn inline_path(id: &str) -> Result<PathBuf> {
    Ok(jobs_dir()?.join(format!("{id}.inline")))
}
fn progress_path(id: &str) -> Result<PathBuf> {
    Ok(jobs_dir()?.join(format!("{id}.progress")))
}

fn covers_path(id: &str) -> Result<PathBuf> {
    Ok(jobs_dir()?.join(format!("{id}.covers")))
}

fn completion_path(job: &WaitJob) -> Result<PathBuf> {
    Ok(jobs_dir()?.join(format!("{}.{}.result", job.id, job.started_at_ms)))
}

fn observed_path(id: &str) -> Result<PathBuf> {
    Ok(jobs_dir()?.join(format!("{id}.observed")))
}

/// the watcher may write more; only this prefix is stored.
const OBSERVED_SUMMARY_MAX: usize = 512;

/// a watcher claims a healthy observation with one line `healthy <detail>`; unknown, empty or malformed content reads as no observation, keeping the rearm guard conservative.
fn parse_observed_summary(content: &str) -> Option<String> {
    let line = content.lines().next()?.trim();
    let detail = line.strip_prefix("healthy")?.strip_prefix(' ')?;
    let detail = detail.trim();
    if detail.is_empty() || detail.contains('\n') {
        return None;
    }
    let bounded: String = detail.chars().take(OBSERVED_SUMMARY_MAX).collect();
    if bounded.trim().is_empty() {
        return None;
    }
    Some(format!("healthy {}", bounded.trim()))
}

/// a bounded monitor that timed out on the clock without progress, with a valid healthy observation fresh within half its timeout. anything else reads as stuck.
fn has_healthy_observation(job: &WaitJob) -> bool {
    if job.state != WaitState::TimedOut || job.progress_at_ms.is_some() {
        return false;
    }
    let (Some(observed_at), Some(summary), Some(finished_at)) = (
        job.observed_at_ms,
        job.observed_summary.as_deref(),
        job.finished_at_ms,
    ) else {
        return false;
    };
    if parse_observed_summary(summary).as_deref() != Some(summary) {
        return false;
    }
    if observed_at < job.started_at_ms || observed_at > finished_at {
        return false;
    }
    finished_at.saturating_sub(observed_at) <= job.timeout_ms / 2
}

/// a deadline ends the local process tree (and same-session strays), never a remote or detached child: a local script that reaches a peer over ssh leaves that side running, so every timeout report carries this scope.
const LOCAL_KILL_SCOPE: &str = "local processes only; a remote or detached child survives and needs its own cleanup where it runs";

fn deadline_phrase(job: &WaitJob) -> String {
    let timeout = format_duration_ms(job.timeout_ms);
    let ran = format_duration_ms(job.elapsed_ms(session::now_ms()));
    if let Some(wall_timeout_ms) = job.wall_timeout_ms
        && job.deadline_ms() == job.started_at_ms.saturating_add(wall_timeout_ms)
    {
        format!(
            "the {} wall-clock deadline",
            format_duration_ms(wall_timeout_ms)
        )
    } else if !job.renewed() {
        format!("the {timeout} deadline")
    } else {
        format!("{timeout} with no progress from what it watches (ran {ran})")
    }
}

pub fn log_path(id: &str) -> Result<PathBuf> {
    let active = jobs_dir()?.join(format!("{id}.log"));
    if active.exists() {
        return Ok(active);
    }
    let finished = finished_dir()?.join(format!("{id}.log"));
    if finished.exists() {
        return Ok(finished);
    }
    Ok(active)
}

fn read_job_unlocked(path: &Path) -> Result<WaitJob> {
    let raw =
        fs::read_to_string(path).with_context(|| format!("read wait job {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("parse wait job {}", path.display()))
}

pub(crate) fn load_job(id: &str) -> Result<WaitJob> {
    let active = record_path(id)?;
    if active.try_exists()? {
        match load_job_at(&active) {
            Ok(job) => return Ok(job),
            Err(error) => {
                let finished = finished_record_path(id)?;
                if finished.try_exists()? {
                    return read_job_unlocked(&finished);
                }
                return Err(error);
            }
        }
    }
    let finished = finished_record_path(id)?;
    if finished.try_exists()? {
        return read_job_unlocked(&finished);
    }
    load_job_at(&active)
}

pub(crate) fn load_named_job(id: &str) -> Result<Option<WaitJob>> {
    let path = record_path(id)?;
    if path.try_exists()? {
        return match load_job_at(&path) {
            Ok(job) => Ok(Some(job)),
            Err(error) => {
                let finished = finished_record_path(id)?;
                if finished.try_exists()? {
                    read_job_unlocked(&finished).map(Some)
                } else {
                    Err(error)
                }
            }
        };
    }
    let finished = finished_record_path(id)?;
    if finished.try_exists()? {
        return read_job_unlocked(&finished).map(Some);
    }
    Ok(None)
}

/// acquiring a lock creates the file and dropping it leaves it, so a retired id (no json) must unlink it before returning. a publisher of a new record takes the lock itself and writes the json while holding it.
fn lock_record(path: &Path) -> Result<crate::session_id::FileLock> {
    let lock_path = path.with_extension("lock");
    let lock = crate::session_id::FileLock::acquire(&lock_path)?;
    match fs::metadata(path) {
        Ok(_) => Ok(lock),
        Err(error) => {
            if error.kind() == std::io::ErrorKind::NotFound {
                drop(lock);
                let _ = fs::remove_file(&lock_path);
            }
            Err(error).with_context(|| format!("read wait job {}", path.display()))
        }
    }
}

fn load_job_at(path: &Path) -> Result<WaitJob> {
    let _lock = lock_record(path)?;
    let mut job = read_job_unlocked(path)?;
    if reconcile_orphaned_job(&mut job, session::now_ms()) {
        if job.state == WaitState::Failed {
            note_orphaned(&job);
        }
        write_job_unlocked(path, &job)?;
        if job.recovery.is_some() {
            index_marker(&held_dir()?, &job.id, false)?;
        }
    }
    // a read must not start recovery while the supervisor is offering the result inline.
    if job.wake_pending
        && wake_eligible(&job)
        && !held_dir()?.join(&job.id).try_exists()?
        && !(path.with_extension("inline").exists()
            && job.supervisor_pid.is_some_and(|pid| {
                recorded_process_live(&job, pid, job.supervisor_started_ms, session::now_ms())
            }))
    {
        pending_marker(&job.id, true)?;
    }
    Ok(job)
}

pub(crate) fn store_job(job: &WaitJob) -> Result<WaitJob> {
    let path = record_path(&job.id)?;
    let lock_path = path.with_extension("lock");
    let lock = crate::session_id::FileLock::acquire(&lock_path)?;
    let mut published = job.clone();
    if !path.try_exists()? {
        let finished = finished_record_path(&job.id)?;
        if finished.try_exists()? {
            let current = read_job_unlocked(&finished)?;
            published = current.clone();
            if job.state == current.state
                && job.exit_code == current.exit_code
                && job.signal == current.signal
                && job.finished_at_ms == current.finished_at_ms
                && published.wake.is_none()
            {
                published.wake = job.wake.clone();
            }
            published.read_bytes = published
                .read_bytes
                .into_iter()
                .chain(current.read_bytes)
                .chain(job.read_bytes)
                .max();
            write_job_unlocked(&finished, &published)?;
            drop(lock);
            let _ = fs::remove_file(&lock_path);
            return Ok(published);
        }
    }
    if path.try_exists()? {
        let current = read_job_unlocked(&path)?;
        if current.state != WaitState::Running {
            published = current.clone();
            if job.state == current.state
                && job.exit_code == current.exit_code
                && job.signal == current.signal
                && job.finished_at_ms == current.finished_at_ms
                && published.wake.is_none()
            {
                published.wake = job.wake.clone();
            }
        } else {
            // routing belongs to the transfer operation: a stale supervisor snapshot must neither move the wake target back nor disarm its wake.
            published.session = current.session.clone();
            published.wake_pending = current.wake_pending || job.wake_pending;
            published.remote_commands = current.remote_commands.clone();
            published.wall_timeout_ms = current.wall_timeout_ms.or(job.wall_timeout_ms);
            if job.pid.is_none() {
                published.pid = current.pid;
                published.pid_started_ms = current.pid_started_ms;
            }
            if job.supervisor_pid.is_none() {
                published.supervisor_pid = current.supervisor_pid;
                published.supervisor_started_ms = current.supervisor_started_ms;
                published.supervisor_armed_at_ms = current.supervisor_armed_at_ms;
            }
            published.progress_at_ms = job.progress_at_ms.max(current.progress_at_ms);
            let job_newer = job.observed_at_ms.unwrap_or(0) >= current.observed_at_ms.unwrap_or(0);
            if job_newer && job.observed_at_ms.is_some() {
                published.observed_at_ms = job.observed_at_ms;
                published.observed_summary = job.observed_summary.clone();
            } else {
                published.observed_at_ms = current.observed_at_ms;
                published.observed_summary = current.observed_summary.clone();
            }
            suppress_already_delivered_wake(&mut published);
        }
        published.read_bytes = published
            .read_bytes
            .into_iter()
            .chain(current.read_bytes)
            .chain(job.read_bytes)
            .max();
    }
    write_job_unlocked(&path, &published)?;
    Ok(published)
}

fn write_job_unlocked(path: &Path, job: &WaitJob) -> Result<()> {
    let body = serde_json::to_string_pretty(job)?;
    let temp = path.with_extension("json.tmp");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&temp)
        .with_context(|| format!("write {}", temp.display()))?;
    file.write_all(body.as_bytes())?;
    file.sync_all()?;
    fs::rename(&temp, path).with_context(|| format!("publish {}", path.display()))?;
    if let Some(parent) = path.parent() {
        fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

/// short, typo-resistant, distinct from session ids. six hex digits: four collided across the fleet often enough that an agent read a peer's job as its own.
fn allocate_id() -> Result<String> {
    let dir = jobs_dir()?;
    for _ in 0..64 {
        let suffix = format!("{:06x}", rand::random::<u32>() & 0xff_ffff);
        let id = format!("w-{suffix}");
        if !dir.join(format!("{id}.json")).exists() {
            return Ok(id);
        }
    }
    bail!("could not allocate a wait job id")
}

fn resolve_timeout(value: Option<&str>, option: &str) -> Result<u64> {
    let Some(value) = value else {
        return Ok(DEFAULT_TIMEOUT_MS);
    };
    let ms = crate::timeutil::parse_duration_ms(value)?;
    if ms == 0 {
        bail!(
            "{option} must be greater than zero; a wait with no deadline cannot be told from a wedged agent"
        );
    }
    if ms > MAX_TIMEOUT_MS {
        bail!(
            "{option} {value} is longer than the 12h maximum; a longer wait cannot be slept through in one call"
        );
    }
    Ok(ms)
}

pub fn format_duration_ms(ms: u64) -> String {
    let total_seconds = ms / 1000;
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    let seconds = total_seconds % 60;
    if hours > 0 {
        format!("{hours}h{minutes:02}m")
    } else if minutes > 0 {
        format!("{minutes}m{seconds:02}s")
    } else {
        format!("{seconds}s")
    }
}

/// a bounded window of a wait log with escape codes stripped and steady-state repeats collapsed.
struct Tail {
    text: String,
    window_lines: usize,
    kept_lines: usize,
    truncated: bool,
    omitted_startup_warnings: bool,
}

impl Tail {
    fn empty() -> Tail {
        Tail {
            text: String::new(),
            window_lines: 0,
            kept_lines: 0,
            truncated: false,
            omitted_startup_warnings: false,
        }
    }

    fn is_empty(&self) -> bool {
        self.text.is_empty() && !self.omitted_startup_warnings
    }

    fn header(&self) -> String {
        let mut dropped = Vec::new();
        if self.omitted_startup_warnings {
            dropped.push("startup config warnings omitted".to_string());
        }
        if self.kept_lines < self.window_lines {
            dropped.push(format!(
                "{} of {} lines",
                self.kept_lines, self.window_lines
            ));
        }
        if self.truncated {
            dropped.push("older output dropped".to_string());
        }
        if dropped.is_empty() {
            "last output".to_string()
        } else {
            format!("last output ({})", dropped.join("; "))
        }
    }
}

fn read_tail(path: &Path, lines: usize, from: u64) -> Tail {
    let Ok(mut file) = fs::File::open(path) else {
        return Tail::empty();
    };
    let Ok(length) = file.metadata().map(|metadata| metadata.len()) else {
        return Tail::empty();
    };
    let from = from.min(length);
    let start_offset = from.max(length.saturating_sub(DEFAULT_TAIL_BYTES));
    let mut bytes = Vec::with_capacity((length - start_offset) as usize);
    let read_from_window = file.seek(SeekFrom::Start(start_offset)).is_ok()
        && Read::by_ref(&mut file)
            .take(length - start_offset)
            .read_to_end(&mut bytes)
            .is_ok();
    if !read_from_window {
        return Tail::empty();
    }
    let mut body = String::from_utf8_lossy(&bytes).into_owned();
    // a window that opens mid-line can open mid-escape, leaving the remains of a color code.
    if opens_mid_escape(&mut file, start_offset) {
        body = trim_escape_remainder(&body);
    }
    let body = crate::ansi::strip(&body);
    let collected: Vec<&str> = body.lines().collect();
    let (without_startup, omitted_startup_warnings) =
        strip_reported_startup_config_warnings(&collected);
    let start = without_startup.len().saturating_sub(lines);
    let window = &without_startup[start..];
    let kept: Vec<String> = collapse_repeats(window)
        .into_iter()
        .map(|line| cap_line(line, TAIL_LINE_CHARS))
        .collect();
    Tail {
        text: kept.join("\n"),
        window_lines: window.len(),
        kept_lines: kept.len(),
        truncated: start_offset > 0 || start > 0,
        omitted_startup_warnings,
    }
}

fn is_unknown_config_key_warning(line: &str) -> bool {
    let line = line.trim_end();
    line.starts_with("warning: ")
        && line.ends_with("unknown configuration key retained; ignored by this binary")
}

fn strip_reported_startup_config_warnings<'a>(lines: &[&'a str]) -> (Vec<&'a str>, bool) {
    let mut startup: HashSet<&'a str> = HashSet::new();
    let mut index = 0;
    while index < lines.len()
        && (is_unknown_config_key_warning(lines[index]) || lines[index].trim().is_empty())
    {
        if is_unknown_config_key_warning(lines[index]) {
            startup.insert(lines[index]);
        }
        index += 1;
    }
    if startup.is_empty() {
        return (lines.to_vec(), false);
    }
    let rest = lines[index..]
        .iter()
        .copied()
        .filter(|line| !startup.contains(line))
        .collect();
    (rest, true)
}

/// a colour code cut at the byte window leaves a remainder like `5;231m`; only that shape is safe to strip.
fn opens_mid_escape(file: &mut fs::File, offset: u64) -> bool {
    if offset == 0 || file.seek(SeekFrom::Start(offset - 1)).is_err() {
        return false;
    }
    let mut byte = [0u8; 1];
    matches!(file.read_exact(&mut byte), Ok(())
        if byte[0].is_ascii_digit() || byte[0] == b';' || byte[0] == b'[')
}

/// an `m` alone is left alone: only digits and semicolons before it mean the window opened inside a sequence.
fn trim_escape_remainder(body: &str) -> String {
    static REMAINDER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[0-9;]+m").expect("remainder pattern compiles"));
    REMAINDER.replace(body, "").into_owned()
}

/// watchers reprint the same line every poll differing only in the clock, so a tail keeps the newest of each state.
fn collapse_repeats(lines: &[&str]) -> Vec<String> {
    let mut newest: HashMap<String, usize> = HashMap::new();
    for (index, line) in lines.iter().enumerate() {
        newest.insert(steady_state_key(line), index);
    }
    let mut kept: Vec<usize> = newest.into_values().collect();
    kept.sort_unstable();
    kept.into_iter()
        .map(|index| lines[index].to_string())
        .collect()
}

/// only times are folded: lines differing in session id, branch or test name stay separate.
fn steady_state_key(line: &str) -> String {
    static CLOCK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\d{4}-\d{2}-\d{2}([T ]\d{2}:\d{2}(:\d{2})?(\.\d+)?Z?)?|\d{1,2}:\d{2}(:\d{2})?(\.\d+)?Z?",
        )
        .expect("clock pattern compiles")
    });
    CLOCK.replace_all(line, "").into_owned()
}

/// a wait often carries inline env like `TOKEN=… cmd`, so every display masks assignment values and known token shapes; the job file keeps the real command.
fn shown_command(command: &str) -> String {
    static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(^|[\s;&|(=])([A-Za-z_][A-Za-z0-9_]*=)("(?:[^"\\]|\\.)*"|'[^']*'|[^\s;&|)]+)"#,
        )
        .expect("assignment pattern compiles")
    });
    static SECRET_FLAG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)((?:^|\s)--?(?:password|passwd|pass|token|secret|api[-_]?key|auth|credentials?|key)\s+)("(?:[^"\\]|\\.)*"|'[^']*'|[^\s;&|)]+)"#)
            .expect("secret flag pattern compiles")
    });
    let masked = ASSIGNMENT.replace_all(command, "${1}${2}[REDACTED]");
    let masked = SECRET_FLAG.replace_all(&masked, "${1}[REDACTED]");
    crate::redaction::redact(&masked)
}

impl WaitJob {
    fn shown(&self) -> WaitJob {
        WaitJob {
            command: shown_command(&self.command),
            message: self.message.as_deref().map(shown_command),
            label: self.label.as_deref().map(shown_command),
            ..self.clone()
        }
    }
}

fn cap_line(line: String, max_chars: usize) -> String {
    let count = line.chars().count();
    if count <= max_chars {
        return line;
    }
    let head = (max_chars - 1) / 2;
    let tail = max_chars - 1 - head;
    let start: String = line.chars().take(head).collect();
    let end: String = line.chars().skip(count - tail).collect();
    format!("{start}…{end}")
}

fn command_preview(command: &str) -> String {
    let command = shown_command(command);
    let mut chars = command.chars();
    let head: String = chars
        .by_ref()
        .take(COMMAND_PREVIEW_CHARS.saturating_sub(1))
        .collect();
    let truncated = chars.next().is_some();
    let collapsed = head.split_whitespace().collect::<Vec<_>>().join(" ");
    if truncated {
        format!("{collapsed}…")
    } else {
        collapsed
    }
}

pub(crate) fn signal_name(sig: i32) -> &'static str {
    match sig {
        libc::SIGHUP => "SIGHUP",
        libc::SIGINT => "SIGINT",
        libc::SIGQUIT => "SIGQUIT",
        libc::SIGILL => "SIGILL",
        libc::SIGTRAP => "SIGTRAP",
        libc::SIGABRT => "SIGABRT",
        libc::SIGBUS => "SIGBUS",
        libc::SIGFPE => "SIGFPE",
        libc::SIGKILL => "SIGKILL",
        libc::SIGUSR1 => "SIGUSR1",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGUSR2 => "SIGUSR2",
        libc::SIGPIPE => "SIGPIPE",
        libc::SIGALRM => "SIGALRM",
        libc::SIGTERM => "SIGTERM",
        libc::SIGCHLD => "SIGCHLD",
        libc::SIGCONT => "SIGCONT",
        libc::SIGSTOP => "SIGSTOP",
        libc::SIGTSTP => "SIGTSTP",
        libc::SIGTTIN => "SIGTTIN",
        libc::SIGTTOU => "SIGTTOU",
        libc::SIGURG => "SIGURG",
        libc::SIGXCPU => "SIGXCPU",
        libc::SIGXFSZ => "SIGXFSZ",
        libc::SIGVTALRM => "SIGVTALRM",
        libc::SIGPROF => "SIGPROF",
        libc::SIGWINCH => "SIGWINCH",
        libc::SIGSYS => "SIGSYS",
        _ => "SIGNAL",
    }
}

pub fn run(request: WaitRequest) -> Result<i32> {
    match request {
        WaitRequest::Start {
            command,
            pid,
            route_execution_target,
            timeout,
            wall_timeout,
            label,
            session,
            reply,
            own_command,
            rearm_on_reboot,
            json,
        } => start(
            command,
            pid,
            route_execution_target,
            timeout,
            wall_timeout,
            label,
            session,
            reply,
            own_command,
            rearm_on_reboot,
            json,
        ),
        WaitRequest::Status { job, full, json } => status(&job, full, json),
        WaitRequest::Cancel { job, json } => cancel(&job, json),
        WaitRequest::Transfer { job, session, json } => transfer(&job, &session, json),
        WaitRequest::Open { session } => open(&session),
        WaitRequest::List {
            json,
            session,
            all,
            full,
        } => list(json, session, all, full),
        WaitRequest::Supervise { job } => supervise(&job),
        WaitRequest::ProcessExit { pid, timeout_ms } => {
            if std::env::var("TM_WINDOW").as_deref() == Ok("heavy") {
                bail!(
                    "tm wait --process-exit refuses to run inside a heavy window (TM_WINDOW=heavy): \
                     waiting holds heavy cores idle and starves builds. Run tm wait without --window heavy."
                );
            }
            crate::process_exit::wait(pid, timeout_ms)
        }
    }
}

fn validate_wait_command_owner(command: &str) -> Result<()> {
    let word = command.split_whitespace().next().unwrap_or_default();
    let executable = word
        .strip_prefix('\'')
        .and_then(|word| word.strip_suffix('\''))
        .or_else(|| {
            word.strip_prefix('"')
                .and_then(|word| word.strip_suffix('"'))
        })
        .unwrap_or(word);
    if Path::new(executable)
        .file_name()
        .is_some_and(|name| name == "ssh")
    {
        bail!(
            "tm wait refuses SSH-first --exec: its timeout kills only the local client, \
             leaving remote and detached children running. Start the remote job itself through \
             the peer runner instead of starting it over ssh and waiting on its pid, for example \
             tm wait --exec \"tm run --wait --machine <machine> --wait-timeout 45m -- <command>\" --timeout 50m. \
             Shell aliases and wrappers are not inspected."
        );
    }
    Ok(())
}

fn resolve_execution_target_command(
    cwd: &Path,
    command: &str,
    pid: Option<u32>,
    route_execution_target: Option<bool>,
) -> Result<Option<String>> {
    let Some(local) = route_execution_target else {
        return Ok(None);
    };
    let process_exit = pid.map(|pid| format!("tm wait --process-exit {pid}"));
    crate::execution_target::route_shell_command(
        cwd,
        process_exit.as_deref().unwrap_or(command),
        local,
    )
}

#[allow(clippy::too_many_arguments)]
fn start(
    command: String,
    pid: Option<u32>,
    route_execution_target: Option<bool>,
    timeout: Option<String>,
    wall_timeout: Option<String>,
    label: Option<String>,
    session: Option<String>,
    reply: bool,
    own_command: bool,
    rearm_on_reboot: bool,
    json: bool,
) -> Result<i32> {
    let command = command.trim().to_string();
    if command.is_empty() {
        bail!("tm wait --exec needs a command");
    }
    validate_wait_command_owner(&command)?;
    let cwd = std::env::current_dir().context("read current directory")?;
    let routed = resolve_execution_target_command(&cwd, &command, pid, route_execution_target)?;
    let recovery = match pid {
        Some(_) if routed.is_none() => Some(WaitRecovery::LocalProcess),
        Some(_) => None,
        None if !own_command || rearm_on_reboot => Some(WaitRecovery::Watch {
            armer: crate::authorization::current_session(),
        }),
        None => None,
    };
    let command = routed.unwrap_or(command);
    // a watcher cannot arm another wait: the outer job would finish before the inner condition.
    if let Some(waiter) = std::env::var("TM_WAIT_SESSION")
        .ok()
        .filter(|waiter| !waiter.is_empty())
    {
        bail!(
            "tm wait cannot arm a job from inside another wait job (this one wakes {waiter}); \
             arm it directly from the session instead: `tm wait --reply <session>` or \
             `tm wait --exec \"<watcher>\"`"
        );
    }
    if std::env::var_os("TM_SESSION").is_some() || std::env::var_os("TM_TOKEN").is_some() {
        let actor = crate::authorization::local_actor(session::now_ms())?;
        if session.is_none() && actor.reply_source_session.is_some() {
            bail!(
                "tm wait refuses a default wake target in temporary exec session `{}`: \
                 its exit cancels its waits. Arm the wait from the durable calling session \
                 with `tm wait --exec \"tm run --wait --machine <machine> --wait-timeout <duration> -- <watcher>\"`, \
                 or name an authorized durable wake target with --session <session>. \
                 An explicit wake target does not extend this shell's credential lifetime.",
                actor.id
            );
        }
        if actor.reply_source_session.is_some() {
            eprintln!(
                "tm wait: this watcher keeps temporary exec session `{}`'s credentials, which end when the shell exits; \
                 Team Machine commands inside it, build admission included, will then fail with 401. \
                 Arm it on the durable caller instead: `tm wait --exec \"tm run --wait --machine <machine> --wait-timeout <duration> -- <watcher>\"`.",
                actor.id
            );
        }
    }
    let timeout_ms = resolve_timeout(timeout.as_deref(), "--timeout")?;
    let wall_timeout_ms = wall_timeout
        .as_deref()
        .map(|v| resolve_timeout(Some(v), "--wall-timeout"))
        .transpose()?;

    // the caller is the default wake target; an explicit --session covers one agent starting a wait on another's behalf.
    let session = match session {
        // follow the target's committed succession so a wait armed on an old id wakes the live run.
        Some(explicit) => Some(crate::succession::current(&session::resolve_id(
            &explicit,
        )?)?),
        None => crate::authorization::current_session(),
    };
    if let Some(target) = session.as_deref()
        && crate::authorization::current_session().is_some_and(|caller| caller != target)
    {
        let view = crate::commands::federated::get_session_view(target, None)
            .with_context(|| format!("could not resolve wait target session `{target}`"))?;
        require_local_delegation_target(target, &view)?;
    }

    // only this session's records for this watcher decide a refusal, so only those are locked; the check and the record that makes it true are one step per waiter, so two arms started together cannot both pass.
    let _arming = match session.as_deref() {
        Some(waiter) => Some(crate::session_id::FileLock::acquire(
            &jobs_dir()?.join(format!("arm-{waiter}.lock")),
        )?),
        None => None,
    };
    let same_watcher = load_same_watcher_jobs(&command, &session);
    if let Some(existing) = find_duplicate_job(&same_watcher, &command, &session, session::now_ms())
    {
        let scope = session
            .as_deref()
            .map(|session| format!(" for session {session}"))
            .unwrap_or_default();
        if let (Some(held), Some(wanted)) = (job_coverage(&existing), reply_watch_targets(&command))
        {
            let new: Vec<&str> = wanted
                .iter()
                .copied()
                .filter(|target| !held.iter().any(|held| held == target))
                .collect();
            if !new.is_empty() {
                anyhow::bail!(
                    "job {} watches `{}`{scope}, which shares sessions with `{}`; two reply waits over the same session can wake {} twice for one finish. it does not cover {}: arm `tm wait --reply {}` for those alone, or cancel {} and re-arm the whole list",
                    existing.id,
                    held.join(" "),
                    command_preview(&command),
                    session.as_deref().unwrap_or("the waiter"),
                    new.join(" "),
                    new.join(" "),
                    existing.id
                );
            }
        }
        anyhow::bail!(
            "job {} already watches `{}`{scope}; read it with `tm wait {}` instead of arming a second watcher",
            existing.id,
            command_preview(&command),
            existing.id
        );
    }

    if let Some((older, newer)) = stalled_rearm(
        &same_watcher,
        &command,
        &session,
        session::now_ms(),
        newest_watched_sender_mail_ms(&command, &session),
    ) {
        anyhow::bail!("{}", stalled_rearm_refusal(&older, &newer, &command));
    }

    let job = WaitJob {
        id: allocate_id()?,
        command: command.clone(),
        cwd: cwd.to_string_lossy().into_owned(),
        label,
        message: None,
        wake_pending: session.is_some(),
        recovery,
        session: session.clone(),
        started_at_ms: session::now_ms(),
        timeout_ms,
        wall_timeout_ms,
        state: WaitState::Running,
        pid: None,
        pid_started_ms: None,
        supervisor_pid: None,
        supervisor_started_ms: None,
        supervisor_armed_at_ms: None,
        exit_code: None,
        signal: None,
        signal_name: None,
        finished_at_ms: None,
        wake: None,
        read_bytes: None,
        progress_at_ms: None,
        observed_at_ms: None,
        observed_summary: None,
        remote_commands: Vec::new(),
    };
    arm_delegation(&job.id)?;
    store_job(&job)?;
    drop(_arming);
    let _ = fs::remove_file(log_path(&job.id)?);
    // a caller arming its own command stays on the call long enough to take a quick result directly; the marker tells the supervisor it is still here.
    let inline =
        (own_command && session.is_some() && session == crate::authorization::current_session())
            .then(|| inline_path(&job.id))
            .transpose()?;
    if let Some(marker) = &inline {
        fs::write(marker, b"")?;
    }
    let job = spawn_supervisor(&job.id)?;
    let job = match (&inline, session.as_deref()) {
        (Some(marker), Some(caller)) => {
            let settled = hold_for_settlement(&job.id, caller, INLINE_RESULT_HOLD_MS);
            let claimed = settled.as_ref().is_ok_and(|job| {
                job.state != WaitState::Running && claim_result(job, caller).unwrap_or(false)
            });
            let _ = fs::remove_file(marker);
            if claimed {
                let code = status(&job.id, false, json)?;
                if !json {
                    println!(
                        "This command finished while tm wait was still arming it. Run one this short directly; it needs no wait job."
                    );
                }
                return Ok(code);
            }
            settled.unwrap_or(job)
        }
        _ => job,
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&job.shown())?);
        return Ok(0);
    }
    println!("{}", start_notice(&job, reply));
    Ok(0)
}

/// what the agent reads when it decides what to do next: the only place the fleet can steer it, so it names the harness's real sleep call.
fn start_notice(job: &WaitJob, reply: bool) -> String {
    if job.state != WaitState::Running {
        return format!(
            "{}\nRead the result with: tm wait {}",
            result_header(job, &format_duration_ms(job.elapsed_ms(session::now_ms()))),
            job.id
        );
    }
    let mut deadline = format_duration_ms(job.timeout_ms);
    if let Some(wall_timeout_ms) = job.wall_timeout_ms {
        deadline.push_str(&format!(
            ", wall cap {}",
            format_duration_ms(wall_timeout_ms)
        ));
    }
    let mut notice = format!(
        "tm wait: job {} is running detached, deadline {deadline}.\n",
        job.id
    );
    notice.push_str("Do not poll this or watch it yourself. Continue other work in scope.\n");
    match job.session.as_deref().and_then(harness_of) {
        Some(Harness::Codex) => {
            // a reply wait restarts its deadline while children progress, so its sleep uses the explicit cap or harness maximum (a first-deadline sleep would wake on its own); its wake ends the sleep. other jobs keep their own deadline, which bounds the sleep if a wake is lost.
            let sleep_ms = if reply {
                job.wall_timeout_ms.unwrap_or(MAX_TIMEOUT_MS)
            } else {
                job.timeout_ms
                    .min(job.wall_timeout_ms.unwrap_or(MAX_TIMEOUT_MS))
            };
            notice.push_str(&format!(
                "When nothing else in scope can move, wait once: clock.sleep with duration_ms={sleep_ms}\n"
            ));
        }
        _ => {
            notice.push_str(
                "When nothing else in scope can move, end your turn. Do not schedule a harness wake (ScheduleWakeup, cron, /loop) as a fallback: this job wakes you itself, and every harness wake you schedule fires separately with your latest prompt.\n",
            );
        }
    }
    if job.session.is_some() {
        notice.push_str(&format!(
            "You will be woken as soon as it finishes. On wake, read the result with: tm wait {}\n",
            job.id
        ));
    } else {
        notice.push_str(&format!(
            "No session to wake (TM_SESSION is unset), so read the result with: tm wait {}\n",
            job.id
        ));
    }
    notice.trim_end().to_string()
}

fn harness_of(session_id: &str) -> Option<Harness> {
    session::load_record(session_id)
        .ok()
        .map(|record| record.harness)
}

fn spawn_supervisor(job_id: &str) -> Result<WaitJob> {
    start_supervisor(job_id, None)
}

fn start_supervisor(job_id: &str, rearmed_by: Option<&str>) -> Result<WaitJob> {
    let exe = std::env::current_exe().context("locate the tm binary")?;
    let mut command = Command::new(exe);
    command.args(["wait", "--supervise", job_id]);
    crate::process_env::mark_independent(&mut command);
    configure_supervisor_actor(&mut command);
    if let Some(armer) = rearmed_by {
        command.env("TM_WAIT_CALLER_SESSION", armer);
        command.env("TM_WAIT_CALLER_TOKEN", "rearmed-wait");
    } else {
        apply_caller_git_auth(&mut command);
    }
    launch_supervisor(job_id, command)
}

/// a detached supervisor otherwise falls through to a read-only deploy key when the tool shell did not inherit the session agent socket.
fn apply_caller_git_auth(command: &mut Command) {
    let session_pid = std::env::var("TM_SESSION")
        .ok()
        .filter(|id| !id.is_empty())
        .and_then(|id| crate::session::load_record(&id).ok())
        .and_then(|record| crate::process_env::proven_session_wrapper(&record))
        .filter(|&pid| crate::session::pid_is_live(pid));
    for key in [
        "SSH_AUTH_SOCK",
        "SSH_AGENT_PID",
        "GIT_SSH_COMMAND",
        "GIT_SSH",
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "GIT_ASKPASS",
    ] {
        let value = session_pid
            .and_then(|pid| crate::process_env::process_env_value(pid, key.as_bytes()))
            .or_else(|| std::env::var(key).ok());
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            command.env(key, value);
        }
    }
}

fn launch_supervisor(job_id: &str, mut command: Command) -> Result<WaitJob> {
    let log = log_path(job_id)?;
    let errors = match OpenOptions::new().create(true).append(true).open(&log) {
        Ok(errors) => errors,
        Err(error) => {
            fail_supervisor_start(job_id, &format!("could not open supervisor log: {error}"))?;
            return Err(error).with_context(|| format!("open supervisor log for {job_id}"));
        }
    };
    // its own session, so the launching agent's terminal closing does not take the wait down.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(errors));
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            fail_supervisor_start(job_id, &format!("could not spawn supervisor: {error}"))?;
            bail!(
                "wait job {job_id} could not start its supervisor: {error}; read `tm wait {job_id} --full`"
            );
        }
    };
    check_in_supervisor(job_id, child.id())?;
    let mut ready = [0];
    let acknowledged = child
        .stdout
        .take()
        .context("missing supervisor startup pipe")?
        .read_exact(&mut ready)
        .is_ok()
        && ready == [1];
    let exited = child.try_wait()?;
    if !acknowledged || exited.is_some() {
        // eof is an exit event, not a readiness claim; cancellation or fast completion can win this race and must keep its verdict.
        let status = child.wait()?;
        let job = fail_supervisor_start(
            job_id,
            &format!("supervisor exited before startup acknowledgement ({status})"),
        )?;
        if job.state == WaitState::Failed {
            bail!(
                "wait job {job_id} could not start its supervisor ({status}); read `tm wait {job_id} --full`"
            );
        }
        return Ok(job);
    }
    crate::reaper::reap_detached(child);
    load_job(job_id)
}

fn check_in_supervisor(job_id: &str, pid: u32) -> Result<WaitJob> {
    let path = record_path(job_id)?;
    let _lock = crate::session_id::FileLock::acquire(&path.with_extension("lock"))?;
    let mut job = read_job_unlocked(&path)?;
    if job.state == WaitState::Running {
        job.supervisor_pid = Some(pid);
        job.supervisor_started_ms = crate::windows::process_started_ms(pid);
        job.supervisor_armed_at_ms = job.recovery.as_ref().map(|_| session::now_ms());
        write_job_unlocked(&path, &job)?;
    }
    Ok(job)
}

fn fail_supervisor_start(job_id: &str, detail: &str) -> Result<WaitJob> {
    let path = record_path(job_id)?;
    let _lock = crate::session_id::FileLock::acquire(&path.with_extension("lock"))?;
    let mut job = read_job_unlocked(&path)?;
    if job.state != WaitState::Running {
        return Ok(job);
    }
    let now = session::now_ms();
    let completed = job
        .pid
        .is_none_or(|pid| !recorded_process_live(&job, pid, job.pid_started_ms, now))
        && settle_recorded_completion(&mut job, now);
    if !completed {
        if let (Some(pid), Some(started)) = (job.pid, job.pid_started_ms) {
            crate::pty::end_wait_process_tree(pid, Some(started));
        }
        job.state = WaitState::Failed;
        job.finished_at_ms = Some(now);
        job.wake_pending &= job.recovery.is_some()
            && crate::startup_recovery::os_boot_time_ms()
                .is_some_and(|boot| job.started_at_ms < boot);
        append_log(&log_path(job_id)?, &format!("tm wait: {detail}"));
    }
    write_job_unlocked(&path, &job)?;
    if job.wake_pending && wake_eligible(&job) {
        pending_marker(job_id, true)?;
    }
    Ok(job)
}

pub(crate) fn delegation_path(job_id: &str) -> Result<PathBuf> {
    Ok(record_path(job_id)?.with_extension("delegate"))
}

pub(crate) fn armed_by(job_id: &str, session_id: &str) -> Result<bool> {
    match fs::read_to_string(delegation_path(job_id)?) {
        Ok(raw) => Ok(raw.lines().nth(1) == Some(session_id)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// a watcher keeps its arming session's bearer, which dies when the session finishes or a same-id resume mints a new one. a session-armed job therefore gets its own secret (line 1) beside the arming session id (line 2); it means nothing until a transfer or resume appends a receipt line.
fn arm_delegation(job_id: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let Some(session) = crate::authorization::current_session() else {
        return Ok(());
    };
    let path = delegation_path(job_id)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("write wait delegation {}", path.display()))?;
    writeln!(file, "{}\n{session}", crate::federation::random_hex(32))?;
    Ok(())
}

fn record_transfer_receipt(job_id: &str) -> Result<()> {
    use std::io::Write;
    let path = delegation_path(job_id)?;
    if !path.try_exists()? {
        return Ok(());
    }
    let mut file = OpenOptions::new().append(true).open(&path)?;
    writeln!(file, "transferred")?;
    Ok(())
}

pub(crate) fn transferred_job_owner(job_id: &str, secret: &str, armer: &str) -> Option<String> {
    if !job_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-')
        || secret.is_empty()
    {
        return None;
    }
    let raw = fs::read_to_string(delegation_path(job_id).ok()?).ok()?;
    let mut lines = raw.lines();
    if lines.next() != Some(secret) || lines.next() != Some(armer) {
        return None;
    }
    let job = load_job(job_id).ok()?;
    if job.state != WaitState::Running {
        return None;
    }
    let (mut transferred, mut rearmed) = (false, false);
    for receipt in lines {
        transferred |= receipt == "transferred";
        rearmed |= receipt == "rearmed";
    }
    if transferred {
        job.session
    } else {
        rearmed.then(|| armer.to_owned())
    }
}

pub(crate) fn remember_remote_command(id: &str, parent: Option<&str>) -> Result<()> {
    let (Some(parent), Some(armer), Ok(token)) = (
        parent,
        crate::authorization::current_session(),
        std::env::var("TM_WAIT_JOB_TOKEN"),
    ) else {
        return Ok(());
    };
    let Some((job_id, secret)) = token.split_once('~') else {
        return Ok(());
    };
    if job_id.strip_prefix("w-").is_none_or(|suffix| {
        suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) || !crate::session_id::is_canonical(id)
        || secret.is_empty()
        || std::env::var("TM_WAIT_SESSION").as_deref() != Ok(parent)
    {
        return Ok(());
    }
    let path = record_path(job_id)?;
    let _lock = lock_record(&path)?;
    let Ok(raw) = fs::read_to_string(delegation_path(job_id)?) else {
        return Ok(());
    };
    let mut lines = raw.lines();
    if lines.next() != Some(secret) || lines.next() != Some(&armer) {
        return Ok(());
    }
    let mut job = read_job_unlocked(&path)?;
    if job.state == WaitState::Running {
        let command = WaitedRemoteCommand {
            id: id.to_string(),
            parent_at_launch: parent.to_string(),
        };
        if !job.remote_commands.contains(&command) {
            job.remote_commands.push(command);
            write_job_unlocked(&path, &job)?;
        }
    }
    Ok(())
}

/// a same-id resume mints a new session credential and the receipt lands with it: between the record rewrite and the receipt the watcher's polls carry a stale bearer for a transfer genuinely in flight. that gap is transient, not a credential failure, while a respawn replaces the armer.
pub(crate) fn transfer_receipt_pending(job_id: &str, secret: &str, armer: &str) -> bool {
    if !job_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-')
        || secret.is_empty()
    {
        return false;
    }
    let Ok(path) = delegation_path(job_id) else {
        return false;
    };
    let Ok(raw) = fs::read_to_string(&path) else {
        return false;
    };
    let mut lines = raw.lines();
    if lines.next() != Some(secret)
        || lines.next() != Some(armer)
        || lines.any(|line| line == "transferred")
    {
        return false;
    }
    load_job(job_id).is_ok_and(|job| job.state == WaitState::Running)
}

fn configure_supervisor_actor(command: &mut Command) {
    // carry the command's caller in process environment only, never in the job receipt or command text.
    for (source, carried) in WATCHER_ACTOR_ENV {
        command.env_remove(carried);
        if let Some(value) = std::env::var_os(source) {
            command.env(carried, value);
        }
    }
    for key in [
        "TM_SESSION",
        "TM_TOKEN",
        "TM_PERMISSIONS",
        "TM_AGENT",
        "TM_WAIT_SESSION",
    ] {
        command.env_remove(key);
    }
}

/// the shell a watcher runs in. `pipefail`, so `deploy.sh 2>&1 | tee log` reports the deploy's exit rather than tee's; probed in a subshell first because a shell without the option would exit on the `set`. a shell killed by TERM or HUP still runs its EXIT trap with `$?` of 0, which would publish a clean receipt for a killed build, so those signals mark it killed.
fn watcher_shell(watcher: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    for (target, carried) in WATCHER_ACTOR_ENV {
        command.env_remove(target);
        command.env_remove(carried);
        if let Some(value) = std::env::var_os(carried) {
            command.env(target, value);
        }
    }
    command.env_remove("TM_WAIT_RESULT");
    command.arg("-c").arg(format!(
        "(set -o pipefail) 2>/dev/null && set -o pipefail\n\
         trap 'tm_wait_killed=1; exit 143' TERM\n\
         trap 'tm_wait_killed=1; exit 129' HUP\n\
         trap 'tm_wait_status=$?; \
         if [ -n \"${{TM_WAIT_RESULT:-}}\" ] && [ -z \"${{tm_wait_killed:-}}\" ]; then \
         printf \"%s\\n\" \"$tm_wait_status\" > \"$TM_WAIT_RESULT.tmp\" && \
         /bin/mv -f \"$TM_WAIT_RESULT.tmp\" \"$TM_WAIT_RESULT\"; fi; \
         exit \"$tm_wait_status\"' EXIT\n{watcher}"
    ));
    command
}

fn supervise(job_id: &str) -> Result<i32> {
    let mut job = check_in_supervisor(job_id, std::process::id())?;
    if job.state != WaitState::Running {
        return Ok(0);
    }
    let log = log_path(job_id)?;
    let handle = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .with_context(|| format!("open wait log {}", log.display()))?;
    let handle_err = handle.try_clone()?;

    let reminder;
    let mut command = watcher_shell(match &job.recovery {
        Some(WaitRecovery::Reminder { due_at_ms }) => {
            reminder = format!(
                "sleep {}",
                due_at_ms.saturating_sub(session::now_ms()).div_ceil(1000)
            );
            &reminder
        }
        _ => &job.command,
    });
    let completion = completion_path(&job)?;
    let _ = fs::remove_file(&completion);
    command.env("TM_WAIT_RESULT", &completion);
    command.current_dir(&job.cwd);
    command.env(
        crate::process_env::MISE_TRUSTED_CONFIG_PATHS_ENV,
        crate::process_env::mise_trusted_config_paths(Path::new(&job.cwd)),
    );
    crate::process_env::mark_independent(&mut command);
    if let Ok(raw) = fs::read_to_string(delegation_path(job_id)?)
        && let Some(secret) = raw.lines().next()
    {
        command.env("TM_WAIT_JOB_TOKEN", format!("{job_id}~{secret}"));
    }
    if let Some(session) = &job.session {
        command.env("TM_WAIT_SESSION", session);
    }
    let progress = progress_path(job_id)?;
    let _ = fs::remove_file(&progress);
    command.env("TM_WAIT_PROGRESS", &progress);
    let covers = covers_path(job_id)?;
    let _ = fs::remove_file(&covers);
    command.env("TM_WAIT_COVERS", &covers);
    // a bounded monitor with healthy coverage writes `healthy <detail>` here; it never restarts the deadline (see `WaitJob::observed_at_ms`).
    let observed = observed_path(job_id)?;
    let _ = fs::remove_file(&observed);
    command.env("TM_WAIT_OBSERVED", &observed);
    command.env("TM_WAIT_TIMEOUT_MS", job.timeout_ms.to_string());
    if crate::startup_recovery::os_boot_time_ms().is_some_and(|boot| job.started_at_ms < boot) {
        command.env("TM_WAIT_STARTED_AT_MS", job.started_at_ms.to_string());
    }
    command.env("TM_WAIT_DEADLINE_MS", job.deadline_ms().to_string());
    command.env_remove("TM_WAIT_WALL_DEADLINE_MS");
    if let Some(cap) = job.wall_timeout_ms {
        command.env(
            "TM_WAIT_WALL_DEADLINE_MS",
            job.started_at_ms.saturating_add(cap).to_string(),
        );
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(bin_dir) = exe.parent()
    {
        let current_path = std::env::var_os("PATH").unwrap_or_default();
        let shims = crate::process_env::mise_shims_dir();
        let mut paths = vec![bin_dir.to_path_buf()];
        paths.extend(shims.clone());
        paths.extend(std::env::split_paths(&current_path));
        if let Some(shims) = shims.as_ref() {
            paths = crate::process_env::watcher_paths_with_direct_runtimes(
                Path::new(&job.cwd),
                shims,
                paths,
            );
        }
        if let Ok(new_path) = std::env::join_paths(paths) {
            command.env("PATH", new_path);
        }
    }
    // its own process group, so a deadline takes the whole tree.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(handle))
        .stderr(Stdio::from(handle_err));

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            fail_supervisor_start(job_id, &format!("could not start command: {error}"))?;
            return Ok(1);
        }
    };
    job.pid = Some(child.id());
    job.pid_started_ms = crate::windows::process_started_ms(child.id());
    job = store_supervised_job(&job, &mut child)?;
    if job.state != WaitState::Running {
        end_wait_child(&mut child, job.pid_started_ms);
        let _ = child.wait();
        return Ok(0);
    }

    let mut startup = std::io::stdout().lock();
    if let Err(error) = startup.write_all(&[1]).and_then(|_| startup.flush()) {
        end_wait_child(&mut child, job.pid_started_ms);
        let _ = child.wait();
        fail_supervisor_start(
            job_id,
            &format!("launcher closed the startup pipe: {error}"),
        )?;
        return Err(error).context("acknowledge wait startup");
    }
    drop(startup);

    let mut progress_seen = None;
    let mut observed_seen = None;
    // the event only wakes the supervisor. waitid still pins the group through cleanup.
    let exit_event = crate::process_exit::subscribe(child.id()).ok().flatten();
    let mut last_poll_ms = session::now_ms();
    let mut suspended_ms = 0;
    loop {
        let polled_ms = session::now_ms();
        let lost = match load_job(job_id) {
            Ok(current) if current.state != WaitState::Running => {
                end_wait_child(&mut child, job.pid_started_ms);
                let _ = child.wait();
                return Ok(0);
            }
            Ok(current) => {
                job = current;
                matches!(log.try_exists(), Ok(false))
            }
            Err(error) => error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound),
        };
        if lost {
            end_wait_child(&mut child, job.pid_started_ms);
            let _ = child.wait();
            job.state = WaitState::Lost;
            job.finished_at_ms = Some(polled_ms);
            break;
        }
        let gap_ms = polled_ms.saturating_sub(last_poll_ms);
        last_poll_ms = polled_ms;
        if gap_ms >= SUSPENSION_GAP_MS {
            suspended_ms += gap_ms;
            append_log(
                &log,
                &format!(
                    "tm wait: this machine slept or the supervisor was stopped for {}; the deadline kept running and the command was not watched",
                    format_duration_ms(gap_ms)
                ),
            );
        }
        // observe exit without reaping: the leader pins the process group id until its background children are cleaned up.
        let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
        // safety: waitid observes our child and initializes info on success.
        let exited = unsafe {
            let rc = libc::waitid(
                libc::P_PID,
                child.id() as libc::id_t,
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            );
            if rc == -1 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                end_wait_child(&mut child, job.pid_started_ms);
                let _ = child.wait();
                return Err(error).context("observe the waited command");
            }
            info.assume_init().si_pid() != 0
        };
        let status = if exited {
            crate::pty::end_wait_process_group(child.id());
            Some(child.wait().context("reap the waited command")?)
        } else {
            None
        };
        match status {
            Some(status) => {
                job.state = WaitState::Finished;
                job.exit_code = status.code();
                if let Some(sig) = status.signal() {
                    job.signal = Some(sig);
                    let name = signal_name(sig);
                    job.signal_name = Some(name.to_string());
                    let elapsed = format_duration_ms(job.elapsed_ms(session::now_ms()));
                    append_log(
                        &log,
                        &format!(
                            "tm wait: command was terminated by signal {name} ({sig}) after {elapsed}"
                        ),
                    );
                }
                job.finished_at_ms = Some(session::now_ms());
                break;
            }
            None => {
                let touched = fs::metadata(&progress)
                    .and_then(|metadata| metadata.modified())
                    .ok();
                if touched.is_some() && touched != progress_seen {
                    progress_seen = touched;
                    job.progress_at_ms = Some(session::now_ms());
                    job = store_supervised_job(&job, &mut child)?;
                }
                let observed_touched = fs::metadata(&observed)
                    .and_then(|metadata| metadata.modified())
                    .ok();
                if observed_touched.is_some() && observed_touched != observed_seen {
                    observed_seen = observed_touched;
                    let content = fs::read_to_string(&observed).unwrap_or_default();
                    if let Some(summary) = parse_observed_summary(&content) {
                        job.observed_at_ms = Some(session::now_ms());
                        job.observed_summary = Some(summary);
                        job = store_supervised_job(&job, &mut child)?;
                    }
                }
                if session::now_ms() >= job.deadline_ms() {
                    end_wait_child(&mut child, job.pid_started_ms);
                    let _ = child.wait();
                    job.state = WaitState::TimedOut;
                    job.exit_code = None;
                    job.signal = None;
                    job.signal_name = None;
                    job.finished_at_ms = Some(session::now_ms());
                    let unwatched = if suspended_ms > 0 {
                        format!(
                            "; this machine slept or the supervisor was stopped for {} while it ran",
                            format_duration_ms(suspended_ms)
                        )
                    } else {
                        String::new()
                    };
                    append_log(
                        &log,
                        &format!(
                            "tm wait: killed after {}{unwatched}; {LOCAL_KILL_SCOPE}. \
                             run remote work under tm run --wait --machine <machine> --wait-timeout <d> -- <command> \
                             so the deadline reaches it",
                            deadline_phrase(&job)
                        ),
                    );
                    break;
                }
                let started = Instant::now();
                if let Some(event) = &exit_event
                    && crate::process_exit::wait_event(event, Some(POLL_INTERVAL)).is_ok()
                {
                    continue;
                }
                std::thread::sleep(POLL_INTERVAL.saturating_sub(started.elapsed()));
            }
        }
    }

    suppress_already_delivered_wake(&mut job);
    job = store_job(&job)?;
    await_inline_claim(&job.id);
    deliver_result_wake(&mut job)?;
    Ok(0)
}

/// long enough for a command that fails or is already true at its start; every other arm pays this whole hold before the caller can go on.
const INLINE_RESULT_HOLD_MS: u64 = 1000;

/// how long a finished supervisor leaves a result for an attached arming call before waking the session; bounds the cost of an arming call that died.
const INLINE_CLAIM_GRACE_MS: u64 = 3 * 1000;

fn await_inline_claim(job_id: &str) {
    let Ok(marker) = inline_path(job_id) else {
        return;
    };
    let grace = std::time::Instant::now() + Duration::from_millis(INLINE_CLAIM_GRACE_MS);
    while marker.exists() && std::time::Instant::now() < grace {
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = fs::remove_file(marker);
}

fn claim_result(observed: &WaitJob, reader: &str) -> Result<bool> {
    let path = record_path(&observed.id)?;
    let _wake_lock = crate::session_id::FileLock::acquire(&path.with_extension("wake.lock"))?;
    let _record_lock = lock_record(&path)?;
    let mut job = read_job_unlocked(&path)?;
    if job.session.as_deref() != Some(reader)
        || job.finished_at_ms != observed.finished_at_ms
        || job.message.is_some()
        || !wake_eligible(&job)
        || !job.wake_pending
        || job.wake.is_some()
    {
        return Ok(false);
    }
    job.wake_pending = false;
    job.wake = Some("none: the waiting session read this result".to_string());
    write_job_unlocked(&path, &job)?;
    pending_marker(&job.id, false)?;
    Ok(true)
}

fn store_supervised_job(job: &WaitJob, child: &mut std::process::Child) -> Result<WaitJob> {
    match store_job(job) {
        Ok(job) => Ok(job),
        Err(error) => {
            end_wait_child(child, job.pid_started_ms);
            let _ = child.wait();
            Err(error)
        }
    }
}

/// a watcher exits with this when the condition it waited on already reached its waiter another way, so no wake is sent.
pub const ALREADY_DELIVERED_EXIT: i32 = 80;

fn suppress_already_delivered_wake(job: &mut WaitJob) {
    if job.state == WaitState::Finished && job.exit_code == Some(ALREADY_DELIVERED_EXIT) {
        job.wake_pending = false;
        job.wake = Some(format!(
            "none: the watcher exited {ALREADY_DELIVERED_EXIT}, its waiter already has the result"
        ));
    }
}

pub(crate) fn cancel_job(job: &mut WaitJob, expected_session: Option<&str>) -> Result<()> {
    {
        let path = record_path(&job.id)?;
        let _lock = crate::session_id::FileLock::acquire(&path.with_extension("lock"))?;
        *job = read_job_unlocked(&path)?;
        // an old-target shutdown enumerates before a handoff lands, so recheck the target under the lock; an explicit `tm wait cancel <job>` passes no expectation.
        if let Some(expected) = expected_session
            && job.session.as_deref() != Some(expected)
        {
            return Ok(());
        }
        if job.state != WaitState::Running {
            return Ok(());
        }
        job.state = WaitState::Cancelled;
        job.wake_pending = false;
        job.finished_at_ms = Some(session::now_ms());
        job.exit_code = Some(130);
        job.signal = None;
        job.signal_name = None;
        write_job_unlocked(&path, job)?;
    }
    if let Ok(log) = log_path(&job.id) {
        append_log(&log, "tm wait: cancelled");
    }
    // signal only a child proven to be this job's: a recycled pid leads someone else's group, and a record without a start time cannot prove it.
    if let (Some(pid), Some(started_ms)) = (job.pid, job.pid_started_ms)
        && (crate::session::pid_is_live(pid)
            && crate::windows::process_started_ms(pid) == Some(started_ms))
    {
        crate::pty::end_wait_process_tree(pid, Some(started_ms));
    }
    Ok(())
}

fn cancel(job_id: &str, json: bool) -> Result<i32> {
    let started = Instant::now();
    let mut job = load_job(job_id)?;
    let already_settled = job.state != WaitState::Running;
    if !already_settled {
        cancel_job(&mut job, None)?;
    }
    let cleanup = if job.state == WaitState::Cancelled {
        stop_transferred_remote_commands(&job, started)
    } else {
        Ok(())
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&shown_result(&job)?)?);
    } else if job.state == WaitState::Cancelled && !already_settled {
        println!("cancelled wait job {}", job.id);
    } else {
        println!("job {} is already {}", job.id, job.state.as_str());
    }
    if !json && job.state == WaitState::Cancelled {
        println!("{}", cancelled_cleanup_notice(&job.id));
        let tail = read_tail(&log_path(&job.id)?, DEFAULT_TAIL_LINES, 0);
        if !tail.is_empty() {
            println!("--- {}\n{}", tail.header(), tail.text);
        }
    }
    cleanup.map(|()| 0)
}

fn stop_transferred_remote_commands(job: &WaitJob, started: Instant) -> Result<()> {
    let Some(owner) = job.session.as_deref() else {
        return Ok(());
    };
    let mut errors = Vec::new();
    for command in &job.remote_commands {
        if command.parent_at_launch == owner {
            continue;
        }
        let result = super::spawn::stop_owned_waited_session(&command.id, owner, started);
        let note = match result {
            Ok(true) => format!("tm wait: remote session `{}` stopped", command.id),
            Ok(false) => continue,
            Err(error) => {
                let note = format!(
                    "tm wait: remote session `{}` cleanup unconfirmed: {error:#}",
                    command.id
                );
                errors.push(note.clone());
                note
            }
        };
        if let Ok(log) = log_path(&job.id) {
            append_log(&log, &note);
        }
    }
    anyhow::ensure!(errors.is_empty(), "{}", errors.join("\n"));
    Ok(())
}

fn cancelled_cleanup_notice(id: &str) -> String {
    format!(
        "cancellation applies to the wait; remote command cleanup may still be in progress or unconfirmed. Before relaunching, inspect `tm wait {id} --full` and reconcile any remote session named there"
    )
}

fn shown_result(job: &WaitJob) -> Result<serde_json::Value> {
    let mut shown = serde_json::to_value(job.shown())?;
    if job.state == WaitState::Cancelled {
        shown["remote_cleanup"] = serde_json::json!("unknown");
        shown["cleanup_notice"] = serde_json::json!(cancelled_cleanup_notice(&job.id));
        let tail = read_tail(&log_path(&job.id)?, DEFAULT_TAIL_LINES, 0);
        if !tail.is_empty() {
            shown["log_tail"] = serde_json::json!(tail.text);
        }
    }
    Ok(shown)
}

/// cancel pending wait jobs and scheduled wakes whose target is `session_id`, since a finished session cannot receive wakes. waits armed by or watching other sessions stay (their targets are alive). a wait transferred away before this runs is not cancelled: the target is rechecked under the record lock.
pub fn cancel_jobs_for_session(session_id: &str) -> Result<Vec<WaitJob>> {
    // exact, never operational: a committed successor is a different live process whose waits must survive.
    let exact = session_id.to_string();
    let all = unsettled_jobs()?;
    let mut cancelled = Vec::new();
    for mut job in all {
        if job.session.as_deref() == Some(&exact) && job.state == WaitState::Running {
            cancel_job(&mut job, Some(&exact))?;
            if job.state == WaitState::Cancelled {
                cancelled.push(job);
            }
        }
    }
    Ok(cancelled)
}

/// older wrappers cancel on exit too, so a stop flag alone cannot protect jobs; the receipt precedes every mutation and survives an interrupted executor.
pub(crate) struct ResumeWaits {
    path: PathBuf,
    _lock: crate::session_id::FileLock,
}

impl ResumeWaits {
    pub(crate) fn take(session_id: &str) -> Result<Self> {
        let dir = jobs_dir()?.join("resuming");
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!(
            "{}.json",
            crate::federation::sha256_hex(session_id.as_bytes())
        ));
        let guard = Self {
            _lock: crate::session_id::FileLock::acquire(&path.with_extension("lock"))?,
            path,
        };
        guard.restore()?;
        let jobs: Vec<String> = load_all_jobs()?
            .into_iter()
            .filter(|job| {
                job.session.as_deref() == Some(session_id)
                    && (job.state == WaitState::Running || job.wake_pending)
            })
            .map(|job| job.id)
            .collect();
        crate::paths::atomic_write_private(
            &guard.path,
            &serde_json::to_vec(&(session_id, &jobs))?,
        )?;
        for id in jobs {
            let path = record_path(&id)?;
            let _wake = crate::session_id::FileLock::acquire(&path.with_extension("wake.lock"))?;
            let _record = lock_record(&path)?;
            let mut job = read_job_unlocked(&path)?;
            if job.session.as_deref() == Some(session_id)
                && (job.state == WaitState::Running || job.wake_pending)
            {
                job.session = None;
                write_job_unlocked(&path, &job)?;
            }
        }
        Ok(guard)
    }

    pub(crate) fn restore(&self) -> Result<()> {
        if !self.path.try_exists()? {
            return Ok(());
        }
        let (session, jobs): (String, Vec<String>) =
            serde_json::from_slice(&fs::read(&self.path)?)?;
        for id in jobs {
            let path = record_path(&id)?;
            let _wake = crate::session_id::FileLock::acquire(&path.with_extension("wake.lock"))?;
            let _record = lock_record(&path)?;
            let mut job = read_job_unlocked(&path)?;
            if job.session.is_none() {
                job.session = Some(session.clone());
                job.wake_pending = job.state == WaitState::Running || wake_eligible(&job);
                write_job_unlocked(&path, &job)?;
                // the resumed launch minted a new bearer, so the watcher's secret carries it.
                record_transfer_receipt(&id)?;
                pending_marker(&id, false)?;
                pending_marker(&id, job.wake_pending && wake_eligible(&job))?;
            }
        }
        fs::remove_file(&self.path)?;
        Ok(())
    }
}

impl Drop for ResumeWaits {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            crate::note!(
                "could not restore resumed waits from {}: {error:#}",
                self.path.display()
            );
        }
    }
}

fn recover_resuming_waits() -> Result<()> {
    let dir = jobs_dir()?.join("resuming");
    if !dir.try_exists()? {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json")
            && let Some(lock) =
                crate::session_id::FileLock::try_acquire(&path.with_extension("lock"))?
        {
            let guard = ResumeWaits { path, _lock: lock };
            guard.restore()?;
        }
    }
    Ok(())
}

/// the daemon calls this in the respawn receipt executor before retiring the predecessor, so its exit cleanup (`cancel_jobs_for_session`, exact to the old run) cannot cancel a wake the successor owns. only the wake destination moves, through the same lock and receipt as `tm wait --transfer`.
pub(crate) fn transfer_all_to_successor(predecessor: &str, successor: &str) -> Result<usize> {
    if predecessor == successor {
        return Ok(0);
    }
    let mut moved = 0;
    for job in load_all_jobs()? {
        if job.session.as_deref() != Some(predecessor)
            || !(job.state == WaitState::Running || job.wake_pending)
        {
            continue;
        }
        let path = record_path(&job.id)?;
        let _wake = crate::session_id::FileLock::acquire(&path.with_extension("wake.lock"))?;
        let _record = lock_record(&path)?;
        let mut job = read_job_unlocked(&path)?;
        if job.session.as_deref() != Some(predecessor)
            || !(job.state == WaitState::Running || job.wake_pending)
        {
            continue;
        }
        job.session = Some(successor.to_string());
        job.wake_pending = true;
        write_job_unlocked(&path, &job)?;
        record_transfer_receipt(&job.id)?;
        if wake_eligible(&job) {
            pending_marker(&job.id, true)?;
            index_marker(&held_dir()?, &job.id, false)?;
        }
        moved += 1;
    }
    Ok(moved)
}

/// the command, actor, PIDs, deadline, progress, output and terminal result stay as armed and the command runs once. the successor must be live. taking the wake needs canonical control on the CURRENT target, read under the lock that moves it: a pre-lock check is stale once a handoff lands, so an actor authorized for a previous target must not steal a newly owned wait. send right on the successor is re-enforced; a wait with no target is denied, not granted by default.
pub(crate) fn transfer_job_record(
    actor: &crate::authorization::Actor,
    now_ms: u64,
    job_id: &str,
    successor: &str,
) -> Result<WaitJob> {
    let path = record_path(job_id)?;
    let _lock = crate::session_id::FileLock::acquire(&path.with_extension("lock"))?;
    let mut job = read_job_unlocked(&path)?;
    if job.state != WaitState::Running {
        bail!(
            "wait job {job_id} is already {}; only a running wait can move to another session",
            job.state.as_str()
        );
    }
    let Some(current) = job.session.clone() else {
        bail!(
            "wait job {job_id} has no wake target; a transfer needs a current target its actor may control"
        );
    };
    crate::authorization::enforce(
        actor,
        crate::authorization::Action::SessionControl,
        &crate::authorization::Resource::session(&current),
        now_ms,
    )
    .map_err(|decision| {
        anyhow::anyhow!(
            "actor `{}` cannot transfer wait job `{job_id}` away from session `{current}`: {}",
            actor.id,
            decision.reason
        )
    })?;
    crate::authorization::enforce(
        actor,
        crate::authorization::Action::SessionSend,
        &crate::authorization::Resource::session(successor),
        now_ms,
    )
    .map_err(|decision| {
        anyhow::anyhow!(
            "actor `{}` cannot transfer a wait to session `{successor}`: {}",
            actor.id,
            decision.reason
        )
    })?;
    job.session = Some(successor.to_string());
    job.wake_pending = true;
    write_job_unlocked(&path, &job)?;
    record_transfer_receipt(job_id)?;
    Ok(job)
}

/// shared by `tm wait --transfer` and finish, which hands a named wait to its parent.
pub(crate) fn transfer_to_live_successor(job_id: &str, successor: &str) -> Result<WaitJob> {
    let successor = crate::succession::current(&session::resolve_id(successor)?)?;
    let view = crate::commands::federated::get_session_view(&successor, None)
        .with_context(|| format!("could not resolve transfer target session `{successor}`"))?;
    let successor = view
        .get("id")
        .and_then(serde_json::Value::as_str)
        .context("daemon returned no transfer target session id")?;
    let now_ms = session::now_ms();
    let actor = crate::authorization::local_actor(now_ms)?;
    crate::authorization::enforce(
        &actor,
        crate::authorization::Action::SessionSend,
        &crate::authorization::Resource::session(successor),
        now_ms,
    )
    .map_err(|decision| {
        anyhow::anyhow!(
            "actor `{}` cannot transfer a wait to session `{successor}`: {}",
            actor.id,
            decision.reason
        )
    })?;
    let live = view
        .get("live")
        .and_then(serde_json::Value::as_bool)
        .context("daemon returned no transfer target liveness")?;
    if !live {
        bail!(
            "transfer target session `{successor}` is not live; a wait can only move to a live successor"
        );
    }
    if delegation_path(job_id)?.exists() {
        require_local_delegation_target(successor, &view)?;
    }
    // fresh credentials at the locked seam: the control check reads the target under the lock that moves it.
    let now_ms = session::now_ms();
    let actor = crate::authorization::local_actor(now_ms)?;
    transfer_job_record(&actor, now_ms, job_id, successor)
}

fn require_local_delegation_target(target: &str, view: &serde_json::Value) -> Result<()> {
    let local = crate::machine::this_machine_id().context("machine identity is unavailable")?;
    let owner = view
        .get("machine_id")
        .and_then(serde_json::Value::as_str)
        .context("wait target has no machine identity")?;
    if owner != local {
        bail!(
            "wait target session `{target}` is on another machine; this wait's credentials cannot transfer there. Arm the wait on the target session's machine instead"
        );
    }
    Ok(())
}

fn transfer(job_id: &str, successor: &str, json: bool) -> Result<i32> {
    let job = transfer_to_live_successor(job_id, successor)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&job.shown())?);
    } else {
        println!(
            "transferred wait job {} to session {}",
            job.id,
            job.session.as_deref().unwrap_or(successor)
        );
    }
    Ok(0)
}

pub(crate) fn running_job_ids_for_sessions(
    session_ids: &std::collections::HashSet<String>,
) -> Result<Vec<String>> {
    Ok(unsettled_jobs()?
        .into_iter()
        .filter(|job| {
            job.state == WaitState::Running
                && job
                    .session
                    .as_ref()
                    .is_some_and(|id| session_ids.contains(id))
        })
        .map(|job| job.id)
        .collect())
}

fn append_log(path: &Path, line: &str) {
    if let Ok(mut handle) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(handle, "{line}");
    }
}

/// the child owns its process group; cleanup must never follow descendants into a group owned by another command or simulator host.
fn end_wait_child(child: &mut std::process::Child, _started_ms: Option<u64>) {
    crate::pty::end_wait_process_group(child.id());
}

fn wake_eligible(job: &WaitJob) -> bool {
    !matches!(job.state, WaitState::Running | WaitState::Cancelled)
        && job.session.is_some()
        && !(job.state == WaitState::Finished && job.exit_code == Some(ALREADY_DELIVERED_EXIT))
}

fn pending_dir() -> Result<PathBuf> {
    let dir = jobs_dir()?.join("pending");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// wakes whose target session is not live, kept until it returns; a separate index so the delivery loop never spins on a target that cannot receive.
fn held_dir() -> Result<PathBuf> {
    let dir = jobs_dir()?.join("held");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn pending_marker(id: &str, pending: bool) -> Result<()> {
    index_marker(&pending_dir()?, id, pending)
}

fn index_marker(dir: &Path, id: &str, present: bool) -> Result<()> {
    let path = dir.join(id);
    if present {
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    } else {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn publish_wake_metadata(job: &WaitJob) -> Result<WaitJob> {
    let path = record_path(&job.id)?;
    let _lock = lock_record(&path)?;
    let mut current = read_job_unlocked(&path)?;
    if current.started_at_ms == job.started_at_ms
        && current.state == job.state
        && current.exit_code == job.exit_code
        && current.signal == job.signal
        && current.finished_at_ms == job.finished_at_ms
        && current.session == job.session
    {
        let next_read_bytes = current.read_bytes.into_iter().chain(job.read_bytes).max();
        if current.wake != job.wake
            || current.wake_pending != job.wake_pending
            || current.read_bytes != next_read_bytes
        {
            current.wake = job.wake.clone();
            current.wake_pending = job.wake_pending;
            current.read_bytes = next_read_bytes;
            write_job_unlocked(&path, &current)?;
        }
    }
    Ok(current)
}

fn wake_message_id(job: &WaitJob) -> String {
    let prefix = if job.message.is_some() {
        crate::pause::WAKE_MESSAGE_ID_PREFIX
    } else {
        "wait-wake:"
    };
    format!("{prefix}{}:{}", job.id, job.finished_at_ms.unwrap_or(0))
}

fn deliver_result_wake(job: &mut WaitJob) -> Result<()> {
    let path = record_path(&job.id)?;
    let wake_lock_path = path.with_extension("wake.lock");
    let wake_lock = crate::session_id::FileLock::acquire(&wake_lock_path)?;
    let delivered = (|| {
        {
            let _record_lock = lock_record(&path)?;
            *job = read_job_unlocked(&path)?;
        }
        if !wake_eligible(job) || (!job.wake_pending && job.wake.is_some()) {
            pending_marker(&job.id, false)?;
            return Ok(());
        }
        let recoverable = job.wake_pending;
        let armed = job.session.clone().expect("eligible wake has a target");
        // delivery-time resolution: the agent may have handed off since arming; the armed id stays in the report.
        let session_id = crate::succession::current_or_self(&armed);
        // a session killed with its machine keeps its record but has no listener: a send would be a final refusal that drops the result, so hold it until the session is ready.
        if recoverable && session_offline(&session_id) {
            job.wake = Some(format!(
                "held: {session_id} is offline; the result is delivered when it comes back"
            ));
            *job = publish_wake_metadata(job)?;
            index_marker(&held_dir()?, &job.id, true)?;
            return pending_marker(&job.id, false);
        }
        let message = result_message(job);
        // one id per terminal result: the wrapper answers a resend of a delivered wake without writing it twice.
        let client_message_id = wake_message_id(job);
        let delivery = crate::commands::federated::post_send_before_dispatch(
            &session_id,
            None,
            &message,
            true,
            None,
            Some(&client_message_id),
            crate::delivery::SendPriority::Regular,
            || {
                job.wake_pending = false;
                *job = publish_wake_metadata(job)?;
                pending_marker(&job.id, false)
            },
        );
        let report = match delivery {
            Ok(delivery) => delivery.human_line(&session_id),
            Err(error) => {
                job.wake_pending = recoverable
                    && (error
                        .downcast_ref::<crate::commands::federated::SendNotDispatched>()
                        .is_some()
                        || (send_unconfirmed(&error) && within_wake_retry_window(job)));
                let retry = if job.wake_pending { " (retrying)" } else { "" };
                format!("{error:#}{retry}")
            }
        };
        job.wake = Some(report);
        *job = publish_wake_metadata(job)?;
        pending_marker(&job.id, job.wake_pending && wake_eligible(job))?;
        index_marker(&held_dir()?, &job.id, false)?;
        Ok(())
    })();
    if delivered.is_err() && !path.try_exists().unwrap_or(true) {
        drop(wake_lock);
        let _ = fs::remove_file(&wake_lock_path);
    }
    delivered
}

fn session_offline(session_id: &str) -> bool {
    crate::session::load_record(session_id).is_ok_and(|record| !session::is_record_live(&record))
}

pub(crate) fn release_held_wakes(session_id: &str) {
    let release = || -> Result<()> {
        for entry in fs::read_dir(held_dir()?)? {
            let Some(id) = entry?.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let Ok(job) = read_job_unlocked(&record_path(&id)?) else {
                index_marker(&held_dir()?, &id, false)?;
                continue;
            };
            let owner = match &job.recovery {
                Some(WaitRecovery::Watch { armer: Some(armer) })
                    if job.state == WaitState::Running =>
                {
                    recovery_owner(&job, armer).ok()
                }
                _ => job.session,
            };
            if owner.as_deref() == Some(session_id) && job.wake_pending {
                pending_marker(&id, true)?;
                index_marker(&held_dir()?, &id, false)?;
            }
        }
        Ok(())
    };
    if let Err(error) = release() {
        tracing::warn!("wait held wake release for {session_id}: {error:#}");
    }
}

const WAKE_RETRY_WINDOW_MS: u64 = 60 * 60 * 1000;
const WAKE_RETRY_SPACING: Duration = Duration::from_secs(2);

/// the send reached no daemon verdict (timeout, daemon down, broken connection mid-restart). a daemon answer, even a refusal, is final; the client message id makes resending a send that landed a no-op.
fn send_unconfirmed(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<reqwest::Error>().is_some_and(|error| {
            error.is_timeout() || error.is_connect() || error.is_request() || error.is_body()
        })
    })
}

fn within_wake_retry_window(job: &WaitJob) -> bool {
    job.finished_at_ms
        .is_some_and(|at| session::now_ms().saturating_sub(at) < WAKE_RETRY_WINDOW_MS)
}

fn boot_interrupted(job: &WaitJob, boot_ms: Option<u64>) -> bool {
    job.state == WaitState::Running
        && job.recovery.is_some()
        && boot_ms.is_some_and(|boot| {
            job.started_at_ms < boot && job.supervisor_armed_at_ms.is_none_or(|armed| armed < boot)
        })
}

fn recovery_owner(job: &WaitJob, armer: &str) -> Result<String> {
    let receipt = fs::read_to_string(delegation_path(&job.id)?)?;
    let mut lines = receipt.lines();
    anyhow::ensure!(
        lines.next().is_some() && lines.next() == Some(armer),
        "wait armer changed"
    );
    Ok(if lines.any(|line| line == "transferred") {
        job.session
            .clone()
            .context("transferred wait has no owner")?
    } else {
        armer.to_owned()
    })
}

fn recover_boot_wait(path: &Path, id: &str, boot_ms: Option<u64>) -> Result<()> {
    let armer = {
        let _lock = lock_record(path)?;
        let mut job = read_job_unlocked(path)?;
        if !boot_interrupted(&job, boot_ms) {
            return Ok(());
        }
        let now = session::now_ms();
        if settle_boot_interruption(&mut job, now) {
            write_job_unlocked(path, &job)?;
            append_log(&log_path(id)?, "tm wait: settled after machine reboot");
            index_marker(&held_dir()?, id, false)?;
            return Ok(());
        }
        let armer = match &job.recovery {
            Some(WaitRecovery::Watch { armer }) => armer.clone(),
            _ => None,
        };
        if let Some(armer) = &armer {
            let owner = match recovery_owner(&job, armer) {
                Ok(owner) => owner,
                Err(error) => {
                    job.state = WaitState::Failed;
                    job.finished_at_ms = Some(now);
                    write_job_unlocked(path, &job)?;
                    append_log(
                        &log_path(id)?,
                        &format!("tm wait: cannot restore armer after reboot: {error:#}"),
                    );
                    return Ok(());
                }
            };
            index_marker(&held_dir()?, id, true)?;
            pending_marker(id, false)?;
            if !session::load_record_readonly(&owner)
                .is_ok_and(|owner| session::is_record_live_fresh(&owner))
            {
                return Ok(());
            }
            index_marker(&held_dir()?, id, false)?;
            writeln!(
                OpenOptions::new().append(true).open(delegation_path(id)?)?,
                "rearmed"
            )?;
        }
        pending_marker(id, false)?;
        job.pid = None;
        job.pid_started_ms = None;
        job.supervisor_pid = None;
        job.supervisor_started_ms = None;
        job.supervisor_armed_at_ms = None;
        write_job_unlocked(path, &job)?;
        append_log(&log_path(id)?, "tm wait: rearming after machine reboot");
        armer
    };
    start_supervisor(id, armer.as_deref())?;
    Ok(())
}

fn repair_pending_index() -> Result<()> {
    recover_resuming_waits()?;
    let boot_ms = crate::startup_recovery::os_boot_time_ms();
    for entry in fs::read_dir(jobs_dir()?)? {
        let path = entry?.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|id| id.to_str()) else {
            continue;
        };
        match load_job_at(&path) {
            Ok(job)
                if job.id == id
                    && (boot_interrupted(&job, boot_ms)
                        || (job.wake_pending && wake_eligible(&job))) =>
            {
                pending_marker(id, true)?;
            }
            Ok(_) => {}
            Err(error) => tracing::warn!("wait recovery cannot read {id}: {error:#}"),
        }
    }
    Ok(())
}

fn recover_pending_wakes() -> Result<()> {
    let boot_ms = crate::startup_recovery::os_boot_time_ms();
    for entry in fs::read_dir(pending_dir()?)? {
        let entry = entry?;
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let path = record_path(&id)?;
        // acquiring the lock creates it; a retired id has no record, so taking it here left orphan files.
        if !path.try_exists()? {
            pending_marker(&id, false)?;
            continue;
        }
        if let Err(error) = recover_boot_wait(&path, &id, boot_ms) {
            tracing::warn!("wait reboot recovery {id}: {error:#}");
        }
        let candidate = {
            let _lock = lock_record(&path)?;
            let candidate = read_job_unlocked(&path);
            if let Ok(job) = &candidate
                && !(job.wake_pending && wake_eligible(job))
                && !boot_interrupted(job, boot_ms)
            {
                pending_marker(&id, false)?;
            }
            candidate
        };
        match candidate {
            Ok(mut job) if job.id == id && job.wake_pending && wake_eligible(&job) => {
                if let Err(error) = deliver_result_wake(&mut job) {
                    tracing::warn!("wait wake recovery {id}: {error:#}");
                }
            }
            Ok(_) => {}
            Err(error) if !path.exists() => {
                tracing::debug!("wait recovery stale marker {id}: {error:#}");
                pending_marker(&id, false)?;
            }
            Err(error) => tracing::warn!("wait recovery cannot read {id}: {error:#}"),
        }
    }
    Ok(())
}

pub(crate) async fn recovery_loop() {
    use notify::{RecursiveMode, Watcher};
    let dir = match pending_dir() {
        Ok(dir) => dir,
        Err(error) => {
            tracing::warn!("wait recovery directory: {error:#}");
            return;
        }
    };
    let (events, mut receiver) = tokio::sync::mpsc::channel(1);
    let mut watcher =
        match notify::recommended_watcher(move |event: notify::Result<notify::Event>| match event {
            Ok(event) if !matches!(event.kind, notify::EventKind::Access(_)) => {
                let _ = events.try_send(());
            }
            Err(error) => tracing::warn!("wait recovery watcher: {error}"),
            _ => {}
        }) {
            Ok(watcher) => watcher,
            Err(error) => {
                tracing::warn!("wait recovery watcher unavailable: {error}");
                return;
            }
        };
    if let Err(error) = watcher.watch(&dir, RecursiveMode::NonRecursive) {
        tracing::warn!("wait recovery cannot watch {}: {error}", dir.display());
        return;
    }
    match tokio::task::spawn_blocking(|| {
        repair_pending_index()?;
        recover_pending_wakes()
    })
    .await
    {
        Ok(Ok(())) => {}
        result => tracing::warn!("wait recovery startup: {result:?}"),
    }
    while receiver.recv().await.is_some() {
        match tokio::task::spawn_blocking(recover_pending_wakes).await {
            Ok(Ok(())) => {}
            result => tracing::warn!("wait recovery event: {result:?}"),
        }
        // a retried wake re-marks itself, so space the passes.
        tokio::time::sleep(WAKE_RETRY_SPACING).await;
    }
}

fn log_length(id: &str) -> Option<u64> {
    let path = log_path(id).ok()?;
    fs::metadata(path).ok().map(|metadata| metadata.len())
}

fn result_message(job: &WaitJob) -> String {
    if let Some(message) = &job.message
        && job.state != WaitState::Lost
    {
        return message.clone();
    }
    let elapsed = format_duration_ms(job.elapsed_ms(session::now_ms()));
    let outcome = match (job.state, job.exit_code, job.signal) {
        (WaitState::Finished, Some(0), _) => format!("finished clean in {elapsed}"),
        (WaitState::Finished, Some(code), _) => format!("finished with exit {code} in {elapsed}"),
        (WaitState::Finished, None, Some(sig)) => {
            if let Some(name) = &job.signal_name {
                format!("was signalled with {name} ({sig}) after {elapsed}")
            } else {
                format!("was signalled with signal {sig} after {elapsed}")
            }
        }
        (WaitState::Finished, None, None) => format!("was signalled after {elapsed}"),
        (WaitState::Cancelled, Some(code), _) => {
            format!("was cancelled (exit {code}) after {elapsed}")
        }
        (WaitState::Cancelled, None, Some(sig)) => {
            if let Some(name) = &job.signal_name {
                format!("was cancelled by {name} ({sig}) after {elapsed}")
            } else {
                format!("was cancelled by signal {sig} after {elapsed}")
            }
        }
        (WaitState::Cancelled, None, None) => format!("was cancelled after {elapsed}"),
        (WaitState::TimedOut, _, _) => {
            format!(
                "did NOT finish; killed after {} ({LOCAL_KILL_SCOPE})",
                deadline_phrase(job)
            )
        }
        (WaitState::Failed, _, _) if job.pid.is_none() => "could not start".to_string(),
        (WaitState::Failed, _, _) => "lost its supervisor; the watched process is gone".to_string(),
        (WaitState::Lost, _, _) => "was lost because its record or output file disappeared".into(),
        (WaitState::Running, _, _) => "is still running".to_string(),
    };
    let mut log_command = String::new();
    if job
        .session
        .as_deref()
        .is_some_and(|id| session::load_record(id).is_err())
        && let Ok(machine) = crate::machine::Machine::load_existing()
    {
        log_command = format!("tm run --wait --machine {} -- ", machine.id());
    }
    let mut message = format!(
        "[tm wait] job {} {outcome}. Read output with `{log_command}tm wait {}`.",
        job.id, job.id
    );
    if job.state == WaitState::TimedOut
        && let Some((older, _)) = stalled_rearm(
            &load_same_watcher_jobs(&job.command, &job.session),
            &job.command,
            &job.session,
            session::now_ms(),
            newest_watched_sender_mail_ms(&job.command, &job.session),
        )
    {
        message.push_str(&format!(
            "\nthis is the second identical expiry (after {}); tm wait refuses a third. tell the condition's owner or your parent once in one line, then do not finish: staff your other ready work and keep at most one exact event watcher on what still blocks you. {}",
            older.id,
            STANDING_MONITOR_REARM_HINT
        ));
    }
    message
}

const STATUS_HOLD_CAP_MS: u64 = 50 * 60 * 1000;

/// how far past the job's deadline a held read waits for the supervisor to publish the timeout; the kill grace alone is 5s.
const DEADLINE_PUBLISH_GRACE_MS: u64 = 30 * 1000;

/// hold muse and codex callers' pending reads so an immediate response does not feed another inference-and-recheck loop.
fn caller_reads_own_running(job: &WaitJob) -> bool {
    job.state == WaitState::Running
        && job.session.is_some()
        && job.session == crate::authorization::current_session()
        && matches!(
            job.session.as_deref().and_then(harness_of),
            Some(Harness::Muse | Harness::Codex)
        )
}

/// block until the record leaves Running, changes owner, or the deadline plus [`DEADLINE_PUBLISH_GRACE_MS`] (at most [`STATUS_HOLD_CAP_MS`]) passes. the directory watch is registered before every read, so a publish between read and wait still fires; nothing polls, and the grace only lets the timeout publication land so `tm wait a && next` sees the real result.
fn hold_for_settlement(job_id: &str, caller: &str, cap_ms: u64) -> Result<WaitJob> {
    use notify::{RecursiveMode, Watcher};
    let dir = jobs_dir()?;
    let record_name = std::ffi::OsString::from(format!("{job_id}.json"));
    let (events, receiver) = std::sync::mpsc::sync_channel::<()>(1);
    let failure = std::sync::Arc::new(Mutex::new(None::<String>));
    let reported = failure.clone();
    let mut watcher =
        notify::recommended_watcher(move |event: notify::Result<notify::Event>| match event {
            Ok(event)
                if !matches!(event.kind, notify::EventKind::Access(_))
                    && event
                        .paths
                        .iter()
                        .any(|path| path.file_name() == Some(record_name.as_os_str())) =>
            {
                let _ = events.try_send(());
            }
            Err(error) => {
                *reported.lock().unwrap_or_else(|e| e.into_inner()) = Some(error.to_string());
                let _ = events.try_send(());
            }
            _ => {}
        })
        .context("watch the wait record")?;
    watcher
        .watch(&dir, RecursiveMode::NonRecursive)
        .with_context(|| format!("watch {}", dir.display()))?;
    let cap = std::time::Instant::now() + Duration::from_millis(cap_ms);
    loop {
        if let Some(error) = failure.lock().unwrap_or_else(|e| e.into_inner()).take() {
            bail!("tm wait: record watch failed: {error}");
        }
        let job = load_job(job_id)?;
        if job.state != WaitState::Running || job.session.as_deref() != Some(caller) {
            return Ok(job);
        }
        let now = session::now_ms();
        let remaining = Duration::from_millis(
            job.deadline_ms()
                .saturating_add(DEADLINE_PUBLISH_GRACE_MS)
                .saturating_sub(now),
        )
        .min(cap.saturating_duration_since(std::time::Instant::now()));
        if remaining.is_zero() {
            return Ok(job);
        }
        match receiver.recv_timeout(remaining) {
            Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                bail!("tm wait: record watch closed")
            }
        }
    }
}

// the supervisor may still be sending, or the reminder may already be in a throttle window.
fn acknowledge_result(job: &WaitJob, reader: &str, scope: &str) -> Result<()> {
    if job.session.as_deref() != Some(reader) || job.message.is_some() || !wake_eligible(job) {
        return Ok(());
    }
    if job.wake.is_none() && claim_result(job, reader)? {
        return Ok(());
    }
    crate::mailbox::withdraw(scope, reader, &wake_message_id(job))?;
    Ok(())
}

fn status(job_id: &str, full: bool, json: bool) -> Result<i32> {
    let mut job = load_job(job_id)?;
    let held = caller_reads_own_running(&job);
    if held {
        let caller = job.session.clone().unwrap_or_default();
        job = hold_for_settlement(job_id, &caller, STATUS_HOLD_CAP_MS)?;
        if job.state == WaitState::Running {
            bail!(
                "wait {} remains pending; no terminal outcome is recorded. End your turn; the wait owns its wake",
                job.id
            );
        }
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&shown_result(&job)?)?);
        return Ok(exit_code_for(&job));
    }
    let now = session::now_ms();
    let elapsed = format_duration_ms(job.elapsed_ms(now));
    match job.state {
        WaitState::Running => {
            let remaining = job.deadline_ms().saturating_sub(now);
            println!(
                "{} running for {elapsed}, {} left on its deadline",
                job.id,
                format_duration_ms(remaining)
            );
            println!("You will be woken when it finishes; do not poll this.");
        }
        _ => println!("{}", result_header(&job, &elapsed)),
    }
    if job.state == WaitState::Cancelled {
        println!("{}", cancelled_cleanup_notice(&job.id));
    }
    if let Some(wake) = &job.wake {
        println!("wake: {wake}");
    }
    let path = log_path(&job.id)?;
    if full {
        println!("command: {}", shown_command(&job.command));
        let body = crate::ansi::strip(&fs::read_to_string(&path).unwrap_or_default());
        if !body.trim().is_empty() {
            println!("---");
            println!("{}", body.trim_end());
        }
    } else {
        let tail = read_tail(&path, DEFAULT_TAIL_LINES, job.read_bytes.unwrap_or(0));
        if !tail.is_empty() {
            println!("--- {}", tail.header());
            println!("{}", tail.text.trim_end());
        } else if job.read_bytes.is_some() {
            println!("--- no new output");
        }
    }
    job.read_bytes = log_length(&job.id);
    let stored = store_job(&job)?;
    if job.state != WaitState::Running
        && job.session.is_some()
        && job.session == crate::authorization::current_session()
        && let Ok(actor) = crate::authorization::local_actor(session::now_ms())
        && actor.kind == crate::authorization::ActorKind::AgentSession
        && let Ok(record) = session::load_record_readonly(&actor.id)
    {
        let _ = acknowledge_result(&job, &actor.id, &record.scope);
    }
    Ok(exit_code_for(&stored))
}

fn result_header(job: &WaitJob, elapsed: &str) -> String {
    match (job.state, job.exit_code, job.signal) {
        (WaitState::Finished, Some(code), _) => {
            format!("{} finished with exit {code} after {elapsed}", job.id)
        }
        (WaitState::Finished, None, Some(sig)) => {
            if let Some(name) = &job.signal_name {
                format!(
                    "{} was signalled with {name} ({sig}) after {elapsed}",
                    job.id
                )
            } else {
                format!("{} was signalled with signal {sig} after {elapsed}", job.id)
            }
        }
        (WaitState::Finished, None, None) => format!("{} was signalled after {elapsed}", job.id),
        (WaitState::Cancelled, Some(code), _) => {
            format!("{} was cancelled (exit {code}) after {elapsed}", job.id)
        }
        (WaitState::Cancelled, None, Some(sig)) => {
            if let Some(name) = &job.signal_name {
                format!("{} was cancelled by {name} ({sig}) after {elapsed}", job.id)
            } else {
                format!("{} was cancelled by signal {sig} after {elapsed}", job.id)
            }
        }
        (WaitState::Cancelled, None, None) => format!("{} was cancelled after {elapsed}", job.id),
        (WaitState::TimedOut, _, _) => format!(
            "{} did NOT finish; killed after {} ({LOCAL_KILL_SCOPE})",
            job.id,
            deadline_phrase(job)
        ),
        (WaitState::Failed, _, _) if job.pid.is_none() => format!("{} could not start", job.id),
        (WaitState::Failed, _, _) => format!(
            "{} lost its supervisor after {elapsed}; the watched process is gone",
            job.id
        ),
        (WaitState::Lost, _, _) => format!(
            "job lost: {}. Its record or output file disappeared.",
            job.id
        ),
        (WaitState::Running, _, _) => format!("{} is still running after {elapsed}", job.id),
    }
}

/// `tm wait <job>` exits like the command it waited on; a deadline miss uses timeout(1)'s 124.
fn exit_code_for(job: &WaitJob) -> i32 {
    match job.state {
        WaitState::Running => 0,
        WaitState::Finished => {
            if let Some(code) = job.exit_code {
                code
            } else if let Some(sig) = job.signal {
                128 + sig
            } else {
                1
            }
        }
        WaitState::TimedOut => 124,
        WaitState::Failed | WaitState::Lost => 1,
        WaitState::Cancelled => {
            if let Some(code) = job.exit_code {
                code
            } else if let Some(sig) = job.signal {
                128 + sig
            } else {
                130
            }
        }
    }
}

pub(crate) fn load_all_jobs() -> Result<Vec<WaitJob>> {
    let dir = jobs_dir()?;
    let mut jobs = Vec::new();
    let mut seen = HashSet::new();
    for path in job_record_paths(&dir)? {
        // settled records are published by atomic rename and never change, so they are read without the lock (a stuck holder cannot stop every scan); running or wake-owing records reconcile under it.
        if let Ok(seen_job) = read_job_unlocked(&path)
            && seen_job.state != WaitState::Running
            && !seen_job.wake_pending
        {
            if seen.insert(seen_job.id.clone()) {
                jobs.push(seen_job);
            }
        } else if let Ok(job) = load_job_at(&path)
            && seen.insert(job.id.clone())
        {
            jobs.push(job);
        }
    }
    if let Ok(finished) = finished_dir()
        && let Ok(paths) = job_record_paths(&finished)
    {
        for path in paths {
            if let Ok(job) = read_job_unlocked(&path)
                && seen.insert(job.id.clone())
            {
                jobs.push(job);
            }
        }
    }
    jobs.sort_by_key(|job| std::cmp::Reverse(job.started_at_ms));
    Ok(jobs)
}

/// `live` still has a watcher reporting to the session; `lost` lost its watcher with the old process and still owes its result.
#[derive(Debug, Default)]
pub(crate) struct SessionWaits {
    pub live: Vec<String>,
    pub lost: Vec<String>,
}

pub(crate) fn session_waits(session_id: &str) -> SessionWaits {
    let mut waits = SessionWaits::default();
    let Ok(paths) = jobs_dir().and_then(|dir| job_record_paths(&dir)) else {
        return waits;
    };
    for path in paths {
        let Ok(seen) = read_job_unlocked(&path) else {
            continue;
        };
        if seen.session.as_deref() != Some(session_id)
            || (seen.state != WaitState::Running && !seen.wake_pending)
        {
            continue;
        }
        let Ok(job) = load_job_at(&path) else {
            continue;
        };
        let name = job.label.unwrap_or(job.command);
        let name: String = name.chars().take(80).collect();
        match job.state {
            WaitState::Running => waits.live.push(name),
            WaitState::Failed if job.wake_pending => waits.lost.push(name),
            _ => {}
        }
    }
    waits
}

/// listing reads the last published state without lifecycle work; atomic rename gives a complete record even while a publisher holds the lock.
fn load_list_jobs() -> Result<Vec<WaitJob>> {
    let mut jobs = Vec::new();
    let mut seen = HashSet::new();
    for path in job_record_paths(&jobs_dir()?)? {
        if let Ok(job) = read_job_unlocked(&path)
            && seen.insert(job.id.clone())
        {
            jobs.push(job);
        }
    }
    if let Ok(finished) = finished_dir()
        && let Ok(paths) = job_record_paths(&finished)
    {
        for path in paths {
            if let Ok(job) = read_job_unlocked(&path)
                && seen.insert(job.id.clone())
            {
                jobs.push(job);
            }
        }
    }
    jobs.sort_by_key(|job| std::cmp::Reverse(job.started_at_ms));
    Ok(jobs)
}

fn job_record_paths(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            paths.push(path);
        }
    }
    Ok(paths)
}

/// reconciled like [`load_all_jobs`] without taking other records' locks. an unlocked read sees a whole record (session and command never change except by transfer); a matching record is then loaded under its own lock.
fn load_same_watcher_jobs(command: &str, session: &Option<String>) -> Vec<WaitJob> {
    let Some(session) = session.as_deref() else {
        return Vec::new();
    };
    let Ok(dir) = jobs_dir() else {
        return Vec::new();
    };
    let Ok(paths) = job_record_paths(&dir) else {
        return Vec::new();
    };
    let mut jobs = Vec::new();
    let mut seen_ids = HashSet::new();
    for path in paths {
        let Ok(seen) = read_job_unlocked(&path) else {
            continue;
        };
        if seen.session.as_deref() != Some(session) || !same_or_overlapping(&seen.command, command)
        {
            continue;
        }
        if let Ok(job) = load_job_at(&path)
            && seen_ids.insert(job.id.clone())
        {
            jobs.push(job);
        }
    }
    let recent_cutoff = Duration::from_millis(STALLED_REARM_WINDOW_MS + 60_000);
    let now = std::time::SystemTime::now();
    if let Ok(finished) = finished_dir()
        && let Ok(paths) = job_record_paths(&finished)
    {
        for path in paths {
            let recent = fs::metadata(&path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_none_or(|age| age <= recent_cutoff);
            if !recent {
                continue;
            }
            let Ok(seen) = read_job_unlocked(&path) else {
                continue;
            };
            if seen.session.as_deref() != Some(session)
                || !same_or_overlapping(&seen.command, command)
            {
                continue;
            }
            if seen_ids.insert(seen.id.clone()) {
                jobs.push(seen);
            }
        }
    }
    jobs
}

/// a Running job with no process behind it is orphaned: its supervisor died without reporting. returns true on transition to terminal. also ends a supervisorless job whose proven child outlived its deadline (see [`reconcile_supervisorless_deadline`]). pure except for that identity-pinned cleanup; callers persist.
fn reconcile_orphaned_job(job: &mut WaitJob, now_ms: u64) -> bool {
    if job.state != WaitState::Running {
        return false;
    }
    if now_ms.saturating_sub(job.started_at_ms) < SUPERVISOR_CHECKIN_GRACE_MS {
        return false;
    }
    let child_gone = match job.pid {
        Some(pid) => !recorded_process_live(job, pid, job.pid_started_ms, now_ms),
        None => true,
    };
    if !child_gone {
        return reconcile_supervisorless_deadline(job, now_ms);
    }
    let supervisor_gone = match job.supervisor_pid {
        Some(pid) => !recorded_process_live(job, pid, job.supervisor_started_ms, now_ms),
        None => true,
    };
    if !supervisor_gone {
        // supervisor alive but child gone: the window between child exit and the supervisor recording it; it owns the report.
        return false;
    }
    if job.recovery.is_some() && boot_interrupted(job, crate::startup_recovery::os_boot_time_ms()) {
        return settle_boot_interruption(job, now_ms);
    }
    if !settle_recorded_completion(job, now_ms) {
        job.state = WaitState::Failed;
        job.finished_at_ms = Some(now_ms);
    }
    true
}

fn settle_boot_interruption(job: &mut WaitJob, now_ms: u64) -> bool {
    if settle_recorded_completion(job, now_ms) {
        return true;
    }
    job.state = match &job.recovery {
        Some(WaitRecovery::LocalProcess) => WaitState::Finished,
        Some(WaitRecovery::Reminder { due_at_ms }) if now_ms >= *due_at_ms => WaitState::Finished,
        _ if now_ms >= job.deadline_ms() => WaitState::TimedOut,
        _ => return false,
    };
    job.finished_at_ms = Some(now_ms);
    job.exit_code = (job.state == WaitState::Finished).then_some(0);
    true
}

fn settle_recorded_completion(job: &mut WaitJob, now_ms: u64) -> bool {
    let Some((code, finished_at)) = read_completion_receipt(job, now_ms) else {
        return false;
    };
    job.state = WaitState::Finished;
    job.exit_code = Some(code);
    job.signal = None;
    job.signal_name = None;
    job.finished_at_ms = Some(finished_at);
    suppress_already_delivered_wake(job);
    true
}

fn read_completion_receipt(job: &WaitJob, now_ms: u64) -> Option<(i32, u64)> {
    let path = completion_path(job).ok()?;
    let finished_at = fs::metadata(&path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis() as u64;
    if finished_at < job.started_at_ms || finished_at > now_ms {
        return None;
    }
    let code = fs::read_to_string(path).ok()?.trim().parse::<i32>().ok()?;
    (0..=255).contains(&code).then_some((code, finished_at))
}

/// a supervisorless job whose command outlived its deadline (nobody enforced it) is ended the same identity-pinned way as the deadline branch and reported timed out. before the deadline it stays Running. only a supervisor that checked in and later died is backstopped; records without a start time are never signalled, and a live supervisor owns enforcement.
fn reconcile_supervisorless_deadline(job: &mut WaitJob, now_ms: u64) -> bool {
    if now_ms < job.deadline_ms() {
        return false;
    }
    // a checked-in supervisor that died owned the deadline; no pid past check-in grace means it died before spawning.
    let Some(supervisor) = job.supervisor_pid else {
        return false;
    };
    if session::pid_is_live(supervisor)
        && job
            .supervisor_started_ms
            .is_none_or(|started| crate::windows::process_started_ms(supervisor) == Some(started))
    {
        return false;
    }
    let (Some(pid), Some(started_ms)) = (job.pid, job.pid_started_ms) else {
        return false;
    };
    if !recorded_process_live(job, pid, Some(started_ms), now_ms) {
        return false;
    }
    crate::pty::end_wait_process_tree(pid, Some(started_ms));
    job.state = WaitState::TimedOut;
    job.exit_code = None;
    job.signal = None;
    job.signal_name = None;
    job.finished_at_ms = Some(now_ms);
    note_supervisorless_timeout(job);
    true
}

fn note_orphaned(job: &WaitJob) {
    if let Ok(path) = log_path(&job.id) {
        append_log(
            &path,
            "tm wait: supervisor died before reporting; watch process gone",
        );
    }
}

fn note_supervisorless_timeout(job: &WaitJob) {
    if let Ok(path) = log_path(&job.id) {
        append_log(
            &path,
            &format!(
                "tm wait: killed after {}; its supervisor was gone, so this read enforced the deadline; {LOCAL_KILL_SCOPE}. \
                 run remote work under tm run --wait --machine <machine> --wait-timeout <d> -- <command> so the deadline reaches it",
                deadline_phrase(job)
            ),
        );
    }
}

/// the child pid is stored right after spawn, so a pid-less record older than this belongs to a supervisor that died before checking in.
const SUPERVISOR_CHECKIN_GRACE_MS: u64 = 30_000;
/// how long a finished wait's record and sidecars stay on disk; every open-wait probe lists the directory, so keeping them forever grew it without bound. a day outlasts any real reader.
const FINISHED_WAIT_RETENTION_MS: u64 = 24 * 60 * 60 * 1000;

/// collapse whitespace runs so a retyped command matches the running job. shell-semantic equivalence is deliberately not attempted: it would refuse genuinely different waits.
fn normalize_watcher_command(command: &str) -> String {
    command.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// the refs a reply watcher watches (the ids after the script path), or `None` for any other command.
fn reply_watch_targets(command: &str) -> Option<Vec<&str>> {
    let mut tokens = command.split_whitespace();
    tokens.find(|token| {
        let token = token.trim_matches('\'');
        token.ends_with(REPLY_WATCHER_SCRIPT) || token.ends_with(LEGACY_REPLY_WATCHER_SCRIPT)
    })?;
    let targets: Vec<&str> = tokens.collect();
    (!targets.is_empty() && targets.iter().all(|target| !target.starts_with('-')))
        .then_some(targets)
}

/// two commands are one watcher when equal after whitespace normalization, or when both are reply watchers sharing a child: otherwise a retyped or extended list would run a second supervisor and wake the parent once per job.
fn same_or_overlapping(a: &str, b: &str) -> bool {
    if normalize_watcher_command(a) == normalize_watcher_command(b) {
        return true;
    }
    match (reply_watch_targets(a), reply_watch_targets(b)) {
        (Some(a), Some(b)) => a.iter().any(|target| b.contains(target)),
        _ => false,
    }
}

/// the sessions a running reply watcher watches now: the supervisor's own list (children drop out as mail is delivered), else the command's.
fn job_coverage(job: &WaitJob) -> Option<Vec<String>> {
    let named = reply_watch_targets(&job.command)?;
    if let Ok(path) = covers_path(&job.id)
        && let Ok(raw) = fs::read_to_string(path)
    {
        return Some(raw.lines().map(str::to_string).collect());
    }
    Some(named.into_iter().map(str::to_string).collect())
}

/// reply watchers match on what they watch now, so a child the supervisor dropped can be armed again.
fn watches_same(job: &WaitJob, command: &str) -> bool {
    match (job_coverage(job), reply_watch_targets(command)) {
        (Some(held), Some(wanted)) => wanted
            .iter()
            .any(|target| held.iter().any(|held| held == target)),
        _ => normalize_watcher_command(&job.command) == normalize_watcher_command(command),
    }
}

/// a live child process, or no pid yet but young enough to be starting. a Running record with a dead child belongs to a crashed supervisor and must not block a re-arm.
fn wait_job_process_live(job: &WaitJob, now_ms: u64) -> bool {
    let live = match job.pid {
        Some(pid) => recorded_process_live(job, pid, job.pid_started_ms, now_ms),
        None => now_ms.saturating_sub(job.started_at_ms) < SUPERVISOR_CHECKIN_GRACE_MS,
    };
    live || (job.recovery.is_some()
        && now_ms < job.deadline_ms()
        && boot_interrupted(job, crate::startup_recovery::os_boot_time_ms()))
}

/// with a start time only an exact match counts (a recycled pid reads gone); without one the pid counts only inside the job's deadline.
fn recorded_process_live(job: &WaitJob, pid: u32, started_ms: Option<u64>, now_ms: u64) -> bool {
    match started_ms {
        Some(started_ms) => {
            crate::session::pid_is_live(pid)
                && crate::windows::process_started_ms(pid) == Some(started_ms)
        }
        None => now_ms < job.deadline_ms() && crate::session::pid_is_live(pid),
    }
}

/// a Running job addressed to it whose supervisor is alive or still checking in; a crashed supervisor's record must not pin the session. the finish backstop treats an open wait as proof the session is working.
pub(crate) fn session_has_open_wait(jobs: &[WaitJob], session_id: &str, now_ms: u64) -> bool {
    jobs.iter().any(|job| {
        job.session.as_deref() == Some(session_id)
            && ((job.state == WaitState::Running && wait_job_process_live(job, now_ms))
                || wake_owed(job))
    })
}

/// a finished wait whose result has yet to reach its session is still the session's: finished with the wake pending, or delivery in flight (the record reserves `wake_pending = false` before the send and writes the report after, with the wake lock held). a retry keeps the previous report until its own is written, so in-flight is told by the lock, never an absent report. delivered, failed-for-good, suppressed, cancelled, held-for-offline and died-mid-flight are not owed.
fn wake_owed(job: &WaitJob) -> bool {
    if !wake_eligible(job) {
        return false;
    }
    if job.wake_pending {
        return !wake_held(&job.id);
    }
    wake_in_flight(&job.id)
}

fn wake_held(id: &str) -> bool {
    jobs_dir().is_ok_and(|dir| dir.join("held").join(id).exists())
}

/// the delivery holds the wake lock from before the send until the report is written, so a held lock is a delivery in flight; an unreadable lock cannot prove it over.
fn wake_in_flight(id: &str) -> bool {
    let Ok(dir) = jobs_dir() else {
        return true;
    };
    !matches!(
        crate::session_id::FileLock::try_acquire(&dir.join(format!("{id}.wake.lock"))),
        Ok(Some(_))
    )
}

/// running, or finished with its wake pending or in flight. kept parsed rather than cached as terminal, since a held wake is released without rewriting its record.
fn wait_unsettled(job: &WaitJob) -> bool {
    job.state == WaitState::Running || (wake_eligible(job) && job.wake_pending) || wake_owed(job)
}

/// one open wait as the fleet reports it: the job as it may be printed, and the machine running it.
#[derive(Deserialize, Serialize)]
struct FleetWait {
    machine: String,
    machine_label: String,
    #[serde(flatten)]
    job: WaitJob,
}

/// a wait runs where its command runs, not where its session lives.
fn fleet_waits(session: &str) -> Result<serde_json::Value> {
    crate::commands::federated::DaemonClient::load_fleet()
        .and_then(|client| client.get_json::<serde_json::Value>(&fleet_waits_path(session)))
}

fn fleet_waits_path(session: &str) -> String {
    format!("/api/fleet/waits-open?session={session}")
}

pub(crate) fn fleet_confirms_no_wait(
    client: &crate::commands::federated::DaemonClient,
    session: &str,
    timeout: Duration,
) -> bool {
    client
        .get_json_once_with_timeout::<serde_json::Value>(&fleet_waits_path(session), timeout)
        .is_ok_and(|answer| {
            answer["open"].as_bool() == Some(false) && wait_coverage_error(&answer).is_none()
        })
}

fn fleet_wait_jobs(answer: &serde_json::Value) -> Vec<FleetWait> {
    answer
        .get("jobs")
        .and_then(|jobs| serde_json::from_value(jobs.clone()).ok())
        .unwrap_or_default()
}

fn print_fleet_waits(jobs: &[FleetWait]) {
    let now = session::now_ms();
    for wait in jobs {
        println!(
            "{:8} {:12} {:10} {:>8}  {}",
            wait.job.id,
            wait.machine_label,
            wait.job.state.as_str(),
            format_duration_ms(wait.job.elapsed_ms(now)),
            command_preview(&wait.job.command)
        );
    }
}

/// a child asleep on its own wait is not idle, so the reply watcher asks the fleet before reporting one. exit 0 open, 1 none, 2 unanswered: an error must not read as "none".
fn open(session: &str) -> Result<i32> {
    if !crate::session_id::is_canonical(session) {
        bail!("--open takes a canonical session id, got `{session}`");
    }
    match fleet_waits(session) {
        Ok(answer) => {
            let open = answer
                .get("open")
                .and_then(serde_json::Value::as_bool)
                .context("waits-open answer has no `open`");
            match open {
                Ok(true) => {
                    let jobs = fleet_wait_jobs(&answer);
                    println!("open");
                    if jobs.is_empty() {
                        println!("no wait job: a command the session started is still running");
                    }
                    print_fleet_waits(&jobs);
                    Ok(0)
                }
                Ok(false) => open_none_or_unanswered(&answer),
                Err(error) => {
                    eprintln!("unanswered: {error:#}");
                    Ok(2)
                }
            }
        }
        Err(error) => {
            eprintln!("unanswered: {error:#}");
            Ok(2)
        }
    }
}

/// only a fully covered fleet (every consulted machine answered, owner's store included) proves none (exit 1); otherwise unanswered (exit 2).
fn open_none_or_unanswered(answer: &serde_json::Value) -> Result<i32> {
    if let Some(error) = wait_coverage_error(answer) {
        eprintln!("unanswered: {error}");
        return Ok(2);
    }
    println!("none");
    Ok(1)
}

fn wait_coverage_error(answer: &serde_json::Value) -> Option<String> {
    let unreachable: Vec<&str> = answer
        .get("unreachable")
        .and_then(serde_json::Value::as_array)
        .map(|peers| peers.iter().filter_map(serde_json::Value::as_str).collect())
        .unwrap_or_default();
    if !unreachable.is_empty() {
        return Some(format!(
            "peer {} never reported; its wait store is uncovered",
            unreachable.join(", ")
        ));
    }
    // older answers carry no `owner_covered`; a clean one still proves none. only a tracked-uncovered owner vetoes.
    let owner_covered = answer
        .get("owner_covered")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    if !owner_covered {
        return Some(
            match answer.get("owner").and_then(serde_json::Value::as_str) {
                Some(owner) => format!("owner {owner} is unreachable; its wait store is uncovered"),
                None => "session owner is unknown; no wait store can vouch for it".into(),
            },
        );
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TerminalWaitFingerprint {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
    mode: u32,
}

impl TerminalWaitFingerprint {
    fn read(path: &Path) -> Result<Self> {
        let metadata = fs::metadata(path)?;
        if !metadata.is_file() {
            bail!("wait record {} is not a file", path.display());
        }
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            mode: metadata.mode(),
        })
    }
}

#[derive(Default)]
struct TerminalWaitCache {
    directory: PathBuf,
    files: HashMap<PathBuf, TerminalWaitFingerprint>,
    memo: Option<RunningMemo>,
    last_finished_prune: Option<std::time::Instant>,
}

/// the running set found by the last full scan. while the directory stamp holds no arm can have happened, and a finish is caught by reloading just these records.
struct RunningMemo {
    stamp: (u64, std::time::SystemTime),
    scanned: std::time::Instant,
    running: Vec<PathBuf>,
}

/// retention and orphan-lock pruning ride on full scans, so one runs at least this often.
const FULL_SCAN_INTERVAL: Duration = Duration::from_secs(30);
/// a directory mtime younger than this may still absorb a create within the same tick, so it cannot vouch for a scan.
const STAMP_SETTLE: Duration = Duration::from_secs(2);
const SETTLED_ARCHIVE_AGE_SECS: i64 = 5;
const ARCHIVE_BATCH_LIMIT: usize = 256;
const FINISHED_PRUNE_INTERVAL: Duration = Duration::from_secs(300);

fn directory_stamp(dir: &Path) -> Result<(u64, std::time::SystemTime)> {
    let metadata = fs::metadata(dir)?;
    Ok((metadata.ino(), metadata.modified()?))
}

static TERMINAL_WAIT_CACHE: LazyLock<Mutex<TerminalWaitCache>> =
    LazyLock::new(|| Mutex::new(TerminalWaitCache::default()));

/// unreadable answers "open": a failed read pins the session rather than firing on unproven idle.
pub(crate) fn has_open_wait(session_id: &str, now_ms: u64) -> bool {
    scan_open_wait(session_id, now_ms, session_has_open_wait).unwrap_or(true)
}

pub(crate) fn open_waits_shown(session_id: &str, now_ms: u64) -> Vec<WaitJob> {
    scan_open_wait(session_id, now_ms, |jobs, session_id, now_ms| {
        jobs.iter()
            .filter(|job| session_has_open_wait(std::slice::from_ref(job), session_id, now_ms))
            .map(WaitJob::shown)
            .collect()
    })
    .unwrap_or_default()
}

fn is_reply_watch(command: &str) -> bool {
    command.contains(REPLY_WATCHER_SCRIPT) || command.contains(LEGACY_REPLY_WATCHER_SCRIPT)
}

fn is_git_task_watch(command: &str) -> bool {
    command.contains(TASK_WATCHER_SCRIPT) || command.contains("watch-task.py")
}

/// a stop needs only running records; parsing every terminal record retained for a day was most of its wait cost.
fn unsettled_jobs() -> Result<Vec<WaitJob>> {
    scan_open_wait("", session::now_ms(), |jobs, _, _| jobs.to_vec())
}

#[derive(PartialEq, Eq)]
pub(crate) struct ActiveWait {
    pub id: String,
    pub session_id: String,
    pub label: String,
    pub started_at_ms: u64,
}

pub(crate) fn active_waits() -> Result<Vec<ActiveWait>> {
    scan_open_wait("", session::now_ms(), |jobs, _, now_ms| {
        let mut waits: Vec<_> = jobs
            .iter()
            .filter(|job| job.state == WaitState::Running)
            .filter_map(|job| {
                let session_id = job.session.as_ref()?;
                if !wait_job_process_live(job, now_ms) {
                    return None;
                }
                let label = match job
                    .label
                    .as_deref()
                    .map(str::trim)
                    .filter(|label| !label.is_empty())
                {
                    Some(label) => crate::redaction::redact(label),
                    None if job.message.is_some() => "Scheduled wake".into(),
                    None if is_reply_watch(&job.command) => "Agent reply".into(),
                    None if job.command.contains(" task watch-board ") => {
                        "Task board update".into()
                    }
                    None if is_git_task_watch(&job.command) => "Task update".into(),
                    None => "Background command".into(),
                };
                Some(ActiveWait {
                    id: job.id.clone(),
                    session_id: session_id.clone(),
                    label: label
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .take(100)
                        .collect(),
                    started_at_ms: job.started_at_ms,
                })
            })
            .collect();
        waits.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        waits
    })
}

fn scan_open_wait<T>(
    session_id: &str,
    now_ms: u64,
    decide: impl Fn(&[WaitJob], &str, u64) -> T,
) -> Result<T> {
    let dir = fs::canonicalize(jobs_dir()?)?;
    let mut cache = TERMINAL_WAIT_CACHE
        .lock()
        .map_err(|_| anyhow::anyhow!("terminal wait cache lock poisoned"))?;
    if cache.directory != dir {
        *cache = TerminalWaitCache {
            directory: dir.clone(),
            ..TerminalWaitCache::default()
        };
    }
    let stamp = directory_stamp(&dir)?;
    let stamp_settled = std::time::SystemTime::now()
        .duration_since(stamp.1)
        .is_ok_and(|age| age >= STAMP_SETTLE);
    if let Some(memo) = &cache.memo
        && memo.stamp == stamp
        && memo.scanned.elapsed() < FULL_SCAN_INTERVAL
    {
        let mut running = Vec::new();
        let mut still_running = Vec::new();
        let mut readable = true;
        for path in &memo.running {
            match load_job_at(path) {
                Ok(job) if wait_unsettled(&job) => {
                    still_running.push(path.clone());
                    running.push(job);
                }
                Ok(_) => {}
                Err(_) => {
                    readable = false;
                    break;
                }
            }
        }
        if readable {
            if let Some(memo) = &mut cache.memo {
                memo.running = still_running;
            }
            return Ok(decide(&running, session_id, now_ms));
        }
    }
    cache.memo = None;
    let scan_started = std::time::Instant::now();
    // in-place rewrites leave the directory stamp unchanged, so each file fingerprint must agree before reusing terminal knowledge.
    let mut seen = HashSet::new();
    let mut running = Vec::new();
    let mut expired = Vec::new();
    let mut to_archive = Vec::new();
    let mut locks = Vec::new();
    let expired_before_secs =
        i64::try_from(now_ms.saturating_sub(FINISHED_WAIT_RETENTION_MS) / 1000).unwrap_or(0);
    let archive_before_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .map(|now_secs| now_secs - SETTLED_ARCHIVE_AGE_SECS);
    for entry in fs::read_dir(&dir)? {
        let path = entry?.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".lock"))
            {
                locks.push(path);
            }
            continue;
        }
        let fingerprint = match TerminalWaitFingerprint::read(&path) {
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
            {
                continue;
            }
            fingerprint => fingerprint?,
        };
        seen.insert(path.clone());
        if cache.files.get(&path) == Some(&fingerprint) {
            if fingerprint.modified.0 < expired_before_secs {
                expired.push(path);
            } else if to_archive.len() < ARCHIVE_BATCH_LIMIT
                && archive_before_secs.is_some_and(|cutoff| fingerprint.modified.0 <= cutoff)
            {
                to_archive.push(path);
            }
            continue;
        }
        cache.files.remove(&path);
        let job = load_job_at(&path)?;
        if wait_unsettled(&job) {
            running.push(job);
        } else if TerminalWaitFingerprint::read(&path)? == fingerprint {
            if fingerprint.modified.0 < expired_before_secs {
                expired.push(path);
            } else if to_archive.len() < ARCHIVE_BATCH_LIMIT
                && archive_before_secs.is_some_and(|cutoff| fingerprint.modified.0 <= cutoff)
            {
                cache.files.insert(path.clone(), fingerprint);
                to_archive.push(path);
            } else {
                cache.files.insert(path, fingerprint);
            }
        }
    }
    cache.files.retain(|path, _| seen.contains(path));
    for path in &expired {
        cache.files.remove(path);
    }
    let live_ids: HashSet<String> = seen
        .iter()
        .filter_map(|path| path.file_stem().and_then(|id| id.to_str()))
        .map(str::to_owned)
        .collect();
    let should_prune_finished = cache
        .last_finished_prune
        .is_none_or(|at| at.elapsed() >= FINISHED_PRUNE_INTERVAL);
    if should_prune_finished {
        cache.last_finished_prune = Some(scan_started);
    }
    if stamp_settled && expired.is_empty() && to_archive.is_empty() {
        cache.memo = Some(RunningMemo {
            stamp,
            scanned: scan_started,
            running: running
                .iter()
                .map(|job| record_path_in(&dir, &job.id))
                .collect(),
        });
    }
    let decision = decide(&running, session_id, now_ms);
    drop(cache);

    for path in expired {
        if let Err(error) = retire_finished_job(&path) {
            tracing::warn!(error = %format!("{error:#}"), "retire finished wait {}", path.display());
        }
    }
    if !to_archive.is_empty()
        && let Ok(finished) = finished_dir()
    {
        for path in to_archive {
            if let Err(error) = archive_settled_job(&path, &finished) {
                tracing::warn!(error = %format!("{error:#}"), "archive settled wait {}", path.display());
            }
        }
    }
    prune_orphan_wait_locks(&dir, &locks, &live_ids);
    if should_prune_finished {
        prune_expired_finished_jobs(expired_before_secs);
    }
    Ok(decision)
}

fn wait_lock_job_id(file_name: &str) -> Option<&str> {
    file_name
        .strip_suffix(".wake.lock")
        .or_else(|| file_name.strip_suffix(".lock"))
        .filter(|id| !id.is_empty())
}

/// removed only while this process holds it and the record is still absent, so a publisher that created the lock before the json is not unlinked mid-write.
fn prune_orphan_wait_locks(dir: &Path, locks: &[PathBuf], live_ids: &HashSet<String>) {
    for path in locks {
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(id) = wait_lock_job_id(file_name) else {
            continue;
        };
        if live_ids.contains(id) {
            continue;
        }
        let record = dir.join(format!("{id}.json"));
        if record.exists() {
            continue;
        }
        let Ok(Some(lock)) = crate::session_id::FileLock::try_acquire(path) else {
            continue;
        };
        if !record.exists() {
            let _ = fs::remove_file(path);
        }
        drop(lock);
    }
}

fn remove_file_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// every sidecar goes while the record lock is held and the lock file last, after release; rechecked under the lock so a record rewritten since the scan stays.
fn retire_finished_job(path: &Path) -> Result<()> {
    let lock_path = path.with_extension("lock");
    {
        let _lock = crate::session_id::FileLock::acquire(&lock_path)?;
        if !path.try_exists()? {
            drop(_lock);
            let _ = fs::remove_file(&lock_path);
            return Ok(());
        }
        let job = read_job_unlocked(path)?;
        if wait_unsettled(&job) {
            return Ok(());
        }
        let completion = completion_path(&job)?;
        for receipt in [completion.with_extension("result.tmp"), completion] {
            remove_file_if_present(&receipt)?;
        }
        for sidecar in [
            path.with_extension("log"),
            path.with_extension("progress"),
            path.with_extension("covers"),
            path.with_extension("observed"),
            path.with_extension("inline"),
            path.with_extension("wake.lock"),
            path.with_extension("delegate"),
        ] {
            remove_file_if_present(&sidecar)?;
        }
        let _ = pending_marker(&job.id, false);
        fs::remove_file(path)?;
    }
    let _ = fs::remove_file(lock_path);
    Ok(())
}

fn archive_settled_job(path: &Path, finished: &Path) -> Result<()> {
    let lock_path = path.with_extension("lock");
    let Some(lock) = crate::session_id::FileLock::try_acquire(&lock_path)? else {
        return Ok(());
    };
    if !path.try_exists()? {
        drop(lock);
        let _ = fs::remove_file(&lock_path);
        return Ok(());
    }
    let job = read_job_unlocked(path)?;
    if wait_unsettled(&job)
        || pending_dir()?.join(&job.id).exists()
        || held_dir()?.join(&job.id).exists()
    {
        return Ok(());
    }
    let completion = completion_path(&job)?;
    for receipt in [completion.with_extension("result.tmp"), completion] {
        remove_file_if_present(&receipt)?;
    }
    for sidecar in [
        path.with_extension("progress"),
        path.with_extension("covers"),
        path.with_extension("observed"),
        path.with_extension("wake.lock"),
        path.with_extension("delegate"),
    ] {
        remove_file_if_present(&sidecar)?;
    }
    let log = path.with_extension("log");
    if log.exists() {
        let dest_log = finished.join(format!("{}.log", job.id));
        if let Err(error) = fs::rename(&log, &dest_log)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
    }
    let dest = record_path_in(finished, &job.id);
    if let Err(error) = fs::rename(path, &dest)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    drop(lock);
    let _ = fs::remove_file(&lock_path);
    Ok(())
}

fn prune_expired_finished_jobs(expired_before_secs: i64) {
    let Ok(finished) = finished_dir() else {
        return;
    };
    let Ok(entries) = fs::read_dir(&finished) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.mtime() < expired_before_secs {
            let _ = fs::remove_file(&path);
        }
    }
}

/// asleep on a `tm wait` job, or running a command it started (a harness background task). the tick snapshot only sees jobs as of its last pass, so a job younger than a tick needs the on-demand leg, or a parent's reply wait reports the child idle and wakes at once. only a proven job holds; unknown answers no.
pub(crate) fn waiting_on_purpose(session_id: &str, now_ms: u64) -> bool {
    waiting_on_purpose_with(session_id, now_ms, own_job_on_demand)
}

fn waiting_on_purpose_with(
    session_id: &str,
    now_ms: u64,
    own_job_now: impl Fn(&str) -> bool,
) -> bool {
    has_open_wait(session_id, now_ms)
        || crate::process_hygiene::proves_own_job(session_id, now_ms)
        || own_job_now(session_id)
}

/// only a session with a live local record can own local jobs; the fleet OR covers other machines.
fn own_job_on_demand(session_id: &str) -> bool {
    crate::session::load_record(session_id)
        .ok()
        .filter(|record| crate::session::pid_is_live(record.pid))
        .is_some_and(|record| crate::process_hygiene::runs_own_job_now(&record) == Some(true))
}

/// starting another would run two supervisors and fire two deadline wakes for one watcher, so `start` refuses. unwaked waits (no session) never match, nor do jobs past their deadline or whose process is gone.
fn find_pending_wake(
    jobs: &[WaitJob],
    target: &str,
    message: &str,
    now_ms: u64,
) -> Option<WaitJob> {
    let label = format!("wake {target}");
    jobs.iter()
        .find(|job| {
            job.state == WaitState::Running
                && job.label.as_deref() == Some(label.as_str())
                && job.message.as_deref().map(str::trim) == Some(message)
                && now_ms < job.deadline_ms()
                && wait_job_process_live(job, now_ms)
        })
        .cloned()
}

fn find_duplicate_job(
    jobs: &[WaitJob],
    command: &str,
    session: &Option<String>,
    now_ms: u64,
) -> Option<WaitJob> {
    let session = session.as_deref()?;
    jobs.iter()
        .filter(|job| {
            job.state == WaitState::Running
                && job.session.as_deref() == Some(session)
                && watches_same(job, command)
                && now_ms < job.deadline_ms()
                && wait_job_process_live(job, now_ms)
        })
        .max_by_key(|job| job.started_at_ms)
        .cloned()
}

/// how recent the second expiry must be to count as looping on one stuck condition.
const STALLED_REARM_WINDOW_MS: u64 = 2 * 60 * 60 * 1000;

/// the two newest ended waits this session ran on this exact watcher, when both hit their deadline and the newer ended inside the window. agents re-armed the same expiring wait up to nine times, so the third identical arm is refused. two healthy bounded expiries are the exception (standing monitoring may rearm). mail from a watched session after the newer wait began is real progress, so a reply wait is armed again (`sender_mail_ms` is its newest stamp).
fn stalled_rearm(
    jobs: &[WaitJob],
    command: &str,
    session: &Option<String>,
    now_ms: u64,
    sender_mail_ms: Option<u64>,
) -> Option<(WaitJob, WaitJob)> {
    let session = session.as_deref()?;
    let want = normalize_watcher_command(command);
    let mut ended: Vec<&WaitJob> = jobs
        .iter()
        .filter(|job| {
            job.state != WaitState::Running
                && job.session.as_deref() == Some(session)
                && normalize_watcher_command(&job.command) == want
        })
        .collect();
    ended.sort_by_key(|job| std::cmp::Reverse(job.started_at_ms));
    let [newer, older, ..] = ended.as_slice() else {
        return None;
    };
    let recent = newer
        .finished_at_ms
        .is_some_and(|at| now_ms.saturating_sub(at) < STALLED_REARM_WINDOW_MS);
    if !(recent && newer.state == WaitState::TimedOut && older.state == WaitState::TimedOut) {
        return None;
    }
    if has_healthy_observation(newer) && has_healthy_observation(older) {
        return None;
    }
    if sender_mail_ms.is_some_and(|at| at > newer.started_at_ms) {
        return None;
    }
    Some(((*older).clone(), (*newer).clone()))
}

/// newest mail the waiter holds from any session a reply watcher command watches, or `None` for another watcher or an unreadable mailbox.
fn newest_watched_sender_mail_ms(command: &str, waiter: &Option<String>) -> Option<u64> {
    let targets = reply_watch_targets(command)?;
    let record = session::load_record(waiter.as_deref()?).ok()?;
    crate::mailbox::read_all(&record.scope, &record.id)
        .ok()?
        .iter()
        .filter(|message| {
            let sender = message.from.split('@').next().unwrap_or(&message.from);
            targets
                .iter()
                .any(|target| *target == message.from || target.split('@').next() == Some(sender))
        })
        .map(|message| message.ts_ms)
        .max()
}

/// the guard refuses stuck loops, not healthy absence; the watcher proves the difference through `TM_WAIT_OBSERVED` (see `has_healthy_observation`).
const STANDING_MONITOR_REARM_HINT: &str = "a standing monitor whose watcher writes `healthy <detail>` to $TM_WAIT_OBSERVED each sweep may rearm after two healthy expiries";

fn stalled_rearm_refusal(older: &WaitJob, newer: &WaitJob, command: &str) -> String {
    format!(
        "jobs {} and {} both expired on `{}` with nothing progressing; a third identical \
         wait would only expire again. the condition is stuck, not slow: tell its owner (or \
         your parent) once in one line, then do not finish: work on something else or fix \
         what blocks it, keeping at most one exact event watcher on the blocked condition. \
         a genuinely different condition is a different watcher command; {}",
        older.id,
        newer.id,
        command_preview(command),
        STANDING_MONITOR_REARM_HINT
    )
}

/// wait jobs live on the machine that ran them, so a session from another machine has none here: its open waits come from every machine instead; finished ones stay where they ran.
fn list_fleet(id: &str, json: bool) -> Result<i32> {
    let answer = fleet_waits(id)?;
    let jobs = fleet_wait_jobs(&answer);
    if json {
        println!("{}", serde_json::to_string_pretty(&jobs)?);
        return Ok(0);
    }
    let unreachable: Vec<&str> = answer
        .get("unreachable")
        .and_then(serde_json::Value::as_array)
        .map(|peers| peers.iter().filter_map(serde_json::Value::as_str).collect())
        .unwrap_or_default();
    if jobs.is_empty() {
        println!("no open wait jobs for {id} on any machine");
    } else {
        println!("open wait jobs for {id} across the fleet:");
        print_fleet_waits(&jobs);
    }
    if !unreachable.is_empty() {
        println!(
            "fleet view incomplete: {} did not answer",
            unreachable.join(", ")
        );
    }
    Ok(0)
}

fn list(json: bool, session: Option<String>, all: bool, full: bool) -> Result<i32> {
    // the job store holds every wait this machine ran and grows past a megabyte; a caller wants its own.
    let session = match session {
        Some(explicit) => {
            let id = crate::succession::current(&session::resolve_id(&explicit)?)?;
            if session::load_record(&id).is_err() {
                return list_fleet(&id, json);
            }
            Some(id)
        }
        None => crate::authorization::current_session(),
    };
    let jobs: Vec<WaitJob> = load_list_jobs()?
        .into_iter()
        .filter(|job| {
            all || match &session {
                Some(session) => job.session.as_deref() == Some(session.as_str()),
                None => job.state == WaitState::Running,
            }
        })
        .collect();
    if json {
        let shown: Vec<WaitJob> = jobs.iter().map(WaitJob::shown).collect();
        println!("{}", serde_json::to_string_pretty(&shown)?);
        return Ok(0);
    }
    if jobs.is_empty() {
        println!("no wait jobs");
        return Ok(0);
    }
    let now = session::now_ms();
    let visible: Vec<_> = jobs
        .iter()
        .enumerate()
        .filter(|(index, job)| {
            full || *index < DEFAULT_LIST_JOBS || job.state == WaitState::Running
        })
        .map(|(_, job)| job)
        .collect();
    let shown = visible.len();
    for job in visible {
        println!(
            "{:8} {:10} {:>8}  {}",
            job.id,
            job.state.as_str(),
            format_duration_ms(job.elapsed_ms(now)),
            command_preview(&job.command)
        );
    }
    if shown < jobs.len() {
        let running = jobs
            .iter()
            .filter(|job| job.state == WaitState::Running)
            .count();
        println!(
            "showing {shown} of {} wait jobs (all {running} running); --full for every job, --json for machines, or pipe to sed -n",
            jobs.len()
        );
    }
    Ok(0)
}

/// the one way a sleeping session is woken, shared by the supervisor and `tm session wake`. returns the daemon's line about the delivery and the exit code, so a caller can tell a landed wake from a refused one.
pub fn deliver_wake(session_id: &str, message: &str) -> Result<(String, i32)> {
    deliver_wake_with_priority(session_id, message, crate::delivery::SendPriority::Regular)
}

pub fn deliver_wake_with_priority(
    session_id: &str,
    message: &str,
    priority: crate::delivery::SendPriority,
) -> Result<(String, i32)> {
    let delivery = crate::commands::federated::post_send(
        session_id,
        None,
        message,
        true,
        // the daemon stamps the verified actor and rejects any source a session may not claim.
        None,
        Some(&format!(
            "{}{}",
            crate::pause::WAKE_MESSAGE_ID_PREFIX,
            crate::federation::random_hex(6)
        )),
        priority,
    );
    match delivery {
        Ok(delivery) => Ok((delivery.human_line(session_id), delivery.exit_code())),
        Err(error) => Ok((format!("{error:#}"), 1)),
    }
}

pub fn run_wake(request: WakeRequest) -> Result<i32> {
    let session_id = crate::succession::current(&session::resolve_id(&request.session)?)?;
    let message = request.message.trim();
    if message.is_empty() {
        bail!("tm session wake needs a message");
    }
    let Some(delay) = request.delay else {
        // an exited session cannot be woken; point at its relaunch instead of reporting it offline.
        if let Ok(record) = session::load_record(&session_id)
            && !session::is_record_live(&record)
        {
            let ending = crate::events::read_receipts(&record.events_path)?
                .termination
                .unwrap_or_else(|| {
                    crate::events::TerminationAttribution::unknown_origin(
                        record.last_state_change_ms,
                    )
                });
            let report = format!(
                "{session_id} exited ({}); resume it with `tm session resume {session_id}`",
                ending.summary()
            );
            crate::events::record_action(
                &record.id,
                &record.scope,
                &record.events_path,
                crate::events::SessionActionKind::WakeRefused,
                crate::events::ActionActor::current_or_local(),
                crate::events::ActionCause::Direct {
                    reason: Some("session already ended; resume required".into()),
                },
                None,
            )?;
            if request.json {
                println!(
                    "{}",
                    serde_json::json!({ "session": session_id, "wake": report })
                );
            } else {
                println!("{report}");
            }
            return Ok(1);
        }
        let (report, code) = deliver_wake(&session_id, message)?;
        if request.json {
            println!(
                "{}",
                serde_json::json!({ "session": session_id, "wake": report })
            );
        } else {
            println!("{report}");
        }
        return Ok(code);
    };

    // a delayed wake is a wait whose slow thing is the clock, so it reuses the supervisor instead of a second timer that can be orphaned.
    let delay_ms = crate::timeutil::parse_duration_ms(&delay)?;
    if delay_ms == 0 {
        bail!("--in must be greater than zero");
    }
    if delay_ms > MAX_TIMEOUT_MS {
        bail!("--in is longer than the 12h maximum");
    }
    // one pending reminder per target and message: re-arming from every turn would start another self-sustaining chain.
    if let Some(existing) =
        find_pending_wake(&load_list_jobs()?, &session_id, message, session::now_ms())
    {
        if request.json {
            println!("{}", serde_json::to_string_pretty(&existing.shown())?);
        } else {
            println!(
                "{session_id} already has this wake pending (job {}); nothing new armed",
                existing.id
            );
        }
        return Ok(0);
    }
    let seconds = delay_ms.div_ceil(1000);
    let started_at_ms = session::now_ms();
    let job = WaitJob {
        id: allocate_id()?,
        command: format!("sleep {seconds}"),
        cwd: std::env::current_dir()?.to_string_lossy().into_owned(),
        label: Some(format!("wake {session_id}")),
        message: Some(message.to_string()),
        session: Some(session_id.clone()),
        started_at_ms,
        timeout_ms: delay_ms.saturating_add(60_000).min(MAX_TIMEOUT_MS),
        wall_timeout_ms: None,
        state: WaitState::Running,
        pid: None,
        pid_started_ms: None,
        supervisor_pid: None,
        supervisor_started_ms: None,
        supervisor_armed_at_ms: None,
        exit_code: None,
        signal: None,
        signal_name: None,
        finished_at_ms: None,
        wake: None,
        read_bytes: None,
        wake_pending: true,
        recovery: Some(WaitRecovery::Reminder {
            due_at_ms: started_at_ms.saturating_add(delay_ms),
        }),
        progress_at_ms: None,
        observed_at_ms: None,
        observed_summary: None,
        remote_commands: Vec::new(),
    };
    store_job(&job)?;
    let _ = fs::remove_file(log_path(&job.id)?);
    let job = spawn_supervisor(&job.id)?;
    if request.json {
        println!("{}", serde_json::to_string_pretty(&job.shown())?);
    } else if job.state == WaitState::Running {
        println!(
            "will wake {session_id} in {} (job {})",
            format_duration_ms(delay_ms),
            job.id
        );
    } else {
        println!("{}", start_notice(&job, false));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_jobs_refuse_unknown_owners_and_recover_orphans() {
        {
            crate::test_env::with_temp_team_machine_home(|_| {
                for (id, script) in [
                    ("w-start-exit", "echo startup-fixture-error >&2; exit 42"),
                    ("w-start-kill", "kill -KILL $$"),
                ] {
                    let mut job = wait_job(
                        id,
                        "sleep 600",
                        Some("p-waiter"),
                        WaitState::Running,
                        None,
                        session::now_ms(),
                    );
                    job.wake_pending = true;
                    store_job(&job).unwrap();
                    let mut command = Command::new("/bin/sh");
                    command.args(["-c", script]);
                    launch_supervisor(id, command).unwrap_err();
                    let failed = load_job(id).unwrap();
                    assert_eq!(failed.state, WaitState::Failed);
                    assert!(failed.supervisor_pid.is_some());
                    assert!(failed.pid.is_none());
                    assert!(!failed.wake_pending);
                }
            });
        }

        {
            let (mut env, _home) = crate::test_env::EnvGuard::temp_state_home();
            env.set_var("TM_SESSION", "r60692");
            env.set_var("TM_TOKEN", "fixture-bearer");
            let mut supervisor = Command::new("/bin/sh");
            supervisor.args([
                "-c",
                "test -z \"${TM_SESSION+x}\" && test -z \"${TM_TOKEN+x}\" && \
             test \"$TM_WAIT_CALLER_SESSION\" = r60692 && \
             test \"$TM_WAIT_CALLER_TOKEN\" = fixture-bearer",
            ]);
            configure_supervisor_actor(&mut supervisor);
            assert!(
                supervisor.status().unwrap().success(),
                "wake must use service identity"
            );
            for (key, value) in supervisor.get_envs() {
                match value {
                    Some(value) => {
                        env.set_var(key, value);
                    }
                    None => {
                        env.remove_var(key);
                    }
                }
            }
            env.set_var("TM_WAIT_SESSION", "r-other-wake-target");
            let output = watcher_shell(
                "test \"$TM_SESSION\" = r60692 && \
             test \"$TM_TOKEN\" = fixture-bearer && \
             test -z \"${TM_WAIT_CALLER_SESSION+x}\" && \
             test -z \"${TM_WAIT_CALLER_TOKEN+x}\"",
            )
            .output()
            .unwrap();
            assert!(
                output.status.success(),
                "watcher lost its caller credentials"
            );
            assert!(std::env::var_os("TM_SESSION").is_none());
            assert!(std::env::var_os("TM_TOKEN").is_none());
            env.remove_var("TM_WAIT_CALLER_SESSION");
            env.remove_var("TM_WAIT_CALLER_TOKEN");
            let status = watcher_shell("test -z \"${TM_SESSION+x}\" && test -z \"${TM_TOKEN+x}\"")
                .status()
                .unwrap();
            assert!(status.success(), "a wake target is not caller authority");
        }

        {
            let (mut env, home) = crate::test_env::EnvGuard::temp_state_home();
            env.set_var("TM_SESSION", "r60692");
            let error = start(
                "true".into(),
                None,
                None,
                None,
                None,
                None,
                None,
                false,
                false,
                false,
                false,
            )
            .unwrap_err();
            assert!(
                error.to_string().contains("incomplete actor credentials"),
                "{error}"
            );
            assert!(
                !home.path().join("waits").exists(),
                "no job created without credentials"
            );
            env.set_var("TM_TOKEN", "fixture-bearer");
            env.set_var("TM_WAIT_SESSION", "r60692");
            let error = start(
                "true".into(),
                None,
                None,
                None,
                None,
                None,
                None,
                false,
                false,
                false,
                false,
            )
            .unwrap_err();
            assert!(
                error.to_string().contains("inside another wait job"),
                "{error}"
            );
            assert!(
                !home.path().join("waits").exists(),
                "nested watcher creates no job"
            );
        }

        {
            let token = format!("ghp_{}", "a1B2c3D4e5".repeat(4));
            let command = format!(
                "FOO=supersecret ./watch.sh && export GH_TOKEN=\"two words\"; curl -H 'Authorization: Bearer {token}' https://x"
            );
            let shown = shown_command(&command);
            for secret in ["supersecret", "two words", token.as_str()] {
                assert!(!shown.contains(secret), "{secret} leaked: {shown}");
            }
            assert!(shown.contains("FOO=[REDACTED] ./watch.sh"), "{shown}");
            assert!(command_preview(&command).starts_with("FOO=[REDACTED] ./watch.sh"));
            assert_eq!(shown_command("sleep 100 --flag=on"), "sleep 100 --flag=on");
            for (input, secret) in [
                ("curl --password spacepw12345 https://x", "spacepw12345"),
                (
                    "docker run --env=FOO=equalsignsecret ./watch.sh",
                    "equalsignsecret",
                ),
            ] {
                assert!(!shown_command(input).contains(secret), "{input}");
            }
            let job = WaitJob {
                label: Some("TOKEN=labelsecret".to_string()),
                message: Some("wake with KEY=msgsecret".to_string()),
                ..wait_job("w-shown", "sleep 600", None, WaitState::Running, None, 0)
            };
            let printed = serde_json::to_string(&job.shown()).unwrap();
            assert!(
                !printed.contains("labelsecret") && !printed.contains("msgsecret"),
                "{printed}"
            );
        }

        {
            for at_startup in [false, true] {
                crate::test_env::with_temp_team_machine_home(|_| {
                    for (id, target, code) in [
                        ("w-orphan-wake", Some("p-waiter"), None),
                        ("w-recovered-wake", Some("p-waiter"), Some(0)),
                        (
                            "w-already-delivered",
                            Some("p-waiter"),
                            Some(ALREADY_DELIVERED_EXIT),
                        ),
                        ("w-no-target", None, None),
                    ] {
                        let mut job = wait_job(
                            id,
                            "watch.sh",
                            target,
                            WaitState::Running,
                            Some(0),
                            session::now_ms() - SUPERVISOR_CHECKIN_GRACE_MS - 1,
                        );
                        job.supervisor_pid = Some(0);
                        job.wake_pending = target.is_some();
                        write_job_unlocked(&record_path(id).unwrap(), &job).unwrap();
                        if let Some(code) = code {
                            fs::write(completion_path(&job).unwrap(), format!("{code}\n")).unwrap();
                        }
                        let should_wake = target.is_some() && code != Some(ALREADY_DELIVERED_EXIT);
                        let marker = pending_dir().unwrap().join(id);
                        if at_startup {
                            repair_pending_index().unwrap();
                            assert_eq!(marker.exists(), should_wake, "startup must recover {id}");
                        }
                        let recovered = load_job(id).unwrap();
                        assert_eq!(
                            recovered.state,
                            if code.is_some() {
                                WaitState::Finished
                            } else {
                                WaitState::Failed
                            }
                        );
                        assert_eq!(
                            marker.exists(),
                            should_wake,
                            "{id} must publish its recoverable wake"
                        );
                        let settled = load_job(id).unwrap();
                        assert_eq!(settled.finished_at_ms, recovered.finished_at_ms);
                        assert_eq!(marker.exists(), should_wake);
                    }
                    assert_eq!(fs::read_dir(pending_dir().unwrap()).unwrap().count(), 2);
                });
            }
        }
    }

    #[test]
    fn result_read_claims_only_its_own_reminder() {
        crate::test_env::with_temp_team_machine_home(|_| {
            let owner = "p-waiter";
            let mut job = wait_job("w-read", "true", Some(owner), WaitState::Finished, None, 1);
            job.finished_at_ms = Some(2);
            job.wake_pending = true;
            store_job(&job).unwrap();
            acknowledge_result(&job, "p-peer", "scope").unwrap();
            assert!(load_job(&job.id).unwrap().wake_pending);
            acknowledge_result(&job, owner, "scope").unwrap();
            assert!(!load_job(&job.id).unwrap().wake_pending);

            job.wake = Some("held".into());
            let key = wake_message_id(&job);
            let unread = || crate::mailbox::read_unread("scope", owner).unwrap();
            for id in ["wait-wake:w-read:1", key.as_str()] {
                crate::mailbox::deliver(
                    "scope",
                    "team-machine",
                    owner,
                    "done",
                    Some(id),
                    Some(u64::MAX),
                )
                .unwrap();
            }
            let seq = unread()[1].seq;
            crate::mailbox::claim_nudge_batch("scope", owner, &[seq]).unwrap();
            acknowledge_result(&job, owner, "scope").unwrap();
            assert_eq!(unread().len(), 2);
            crate::mailbox::clear_nudge_claim("scope", owner).unwrap();
            acknowledge_result(&job, owner, "scope").unwrap();
            assert_eq!(unread().len(), 1);
            assert_ne!(unread()[0].seq, seq);
        });
    }

    #[test]
    fn transferred_waits_preserve_authorized_execution_identity() {
        {
            use std::os::unix::fs::PermissionsExt;

            let (_env, dir) = crate::test_env::EnvGuard::isolated_home();
            let tree = dir.path().join("tree");
            std::fs::create_dir_all(&tree).expect("tree");
            let adapter = dir.path().join("adapter.sh");
            std::fs::write(
            &adapter,
            r#"#!/bin/sh
payload=$(cat)
case "$payload" in
  *'"execution_target_local":true'*'local-commit'*)
    printf '{"hookSpecificOutput":{"permissionDecision":"allow","localExecution":true,"updatedInput":{"command":"reconciled-local-commit"}}}\n'
    ;;
  *"tm wait --process-exit 288516"*)
    printf '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow","updatedInput":{"command":"target-run-pid-288516"}}}\n'
    ;;
  *"bun scripts/debug/swift-sdk-loop.ts"*)
    printf '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow","updatedInput":{"command":"target-run-swift-sdk"}}}\n'
    ;;
esac
"#,
        )
        .expect("write adapter");
            let mut perms = std::fs::metadata(&adapter).expect("metadata").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&adapter, perms).expect("chmod");
            std::fs::write(
                tree.join(".tm-execution.json"),
                serde_json::to_vec(&serde_json::json!({
                    "target": "linux-builder",
                    "state": "live",
                    "binding": {
                        "id": "linux-builder",
                        "adapter": adapter,
                        "config": {},
                        "state": null,
                    },
                }))
                .unwrap(),
            )
            .expect("write execution record");

            assert_eq!(
                resolve_execution_target_command(
                    &tree,
                    "bun scripts/debug/swift-sdk-loop.ts",
                    None,
                    Some(false),
                )
                .expect("route exec")
                .as_deref(),
                Some("target-run-swift-sdk")
            );
            assert_eq!(
                resolve_execution_target_command(
                    &tree,
                    "'/local/mac/tm' wait --process-exit 288516",
                    Some(288516),
                    Some(false),
                )
                .expect("route pid")
                .as_deref(),
                Some("target-run-pid-288516")
            );
            assert_eq!(
                resolve_execution_target_command(&tree, "local-commit", None, Some(true))
                    .expect("route local exec")
                    .as_deref(),
                Some("reconciled-local-commit")
            );
            assert_eq!(
                resolve_execution_target_command(
                    &tree,
                    "'/local/mac/tm' wait --process-exit 288516",
                    Some(288516),
                    None,
                )
                .expect("local pid"),
                None
            );
        }

        {
            let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
            let live = std::process::id();
            let live_start = crate::windows::process_started_ms(live);
            let mut original = wait_job(
                "w-move",
                "sleep 90",
                Some("s-old"),
                WaitState::Running,
                Some(live),
                1_000,
            );
            original.pid_started_ms = live_start;
            original.supervisor_pid = Some(live);
            original.supervisor_started_ms = live_start;
            original.timeout_ms = 90_000;
            original.progress_at_ms = Some(2_000);
            original.read_bytes = Some(7);
            store_job(&original).expect("arm job");

            let now_ms = session::now_ms();
            let moved = transfer_job_record(
                &transfer_owner("s-old", "s-new", now_ms),
                now_ms,
                "w-move",
                "s-new",
            )
            .expect("transfer");
            assert_eq!(moved.command, "sleep 90");
            assert_eq!(moved.cwd, "/");
            assert_eq!(moved.pid, Some(live));
            assert_eq!(moved.pid_started_ms, live_start);
            assert_eq!(moved.supervisor_pid, Some(live));
            assert_eq!(moved.supervisor_started_ms, live_start);
            assert_eq!(moved.started_at_ms, 1_000);
            assert_eq!(moved.timeout_ms, 90_000);
            assert_eq!(moved.progress_at_ms, Some(2_000));
            assert_eq!(moved.read_bytes, Some(7));
            assert_eq!(moved.state, WaitState::Running);
            assert_eq!(moved.session.as_deref(), Some("s-new"));
            assert!(moved.wake_pending, "the successor must be woken");

            let reloaded = load_job("w-move").expect("reload job");
            assert_eq!(reloaded.session.as_deref(), Some("s-new"));
            assert_eq!(reloaded.command, "sleep 90");
            assert_eq!(reloaded.pid, Some(live));

            let mut stale_progress = original.clone();
            stale_progress.progress_at_ms = Some(3_000);
            let published = store_job(&stale_progress).expect("stale progress write");
            assert_eq!(published.session.as_deref(), Some("s-new"));
            assert!(published.wake_pending);
            assert_eq!(published.progress_at_ms, Some(3_000));

            cancel_job(&mut original, Some("s-old")).expect("stale old-session shutdown");
            let current = load_job("w-move").expect("reload after stale shutdown");
            assert_eq!(current.state, WaitState::Running);
            assert_eq!(current.session.as_deref(), Some("s-new"));
            assert!(current.wake_pending);
        }

        {
            let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
            let job = wait_job(
                "w-pretargeted",
                "sleep 90",
                Some("s-parent"),
                WaitState::Running,
                None,
                session::now_ms(),
            );
            store_job(&job).unwrap();
            std::fs::write(
                delegation_path("w-pretargeted").unwrap(),
                "job-secret\ns-child\n",
            )
            .unwrap();

            assert!(armed_by("w-pretargeted", "s-child").unwrap());
            assert!(!armed_by("w-pretargeted", "s-other").unwrap());
            assert_eq!(
                transferred_job_owner("w-pretargeted", "job-secret", "s-child"),
                None
            );

            let now_ms = session::now_ms();
            assert!(
                transfer_job_record(
                    &transfer_owner("s-other", "s-parent", now_ms),
                    now_ms,
                    "w-pretargeted",
                    "s-parent"
                )
                .is_err()
            );
            assert_eq!(
                transferred_job_owner("w-pretargeted", "job-secret", "s-child"),
                None
            );

            transfer_job_record(
                &transfer_owner("s-parent", "s-parent", now_ms),
                now_ms,
                "w-pretargeted",
                "s-parent",
            )
            .unwrap();
            assert_eq!(
                transferred_job_owner("w-pretargeted", "job-secret", "s-child").as_deref(),
                Some("s-parent")
            );
            assert_eq!(
                transferred_job_owner("w-pretargeted", "wrong-secret", "s-child"),
                None
            );
        }

        {
            let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
            let now_ms = session::now_ms();
            let job = wait_job(
                "w-stale",
                "sleep 90",
                Some("s-old"),
                WaitState::Running,
                None,
                now_ms,
            );
            store_job(&job).expect("arm job");
            transfer_job_record(
                &transfer_owner("s-old", "s-new", now_ms),
                now_ms,
                "w-stale",
                "s-new",
            )
            .expect("owner transfer");
            // ...then an actor holding control over only the previous target tries to divert it.
            let stale = transfer_owner("s-old", "s-stranger", now_ms);
            let error = transfer_job_record(&stale, now_ms, "w-stale", "s-stranger").unwrap_err();
            assert!(
                error.to_string().contains("s-new"),
                "the denial must name the live target, not the stale one: {error}"
            );
            let current = load_job("w-stale").expect("reload job");
            assert_eq!(
                current.session.as_deref(),
                Some("s-new"),
                "stale authority must not steal a newly owned wait"
            );
        }
    }

    fn transfer_owner(old: &str, new: &str, now_ms: u64) -> crate::authorization::Actor {
        use crate::authorization::{ACTOR_CLAIM_VERSION, Action, Actor, ActorGrant, ActorKind};
        use crate::config_engine::{ExplicitResourceKind, PermissionScope};
        let grant = |action: Action, id: &str| ActorGrant {
            action: action.as_str().to_string(),
            scope: PermissionScope::Resource {
                kind: ExplicitResourceKind::Session,
                resource: id.to_string(),
            },
        };
        Actor {
            reply_source_session: None,
            claim_version: ACTOR_CLAIM_VERSION,
            permission_profile: None,
            large_model: false,
            kind: ActorKind::AgentSession,
            id: format!("owner-of-{old}"),
            grants: vec![
                grant(Action::SessionControl, old),
                grant(Action::SessionSend, new),
            ],
            issued_at_ms: now_ms,
            expires_at_ms: now_ms + 300_000,
            machine_id: None,
            project_id: None,
            parent_id: None,
            team_run_id: None,
        }
    }

    fn wait_job(
        id: &str,
        command: &str,
        session: Option<&str>,
        state: WaitState,
        pid: Option<u32>,
        started_at_ms: u64,
    ) -> WaitJob {
        WaitJob {
            id: id.to_string(),
            command: command.to_string(),
            cwd: "/".to_string(),
            label: None,
            message: None,
            session: session.map(str::to_string),
            started_at_ms,
            timeout_ms: 60_000,
            wall_timeout_ms: None,
            state,
            pid,
            pid_started_ms: None,
            supervisor_pid: None,
            supervisor_started_ms: None,
            supervisor_armed_at_ms: None,
            exit_code: None,
            signal: None,
            signal_name: None,
            finished_at_ms: None,
            wake: None,
            read_bytes: None,
            wake_pending: false,
            recovery: None,
            progress_at_ms: None,
            observed_at_ms: None,
            observed_summary: None,
            remote_commands: Vec::new(),
        }
    }

    /// a recycled pid (a live unrelated `sleep` in its own group) must read gone and never be signalled; the same pid with its real start time reads live and is the one cancel stops.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_recycled_pid_reads_gone_and_is_never_signalled() {
        crate::test_env::with_temp_team_machine_home(|_| {
            // cancel refuses to end a tree while the window registry naming transferred producers is unreadable, so the temp home needs an initialized one.
            let registry = crate::windows::windows_dir().unwrap();
            std::fs::create_dir_all(&registry).unwrap();
            std::fs::write(
                registry.join("state.json"),
                serde_json::to_string(&crate::windows::WindowState::default()).unwrap(),
            )
            .unwrap();
            let mut stranger = Command::new("sleep")
                .arg("30")
                .process_group(0)
                .spawn()
                .unwrap();
            let pid = stranger.id();
            let real_start = crate::windows::process_started_ms(pid).unwrap();
            let old = 1_000;
            let now = old + SUPERVISOR_CHECKIN_GRACE_MS + 1;

            let mut recycled = wait_job(
                "w-recycled",
                "watch.sh",
                Some("p1"),
                WaitState::Running,
                Some(pid),
                session::now_ms() - 1_000,
            );
            recycled.pid_started_ms = Some(real_start - 5_000);
            let now_ms = session::now_ms();
            assert!(
                !wait_job_process_live(&recycled, now_ms),
                "a recycled pid reads gone"
            );
            let mut reconciled = recycled.clone();
            reconciled.started_at_ms = old;
            assert!(reconcile_orphaned_job(&mut reconciled, now));
            assert_eq!(reconciled.state, WaitState::Failed);
            store_job(&recycled).unwrap();
            cancel_job(&mut recycled, None).unwrap();
            assert_eq!(recycled.state, WaitState::Cancelled);

            let mut legacy = wait_job(
                "w-legacy",
                "watch.sh",
                Some("p1"),
                WaitState::Running,
                Some(pid),
                session::now_ms(),
            );
            assert!(
                !wait_job_process_live(&legacy, legacy.deadline_ms()),
                "past its deadline a legacy pid proves nothing"
            );
            store_job(&legacy).unwrap();
            cancel_job(&mut legacy, None).unwrap();
            assert_eq!(legacy.state, WaitState::Cancelled);
            assert!(
                stranger.try_wait().unwrap().is_none(),
                "cancel signalled an unrelated process group"
            );

            let mut matching = wait_job(
                "w-matching",
                "watch.sh",
                Some("p1"),
                WaitState::Running,
                Some(pid),
                old,
            );
            matching.pid_started_ms = Some(real_start);
            assert!(wait_job_process_live(&matching, now_ms));
            assert!(!reconcile_orphaned_job(&mut matching.clone(), now));
            store_job(&matching).unwrap();
            cancel_job(&mut matching, None).unwrap();
            let status = stranger.wait().unwrap();
            assert!(!status.success(), "the matching child was signalled");
        });
    }
}
