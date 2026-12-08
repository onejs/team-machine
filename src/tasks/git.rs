use super::*;

pub(super) static TASK_SEQ: AtomicU64 = AtomicU64::new(0);
/// the throttle is a marker file in the lane ([`fetch_marker_path`]) shared by every process: a per-process window cannot throttle the CLI, where each invocation is fresh.
pub(super) const TASK_FETCH_INTERVAL: Duration = Duration::from_secs(60);
pub(super) const TASK_ARCHIVE_RETRY_INTERVAL: Duration = Duration::from_secs(300);

pub(super) const LANE_CONVERGED_FILE: &str = ".lane-converged";
pub(super) const LANE_RETRY_FILE: &str = ".lane-retry";
/// operator hold: while it exists in a lane's cache dir every lane sync returns before touching the repository, so the checkout's `.git` can be relocated.
pub(super) const LANE_RELOCATION_HOLD_FILE: &str = ".relocation-hold";

/// kill deadline for a synchronous network git op; cached reads and writes do not wait on network.
pub(super) const TASK_GIT_NETWORK_TIMEOUT: Duration = Duration::from_secs(60);

/// kill deadline for a local lane git op. healthy ops take milliseconds (a stalled volume once wedged one for 17m), so this only fires on a wedged repo or disk, failing the op instead of hanging its caller.
pub(crate) const TASK_GIT_LOCAL_TIMEOUT: Duration = Duration::from_secs(60);

pub(super) const TASK_WRITE_BASE_TIMEOUT: Duration = Duration::from_secs(5);

/// idle-host write budget stretched by load per core (at most 6x): a budget that expires mid-transaction kills git holding a ref lock or a half-written object.
pub(super) fn task_write_timeout() -> Duration {
    TASK_WRITE_BASE_TIMEOUT.mul_f64(load_per_core().clamp(1.0, 6.0))
}

/// fetch kill deadline stretched by load per core (at most 3x); a kill discards the received pack so the retry starts over.
pub(super) fn task_fetch_timeout() -> Duration {
    TASK_GIT_NETWORK_TIMEOUT.mul_f64(load_per_core().clamp(1.0, 3.0))
}

/// the idle budget stretched by host load like a fetch, so a loaded host does not refuse finishes a quiet one would complete.
pub fn lane_read_deadline() -> Duration {
    Duration::from_secs(20).mul_f64(load_per_core().clamp(1.0, 3.0))
}

pub(crate) struct LaneReadProgress {
    pub(crate) phase: LaneReadPhase,
    pub(crate) advanced_at: Instant,
}

thread_local! {
    pub(crate) static LANE_READ_PROGRESS: RefCell<Option<Arc<Mutex<LaneReadProgress>>>> = const { RefCell::new(None) };
}

#[derive(Clone, Copy)]
pub(crate) enum LaneReadPhase {
    Starting,
    HashingInputs,
    OpeningIndex,
    CheckingIndexStamp,
    ScanningIndexMetadata,
    QueryingOpenRecords,
    QueryingClosedRecords,
    OpeningIndexWriter,
    SettingIndexJournalMode,
    MergingStaleTasks,
    SavingIndex,
    ReadingMatchingTasks,
    ReadingEntireLane,
}

impl LaneReadPhase {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Starting => "starting lane read",
            Self::HashingInputs => "hashing lane inputs",
            Self::OpeningIndex => "opening read index",
            Self::CheckingIndexStamp => "checking read index stamp",
            Self::ScanningIndexMetadata => "scanning read index entry metadata",
            Self::QueryingOpenRecords => "querying open read index records",
            Self::QueryingClosedRecords => "querying closed read index records",
            Self::OpeningIndexWriter => "opening read index writer",
            Self::SettingIndexJournalMode => "configuring read index writer WAL and pragmas",
            Self::MergingStaleTasks => "merging stale tasks",
            Self::SavingIndex => "saving read index",
            Self::ReadingMatchingTasks => "reading matching tasks",
            Self::ReadingEntireLane => "reading entire lane",
        }
    }
}

pub(super) fn lane_read_phase(phase: LaneReadPhase) {
    LANE_READ_PROGRESS.with(|slot| {
        if let Some(progress) = slot.borrow().as_ref() {
            progress.lock().unwrap().phase = phase;
        }
    });
}

