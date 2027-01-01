use super::*;
use crate::config::WorktreeConfig;
use std::collections::VecDeque;

const CHECKPOINT: &str = "worktree-prune-v2";
const CLEANUP_RESERVE: Duration = Duration::from_millis(250);
/// what a unit's supervisor keeps back from its budget to end and report the unit.
const STEP_RESERVE: Duration = Duration::from_millis(200);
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
    fn target(&self) -> (&'static str, Option<&Path>) {
        match self {
            Self::Seed => ("seed", None),
            Self::Roots => ("roots", None),
            Self::Discover(path) => ("discover", Some(path)),
            Self::Repository(path) => ("repository", Some(path)),
            Self::Registry(path) => ("registry", Some(path)),
            Self::Tree(path) => ("tree", Some(path)),
            Self::Pending(_, path) => ("pending", Some(path)),
            Self::Root(path) => ("root", Some(path)),
            Self::Bin(path) => ("bin", Some(path)),
            Self::LooseRoot(path) => ("loose-root", Some(path)),
            Self::Entry(path) => ("entry", Some(path)),
            Self::CheckTree(path) => ("check-tree", Some(path)),
            Self::Unregistered(path) => ("unregistered", Some(path)),
            Self::Recovery(path) => ("recovery", Some(path)),
            Self::Refs(path) => ("refs", Some(path)),
            Self::Exit(path) => ("exit", Some(path)),
        }
    }

    fn key(&self) -> String {
        match self.target() {
            (name, Some(path)) => format!("{name}:{}", path.display()),
            (name, None) => name.into(),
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
    #[serde(skip)]
    paused: Vec<PathBuf>,
}

impl Checkpoint {
    fn start_pass(&mut self, full: bool, manual: bool) {
        let enqueue_seed = full && (!manual || self.queue.is_empty());
        // scheduled discovery stays periodic even if old entries keep deferring; a repeated manual command continues its existing pass.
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
        self.queue.push_back(Work {
            unit,
            attempts: 0,
            retry_at_ms: 0,
            resume_front: false,
        });
    }

    fn prioritize(&mut self, config: &WorktreeConfig) {
        // deadline sorting reads the entry. park both old and newly discovered work before that read.
        if !self.paused.is_empty() {
            self.queue.retain(|work| {
                let (_, Some(path)) = work.unit.target() else {
                    return true;
                };
                if !self.paused.iter().any(|root| path.starts_with(root)) {
                    return true;
                }
                self.deferred.push(Work {
                    resume_front: false,
                    ..work.clone()
                });
                false
            });
        }
        let queue = self.queue.make_contiguous();
        queue.sort_by_key(|work| unit_priority(&work.unit));
        // wait for all roots and bins before comparing recovery deadlines across volumes.
        if !queue.first().is_some_and(|work| is_drain_unit(&work.unit)) {
            return;
        }
        let drains = queue.partition_point(|work| is_drain_unit(&work.unit));
        let now = now_ms();
        let mut ordered: Vec<((u8, u64), Work)> = queue[..drains]
            .iter()
            .map(|work| (drain_deadline(&work.unit, config, now), work.clone()))
            .collect();
        ordered.sort_by_key(|(order, _)| *order);
        // managed roots take turns, so one slow volume's backlog cannot hold back another's expired entries.
        let mut turns = HashMap::<(u8, Option<PathBuf>), usize>::new();
        let mut ordered: Vec<((u8, usize), Work)> = ordered
            .into_iter()
            .map(|((rank, _), work)| {
                let turn = turns.entry((rank, drain_root(&work.unit))).or_default();
                *turn += 1;
                ((rank, *turn), work)
            })
            .collect();
        ordered.sort_by_key(|(order, _)| *order);
        for (slot, (_, work)) in queue.iter_mut().zip(ordered) {
            *slot = work;
        }
    }

    /// perf: deletes and tree checks split a pass by time spent. each retired entry can wait 120s for the
    /// volume's delete lock, so four of them used a whole 480s pass and idle trees were never released.
    /// roots, bins and exits still go first.
    fn take_turn(&mut self, draining: Duration, checking: Duration) {
        if draining < checking
            || !self
                .queue
                .front()
                .is_some_and(|work| is_drain_unit(&work.unit))
        {
            return;
        }
        if let Some(index) = self
            .queue
            .iter()
            .position(|work| !is_drain_unit(&work.unit))
        {
            let work = self.queue.remove(index).expect("position checked");
            self.queue.push_front(work);
        }
    }
}

/// expired entries and check trees by age, then everything still in its retention window.
fn drain_deadline(unit: &Unit, config: &WorktreeConfig, now: u64) -> (u8, u64) {
    let path = match unit {
        Unit::Entry(path) => path,
        // discovery queues only expired check trees. a busy root always has expired entries, so a lower rank never drains.
        Unit::CheckTree(path) => {
            let retired_at = path_modified_ms(path).unwrap_or(0);
            return (0, retired_at.saturating_add(config.trash_expire_ms()));
        }
        _ => return (2, u64::MAX),
    };
    let bin = path.parent().and_then(Path::file_name);
    let retention = match bin.and_then(|name| name.to_str()) {
        Some(".archive") => config.archive_expire_ms(),
        Some(".trash") => config.trash_expire_ms(),
        _ => return (2, u64::MAX),
    };
    if !plain_directory(path) {
        return (2, u64::MAX);
    }
    let deadline = trash_marker(path).map_or(u64::MAX, |marker| {
        marker.trashed_at_ms.saturating_add(retention)
    });
    (if deadline <= now { 0 } else { 2 }, deadline)
}

/// entries sit in `<root>/<bin>/<entry>`, check trees directly in `<root>`.
fn drain_root(unit: &Unit) -> Option<PathBuf> {
    let root = match unit {
        Unit::Entry(path) => path.parent()?.parent(),
        Unit::CheckTree(path) => path.parent(),
        _ => None,
    };
    root.map(Path::to_path_buf)
}

#[derive(Serialize, Deserialize)]
struct Request {
    unit: Unit,
    apply: bool,
    all: bool,
    #[serde(default)]
    manual: bool,
    #[serde(default)]
    parallel: bool,
    budget_ms: u64,
    #[serde(default)]
    remote_refs_cache: Option<PathBuf>,
}

#[derive(Default, Serialize, Deserialize)]
struct Response {
    units: Vec<Unit>,
    rows: Vec<ReleaseReport>,
    retry: bool,
}

fn checkpoint_path(apply: bool, all: bool) -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join(format!("{CHECKPOINT}-{apply}-{all}.json")))
}

