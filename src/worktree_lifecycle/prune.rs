use super::*;
use std::collections::VecDeque;

const CHECKPOINT: &str = "worktree-prune-v2";
const CLEANUP_RESERVE: Duration = Duration::from_millis(250);
const MIN_SCHEDULED_DRAIN_BUDGET: Duration = Duration::from_secs(25);
const DRAIN_DELETE_HEADROOM_SECS: u64 = 10;

#[derive(Clone, Serialize, Deserialize)]
enum Unit {
    Seed,
    Discover(PathBuf),
    Repository(PathBuf),
    Registry(PathBuf),
    Tree(PathBuf),
    Pending(PathBuf, PathBuf),
    Roots,
    Root(PathBuf),
    Bin(PathBuf),
    LooseRoot(PathBuf),
    Entry(PathBuf),
    CheckTree(PathBuf),
    Unregistered(PathBuf),
    Recovery(PathBuf),
    Refs(PathBuf),
    Exit(PathBuf),
}

impl Unit {
    fn key(&self) -> String {
        match self {
            Self::Seed => "seed".into(),
            Self::Roots => "roots".into(),
            Self::Discover(path) => format!("discover:{}", path.display()),
            Self::Repository(path) => format!("repository:{}", path.display()),
            Self::Registry(path) => format!("registry:{}", path.display()),
            Self::Tree(path) => format!("tree:{}", path.display()),
            Self::Pending(_, path) => format!("pending:{}", path.display()),
            Self::Root(path) => format!("root:{}", path.display()),
            Self::Bin(path) => format!("bin:{}", path.display()),
            Self::LooseRoot(path) => format!("loose-root:{}", path.display()),
            Self::Entry(path) => format!("entry:{}", path.display()),
            Self::CheckTree(path) => format!("check-tree:{}", path.display()),
            Self::Unregistered(path) => format!("unregistered:{}", path.display()),
            Self::Recovery(path) => format!("recovery:{}", path.display()),
            Self::Refs(path) => format!("refs:{}", path.display()),
            Self::Exit(path) => format!("exit:{}", path.display()),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Work {
    unit: Unit,
    attempts: u32,
    #[serde(default)]
    retry_at_ms: u64,
    #[serde(default)]
    resume_front: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct Checkpoint {
    queue: VecDeque<Work>,
    deferred: Vec<Work>,
    seen: HashSet<String>,
    repositories: Vec<PathBuf>,
}

impl Checkpoint {
    fn start_pass(&mut self, full: bool, manual: bool) {
        let enqueue_seed = full && (!manual || self.queue.is_empty());
        // scheduled discovery stays periodic even if old entries keep deferring.
        // a repeated manual command continues its existing pass.
        if enqueue_seed {
            self.seen = self
                .queue
                .iter()
                .chain(&self.deferred)
                .map(|work| work.unit.key())
                .collect();
        }
        let deferred = std::mem::take(&mut self.deferred);
        let mut front = Vec::new();
        for work in deferred {
            if manual || work.retry_at_ms <= now_ms() {
                if work.resume_front {
                    front.push(work);
                } else {
                    self.queue.push_back(work);
                }
            } else {
                self.deferred.push(work);
            }
        }
        // continue partial drain passes ahead of newly queued entries.
        for mut work in front.into_iter().rev() {
            work.resume_front = false;
            self.queue.push_front(work);
        }
        if enqueue_seed {
            self.enqueue(Unit::Seed);
        }
    }

    fn enqueue(&mut self, unit: Unit) {
        if !self.seen.insert(unit.key()) {
            return;
        }
        let work = Work {
            unit,
            attempts: 0,
            retry_at_ms: 0,
            resume_front: false,
        };
        let priority = unit_priority(&work.unit);
        if priority < 2 {
            // drain existing trash/archive bins before repo discovery so busy
            // builders reclaim disk space immediately instead of burning the
            // pass budget on git/lsof scans first.
            let insert_at = self
                .queue
                .iter()
                .position(|existing| unit_priority(&existing.unit) > priority)
                .unwrap_or(self.queue.len());
            self.queue.insert(insert_at, work);
        } else {
            self.queue.push_back(work);
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Request {
    unit: Unit,
    repositories: Vec<PathBuf>,
    apply: bool,
    all: bool,
    #[serde(default)]
    manual: bool,
    #[serde(default)]
    parallel: bool,
    budget_ms: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Response {
    units: Vec<Unit>,
    repositories: Vec<PathBuf>,
    rows: Vec<ReleaseReport>,
    retry: bool,
}

fn checkpoint_path(apply: bool, all: bool) -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join(format!("{CHECKPOINT}-{apply}-{all}.json")))
}

/// who holds the prune lock and how far its pass has got, written beside the
/// lock by the holder and read by a caller the lock refuses. without it the
/// refusal named neither a process to watch nor a way to wait for it.
#[derive(Serialize, Deserialize)]
struct Progress {
    pid: u32,
    started_at_ms: u64,
    updated_at_ms: u64,
    unit: Option<String>,
    queued: usize,
    deferred: usize,
    seen: usize,
    apply: bool,
    all: bool,
    manual: bool,
}

fn progress_path() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join(format!("{CHECKPOINT}.progress.json")))
}

fn write_progress(path: &Path, state: &Checkpoint, progress: &mut Progress, unit: Option<&Unit>) {
    progress.updated_at_ms = now_ms();
    if let Some(unit) = unit {
        progress.unit = Some(unit.key());
    }
    progress.queued = state.queue.len();
    progress.deferred = state.deferred.len();
    progress.seen = state.seen.len();
    if let Ok(bytes) = serde_json::to_vec(&*progress) {
        let _ = crate::paths::atomic_write_private(path, &bytes);
    }
}

/// the refusal a caller gets while another pass holds the lock: the holder
/// process, its current unit and queue position, and how to wait for it.
fn holder_message() -> String {
    let read = progress_path()
        .and_then(|path| fs::read(path).map_err(anyhow::Error::from))
        .and_then(|bytes| serde_json::from_slice::<Progress>(&bytes).map_err(anyhow::Error::from));
    let Ok(progress) = read else {
        return "another prune pass is running (holder did not record progress)".into();
    };
    format_holder(
        &progress,
        now_ms(),
        crate::session::pid_is_live(progress.pid),
    )
}

fn format_holder(progress: &Progress, now: u64, holder_live: bool) -> String {
    let done = progress
        .seen
        .saturating_sub(progress.queued + progress.deferred);
    let unit = progress.unit.as_deref().unwrap_or("starting");
    let mut message = format!(
        "another prune pass is running: pid {} since {}, at {unit} ({done}/{} units done, {} queued, {} deferred, updated {}s ago)",
        progress.pid,
        crate::timeutil::format_timestamp_utc(progress.started_at_ms),
        progress.seen,
        progress.queued,
        progress.deferred,
        now.saturating_sub(progress.updated_at_ms) / 1000,
    );
    if holder_live {
        message.push_str(&format!("; wait with `tm wait --pid {}`", progress.pid));
    } else {
        message.push_str("; that pid is gone, so a deletion child may still hold the lock");
    }
    message
}

/// removes the progress file when the holding pass ends, however it ends.
struct ProgressGuard(PathBuf);

impl Drop for ProgressGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn load(path: &Path) -> Result<Checkpoint> {
    match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(state) => Ok(state),
            Err(error) => {
                tracing::warn!(%error, "obsolete prune checkpoint; rediscovering with fresh guards");
                Ok(Checkpoint::default())
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Checkpoint::default()),
        Err(error) => Err(error.into()),
    }
}

fn save(path: &Path, state: &Checkpoint) -> Result<()> {
    let temporary = path.with_extension("next");
    fs::write(&temporary, serde_json::to_vec(state)?)?;
    fs::rename(temporary, path)?;
    Ok(())
}

/// a background pass run by a schedule. it yields to quiet windows and retry
/// timers; only `Discover` queues a fresh sweep of every tree and bin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum ScheduledPass {
    Discover,
    Resume,
}

pub(crate) fn run(
    apply: bool,
    all: bool,
    budget_secs: u64,
    scheduled: Option<ScheduledPass>,
    drain_width: usize,
) -> Result<SweepReport> {
    if scheduled == Some(ScheduledPass::Discover)
        && let Err(error) = crate::execution_target::sweep()
    {
        eprintln!("execution target sweep: {error:#}");
    }
    let full = scheduled != Some(ScheduledPass::Resume);
    run_mode(
        apply,
        all,
        budget_secs,
        full,
        scheduled.is_none(),
        drain_width,
    )
}

fn run_mode(
    apply: bool,
    all: bool,
    budget_secs: u64,
    full: bool,
    manual: bool,
    drain_width: usize,
) -> Result<SweepReport> {
    let deadline = Instant::now() + Duration::from_secs(budget_secs);
    let path = checkpoint_path(apply, all)?;
    let lock = crate::paths::state_dir()?.join(format!("{CHECKPOINT}.lock"));
    let Some(_lock) = crate::disk_cache::MaintenanceLock::try_acquire(&lock)? else {
        return Ok(SweepReport {
            resume_after: Some(holder_message()),
            ..Default::default()
        });
    };
    let progress_file = progress_path()?;
    let _progress_guard = ProgressGuard(progress_file.clone());
    let mut progress = Progress {
        pid: std::process::id(),
        started_at_ms: now_ms(),
        updated_at_ms: now_ms(),
        unit: None,
        queued: 0,
        deferred: 0,
        seen: 0,
        apply,
        all,
        manual,
    };
    let mut state = load(&path)?;
    state.start_pass(full, manual);
    if apply {
        let directory = crate::paths::state_dir()?.join("worktree-exit-releases");
        match fs::read_dir(directory) {
            Ok(entries) => {
                for entry in entries {
                    let path = entry?.path();
                    if path.extension().is_none_or(|extension| extension != "json") {
                        continue;
                    }
                    let unit = Unit::Exit(path);
                    let key = unit.key();
                    if !state
                        .queue
                        .iter()
                        .chain(state.deferred.iter())
                        .any(|work| work.unit.key() == key)
                    {
                        state.seen.insert(key);
                        state.queue.push_front(Work {
                            unit,
                            attempts: 0,
                            retry_at_ms: 0,
                            resume_front: false,
                        });
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    save(&path, &state)?;
    write_progress(&progress_file, &state, &mut progress, None);
    let directory = tempfile::tempdir_in(crate::home_layout::scratch_dir()?)?;
    let mut report = SweepReport::default();
    let mut cleanup_remaining = Config::load()?.worktree.cleanup_batch_size;
    loop {
        // on a manual pass with budget left, resume entries that cleanly
        // checkpointed partway through a large delete instead of stranding
        // them until another invocation (applies to both batch and sequential).
        if state.queue.is_empty()
            && manual
            && cleanup_remaining > 0
            && !crate::windows::quiet_active()
            && deadline.saturating_duration_since(Instant::now()) >= MIN_SCHEDULED_DRAIN_BUDGET
        {
            let mut rest = Vec::new();
            let mut resumed = Vec::new();
            for item in std::mem::take(&mut state.deferred) {
                if item.resume_front {
                    resumed.push(Work {
                        resume_front: false,
                        ..item
                    });
                } else {
                    rest.push(item);
                }
            }
            state.deferred = rest;
            if !resumed.is_empty() {
                for item in resumed.into_iter().rev() {
                    state.queue.push_front(item);
                }
                save(&path, &state)?;
            }
        }
        if state.queue.is_empty() {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let Some(remaining) = remaining.checked_sub(CLEANUP_RESERVE) else {
            break;
        };
        if remaining.is_zero() {
            break;
        }
        // git status and fetch under a unit cost cores a measurement must not share.
        if !manual && crate::windows::quiet_active() {
            break;
        }
        if state
            .queue
            .front()
            .is_some_and(|work| scheduled_drain_budget_exhausted(manual, &work.unit, remaining))
        {
            break;
        }
        let draining = apply
            && state
                .queue
                .front()
                .is_some_and(|work| is_drain_unit(&work.unit));
        let width = if draining && cleanup_remaining > 0 {
            drain_width
        } else {
            1
        };
        if width > 1 {
            if let Some(front) = state.queue.front().map(|work| work.unit.clone()) {
                write_progress(&progress_file, &state, &mut progress, Some(&front));
            }
            run_drain_batch(
                &mut state,
                &mut report,
                &mut cleanup_remaining,
                &path,
                directory.path(),
                width,
                remaining,
                apply,
                all,
                manual,
            )?;
            continue;
        }
        let work = state.queue.front().cloned().expect("front checked");
        if draining {
            if cleanup_remaining == 0 {
                state.queue.pop_front();
                state.deferred.push(Work {
                    retry_at_ms: now_ms().saturating_add(30_000),
                    ..work
                });
                save(&path, &state)?;
                continue;
            }
            cleanup_remaining -= 1;
        }
        let quantum = unit_quantum(&work);
        let budget = remaining.min(quantum);
        let request = Request {
            unit: work.unit.clone(),
            repositories: state.repositories.clone(),
            apply,
            all,
            manual,
            parallel: false,
            budget_ms: budget.as_millis().try_into()?,
        };
        phase(&work.unit.key());
        write_progress(&progress_file, &state, &mut progress, Some(&work.unit));
        let result = execute(directory.path(), &request, budget, false);
        state.queue.pop_front();
        absorb_unit_result(&mut state, &mut report, work, result);
        // a killed worker may have persisted an archive-pending receipt. its
        // retry uses that receipt; it never reuses a preview as authority.
        save(&path, &state)?;
    }
    if state.queue.is_empty() && state.deferred.is_empty() {
        fs::remove_file(path)?;
    } else {
        report.resume_after = Some(
            state
                .queue
                .front()
                .or_else(|| state.deferred.first())
                .expect("pending work")
                .unit
                .key(),
        );
    }
    Ok(report)
}

/// units that delete one fenced retirement entry. per-entry fences and
/// registry locks isolate them, so a batch runs them together.
fn is_drain_unit(unit: &Unit) -> bool {
    matches!(unit, Unit::Entry(_) | Unit::CheckTree(_))
}

/// priority tiers: 0 = fast retirement bin discovery, 1 = actual disk-reclaiming
/// drains, 2 = slower repo/worktree discovery and git maintenance.
fn unit_priority(unit: &Unit) -> u8 {
    match unit {
        Unit::Seed | Unit::Roots | Unit::Root(_) | Unit::Bin(_) => 0,
        Unit::Entry(_) | Unit::CheckTree(_) => 1,
        _ => 2,
    }
}

fn drain_device(unit: &Unit) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    let path = match unit {
        Unit::Entry(path) | Unit::CheckTree(path) => path,
        _ => return None,
    };
    fs::symlink_metadata(path)
        .ok()
        .or_else(|| {
            path.parent()
                .and_then(|parent| fs::symlink_metadata(parent).ok())
        })
        .map(|meta| meta.dev())
}

fn scheduled_drain_budget_exhausted(manual: bool, unit: &Unit, remaining: Duration) -> bool {
    !manual
        && (is_drain_unit(unit) || matches!(unit, Unit::Exit(_)))
        && remaining < MIN_SCHEDULED_DRAIN_BUDGET
}

fn unit_quantum(work: &Work) -> Duration {
    // busy builders can spend up to 35s in process inspection before deleting;
    // give drains a 120s base quantum so large trees make real progress before
    // checkpointing cleanly via TM_TRASH_STEP_DEADLINE.
    let base: u64 = if is_drain_unit(&work.unit) { 120 } else { 30 };
    Duration::from_secs(base.saturating_mul(1 << work.attempts.min(9)))
}

fn step_delete_deadline_secs(request: &Request) -> Option<u64> {
    if request.budget_ms == 0 {
        return None;
    }
    let budget_secs = request.budget_ms / 1000;
    let margin = budget_secs
        .saturating_sub(DRAIN_DELETE_HEADROOM_SECS)
        .max(5);
    Some(now_ms() / 1000 + margin)
}

/// consecutive deletable units at the front of the queue, up to `width`,
/// with one entry per device because the deletion hook serializes a volume.
/// stops at the first non-drain unit without reordering.
fn pop_drain_batch(queue: &mut VecDeque<Work>, width: usize) -> Vec<Work> {
    let mut batch = Vec::new();
    let mut seen_devices = HashSet::new();
    let mut index = 0;
    while batch.len() < width && index < queue.len() {
        let unit = &queue[index].unit;
        if !is_drain_unit(unit) {
            break;
        }
        if drain_device(unit).is_some_and(|device| !seen_devices.insert(device)) {
            index += 1;
            continue;
        }
        batch.push(queue.remove(index).expect("index checked"));
    }
    batch
}

fn absorb_unit_result(
    state: &mut Checkpoint,
    report: &mut SweepReport,
    work: Work,
    result: Result<Response>,
) {
    match result {
        Ok(response) => {
            for unit in response.units {
                state.enqueue(unit);
            }
            for repository in response.repositories {
                if !state.repositories.contains(&repository) {
                    state.repositories.push(repository);
                }
            }
            report.rows.extend(response.rows);
            if response.retry {
                let resume_front = is_drain_unit(&work.unit);
                state.deferred.push(Work {
                    unit: work.unit,
                    // clean checkpoint retries need the expanded quantum without
                    // turning into failure backoff if a later unit fails.
                    attempts: work.attempts.max(1),
                    retry_at_ms: now_ms().saturating_add(30_000),
                    resume_front,
                });
            }
        }
        Err(error) => {
            report.rows.push(ReleaseReport {
                path: work.unit.key(),
                worktree_id: None,
                action: ReleaseAction::Kept,
                detail: format!("deferred until a later pass: {error:#}"),
            });
            state.deferred.push(Work {
                unit: work.unit,
                attempts: work.attempts.saturating_add(1),
                retry_at_ms: now_ms().saturating_add(30_000_u64 << work.attempts.min(6)),
                resume_front: false,
            });
        }
    }
}

/// run one batch of entry deletes together. workers share the pass
/// deadline and join in queue order, so rows and retries land exactly as
/// the sequential pass would order them; the checkpoint saves once, after
/// the whole batch is absorbed.
#[allow(clippy::too_many_arguments)]
fn run_drain_batch(
    state: &mut Checkpoint,
    report: &mut SweepReport,
    cleanup_remaining: &mut usize,
    checkpoint: &Path,
    directory: &Path,
    width: usize,
    remaining: Duration,
    apply: bool,
    all: bool,
    manual: bool,
) -> Result<()> {
    let mut runnable = Vec::new();
    for work in pop_drain_batch(&mut state.queue, width) {
        if apply && is_drain_unit(&work.unit) {
            if *cleanup_remaining == 0 {
                state.deferred.push(Work {
                    retry_at_ms: now_ms().saturating_add(30_000),
                    ..work
                });
                continue;
            }
            *cleanup_remaining -= 1;
        }
        runnable.push(work);
    }
    if runnable.is_empty() {
        return save(checkpoint, state);
    }
    struct Job {
        work: Work,
        request: Request,
        budget: Duration,
    }
    let mut jobs = Vec::with_capacity(runnable.len());
    for work in runnable {
        let quantum = unit_quantum(&work);
        let budget = remaining.min(quantum);
        phase(&work.unit.key());
        jobs.push(Job {
            request: Request {
                unit: work.unit.clone(),
                repositories: state.repositories.clone(),
                apply,
                all,
                manual,
                parallel: true,
                budget_ms: budget.as_millis().try_into()?,
            },
            budget,
            work,
        });
    }
    let results: Vec<(Work, Result<Response>)> = if jobs.len() == 1 {
        let job = jobs.pop().expect("one job");
        vec![(
            job.work,
            execute(directory, &job.request, job.budget, false),
        )]
    } else {
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(jobs.len());
            for (index, job) in jobs.into_iter().enumerate() {
                let slot = directory.join(format!("slot-{index}"));
                fs::create_dir_all(&slot)?;
                let Job {
                    work,
                    request,
                    budget,
                } = job;
                handles.push((
                    work,
                    scope.spawn(move || execute(&slot, &request, budget, false)),
                ));
            }
            let mut out = Vec::with_capacity(handles.len());
            for (work, handle) in handles {
                out.push((
                    work,
                    handle
                        .join()
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("drain worker panicked"))),
                ));
            }
            Ok::<_, anyhow::Error>(out)
        })?
    };
    for (work, result) in results {
        absorb_unit_result(state, report, work, result);
    }
    save(checkpoint, state)
}

fn execute(directory: &Path, request: &Request, budget: Duration, raw: bool) -> Result<Response> {
    let input = directory.join("request.json");
    let output = directory.join("response.json");
    fs::write(&input, serde_json::to_vec(request)?)?;
    if output.exists() {
        fs::remove_file(&output)?;
    }
    #[cfg(target_os = "linux")]
    let executable = PathBuf::from("/proc/self/exe");
    #[cfg(not(target_os = "linux"))]
    let executable = std::env::current_exe()?;
    let mut command = Command::new(executable);
    command
        .args(["git", "worktree", "prune-step"])
        .arg(&input)
        .arg(&output)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    // a session also contains git's separate process groups. its unreaped
    // leader pins the identity until every owned helper has been stopped.
    if raw {
        command.arg("--execute");
    } else {
        // let entrypoint perform setsid after posix_spawn, without forking the daemon.
        command.env(crate::process_env::PROCESS_DETACH_ENV, "1");
    }
    let mut child = command.spawn()?;
    let until = Instant::now() + budget;
    let finished = loop {
        let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                child.id(),
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result < 0 {
            break false;
        }
        if unsafe { info.assume_init().si_pid() } != 0 {
            break true;
        }
        if Instant::now() >= until {
            break false;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if !finished {
        // kill, never stop, before the session census: a stopped child outlives a caller
        // killed mid-teardown. the unreaped zombie still pins the session id.
        let _ = child.kill();
    }
    crate::pty::end_session_members_with_grace(
        if raw { std::process::id() } else { child.id() },
        Duration::from_millis(100),
    );
    if !finished {
        // a kernel-blocked child cannot hold up the caller's deadline.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        bail!("prune unit exceeded {budget:?}");
    }
    let status = child.wait()?;
    anyhow::ensure!(status.success(), "prune unit exited with {status}");
    serde_json::from_slice(&fs::read(output)?).context("read prune unit response")
}

pub(crate) fn step(input: &Path, output: &Path, raw: bool) -> Result<()> {
    let request: Request = serde_json::from_slice(&fs::read(input)?)?;
    if !raw {
        anyhow::ensure!(
            unsafe { libc::getsid(0) == libc::getpid() },
            "prune supervisor must lead its own session"
        );
        let budget = Duration::from_millis(request.budget_ms.saturating_sub(200));
        let response = execute(
            input.parent().context("prune request directory missing")?,
            &request,
            budget,
            true,
        )?;
        return write_response(output, &response);
    }
    report_phases_with(|message| eprintln!("worktree: {message}..."));
    let mut response = Response::default();
    if let Unit::Repository(root) | Unit::Registry(root) | Unit::Refs(root) = &request.unit
        && matches!(fs::metadata(root), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        return write_response(output, &response);
    }
    let delete_deadline_secs = step_delete_deadline_secs(&request);
    match request.unit {
        Unit::Seed => {
            let machine = crate::machine::Machine::load_or_init()?;
            let sessions = drift::local_sessions(machine.id())?;
            let mut paths: Vec<_> = sessions
                .into_iter()
                .filter_map(|session| {
                    let cwd = Path::new(&session.cwd);
                    match fs::canonicalize(cwd) {
                        Ok(path) => Some(crate::scope::git_toplevel(&path).unwrap_or(path)),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                        Err(_) => Some(cwd.to_path_buf()),
                    }
                })
                .collect();
            paths.push(std::env::current_dir()?);
            paths.sort();
            paths.dedup();
            response.units.push(Unit::Roots);
            response.units.extend(paths.into_iter().map(Unit::Discover));
        }
        Unit::Discover(path) => {
            if let Some(root) = crate::git::toplevel(&path) {
                let primary = crate::git::primary_worktree(&root).unwrap_or(root);
                response.repositories.push(primary.clone());
                response.units.push(Unit::Repository(primary));
            }
        }
        Unit::Repository(root) => {
            let holders = (!request.manual).then(LiveSessions::load).transpose()?;
            let isolated = is_isolated_state_dir();
            let (roots, owned_paths) = if isolated {
                let roots = configured_worktree_roots()?;
                let owned_paths: HashSet<PathBuf> = open_for_path(&root)?
                    .map(|service| service.list_managed())
                    .transpose()?
                    .unwrap_or_default()
                    .into_iter()
                    .filter(record_belongs_to_active_state)
                    .map(|managed| {
                        crate::paths::canonical_or_ancestor(Path::new(&managed.canonical_path))
                    })
                    .collect();
                (roots, owned_paths)
            } else {
                (Vec::new(), HashSet::new())
            };
            let mut has_tree_in_roots = false;
            for tree in crate::worktrees::linked_worktree_paths_complete(&root)? {
                if isolated {
                    if is_disallowed_isolated_path(&tree) {
                        continue;
                    }
                    let in_roots = roots
                        .iter()
                        .any(|managed_root| paths_equal_or_within(&tree, managed_root));
                    let in_ledger =
                        owned_paths.contains(&crate::paths::canonical_or_ancestor(&tree));
                    if !in_roots && !in_ledger {
                        continue;
                    }
                    if in_roots {
                        has_tree_in_roots = true;
                    }
                }
                if holders.as_ref().is_none_or(|live| !live.holds_path(&tree)) {
                    response.units.push(Unit::Tree(tree));
                }
            }
            if !isolated || !owned_paths.is_empty() || has_tree_in_roots {
                response.units.push(Unit::Recovery(root.clone()));
                response.units.push(Unit::Refs(root.clone()));
                response.units.push(Unit::Registry(root));
            }
        }
        Unit::Registry(root) => {
            let Some(service) = open_for_path(&root)? else {
                bail!("repository unavailable")
            };
            let mut records = service.list_managed()?;
            records.retain(record_belongs_to_active_state);
            for extra in extra_retirement_roots_from_records(records.iter()) {
                if !is_disallowed_isolated_path(&extra) {
                    response.units.push(Unit::Root(extra));
                }
            }
            let now = now_ms();
            let dirty_idle = idle_duration_ms(Config::load()?.worktree.dirty_idle.as_deref())?;
            for managed in records {
                if managed.lifecycle == ManagedLifecycle::ArchivePending {
                    response.units.push(Unit::Pending(
                        root.clone(),
                        PathBuf::from(managed.canonical_path),
                    ));
                } else if interrupted_creation(&managed)
                    && managed.machine_id == service.machine_id()
                    && now.saturating_sub(managed.updated_at_ms) > dirty_idle
                {
                    let path = PathBuf::from(&managed.canonical_path);
                    if !path.parent().is_some_and(plain_directory)
                        || !matches!(fs::symlink_metadata(&path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
                    {
                        continue;
                    }
                    let _lock = request.apply.then(|| service.lock()).transpose()?;
                    if service.inspect_worktree(&managed.managed_worktree_id)? == managed {
                        match retire_vanished_locked(&service, managed, &path, request.apply) {
                            Ok(row) => response.rows.extend(row),
                            Err(error) => {
                                response
                                    .rows
                                    .push(kept_report(&path, None, &format!("{error:#}")))
                            }
                        }
                    }
                }
            }
        }
        Unit::Tree(path) => {
            // a tree retired since discovery has nothing left to prune.
            if is_disallowed_isolated_path(&path)
                || is_primary_path(&path)
                || matches!(fs::symlink_metadata(&path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
            {
                return write_response(output, &response);
            }
            let service = open_for_path(&path)?;
            let snapshot = drift::scan_one(&path)?;
            if request.apply && request.manual {
                let plan = sweep_with_snapshot_scoped(
                    &snapshot,
                    false,
                    request.all,
                    DrainMode::Skip,
                    crate::disk_cache::sampled_idle,
                    false,
                )?;
                for row in &plan.rows {
                    eprintln!("plan\t{:?}\t{}\t{}", row.action, row.path, row.detail);
                }
            }
            let plan = sweep_with_snapshot_scoped(
                &snapshot,
                request.apply,
                request.all,
                DrainMode::Skip,
                crate::disk_cache::sampled_idle,
                false,
            )?;
            if request.apply
                && let Some(service) = service
            {
                response.units = retired_units(&service, &plan.rows)?;
            }
            response.rows = plan.rows;
        }
        Unit::Pending(root, path) => {
            let Some(service) = open_for_path(&root)? else {
                bail!("repository unavailable")
            };
            let Some(managed) = service.find_managed_by_path(&path)? else {
                return write_response(output, &response);
            };
            if managed.lifecycle != ManagedLifecycle::ArchivePending
                || !(fs::symlink_metadata(&path).is_err()
                    || open_for_path(&path).ok().flatten().is_none()
                    || service.receipt_retired_at(&managed, &path))
            {
                return write_response(output, &response);
            }
            let mut report = SweepReport::default();
            resume_stranded_retirements(
                &service,
                &LiveSessions::load()?,
                &mut report,
                vec![managed],
                request.apply,
            )?;
            if request.apply {
                response.units = retired_units(&service, &report.rows)?;
            }
            response.rows = report.rows;
        }
        Unit::Roots => {
            for root in configured_worktree_roots()? {
                response.units.push(Unit::Root(root));
            }
        }
        Unit::Root(root) => {
            if is_disallowed_isolated_path(&root) {
                return write_response(output, &response);
            }
            if request.all {
                response.units.push(Unit::LooseRoot(root.clone()));
            }
            // retired check trees carry no marker or receipt, so only the
            // exact retired prefix drains, and only past the trash grace.
            // young ones wait for the next full sweep's root scan rather
            // than spending batch budget; anything else loose stays for --all.
            let trash_expire_ms = Config::load()?.worktree.trash_expire_ms();
            for entry in expired_check_trees(&root, now_ms(), trash_expire_ms) {
                response.units.push(Unit::CheckTree(entry));
            }
            for bin in [".trash", ".archive", ".held", ".archive/.held"] {
                response.units.push(Unit::Bin(root.join(bin)));
            }
        }
        Unit::LooseRoot(root) => {
            if root.is_dir() {
                for entry in fs::read_dir(root)? {
                    let entry = entry?;
                    if ![".trash", ".archive", ".held"]
                        .iter()
                        .any(|name| entry.file_name() == *name)
                    {
                        response.units.push(Unit::Unregistered(entry.path()));
                    }
                }
            }
        }
        Unit::Bin(directory) => match fs::read_dir(directory) {
            Ok(entries) => {
                let mut candidates = Vec::new();
                for entry in entries {
                    let entry = entry?;
                    let name = entry.file_name();
                    if name.to_string_lossy().starts_with('.') {
                        continue;
                    }
                    let path = entry.path();
                    if !plain_directory(&path) {
                        continue;
                    }
                    let retired_at = retired_entry_marker(&path).map_or(u64::MAX, |(at, _)| at);
                    candidates.push((retired_at, path));
                }
                candidates.sort();
                for (_, path) in candidates {
                    response.units.push(Unit::Entry(path));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        },
        Unit::Entry(entry) => {
            if is_disallowed_isolated_path(&entry) {
                return write_response(output, &response);
            }
            let report = maintenance_entry(
                &entry,
                request.apply,
                &request.repositories,
                delete_deadline_secs,
                request.parallel,
            )?;
            response.rows = report.rows;
            response.retry = report.retry_cleanup;
        }
        Unit::CheckTree(entry) => {
            if is_disallowed_isolated_path(&entry) {
                return write_response(output, &response);
            }
            let trash_expire_ms = Config::load()?.worktree.trash_expire_ms();
            let pins = ProcessPins::load();
            let report = maintenance_check_tree(
                &entry,
                request.apply,
                trash_expire_ms,
                &pins,
                &mut |command, lock| {
                    run_retirement_command(command, lock, delete_deadline_secs, request.parallel)
                },
            )?;
            response.rows = report.rows;
            response.retry = report.retry_cleanup;
        }
        Unit::Unregistered(path) => {
            if let Some(detail) = classify_unregistered(&path) {
                response.rows.push(ReleaseReport {
                    path: path.display().to_string(),
                    worktree_id: None,
                    action: ReleaseAction::Kept,
                    detail,
                });
            }
        }
        Unit::Recovery(path) => {
            if request.apply
                && let Some(days) = Config::load()?.worktree.recovery_expire_days
            {
                let mut report = SweepReport::default();
                expire_recovery_refs(
                    [(path.to_str().context("repository path is not UTF-8")?, None)],
                    days,
                    now_ms(),
                    &mut report,
                );
                response.rows = report.rows;
            }
        }
        Unit::Refs(root) => {
            let report = crate::git_ref_cleanup::cleanup_repo_refs(
                &root,
                &crate::git_ref_cleanup::RefCleanupOptions {
                    dry_run: !request.apply,
                    // recovery refs expire by age above; merge tests would outlast the unit budget.
                    merged_content: false,
                    ..Default::default()
                },
            )?;
            eprintln!(
                "worktree: refs {}: deleted {:?}, would delete {}, errors {:?}",
                root.display(),
                report.deleted_by_family,
                report.would_delete.len(),
                report.errors,
            );
        }
        Unit::Exit(path) => {
            if request.apply && path.exists() {
                response.rows = release_due_exits(&path)?.rows;
            }
        }
    }
    write_response(output, &response)
}

fn write_response(output: &Path, response: &Response) -> Result<()> {
    fs::write(output, serde_json::to_vec(response)?)?;
    Ok(())
}

fn retired_units(service: &GitOperations, rows: &[ReleaseReport]) -> Result<Vec<Unit>> {
    let mut units = Vec::new();
    for row in rows
        .iter()
        .filter(|row| row.action == ReleaseAction::Removed)
    {
        if let Some(id) = &row.worktree_id
            && let Some(receipt) = service.inspect_worktree(id)?.retirement
        {
            units.push(Unit::Entry(PathBuf::from(receipt.entry_path)));
        }
    }
    Ok(units)
}

fn maintenance_entry(
    entry: &Path,
    apply: bool,
    repositories: &[PathBuf],
    delete_deadline_secs: Option<u64>,
    parallel: bool,
) -> Result<SweepReport> {
    let mut report = SweepReport::default();
    if !plain_directory(entry)
        || (trash_marker(entry).is_none() && legacy_trash_marker(entry).is_none())
    {
        return Ok(report);
    }
    let pins = ProcessPins::load();
    if apply && legacy_trash_marker(entry).is_some() {
        for repository in repositories {
            let Some(service) = open_for_path(repository)? else {
                continue;
            };
            match migrate_legacy_trash_entry(&service, entry, &pins)? {
                LegacyMigration::UnknownId => continue,
                LegacyMigration::Kept {
                    worktree_id,
                    detail,
                } => {
                    report.rows.push(ReleaseReport {
                        path: entry.display().to_string(),
                        worktree_id,
                        action: ReleaseAction::Kept,
                        detail,
                    });
                    return Ok(report);
                }
                _ => break,
            }
        }
    }
    let bin = entry.parent().context("retirement bin missing")?;
    let held = bin.file_name().is_some_and(|name| name == ".held");
    if !held {
        return prune_retired_entry_with_deadline(
            entry,
            apply,
            true,
            delete_deadline_secs,
            parallel,
        );
    }
    if !apply || !entry.is_dir() {
        return Ok(report);
    }
    let Some(lock) = super::try_entry_fence(entry)? else {
        bail!("retirement entry is being drained elsewhere; entry preserved")
    };
    if Config::load()?.worktree.cleanup_batch_size == 0 {
        return Ok(report);
    }
    if is_trash_entry(entry, bin)
        && entry.join(RETIRED_OUTPUT_DIR).exists()
        && pins.hold_detail(entry).is_none()
        && retirement_capacity(crate::disk_cache::sampled_idle)(entry)
    {
        let output = run_retirement_command(
            archive_strip_command(entry, &[RETIRED_OUTPUT_DIR.to_string()]),
            &lock,
            delete_deadline_secs,
            parallel,
        )?;
        anyhow::ensure!(output.status.success(), "held output cleanup failed");
    }
    Ok(report)
}

/// retired check trees at a root that are past the trash grace. the
/// alert's candidate scan dates them; the drain admits only expired ones.
fn expired_check_trees(root: &Path, now: u64, expire_ms: u64) -> Vec<PathBuf> {
    retired_check_tree_candidates(root)
        .filter(|(_, retired_at)| now.saturating_sub(*retired_at) >= expire_ms)
        .map(|(name, _)| root.join(name))
        .collect()
}

/// drain one retired check tree parked at a worktree root. check trees
/// carry no marker or receipt, so the exact retired prefix plus the trash
/// grace is the whole identity: anything renamed, young, pinned, or not a
/// plain directory stays. `delete` runs the guarded delete under a quiet
/// window; tests inject a stub that runs the command directly.
fn maintenance_check_tree(
    entry: &Path,
    apply: bool,
    expire_ms: u64,
    pins: &ProcessPins,
    delete: &mut impl FnMut(
        Command,
        &crate::disk_cache::MaintenanceLock,
    ) -> std::io::Result<std::process::Output>,
) -> Result<SweepReport> {
    let mut report = SweepReport::default();
    let name = entry
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if !name.starts_with(RETIRED_CHECK_TREE_PREFIX) {
        return Ok(report);
    }
    match fs::symlink_metadata(entry) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(report),
        Err(error) => {
            return Err(error).with_context(|| format!("stat {}", entry.display()));
        }
        Ok(meta) if !meta.file_type().is_dir() => {
            report.rows.push(ReleaseReport {
                path: entry.display().to_string(),
                worktree_id: None,
                action: ReleaseAction::Kept,
                detail: "check tree; not a plain directory, left for hand inspection".into(),
            });
            return Ok(report);
        }
        Ok(_) => {}
    }
    // the same mtime clock the backlog alert dates check trees by.
    let now = now_ms();
    let retired_at = path_modified_ms(entry).unwrap_or(now);
    if now.saturating_sub(retired_at) < expire_ms {
        return Ok(report);
    }
    if let Some(detail) = pins.hold_detail(entry) {
        report.rows.push(ReleaseReport {
            path: entry.display().to_string(),
            worktree_id: None,
            action: ReleaseAction::Kept,
            detail: format!("check tree; {detail}"),
        });
        return Ok(report);
    }
    if !apply {
        report.rows.push(ReleaseReport {
            path: entry.display().to_string(),
            worktree_id: None,
            action: ReleaseAction::Removed,
            detail: "check tree; expired, apply deletes it".into(),
        });
        return Ok(report);
    }
    let Some(lock) = super::try_entry_fence(entry)? else {
        bail!("retirement entry is being drained elsewhere; entry preserved")
    };
    // the root scan is stale by now; revalidate the cheap gates under the
    // fence. pins stay pass-granular, as they are for marked entries.
    let recheck = || {
        let name = entry
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if !name.starts_with(RETIRED_CHECK_TREE_PREFIX) {
            return false;
        }
        if !plain_directory(entry) {
            return false;
        }
        let now = now_ms();
        now.saturating_sub(path_modified_ms(entry).unwrap_or(now)) >= expire_ms
    };
    if !recheck() {
        report.rows.push(ReleaseReport {
            path: entry.display().to_string(),
            worktree_id: None,
            action: ReleaseAction::Kept,
            detail: "check tree; changed after scan, left for the next pass".into(),
        });
        return Ok(report);
    }
    let display = entry.display().to_string();
    let (action, detail) = match delete(trash_delete_command(entry), &lock) {
        Ok(output) if output.status.success() || !entry.exists() => {
            (ReleaseAction::Removed, "check tree; deleted".into())
        }
        Ok(output) => (
            ReleaseAction::Kept,
            format!("check tree; background delete failed ({})", output.status),
        ),
        Err(error) => {
            let deferred = is_cleanup_deferral(&error);
            report.rows.push(ReleaseReport {
                path: display,
                worktree_id: None,
                action: ReleaseAction::Kept,
                detail: format!("check tree; background delete failed: {error}"),
            });
            report.retry_cleanup = deferred;
            forget_gone_entry_fence(entry);
            return Ok(report);
        }
    };
    report.rows.push(ReleaseReport {
        path: display,
        worktree_id: None,
        action,
        detail,
    });
    forget_gone_entry_fence(entry);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_finishes_checks_for_removed_repositories() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("removed");
        let input = directory.path().join("request.json");
        let output = directory.path().join("response.json");
        for unit in [Unit::Repository(missing.clone()), Unit::Registry(missing)] {
            let request = Request {
                unit,
                repositories: Vec::new(),
                apply: true,
                all: false,
                manual: true,
                parallel: false,
                budget_ms: 1_000,
            };
            fs::write(&input, serde_json::to_vec(&request).unwrap()).unwrap();
            step(&input, &output, true).unwrap();
            let response: Response = serde_json::from_slice(&fs::read(&output).unwrap()).unwrap();
            assert!(response.units.is_empty() && response.rows.is_empty() && !response.retry);
        }
    }

    #[test]
    fn scheduled_prune_preserves_live_tree_boundaries_and_windows() {
        {
            let mut state = Checkpoint::default();
            let queued = Unit::Entry(PathBuf::from("/retired/queued"));
            let deferred = Unit::Entry(PathBuf::from("/retired/deferred"));
            state.enqueue(queued.clone());
            state.seen.insert(deferred.key());
            state.seen.insert(Unit::Roots.key());
            state.deferred.push(Work {
                unit: deferred.clone(),
                attempts: 3,
                retry_at_ms: u64::MAX,
                resume_front: false,
            });

            state.start_pass(true, false);
            state.start_pass(true, false);
            assert_eq!(state.queue.len(), 2);
            assert!(matches!(state.queue.pop_front().unwrap().unit, Unit::Seed));
            assert_eq!(state.queue.pop_front().unwrap().unit.key(), queued.key());
            assert_eq!(state.deferred[0].attempts, 3);
            state.enqueue(deferred.clone());
            state.enqueue(Unit::Roots);
            assert_eq!(state.queue.len(), 1);

            state.start_pass(true, true);
            assert_eq!(state.queue.len(), 2);
            assert!(matches!(state.queue.pop_front().unwrap().unit, Unit::Roots));
            assert_eq!(state.queue.pop_front().unwrap().unit.key(), deferred.key());
        }

        {
            let mut state = Checkpoint::default();
            let mut report = SweepReport::default();
            let queued = Unit::Entry(PathBuf::from("/retired/queued"));
            let retrying = Unit::Entry(PathBuf::from("/retired/retrying"));
            state.enqueue(queued.clone());
            state.seen.insert(retrying.key());
            absorb_unit_result(
                &mut state,
                &mut report,
                work(retrying.clone()),
                Ok(Response {
                    retry: true,
                    ..Default::default()
                }),
            );
            state.deferred[0].retry_at_ms = 0;

            state.start_pass(false, false);
            assert_eq!(state.queue.len(), 2);
            let first = state.queue.pop_front().unwrap();
            assert_eq!(first.unit.key(), retrying.key());
            assert!(!first.resume_front);
            assert_eq!(first.attempts, 1);
            assert_eq!(state.queue.pop_front().unwrap().unit.key(), queued.key());
        }

        {
            let root = tempfile::tempdir().unwrap();
            let first = root.path().join("first");
            let second = root.path().join("second");
            fs::create_dir_all(&first).unwrap();
            fs::create_dir_all(&second).unwrap();
            let mut queue = VecDeque::from([
                work(Unit::Entry(first.clone())),
                work(Unit::Entry(second.clone())),
                work(Unit::Tree(root.path().to_path_buf())),
            ]);
            let batch = pop_drain_batch(&mut queue, 4);
            assert_eq!(batch.len(), 1);
            assert_eq!(batch[0].unit.key(), Unit::Entry(first).key());
            assert_eq!(queue.len(), 2);
            assert_eq!(queue.front().unwrap().unit.key(), Unit::Entry(second).key());
        }

        {
            let root = tempfile::tempdir().unwrap();
            let old = root.path().join(".tm-retired-check-tree-old");
            let young = root.path().join(".tm-retired-check-tree-young");
            let live = root.path().join("example-app-live-tree");
            fs::create_dir_all(&old).unwrap();
            fs::create_dir_all(&young).unwrap();
            fs::create_dir_all(&live).unwrap();
            let mut listed = expired_check_trees(root.path(), now_ms(), 0);
            listed.sort();
            let mut expected = vec![old, young];
            expected.sort();
            assert_eq!(listed, expected);
            assert!(expired_check_trees(root.path(), now_ms(), u64::MAX).is_empty());
        }

        {
            let root = tempfile::tempdir().unwrap();
            let pins = ProcessPins::load();
            let mut unreachable = |_: Command,
                                   _: &crate::disk_cache::MaintenanceLock|
             -> std::io::Result<std::process::Output> {
                panic!("gated entries must not delete")
            };
            let live = root.path().join("example-app-live-tree");
            fs::create_dir_all(&live).unwrap();
            let report = maintenance_check_tree(&live, true, 0, &pins, &mut unreachable).unwrap();
            assert!(report.rows.is_empty());
            assert!(live.is_dir());
            let young = root.path().join(".tm-retired-check-tree-young");
            fs::create_dir_all(&young).unwrap();
            let report =
                maintenance_check_tree(&young, true, u64::MAX, &pins, &mut unreachable).unwrap();
            assert!(report.rows.is_empty());
            assert!(young.is_dir());
            let link = root.path().join(".tm-retired-check-tree-link");
            std::os::unix::fs::symlink(&young, &link).unwrap();
            let report = maintenance_check_tree(&link, true, 0, &pins, &mut unreachable).unwrap();
            assert_eq!(report.rows.len(), 1);
            assert_eq!(report.rows[0].action, ReleaseAction::Kept);
            assert!(fs::symlink_metadata(&link).is_ok());
            let gone = root.path().join(".tm-retired-check-tree-gone");
            let report = maintenance_check_tree(&gone, true, 0, &pins, &mut unreachable).unwrap();
            assert!(report.rows.is_empty());
        }

        {
            let entry = Unit::Entry(PathBuf::from("/retired/entry"));
            let tree = Unit::Tree(PathBuf::from("/worktree"));
            assert!(scheduled_drain_budget_exhausted(
                false,
                &entry,
                Duration::from_secs(24)
            ));
            assert!(!scheduled_drain_budget_exhausted(
                false,
                &entry,
                Duration::from_secs(25)
            ));
            assert!(!scheduled_drain_budget_exhausted(
                true,
                &entry,
                Duration::from_secs(1)
            ));
            assert!(!scheduled_drain_budget_exhausted(
                false,
                &tree,
                Duration::from_secs(1)
            ));
            assert_eq!(unit_quantum(&work(entry.clone())), Duration::from_secs(120));
            assert_eq!(unit_quantum(&work(tree)), Duration::from_secs(30));

            let req = Request {
                unit: entry.clone(),
                repositories: Vec::new(),
                apply: true,
                all: false,
                manual: false,
                parallel: false,
                budget_ms: 120_000,
            };
            let now_secs = now_ms() / 1000;
            let deadline = step_delete_deadline_secs(&req).expect("scheduled deadline");
            assert!(deadline >= now_secs + 109 && deadline <= now_secs + 111);
            let manual_req = Request {
                manual: true,
                ..req
            };
            let manual_deadline = step_delete_deadline_secs(&manual_req).expect("manual deadline");
            assert!(manual_deadline >= now_secs + 109 && manual_deadline <= now_secs + 111);

            // retirement bins and drains run ahead of repo/worktree discovery.
            let mut order = Checkpoint::default();
            order.enqueue(Unit::Discover(PathBuf::from("/repo")));
            order.enqueue(Unit::Repository(PathBuf::from("/repo")));
            order.enqueue(entry.clone());
            order.enqueue(Unit::Roots);
            assert!(matches!(order.queue.pop_front().unwrap().unit, Unit::Roots));
            assert_eq!(order.queue.pop_front().unwrap().unit.key(), entry.key());
            assert!(matches!(
                order.queue.pop_front().unwrap().unit,
                Unit::Discover(_)
            ));
            assert!(matches!(
                order.queue.pop_front().unwrap().unit,
                Unit::Repository(_)
            ));
        }

        {
            // retirement_window_with waits through transient Busy until granted,
            // and defers immediately on Quiet.
            use crate::windows::BackgroundDenial;
            let mut calls = 0usize;
            let granted = retirement_window_with(
                || {
                    calls += 1;
                    if calls < 3 {
                        Ok(Err(BackgroundDenial::Busy))
                    } else {
                        Ok(Ok(42usize))
                    }
                },
                || false,
                Duration::from_secs(1),
                Duration::from_millis(1),
            )
            .unwrap();
            assert_eq!(granted, 42);
            assert_eq!(calls, 3);

            let mut quiet_calls = 0usize;
            let err = retirement_window_with::<usize>(
                || {
                    quiet_calls += 1;
                    Ok(Err(BackgroundDenial::Quiet))
                },
                || false,
                Duration::from_secs(1),
                Duration::from_millis(1),
            )
            .unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
            assert_eq!(quiet_calls, 1);
        }
    }

    fn work(unit: Unit) -> Work {
        Work {
            unit,
            attempts: 0,
            retry_at_ms: 0,
            resume_front: false,
        }
    }
}