pub(super) fn load_per_core() -> f64 {
    let mut loads = [0.0; 1];
    let load = if unsafe { libc::getloadavg(loads.as_mut_ptr(), 1) } == 1 {
        loads[0]
    } else {
        0.0
    };
    let cores = tm_machine::machine::host_cores().max(1) as f64;
    load / cores
}

#[derive(Clone, Copy)]
pub(super) struct WriteDeadline {
    pub(super) at: Instant,
    pub(super) budget: Duration,
}

thread_local! {
    pub(super) static WRITE_DEADLINE: Cell<Option<WriteDeadline>> = const { Cell::new(None) };
}

/// waiters give up at the write deadline, so a longer hold only blocks them.
pub(super) const TASK_LOCKED_READ_TIMEOUT: Duration = Duration::from_secs(10);

thread_local! {
    pub(super) static LOCKED_READS: Cell<Option<Instant>> = const { Cell::new(None) };
}

pub(super) struct LockedReads(Option<Instant>);

impl LockedReads {
    pub(super) fn begin() -> Self {
        let deadline = LOCKED_READS
            .get()
            .unwrap_or_else(|| Instant::now() + TASK_LOCKED_READ_TIMEOUT);
        Self(LOCKED_READS.replace(Some(deadline)))
    }
}

impl Drop for LockedReads {
    fn drop(&mut self) {
        LOCKED_READS.set(self.0);
    }
}

pub(crate) struct TaskWriteDeadline(pub(super) Option<WriteDeadline>);

pub(crate) fn task_write_deadline() -> TaskWriteDeadline {
    let deadline = WRITE_DEADLINE.get().unwrap_or_else(|| {
        let budget = task_write_timeout();
        WriteDeadline {
            at: Instant::now() + budget,
            budget,
        }
    });
    TaskWriteDeadline(WRITE_DEADLINE.replace(Some(deadline)))
}

impl TaskWriteDeadline {
    pub(super) fn fresh(timeout: Duration) -> Self {
        Self(WRITE_DEADLINE.replace(Some(WriteDeadline {
            at: Instant::now() + timeout,
            budget: timeout,
        })))
    }
}

impl Drop for TaskWriteDeadline {
    fn drop(&mut self) {
        WRITE_DEADLINE.set(self.0);
    }
}

pub(super) fn task_git_budget(timeout: Duration) -> Result<Duration> {
    let deadline = WRITE_DEADLINE.get();
    let remaining = deadline.map_or(timeout, |deadline| {
        timeout.min(deadline.at.saturating_duration_since(Instant::now()))
    });
    if remaining.is_zero() {
        let budget = deadline.map_or_else(task_write_timeout, |deadline| deadline.budget);
        return Err(git_timeout("task write".to_string(), budget));
    }
    Ok(remaining)
}

pub(super) fn locked_read_budget(timeout: Duration) -> Result<Duration> {
    let Some(deadline) = LOCKED_READS.get() else {
        return Ok(timeout);
    };
    let remaining = timeout.min(deadline.saturating_duration_since(Instant::now()));
    if remaining.is_zero() {
        return Err(git_timeout(
            "task read under the refs lock".to_string(),
            TASK_LOCKED_READ_TIMEOUT,
        ));
    }
    Ok(remaining)
}

pub(super) fn git_subcommand<'a>(args: &[&'a str]) -> Option<&'a str> {
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        if arg != "-c" {
            return Some(arg);
        }
        args.next();
    }
    None
}

pub(super) fn task_git_operation_timeout(args: &[&str], timeout: Duration) -> Result<Duration> {
    let timeout = locked_read_budget(timeout)?;
    if matches!(
        git_subcommand(args),
        Some("mktree" | "commit-tree" | "update-ref" | "fetch" | "push" | "notes")
    ) || (git_subcommand(args) == Some("hash-object") && args.contains(&"-w"))
    {
        task_git_budget(timeout)
    } else {
        Ok(timeout)
    }
}

/// ref writes run without task locks (see the module docs); a concurrent writer moving the ref fails the expected-old and the next attempt transacts on its state.
pub(super) const REF_TRANSACTION_ATTEMPTS: u32 = 3;

/// each attempt pays several git spawns (~200ms loaded) and fleet writers keep the lock hot across a burst, so immediate retries fail. attempt-scale pause with jitter lands past the burst; a contended update waits at most ~1.4s past its attempts.
pub(super) const REF_TRANSACTION_BACKOFF: Duration = Duration::from_millis(300);