/// written beside the lock by its holder and read by a caller the lock refuses, so the refusal can name a process to watch.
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
) -> Result<SweepReport> {
    if scheduled == Some(ScheduledPass::Discover)
        && let Err(error) = crate::execution_target::sweep()
    {
        eprintln!("execution target sweep: {error:#}");
    }
    let full = scheduled != Some(ScheduledPass::Resume);
    run_mode(apply, all, budget_secs, full, scheduled.is_none())
}

fn run_mode(
    apply: bool,
    all: bool,
    budget_secs: u64,
    full: bool,
    manual: bool,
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
    let config = Config::load()?.worktree;
    if !manual && let Ok(roots) = std::env::var("TM_PRUNE_PAUSED_ROOTS") {
        state.paused = serde_json::from_str(&roots).context("invalid scheduled prune roots")?;
    }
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
    state.prioritize(&config);
    save(&path, &state)?;
    write_progress(&progress_file, &state, &mut progress, None);
    let directory = tempfile::tempdir_in(crate::home_layout::scratch_dir()?)?;
    let remote_refs_cache = directory.path().join("remote-refs");
    let mut report = SweepReport::default();
    let mut cleanup_remaining = config.cleanup_batch_size;
    let (mut draining_time, mut checking_time) = (Duration::ZERO, Duration::ZERO);
    loop {
        // with budget left, resume entries that checkpointed partway through a large delete: one
        // quantum per pass cannot keep up with a volume archiving several large worktrees an hour.
        if state.queue.is_empty()
            && cleanup_remaining > 0
            && !crate::windows::quiet_held_or_starting()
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
                state.prioritize(&config);
                save(&path, &state)?;
            }
        }
        if state.queue.is_empty() {
            break;
        }
        state.take_turn(draining_time, checking_time);
        let remaining = deadline.saturating_duration_since(Instant::now());
        let Some(remaining) = remaining.checked_sub(CLEANUP_RESERVE) else {
            break;
        };
        // a unit with only its supervisor's reserve left fails at once and backs off for nothing.
        if remaining <= STEP_RESERVE {
            break;
        }
        // git status and fetch under a unit cost cores a measurement must not share.
        if !manual && crate::windows::quiet_held_or_starting() {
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
        let work = state.queue.front().cloned().expect("front checked");
        if draining {
            if cleanup_remaining == 0 {
                state.queue.pop_front();
                report.rows.push(ReleaseReport {
                    path: work.unit.key(),
                    worktree_id: None,
                    action: ReleaseAction::Kept,
                    detail: "deferred: this pass reached worktree.cleanup_batch_size".into(),
                });
                state.deferred.push(Work {
                    retry_at_ms: now_ms().saturating_add(30_000),
                    ..work
                });
                save(&path, &state)?;
                continue;
            }
            cleanup_remaining -= 1;
        }
        let mut budget = remaining.min(unit_quantum(&work));
        let drain = is_drain_unit(&work.unit);
        // a retried delete's longer turn must still leave the waiting trees their half.
        if drain && state.queue.iter().any(|work| !is_drain_unit(&work.unit)) {
            budget =
                budget.min((Duration::from_secs(budget_secs) / 2).max(MIN_SCHEDULED_DRAIN_BUDGET));
        }
        let request = Request {
            unit: work.unit.clone(),
            apply,
            all,
            manual,
            parallel: false,
            budget_ms: budget.as_millis().try_into()?,
            remote_refs_cache: Some(remote_refs_cache.clone()),
        };
        phase(&work.unit.key());
        write_progress(&progress_file, &state, &mut progress, Some(&work.unit));
        let started = Instant::now();
        let result = execute(directory.path(), &request, budget, false);
        *(if drain {
            &mut draining_time
        } else {
            &mut checking_time
        }) += started.elapsed();
        state.queue.pop_front();
        absorb_unit_result(&mut state, &mut report, work, result);
        if !drain {
            state.prioritize(&config);
        }
        // a killed worker may have persisted an archive-pending receipt; its retry uses that receipt, never a preview.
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

fn is_drain_unit(unit: &Unit) -> bool {
    matches!(unit, Unit::Entry(_) | Unit::CheckTree(_))
}

fn unit_priority(unit: &Unit) -> u8 {
    match unit {
        Unit::Seed | Unit::Roots | Unit::Root(_) | Unit::Bin(_) | Unit::Exit(_) => 0,
        Unit::Entry(_) | Unit::CheckTree(_) => 1,
        _ => 2,
    }
}

fn scheduled_drain_budget_exhausted(manual: bool, unit: &Unit, remaining: Duration) -> bool {
    !manual
        && (is_drain_unit(unit) || matches!(unit, Unit::Exit(_)))
        && remaining < MIN_SCHEDULED_DRAIN_BUDGET
}

fn unit_quantum(work: &Work) -> Duration {
    // process inspection on busy builders can take 35s, so drains get a 120s quantum before checkpointing via TM_TRASH_STEP_DEADLINE.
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
            report.rows.extend(response.rows);
            if response.retry {
                let resume_front = is_drain_unit(&work.unit);
                state.deferred.push(Work {
                    unit: work.unit,
                    // a clean checkpoint retry gets the expanded quantum without becoming failure backoff.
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
    // git's separate process groups live in the session; its unreaped leader pins the identity until every helper is stopped.
    if raw {
        command.arg("--execute");
    } else {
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
        // kill, never stop: a stopped child outlives a caller killed mid-teardown, and the zombie pins the session id.
        let _ = child.kill();
    }
    crate::pty::end_session_members_with_grace(
        if raw { std::process::id() } else { child.id() },
        Duration::from_millis(100),
    );
    if !finished {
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
        let budget = Duration::from_millis(request.budget_ms).saturating_sub(STEP_RESERVE);
        let response = execute(
            input.parent().context("prune request directory missing")?,
            &request,
            budget,
            true,
        )?;
        return write_response(output, &response);
    }
    if let Some(cache) = request.remote_refs_cache.clone() {
        drift::set_scan_remote_refs_cache(cache);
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
            if is_disallowed_isolated_path(&path)
                || is_primary_path(&path)
                || matches!(fs::symlink_metadata(&path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
                || matches!(fs::symlink_metadata(path.join(".git")), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
            {
                return write_response(output, &response);
            }
            let service = open_for_path(&path)?;
            // perf: a person's lock keeps the tree whatever a scan finds. the scan reads its files and
            // asks the remote, 2 to 9 s a tree, which left no time for the trees behind it. an
            // interrupted retirement holds a lock of its own and resumes through the full check below.
            if let Some(service) = &service
                && super::human_lock(&path)?
            {
                let managed = service
                    .find_managed_by_path(&path)?
                    .filter(|managed| managed.lifecycle != ManagedLifecycle::Archived);
                if managed
                    .as_ref()
                    .is_none_or(|managed| managed.lifecycle != ManagedLifecycle::ArchivePending)
                {
                    response.rows.push(kept_report(
                        &path,
                        managed.as_ref(),
                        super::HUMAN_LOCK_HOLD,
                    ));
                    return write_response(output, &response);
                }
            }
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
            let mut report = SweepReport::default();
            resume_stranded_retirements(
                &service,
                &LiveSessions::load()?,
                &mut report,
                Some(&path),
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
            if request.apply {
                super::drop_stale_entry_fences(&root);
            }
            if request.all {
                response.units.push(Unit::LooseRoot(root.clone()));
            }
            // retired check trees carry no marker or receipt: only the exact retired prefix drains, past the trash grace; young ones wait for the next root scan.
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
        Unit::Bin(directory) => {
            if request.apply {
                super::drop_stale_entry_fences(&directory);
            }
            match fs::read_dir(directory) {
                Ok(entries) => {
                    for entry in entries {
                        let entry = entry?;
                        let name = entry.file_name();
                        if name.to_string_lossy().starts_with('.') {
                            continue;
                        }
                        if entry.file_type()?.is_dir() {
                            response.units.push(Unit::Entry(entry.path()));
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Unit::Entry(entry) => {
            if is_disallowed_isolated_path(&entry) {
                return write_response(output, &response);
            }
            let report = maintenance_entry(
                &entry,
                request.apply,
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
                    run_retirement_command(
                        &entry,
                        command,
                        lock,
                        delete_deadline_secs,
                        request.parallel,
                    )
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
    delete_deadline_secs: Option<u64>,
    parallel: bool,
) -> Result<SweepReport> {
    let report = SweepReport::default();
    if !plain_directory(entry) || trash_marker(entry).is_none() {
        return Ok(report);
    }
    let pins = ProcessPins::load();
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
            entry,
            archive_strip_command(entry, &[RETIRED_OUTPUT_DIR.to_string()]),
            &lock,
            delete_deadline_secs,
            parallel,
        )?;
        anyhow::ensure!(output.status.success(), "held output cleanup failed");
    }
    Ok(report)
}

fn expired_check_trees(root: &Path, now: u64, expire_ms: u64) -> Vec<PathBuf> {
    let mut candidates: Vec<(u64, PathBuf)> = retired_check_tree_candidates(root)
        .filter(|(_, retired_at)| now.saturating_sub(*retired_at) >= expire_ms)
        .map(|(name, retired_at)| (retired_at, root.join(name)))
        .collect();
    candidates.sort();
    candidates.into_iter().map(|(_, path)| path).collect()
}

/// check trees carry no marker or receipt, so the retired prefix plus the trash grace is the whole identity: anything renamed, young, pinned or not a plain directory stays. tests inject a stub for `delete`.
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
    // the root scan is stale; revalidate the cheap gates under the fence.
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
    let delete_command =
        super::archive_strip_command(entry.parent().unwrap_or(entry), &[name.to_string()]);
    let (action, detail) = match delete(delete_command, &lock) {
        Ok(_) if !entry.exists() => (ReleaseAction::Removed, "check tree; deleted".into()),
        Ok(output) => {
            report.retry_cleanup = true;
            (
                ReleaseAction::Kept,
                format!("check tree; background delete failed ({})", output.status),
            )
        }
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
                apply: true,
                all: false,
                manual: true,
                parallel: false,
                budget_ms: 1_000,
                remote_refs_cache: None,
            };
            fs::write(&input, serde_json::to_vec(&request).unwrap()).unwrap();
            step(&input, &output, true).unwrap();
            let response: Response = serde_json::from_slice(&fs::read(&output).unwrap()).unwrap();
            assert!(response.units.is_empty() && response.rows.is_empty() && !response.retry);
        }
    }

    #[test]
    fn expired_entries_and_check_trees_drain_by_age() {
        let root = tempfile::tempdir().unwrap();
        let entry = |name: &str, retired: u64| {
            let path = root.path().join(name);
            fs::create_dir_all(&path).unwrap();
            let marker = serde_json::json!({
                "version": TRASH_MARKER_VERSION, "original_path": "/tree",
                "pid": 1, "trashed_at_ms": retired
            });
            fs::write(path.join(TRASH_MARKER_FILE), marker.to_string()).unwrap();
            Unit::Entry(path)
        };
        let archive = entry("other/.archive/old", 2);
        let trash = entry(".trash/later", 1);
        let backlog = entry("other/.archive/next", 3);
        let check_path = root.path().join(".tm-retired-check-tree-retry");
        fs::create_dir(&check_path).unwrap();
        fs::File::open(&check_path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        let check = Unit::CheckTree(check_path);
        let mut state = Checkpoint::default();
        state.enqueue(Unit::Discover(root.path().into()));
        state.enqueue(entry(".archive/young", now_ms()));
        state.enqueue(backlog.clone());
        state.enqueue(trash.clone());
        state.enqueue(archive.clone());
        state.deferred.push(Work {
            resume_front: true,
            ..work(check.clone())
        });
        state.start_pass(false, false);
        state.prioritize(&WorktreeConfig {
            archive_expire_hours: Some(1),
            trash_expire_hours: Some(2),
            ..Default::default()
        });
        assert_eq!(state.queue[0].unit.key(), archive.key());
        assert_eq!(state.queue[1].unit.key(), check.key());
        // the other root's second entry expired earlier, but waits for its next turn.
        assert_eq!(state.queue[2].unit.key(), backlog.key());
        assert_eq!(state.queue[3].unit.key(), trash.key());
        assert!(matches!(state.queue[4].unit, Unit::Entry(_)));
        assert!(matches!(state.queue[5].unit, Unit::Discover(_)));
    }

    #[test]
    fn deletes_and_tree_checks_take_turns() {
        let secs = Duration::from_secs;
        let entry = Unit::Entry(PathBuf::from("/retired/.trash/entry"));
        let tree = Unit::Tree(PathBuf::from("/worktree"));
        let front = |units: &[&Unit], draining, checking| {
            let mut state = Checkpoint::default();
            for unit in units {
                state.enqueue((*unit).clone());
            }
            state.prioritize(&WorktreeConfig::default());
            state.take_turn(draining, checking);
            assert_eq!(state.queue.len(), units.len());
            state.queue[0].unit.key()
        };
        let both = [&entry, &tree];
        assert_eq!(front(&both, secs(120), secs(5)), tree.key());
        assert_eq!(front(&both, secs(120), secs(121)), entry.key());
        assert_eq!(front(&[&entry], secs(120), secs(0)), entry.key());
        assert_eq!(
            front(&[&entry, &tree, &Unit::Roots], secs(120), secs(5)),
            Unit::Roots.key()
        );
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
            state.prioritize(&WorktreeConfig::default());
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
            let old = root.path().join(".tm-retired-check-tree-z-old");
            let young = root.path().join(".tm-retired-check-tree-a-young");
            let live = root.path().join("example-app-live-tree");
            fs::create_dir_all(&old).unwrap();
            std::thread::sleep(Duration::from_millis(20));
            fs::create_dir_all(&young).unwrap();
            fs::create_dir_all(&live).unwrap();
            let listed = expired_check_trees(root.path(), now_ms(), 0);
            assert_eq!(listed, vec![old, young]);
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

            // check trees have no .tm-trash marker, so deletion uses --entries / entry strip rather than trash_delete_command; a zero exit that leaves the tree in place must stay Kept and retry.
            let noop_tree = root.path().join(".tm-retired-check-tree-noop");
            fs::create_dir_all(&noop_tree).unwrap();
            let mut saw_entries_or_strip = false;
            let mut noop = |cmd: Command, _: &crate::disk_cache::MaintenanceLock| {
                let args: Vec<String> = cmd
                    .get_args()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect();
                saw_entries_or_strip = args
                    .iter()
                    .any(|arg| arg == "--entries" || arg == "tm-archive-strip");
                Ok(std::process::Command::new("true").output().unwrap())
            };
            let report = maintenance_check_tree(&noop_tree, true, 0, &pins, &mut noop).unwrap();
            assert!(saw_entries_or_strip);
            assert!(report.retry_cleanup);
            assert_eq!(report.rows[0].action, ReleaseAction::Kept);

            let doomed = root.path().join(".tm-retired-check-tree-doomed");
            fs::create_dir_all(doomed.join("tree")).unwrap();
            let mut remove = |_: Command, _: &crate::disk_cache::MaintenanceLock| {
                fs::remove_dir_all(&doomed).unwrap();
                Ok(std::process::Command::new("true").output().unwrap())
            };
            let report = maintenance_check_tree(&doomed, true, 0, &pins, &mut remove).unwrap();
            assert!(!report.retry_cleanup);
            assert_eq!(report.rows[0].action, ReleaseAction::Removed);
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
                apply: true,
                all: false,
                manual: false,
                parallel: false,
                budget_ms: 120_000,
                remote_refs_cache: None,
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
        }

        {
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