/// git's default 100ms ref-lock wait is shorter than one contending writer's rebuild, failing all three attempts. waiting inside git serializes writers on the lock and never touches a live holder's lock; stays under the 5s write budget so a wedged holder still fails.
pub(super) const REF_LOCK_WAIT_CONFIG: [&str; 2] = ["-c", "core.filesRefLockTimeout=2000"];

/// grace to reap our own SIGKILLed git writer before cleaning its stranded locks; a writer still wedged reaps in a detached waiter, with the next writer's age check as backstop.
pub(super) const OWN_LOCK_REAP_GRACE: Duration = Duration::from_secs(2);

/// doubles per failed attempt with up to 50% jitter; timeouts fail fast in the retry guard and the last attempt never sleeps.
pub(super) fn ref_transaction_backoff(failed_attempt: u32) {
    let base = REF_TRANSACTION_BACKOFF * 2u32.saturating_pow(failed_attempt.saturating_sub(1));
    let jitter = rand::rng().random_range(0..=base.as_millis() as u64 / 2);
    std::thread::sleep(base + Duration::from_millis(jitter));
}

/// bounded attempts for concurrent ref locks and confirmed missing tracking objects; unreachable remotes and timeouts fail on the first try.
pub(super) const FETCH_CONTENTION_ATTEMPTS: u32 = 3;

/// locks guard cache-file reads and writes only, never a subprocess, so a longer wait is a pile-up worth surfacing.
pub(super) const TASK_FILE_LOCK_TIMEOUT: Duration = Duration::from_secs(10);

/// typed (not matched by message) so retry loops tell "disk wedged, fail fast" from "writer moved my ref, rebuild", and soft readers tell it from "no such ref".
#[derive(Debug)]
pub(super) struct GitTimeout {
    pub(super) command: String,
    pub(super) timeout: Duration,
}

impl std::fmt::Display for GitTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} timed out after {:?}", self.command, self.timeout)
    }
}

impl std::error::Error for GitTimeout {}

pub(super) fn is_git_timeout(error: &anyhow::Error) -> bool {
    error.downcast_ref::<GitTimeout>().is_some()
}

pub(super) fn git_timeout(command: String, timeout: Duration) -> anyhow::Error {
    anyhow::Error::new(GitTimeout { command, timeout })
}

/// not a lane failure: the answer exists, this lane's fetch is moot.
#[derive(Debug)]
pub(super) struct LookupAnswered;

impl std::fmt::Display for LookupAnswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "lookup answered by another lane")
    }
}

impl std::error::Error for LookupAnswered {}

thread_local! {
    pub(super) static LOOKUP_ANSWERED: std::cell::RefCell<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn lookup_answered() -> bool {
    LOOKUP_ANSWERED.with_borrow(|flag| {
        flag.as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
    })
}

pub(crate) const TASK_REF_PREFIX: &str = "refs/team-machine/tasks/";
pub(super) const TASK_ARCHIVE_REF: &str = "refs/team-machine/task-archive";
pub(super) const GLOBAL_TASK_REF_PREFIX: &str = "refs/team-machine/global-tasks/";
pub(super) const GLOBAL_TASK_ARCHIVE_REF: &str = "refs/team-machine/global-task-archive";
pub(super) const TASK_REMOTE_REF_PREFIX: &str = "refs/team-machine/remotes/";
/// a normal clone never pulls it; the lane fetches it into an owned tracking ref and merges explicitly.
pub(crate) const NOTES_REF: &str = "refs/notes/team-machine";
/// from before the agentbus rename; a direct fetch mapping fails every fetch once the remote ref is gone.
pub(crate) const LEGACY_NOTES_REF: &str = "refs/notes/agentbus";
pub(super) const NOTES_TRACKING_SUFFIX: &str = "notes-team-machine";
pub(super) const GIT_LANE_MARKER: &str = ".git-store.json";
/// `git --quiet` writes nothing on success, so this holds failures only.
pub(super) const GIT_SYNC_ERROR_LOG: &str = ".git-sync-errors.log";
pub(super) const GIT_SYNC_ERROR_LOG_MAX_BYTES: u64 = 64 * 1024;
pub(super) const GIT_SYNC_PENDING_ERRORS: &str = ".git-sync-pending-errors.json";

#[derive(Serialize, Deserialize)]
pub(super) struct UnpublishedTaskError {
    pub(super) first_failed_at: u64,
    pub(super) consecutive_failures: u32,
    pub(super) local_oid: String,
}

/// project lanes live in the project's repository; the global lane lives in the configured authority repository under separate refs and cache, so neither fetch materializes the other's records.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum TaskLaneScope {
    #[default]
    Project,
    Global,
}

impl TaskLaneScope {
    pub(crate) fn of_global(global: bool) -> Self {
        if global { Self::Global } else { Self::Project }
    }

    pub(crate) fn is_project(&self) -> bool {
        *self == Self::Project
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct GitTaskLane {
    pub(super) git_dir: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) remote: Option<String>,
    #[serde(default, skip_serializing_if = "TaskLaneScope::is_project")]
    pub(super) scope: TaskLaneScope,
}

impl GitTaskLane {
    pub(super) fn task_prefix(&self) -> &'static str {
        match self.scope {
            TaskLaneScope::Project => TASK_REF_PREFIX,
            TaskLaneScope::Global => GLOBAL_TASK_REF_PREFIX,
        }
    }

    pub(super) fn archive_ref(&self) -> &'static str {
        match self.scope {
            TaskLaneScope::Project => TASK_ARCHIVE_REF,
            TaskLaneScope::Global => GLOBAL_TASK_ARCHIVE_REF,
        }
    }

    pub(super) fn tracking_tasks_prefix(&self, remote: &str) -> String {
        let leaf = match self.scope {
            TaskLaneScope::Project => "tasks",
            TaskLaneScope::Global => "global-tasks",
        };
        format!("{TASK_REMOTE_REF_PREFIX}{remote}/{leaf}/")
    }

    /// a project lane keeps the whole remotes tree; the global lane shares its repository with project lanes, so it scans only its own task refs and archive.
    pub(super) fn tracking_scan_prefixes(&self) -> Vec<String> {
        match (self.scope, self.remote.as_deref()) {
            (TaskLaneScope::Global, Some(remote)) => {
                vec![
                    self.tracking_tasks_prefix(remote),
                    self.tracking_archive(remote),
                ]
            }
            (TaskLaneScope::Global, None) => Vec::new(),
            _ => vec![TASK_REMOTE_REF_PREFIX.to_string()],
        }
    }

    pub(super) fn fetch_refspec(&self, remote: &str) -> String {
        format!(
            "{}*:{}*",
            self.task_prefix(),
            self.tracking_tasks_prefix(remote)
        )
    }

    pub(super) fn archive_fetch_refspec(&self, remote: &str) -> String {
        format!("{}*:{}*", self.archive_ref(), self.tracking_archive(remote))
    }

    pub(super) fn tracking_archive(&self, remote: &str) -> String {
        let leaf = match self.scope {
            TaskLaneScope::Project => "task-archive",
            TaskLaneScope::Global => "global-task-archive",
        };
        format!("{TASK_REMOTE_REF_PREFIX}{remote}/{leaf}")
    }

    pub(super) fn cache_leaf(&self) -> &'static str {
        match self.scope {
            TaskLaneScope::Project => "tasks",
            TaskLaneScope::Global => "global-tasks",
        }
    }
}

/// the foreground caller owns its timeout; holder checks preserve locks whose ownership cannot be established.
pub(super) fn arm_late_own_lock_cleanup(
    lane: &GitTaskLane,
    args: &[&str],
    input: &[u8],
    receiver: std::sync::mpsc::Receiver<std::io::Result<std::process::ExitStatus>>,
) {
    if args != ["update-ref", "--stdin"] {
        return;
    }
    let refs = crate::task_ref_locks::locked_refs_in_transaction(&String::from_utf8_lossy(input));
    if refs.is_empty() {
        return;
    }
    tracing::warn!(
        "task git writer still unreaped after SIGKILL; late own-lock cleanup armed for {}",
        refs.join(", ")
    );
    let git_dir = lane.git_dir.clone();
    if std::thread::Builder::new()
        .name("task-git-late-cleanup".to_string())
        .spawn(move || {
            if let Ok(Ok(status)) = receiver.recv()
                && !status.success()
            {
                crate::task_ref_locks::release_own_locks(&git_dir, &refs);
            }
        })
        .is_err()
    {
        tracing::warn!("task git late cleanup thread failed to spawn; locks preserved");
    }
}

pub(super) fn git_input(lane: &GitTaskLane, args: &[&str], input: &[u8]) -> Result<String> {
    Ok(git_input_untrimmed(lane, args, input)?.trim().to_string())
}

pub(super) fn git_input_untrimmed(
    lane: &GitTaskLane,
    args: &[&str],
    input: &[u8],
) -> Result<String> {
    let timeout = task_git_operation_timeout(args, TASK_GIT_LOCAL_TIMEOUT)?;
    // regular files cannot deadlock on pipe capacity or inherited descriptors after the deadline kills the git leader.
    let mut stdin = tempfile::tempfile().context("capture git input")?;
    stdin.write_all(input)?;
    stdin.rewind()?;
    let mut stdout = tempfile::tempfile().context("capture git stdout")?;
    let mut stderr = tempfile::tempfile().context("capture git stderr")?;
    let git_dir = format!("--git-dir={}", lane.git_dir.display());
    let mut command = crate::git::command();
    command
        .arg(&git_dir)
        .args(REF_LOCK_WAIT_CONFIG)
        .args(args)
        .env("GIT_NO_LAZY_FETCH", "1");
    if git_subcommand(args) == Some("fetch") {
        command.env("GIT_TERMINAL_PROMPT", "0").env(
            "GIT_SSH_COMMAND",
            crate::git_operations::noninteractive_git_ssh(&[git_dir.as_ref()]),
        );
    }
    let started = SystemTime::now();
    let mut child = command
        .stdin(stdin)
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .process_group(0)
        .spawn()?;
    let record = (args == ["update-ref", "--stdin"])
        .then(|| {
            crate::task_ref_locks::record_writer(
                &lane.git_dir,
                child.id(),
                started,
                &crate::task_ref_locks::locked_refs_in_transaction(&String::from_utf8_lossy(input)),
            )
        })
        .flatten();
    // a disk-stalled process may not reap even after SIGKILL; the waiter owns the child until it exits while the caller keeps its deadline.
    let pid = child.id();
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("task-git-wait".to_string())
        .spawn(move || {
            let _ = sender.send(child.wait());
        })?;
    let status = match receiver.recv_timeout(timeout) {
        Ok(status) => status?,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            // this child leads the private group created above.
            // SIGTERM first: git removes its ref locks and tmp objects on it, while SIGKILL strands them.
            unsafe { libc::kill(-(pid as i32), libc::SIGTERM) };
            // the waiter sends exactly one status, so keep the TERM-grace reap's result; discarding it skipped cleanup for a writer that exited on SIGTERM.
            let reaped = match receiver.recv_timeout(OWN_LOCK_REAP_GRACE) {
                Ok(status) => Some(status),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
                    match receiver.recv_timeout(OWN_LOCK_REAP_GRACE) {
                        Ok(status) => Some(status),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                            arm_late_own_lock_cleanup(lane, args, input, receiver);
                            None
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => None,
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
                    None
                }
            };
            if let Some(Ok(status)) = reaped {
                if status.code().is_some()
                    && let Some(record) = record
                {
                    record.finished();
                } else if !status.success() && args == ["update-ref", "--stdin"] {
                    let refs = crate::task_ref_locks::locked_refs_in_transaction(
                        &String::from_utf8_lossy(input),
                    );
                    crate::task_ref_locks::release_own_locks(&lane.git_dir, &refs);
                }
            }
            return Err(git_timeout(format!("git {args:?}"), timeout));
        }
        Err(error) => return Err(error).context("wait for task git"),
    };
    if status.code().is_some()
        && let Some(record) = record
    {
        record.finished();
    }
    stdout.rewind()?;
    stderr.rewind()?;
    let mut output = String::new();
    let mut diagnostic = String::new();
    stdout.read_to_string(&mut output)?;
    stderr.read_to_string(&mut diagnostic)?;
    if !status.success() {
        bail!("git {args:?} failed: {}", diagnostic.trim());
    }
    Ok(output)
}

pub(super) fn git_worktree_output(repo: &Path, args: &[&str]) -> Result<std::process::Output> {
    let timeout = task_git_operation_timeout(args, TASK_GIT_LOCAL_TIMEOUT)?;
    let mut stdout = tempfile::tempfile().context("capture git stdout")?;
    let mut stderr = tempfile::tempfile().context("capture git stderr")?;
    let label = format!("git {args:?} in {}", repo.display());
    use std::os::unix::process::CommandExt;
    let mut child = crate::git::command()
        .process_group(0)
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()
        .with_context(|| format!("run {label}"))?;
    wait_git_output(&mut child, &mut stdout, &mut stderr, label, timeout)
}

/// a stalled volume wedges git in uninterruptible IO; the blocking `wait_with_output` this replaces held the caller forever. past the deadline the child's group is ended and the timeout reported; an unreaped child keeps no capture the caller waits on.
pub(super) fn wait_git_output(
    child: &mut std::process::Child,
    stdout: &mut File,
    stderr: &mut File,
    label: String,
    timeout: Duration,
) -> Result<std::process::Output> {
    let status = match crate::process_exit::wait_child_until(child, Instant::now() + timeout) {
        Ok(Some(status)) => status,
        Ok(None) => {
            crate::session_resources::end_owned_group(child);
            return Err(git_timeout(label, timeout));
        }
        Err(error) => {
            crate::session_resources::end_owned_group(child);
            return Err(error).context(format!("wait for {label}"));
        }
    };
    stdout.rewind()?;
    stderr.rewind()?;
    let mut output = std::process::Output {
        status,
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    stdout.read_to_end(&mut output.stdout)?;
    stderr.read_to_end(&mut output.stderr)?;
    Ok(output)
}

pub(super) fn git_stdout_worktree(repo: &Path, args: &[&str]) -> Option<String> {
    let output = git_worktree_output(repo, args).ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!value.is_empty()).then_some(value)
}

/// capture is files, never pipes (see [`wait_git_output`]).
pub(super) fn git_output(lane: &GitTaskLane, args: &[&str]) -> Result<std::process::Output> {
    let timeout = task_git_operation_timeout(args, TASK_GIT_LOCAL_TIMEOUT)?;
    let mut stdout = tempfile::tempfile().context("capture git stdout")?;
    let mut stderr = tempfile::tempfile().context("capture git stderr")?;
    use std::os::unix::process::CommandExt;
    let mut child = crate::git::command()
        .process_group(0)
        .arg(format!("--git-dir={}", lane.git_dir.display()))
        .args(REF_LOCK_WAIT_CONFIG)
        .args(args)
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()
        .with_context(|| format!("run git {args:?}"))?;
    let output = wait_git_output(
        &mut child,
        &mut stdout,
        &mut stderr,
        format!("git {args:?}"),
        timeout,
    );
    // a timed-out writer may not have cleaned its lock; an unreaped writer may still own it, so leave it alone.
    if output.as_ref().err().is_some_and(is_git_timeout)
        && matches!(child.try_wait(), Ok(Some(status)) if !status.success())
        && let Some(locked) = crate::task_ref_locks::locked_ref_in_argv(args)
    {
        crate::task_ref_locks::release_own_locks(&lane.git_dir, &[locked]);
    }
    output
}

pub(super) fn git_output_timeout(
    lane: &GitTaskLane,
    args: &[&str],
    timeout: Duration,
) -> Result<std::process::Output> {
    git_output_timeout_objects(lane, args, timeout, None)
}

// retain only typed timing and known phase names, never Trace2 argv, messages, config, URLs or task bodies.
pub(super) fn task_git_trace_tail(trace: &mut File) -> std::io::Result<serde_json::Value> {
    use std::io::SeekFrom;
    let size = trace.metadata()?.len();
    trace.rewind()?;
    let mut prefix = Vec::new();
    (&mut *trace).take(8192).read_to_end(&mut prefix)?;
    let executable = prefix.split(|byte| *byte == b'\n').find_map(|line| {
        let value: serde_json::Value = serde_json::from_slice(line).ok()?;
        if value["event"] != "start" {
            return None;
        }
        value["argv"][0]
            .as_str()
            .filter(|path| path.len() <= 512)
            .map(str::to_owned)
    });
    let offset = size.saturating_sub(64 * 1024);
    trace.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    (&mut *trace).take(64 * 1024).read_to_end(&mut bytes)?;
    let mut events = std::collections::VecDeque::new();
    for line in bytes.split(|byte| *byte == b'\n') {
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(line) else {
            continue;
        };
        let Some(event) = value["event"].as_str().filter(|event| {
            matches!(
                *event,
                "region_enter" | "region_leave" | "child_start" | "child_exit" | "exit"
            )
        }) else {
            continue;
        };
        let mut safe = serde_json::json!({"event": event});
        // hash the session identifier so nested events stay distinguishable without retaining a child's free-form identifier.
        if let Some(sid) = value["sid"].as_str() {
            safe["process"] = serde_json::json!(crate::crypto::sha256_hex(sid.as_bytes())[..16]);
        }
        if let Some(time) = value["time"].as_str().filter(|time| {
            time.len() <= 40 && time.bytes().all(|byte| b"0123456789-:.TZ".contains(&byte))
        }) {
            safe["time"] = serde_json::json!(time);
        }
        for key in ["t_abs", "t_rel", "child_id", "pid", "code", "nesting"] {
            if value[key].is_number() {
                safe[key] = value[key].clone();
            }
        }
        for key in ["category", "label", "child_class", "hook_name"] {
            if let Some(word) = value[key].as_str().filter(|word| {
                matches!(
                    *word,
                    "push"
                        | "transport_push"
                        | "get_refs_list"
                        | "push_refs"
                        | "fetch"
                        | "fetch-one"
                        | "fetch-multiple"
                        | "remote_refs"
                        | "fetch_refs"
                        | "consume_refs"
                        | "setup-partial"
                        | "negotiate-only"
                        | "recurse-submodule"
                        | "write-commit-graph"
                        | "fetch-pack"
                        | "parse_remote_refs_and_find_cutoff"
                        | "mark_complete_local_refs"
                        | "mark_common_remote_refs"
                        | "negotiation_v0_v1"
                        | "negotiation_v2"
                        | "negotiate_using_fetch"
                        | "round"
                        | "pack-objects"
                        | "enumerate-objects"
                        | "prepare-pack"
                        | "write-pack-file"
                        | "transport/ssh"
                        | "remote-https"
                        | "hook"
                        | "pre-push"
                )
            }) {
                safe[key] = serde_json::json!(word);
            }
        }
        // unclassified children use "?"; keep a fixed command role without retaining argv.
        if event == "child_start"
            && value["use_shell"].as_bool() == Some(false)
            && value["argv"][0].as_str() == Some("git")
            && value["child_class"]
                .as_str()
                .is_none_or(|class| class == "?")
            && let Some(command) = value["argv"][1].as_str().filter(|command| {
                matches!(
                    *command,
                    "rev-list"
                        | "index-pack"
                        | "unpack-objects"
                        | "pack-objects"
                        | "fetch-pack"
                        | "maintenance"
                        | "gc"
                        | "commit-graph"
                        | "multi-pack-index"
                )
            })
        {
            safe["child_command"] = serde_json::json!(command);
        }
        if events.len() == 32 {
            events.pop_front();
        }
        events.push_back(safe);
    }
    Ok(
        serde_json::json!({"bytes": size, "executable": executable, "tail_truncated": offset != 0, "events": events}),
    )
}

pub(super) fn task_git_capture_summary(file: &mut File) -> std::io::Result<serde_json::Value> {
    let size = file.metadata()?.len();
    file.seek(std::io::SeekFrom::Start(size.saturating_sub(8192)))?;
    let mut bytes = Vec::new();
    file.take(8192).read_to_end(&mut bytes)?;
    let markers: Vec<_> = [
        "Permission denied",
        "Authentication failed",
        "Could not resolve hostname",
        "Connection timed out",
        "Connection refused",
        "remote rejected",
        "stale info",
        "Everything up-to-date",
    ]
    .into_iter()
    .filter(|marker| {
        bytes
            .windows(marker.len())
            .any(|part| part == marker.as_bytes())
    })
    .collect();
    Ok(serde_json::json!({"bytes": size, "markers": markers}))
}

pub(super) fn task_git_timeout_evidence(
    trace: &mut File,
    stdout: &mut File,
    stderr: &mut File,
    pid: u32,
    elapsed: Duration,
    status: Option<std::process::ExitStatus>,
) -> Option<PathBuf> {
    let evidence = serde_json::json!({
        "schema": 1,
        "at_ms": now_ms(),
        "cli_executable": std::env::current_exe().ok(),
        "cli_build": crate::build_info::current(),
        "pid": pid,
        "state_at_deadline": "running",
        "elapsed_ms": elapsed.as_millis(),
        "status_after_group_cleanup": status.map(|status| status.to_string()),
        "stdout": task_git_capture_summary(stdout).ok(),
        "stderr": task_git_capture_summary(stderr).ok(),
        "trace": task_git_trace_tail(trace).ok(),
    });
    // a diagnostic I/O failure must not hide or change the typed timeout.
    let mut file = tempfile::Builder::new()
        .prefix("tm-task-git-timeout-")
        .suffix(".json")
        .tempfile()
        .ok()?;
    serde_json::to_writer(file.as_file_mut(), &evidence).ok()?;
    file.keep().ok().map(|(_, path)| path)
}

/// a push of hundreds of refs would otherwise print every refspec.
pub(super) fn git_label(args: &[&str]) -> String {
    const SHOWN: usize = 4;
    if args.len() <= SHOWN + 2 {
        return format!("git {args:?}");
    }
    format!(
        "git {:?} (+{} more args)",
        &args[..SHOWN],
        args.len() - SHOWN
    )
}

pub(super) fn git_output_timeout_objects(
    lane: &GitTaskLane,
    args: &[&str],
    timeout: Duration,
    objects: Option<&Path>,
) -> Result<std::process::Output> {
    let timeout = task_git_budget(timeout)?;
    let mut stdout = tempfile::tempfile().context("capture git stdout")?;
    let mut stderr = tempfile::tempfile().context("capture git stderr")?;
    let mut trace = tempfile::NamedTempFile::new().context("capture git phase timing")?;
    let git_dir = format!("--git-dir={}", lane.git_dir.display());
    let mut command = crate::git::command();
    if let Some(objects) = objects {
        // pack-objects otherwise lazily fetches unrelated annotated tags from a promisor remote into this blob-only store.
        command
            .env("GIT_OBJECT_DIRECTORY", objects)
            .env("GIT_NO_LAZY_FETCH", "1");
    }
    let mut child = command
        .env("GIT_TRACE2_EVENT", trace.path())
        .env("GIT_TRACE2_EVENT_NESTING", "5")
        .arg(&git_dir)
        .args(args)
        // task refs have no LFS objects, and the repo's LFS pre-push lock check blocked every publish while GitHub's LFS lock API failed.
        .env("GIT_LFS_SKIP_PUSH", "1")
        // a credential or host-key prompt stalled publication until the timeout; refuse to ask so the failure says why.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env(
            "GIT_SSH_COMMAND",
            crate::git_operations::noninteractive_git_ssh(&[git_dir.as_ref()]),
        )
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .process_group(0)
        .spawn()
        .with_context(|| format!("run git {args:?}"))?;
    let start = Instant::now();
    loop {
        match child
            .try_wait()
            .with_context(|| format!("poll git {args:?}"))?
        {
            Some(status) => {
                stdout.rewind()?;
                stderr.rewind()?;
                let mut output = std::process::Output {
                    status,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                };
                stdout.read_to_end(&mut output.stdout)?;
                stderr.read_to_end(&mut output.stderr)?;
                return Ok(output);
            }
            None if lookup_answered() => {
                crate::session_resources::end_owned_group(&mut child);
                return Err(anyhow::Error::new(LookupAnswered));
            }
            None if start.elapsed() >= timeout => {
                let pid = child.id();
                let elapsed = start.elapsed();
                crate::session_resources::end_owned_group(&mut child);
                let evidence = task_git_timeout_evidence(
                    trace.as_file_mut(),
                    &mut stdout,
                    &mut stderr,
                    pid,
                    elapsed,
                    child.try_wait().ok().flatten(),
                );
                let error = git_timeout(git_label(args), timeout);
                return Err(match evidence {
                    Some(path) => error.context(format!(
                        "private task Git timeout diagnostic: {}",
                        path.display()
                    )),
                    None => error.context("task Git timeout diagnostic unavailable"),
                });
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// spawn failures and watchdog timeouts are errors, never silent absence.
pub(super) fn git_stdout(lane: &GitTaskLane, args: &[&str]) -> Result<Option<String>> {
    let output = git_output(lane, args)?;
    if !output.status.success() {
        return Ok(None);
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok((!value.is_empty()).then_some(value))
}
