//! `tm git worktree` — create, adopt, list, remove, and prune managed worktrees.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::cli::WorktreeRequest;
use crate::git_operations::{CreateWorktree, GitOperations, ManagedLifecycle, ManagedWorktree};
use crate::machine;
use crate::projects::ProjectRecord;
use crate::worktree_lifecycle::{self, ReleaseAction, ReleaseReport};

#[derive(Serialize)]
struct AddOutput {
    path: String,
    worktree_id: String,
    operation_id: String,
    branch: String,
    base: String,
    reused: bool,
    warnings: Vec<String>,
    setup_log: String,
}

/// Sends this process's stderr, and every child that inherits it, to a log
/// file while hydration and install run, so a setup that prints hundreds of
/// lines cannot bury the receipt or an error from the same command.
struct StderrLog {
    path: PathBuf,
    saved: libc::c_int,
}

impl StderrLog {
    fn start(slug: &str) -> Result<Self> {
        use std::os::unix::io::AsRawFd;
        let dir = crate::paths::state_dir()?.join("worktree-setup");
        fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        let week = std::time::Duration::from_secs(7 * 24 * 3600);
        for entry in fs::read_dir(&dir)?.flatten() {
            let old = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age > week);
            if old {
                let _ = fs::remove_file(entry.path());
            }
        }
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let path = dir.join(format!("{slug}-{stamp}-{}.log", std::process::id()));
        let file = fs::File::create(&path).with_context(|| format!("create {}", path.display()))?;
        let saved = unsafe { libc::dup(2) };
        if saved < 0 || unsafe { libc::dup2(file.as_raw_fd(), 2) } < 0 {
            bail!("redirect worktree setup output to {}", path.display());
        }
        Ok(Self { path, saved })
    }

    fn restore(self) -> PathBuf {
        unsafe {
            libc::dup2(self.saved, 2);
            libc::close(self.saved);
        }
        self.path
    }
}

fn log_tail(path: &Path, lines: usize) -> String {
    let text = fs::read_to_string(path).unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

pub fn run(request: WorktreeRequest) -> Result<i32> {
    match request {
        WorktreeRequest::LandedSources { ledger, base } => {
            let repo = std::env::current_dir()?;
            let sources = std::io::stdin()
                .lines()
                .collect::<std::io::Result<Vec<_>>>()?;
            let landed = crate::source_identity::landed_sources(&repo, &ledger, &base, &sources);
            println!("{}", serde_json::to_string(&landed)?);
            Ok(0)
        }
        WorktreeRequest::PruneStep {
            request,
            response,
            execute,
        } => {
            worktree_lifecycle::prune::step(&request, &response, execute)?;
            Ok(0)
        }
        WorktreeRequest::Release {
            target,
            machine,
            json,
        } => {
            let report: ManagedWorktree = match machine.as_deref() {
                // the worktree's machine re-reads this session's authority from
                // its owner machine, so the release needs no credential here.
                Some(machine) => crate::commands::federated::DaemonClient::load()?.post_json(
                    "/api/worktrees/release",
                    &serde_json::json!({ "target": target, "machine": machine }),
                )?,
                None => {
                    let path = resolve_remove_target(&target)?;
                    worktree_lifecycle::release_own_attachment(&path)?
                }
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "{}: attachment released; worktree preserved",
                    report.canonical_path
                );
            }
            Ok(0)
        }
        WorktreeRequest::Adopt {
            target,
            machine,
            json,
        } => adopt(&target, machine.as_deref(), json),
        request @ WorktreeRequest::Add { .. } => add(request),
        WorktreeRequest::Remove {
            target,
            machine,
            json,
        } => remove(&target, machine.as_deref(), json),
        WorktreeRequest::List { project, all, json } => list(project.as_deref(), all, json),
        WorktreeRequest::Prune {
            all,
            entry,
            apply,
            budget_secs,
            scheduled,
            drain_width,
            json,
        } => prune(
            all,
            entry.as_deref(),
            apply,
            budget_secs.unwrap_or(120),
            scheduled,
            drain_width.into(),
            json,
        ),
        WorktreeRequest::SetupStatus { path, json } => setup_status(&path, json),
        WorktreeRequest::SetupWait {
            path,
            worktree_id,
            generation,
            json,
            released,
        } => {
            let (path, service) = setup_service(&path)?;
            let result = service.wait_worktree_setup(&path, &worktree_id, &generation, released)?;
            let ready = matches!(
                result.outcome,
                crate::git_operations::SetupWaitOutcome::RootReady
                    | crate::git_operations::SetupWaitOutcome::Released
            );
            if json {
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                println!(
                    "{:?}: {}",
                    result.outcome,
                    result
                        .detail
                        .as_deref()
                        .unwrap_or("see setup-status for current readiness")
                );
            }
            Ok(if ready { 0 } else { 1 })
        }
        WorktreeRequest::DependencyWrite {
            path,
            worktree_id,
            generation,
            command,
        } => {
            use std::os::unix::process::ExitStatusExt;
            let (path, service) = setup_service(&path)?;
            let admission =
                service.admit_dependency_write(&path, &worktree_id, generation.as_deref())?;
            let (program, args) = command
                .split_first()
                .context("dependency writer command is required")?;
            let mut writer = std::process::Command::new(program);
            writer.args(args).current_dir(&path);
            // a cache on another volume makes bun copy every package file
            // into the tree; an explicit same-volume choice is kept.
            if let Some(cache) = crate::worktree_hydrate::same_volume_bun_cache(&path) {
                writer.env("BUN_INSTALL_CACHE_DIR", cache);
            }
            let status = admission.run(&mut writer)?;
            Ok(status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)))
        }
        WorktreeRequest::Setup {
            worktree_id,
            project,
        } => setup_only(&worktree_id, &project),
    }
}

fn setup_service(path: &Path) -> Result<(PathBuf, GitOperations)> {
    let path = fs::canonicalize(path).context("resolve exact worktree root")?;
    let machine_id = machine::Machine::load_existing()
        .context("local machine identity is unavailable")?
        .id;
    let project = ProjectRecord::derive_for_inventory(&path, Some(&machine_id));
    // an unreadable root commit (git busy or failing under setup load) derives a
    // cwd-keyed project id that never matches the managed record, which setup-wait
    // would report as an unexplained "identity is not current". name the real cause.
    if project.root_commit.is_none() {
        bail!(
            "cannot read the git identity of {}: refusing to compare it with the managed record",
            path.display()
        );
    }
    let service = GitOperations::resolve(project, &machine_id, "tm-worktree-status")?;
    Ok((path, service))
}

fn setup_status(path: &Path, json: bool) -> Result<i32> {
    let (path, service) = setup_service(path)?;
    let status = service.worktree_setup_status(&path)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&status)?);
    } else {
        println!(
            "{}: root commands ready={}, full setup ready={}, phase={:?}, lock={:?}",
            status.path,
            status.root_commands_ready,
            status.full_setup_ready,
            status.phase,
            status.lock
        );
    }
    Ok(0)
}

/// Body of the detached install `add` starts: finish the pending setup of one
/// existing tree and nothing else. A tree released before this runs is
/// refused, never recreated, so the copy cannot resurrect it unowned past the
/// lane cap or reopen its branch.
fn setup_only(worktree_id: &str, project: &str) -> Result<i32> {
    let service = open_service(&resolve_project_cwd(Some(project))?)?;
    service.ensure_worktree_setup(worktree_id, None)?;
    Ok(0)
}

fn adopt(target: &str, machine: Option<&str>, json: bool) -> Result<i32> {
    if crate::authorization::current_session().is_none() {
        bail!("worktree adoption requires a live Team Machine session; run it inside that session");
    }
    let target = if machine.is_none() && !target.starts_with("wt_") {
        std::env::current_dir()?
            .join(crate::paths::expand_home(target))
            .to_string_lossy()
            .into_owned()
    } else {
        target.to_owned()
    };
    let adopted: ManagedWorktree = crate::commands::federated::DaemonClient::load()?.post_json(
        "/api/worktrees/adopt",
        &serde_json::json!({ "target": target, "machine": machine }),
    )?;
    if json {
        println!("{}", serde_json::to_string_pretty(&adopted)?);
    } else {
        println!("{}", adopted.canonical_path);
    }
    Ok(0)
}

fn add(request: WorktreeRequest) -> Result<i32> {
    let WorktreeRequest::Add {
        slug,
        project,
        base,
        branch,
        detach,
        no_hydrate,
        root,
        json,
    } = request
    else {
        bail!("worktree add received another request");
    };
    // a path or an over-long name would be reshaped into a directory the
    // caller never named, and its next `cd` would miss.
    let normalized = crate::git_operations::slug_for_path(&slug);
    if normalized != slug {
        bail!(
            "tm git worktree add takes a slug (lowercase letters, digits and '-', at most 40), not `{slug}`; it would become `{normalized}`"
        );
    }
    let cwd = resolve_project_cwd(project.as_deref())?;
    let log = StderrLog::start(&slug)?;
    let created = ensure_at(EnsureAtRequest {
        cwd: &cwd,
        slug: &slug,
        branch: branch.as_deref(),
        base: base.as_deref(),
        detach,
        no_hydrate,
        root: root.as_deref(),
        eager_setup: true,
        caller: crate::authorization::current_session().as_deref(),
    });
    let log_path = log.restore();
    let created = created.with_context(|| {
        format!(
            "worktree setup failed; log {}\n{}",
            log_path.display(),
            log_tail(&log_path, 40)
        )
    })?;
    if let Some(session) = acting_session() {
        let owner = tree_owner(&session);
        worktree_lifecycle::attach_launch(
            Path::new(&created.managed.canonical_path),
            &session,
            (owner != session).then_some(owner.as_str()),
        )?;
    }
    let output = AddOutput {
        path: created.managed.canonical_path.clone(),
        worktree_id: created.managed.managed_worktree_id.clone(),
        operation_id: created.operation_id,
        branch: created.managed.branch,
        base: created.managed.requested_base,
        reused: created.reused,
        warnings: created.warnings,
        setup_log: log_path.display().to_string(),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        println!("{}", output.path);
        eprintln!("worktree: setup log {}", output.setup_log);
        for warning in &output.warnings {
            eprintln!("worktree: {warning}");
        }
    }
    Ok(0)
}

pub struct EnsuredWorktree {
    pub managed: ManagedWorktree,
    pub operation_id: String,
    pub reused: bool,
    pub warnings: Vec<String>,
}

/// Create the managed worktree for `<project>-<slug>`, or hand back the live
/// one that already carries that name.
///
/// Reuse is what makes `--worktree <slug>` addressable: asking for the same
/// slug twice has to mean the same tree, not `…-<random>` beside it. It is also
/// why the durable create takes a fresh request id every time. The receipt's
/// idempotency key is per payload and never expires, so a stable key answered a
/// re-add after a removal with the old receipt, pointing at a directory that no
/// longer existed.
///
/// A new checkout returns with its dependency install still pending; reusing
/// an existing slug finishes that install, which is the explicit retry path.
pub fn ensure(
    cwd: &Path,
    slug: &str,
    branch: Option<&str>,
    base: Option<&str>,
    detach: bool,
    no_hydrate: bool,
) -> Result<EnsuredWorktree> {
    ensure_at(EnsureAtRequest {
        cwd,
        slug,
        branch,
        base,
        detach,
        no_hydrate,
        root: None,
        eager_setup: true,
        caller: crate::authorization::current_session().as_deref(),
    })
}

/// Hand back the checkout for `slug` without ever running its dependency
/// install. `tm run --worktree` launches through here so a slow install can
/// never stall the spawn API; the session works on the hydrated checkout and
/// installs itself on the rare lockfile-mismatch miss.
/// The caller comes from spawn resolution, since a daemon executor has no
/// calling session in its environment.
pub fn ensure_fast(
    cwd: &Path,
    slug: &str,
    branch: Option<&str>,
    base: Option<&str>,
    detach: bool,
    no_hydrate: bool,
    caller: Option<&str>,
) -> Result<EnsuredWorktree> {
    ensure_at(EnsureAtRequest {
        cwd,
        slug,
        branch,
        base,
        detach,
        no_hydrate,
        root: None,
        eager_setup: false,
        caller,
    })
}

struct EnsureAtRequest<'a> {
    cwd: &'a Path,
    slug: &'a str,
    branch: Option<&'a str>,
    base: Option<&'a str>,
    detach: bool,
    no_hydrate: bool,
    root: Option<&'a Path>,
    eager_setup: bool,
    caller: Option<&'a str>,
}

struct SlugLock(#[allow(dead_code)] fs::File);

impl SlugLock {
    fn acquire(cwd: &Path, slug: &str) -> Result<Self> {
        let dir = worktree_lifecycle::git_common_dir(cwd)
            .context("find the git directory for the worktree lock")?
            .join("team-machine")
            .join("worktree-locks");
        fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        let path = dir.join(format!("{}.lock", slug.replace('/', "_")));
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("open {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // the lock drops with the descriptor, so a crashed holder frees it.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
                return Err(std::io::Error::last_os_error())
                    .with_context(|| format!("lock {}", path.display()));
            }
        }
        Ok(Self(file))
    }
}

fn ensure_at(request: EnsureAtRequest<'_>) -> Result<EnsuredWorktree> {
    let EnsureAtRequest {
        cwd,
        slug,
        branch,
        base,
        detach,
        no_hydrate,
        root,
        eager_setup,
        caller,
    } = request;
    let root = root
        .map(crate::worktree_lifecycle::validate_managed_root)
        .transpose()?;
    let service = open_service(cwd)?;
    // same-slug callers run the lookup and the create one at a time, so
    // parallel launches of one slug reuse the winner's tree instead of racing
    // it to the branch and failing "branch already exists".
    let _slug_lock = SlugLock::acquire(cwd, slug)?;
    if let Some(managed) = live_managed_for_slug(&service, slug)? {
        if let Some(requested) = root.as_deref() {
            let existing = recorded_root(&managed)?;
            if !same_directory(requested, &existing) {
                bail!(
                    "worktree {slug} already exists at {}; --root {} does not match that root",
                    managed.canonical_path,
                    requested.display()
                );
            }
        }
        if no_hydrate {
            bail!(
                "--no-hydrate requires a new worktree; {} already exists and may contain copied ignored paths",
                managed.canonical_path
            );
        }
        // eager callers (an explicit re-add retry) finish the pending install
        // here; launch callers never wait on it.
        let managed = if eager_setup {
            service.ensure_worktree_setup(&managed.managed_worktree_id, Some(slug))?
        } else {
            if managed.pending_setup.is_some() {
                start_background_setup(&service, cwd, &managed.managed_worktree_id)?;
            }
            managed
        };
        let operation_id = managed.creation_operation.clone();
        return Ok(EnsuredWorktree {
            managed,
            operation_id,
            reused: true,
            warnings: Vec::new(),
        });
    }
    if !detach {
        refuse_past_lane_cap(cwd, &service, slug, caller)?;
    }
    let branch_name = if detach {
        String::new()
    } else {
        branch
            .map(str::to_string)
            .unwrap_or_else(|| format!("tm/{slug}"))
    };
    // a branch that exists (locally, or pushed from another machine) opens
    // that branch, whether `--branch` names it or it is the default
    // `tm/<slug>` a retired tree left behind. only an explicit `--branch`
    // together with an explicit `--base` starts from the base (or refuses,
    // when that branch already exists). the spawn path always passes a base
    // (HEAD) with the default branch name, so gating on the base made a
    // same-slug retry after a failed launch refuse the branch the retired
    // tree left behind; gating on the branch name reopens it instead. a name
    // that exists nowhere starts from the caller's base.
    let named = (!detach && (base.is_none() || branch.is_none())).then_some(branch_name.as_str());
    let (base_ref, existing_branch) = match named {
        Some(name) => resolve_named_branch(cwd, name, base)?,
        None => (Some(resolve_base(cwd, base)?), false),
    };
    worktree_lifecycle::phase("creating the managed worktree");
    let receipt = service.create_worktree(CreateWorktree {
        branch: branch_name.clone(),
        slug: Some(slug.to_string()),
        base_ref: base_ref.clone(),
        task_id: None,
        creator_session: acting_session().map(|id| tree_owner(&id)),
        request_id: new_request_id(),
        detach,
        no_hydrate,
        existing_branch,
        root,
        directory: None,
    })?;
    // Running means the checkout exists with its dependency install still
    // pending: add returns now and the install runs on an explicit re-add.
    if !matches!(
        receipt.state,
        crate::git_operations::OperationState::Succeeded
            | crate::git_operations::OperationState::Running
    ) {
        bail!(
            "worktree add ended {:?}: {}",
            receipt.state,
            receipt
                .recovery_instructions
                .as_deref()
                .unwrap_or("no detail")
        );
    }
    let worktree_id = receipt
        .worktree_id
        .clone()
        .context("create receipt missing worktree id")?;
    // a branch started from its pushed copy tracks it, so push and pull work
    // without naming the remote
    if let (Some(name), Some(base)) = (named, base_ref.as_deref())
        && base == format!("origin/{name}")
    {
        let _ = crate::git_operations::run_git_with_timeout(
            cwd,
            &["branch", "--set-upstream-to", base, name],
            std::time::Duration::from_secs(10),
        );
    }
    let mut managed = service.inspect_worktree(&worktree_id)?;
    let mut warnings = receipt.warnings;
    // an explicit add promises a usable checkout, as its re-add does: the
    // first create finishes setup and hydration before returning. launches
    // (eager_setup false) keep the detached install.
    // an explicit base may be stale source the caller will rebase before it
    // installs, so that add leaves setup pending for `tm git worktree add {slug}`
    // after the rebase instead of installing (and failing) on the old tree.
    let defer_setup = eager_setup && base.is_some();
    if defer_setup && managed.pending_setup.is_some() {
        warnings.push(format!(
            "setup deferred because --base was given: rebase if needed, then run `tm git worktree add {slug}` to install"
        ));
    } else if eager_setup && managed.pending_setup.is_some() {
        managed = service.ensure_worktree_setup(&managed.managed_worktree_id, None)?;
    }
    if !defer_setup && managed.pending_setup.is_some() {
        // the install must not block this return, but a tree nobody finishes
        // fails its first commit: the pre-commit hook refuses a checkout
        // without an install.
        match start_background_setup(&service, cwd, &managed.managed_worktree_id) {
            Ok(()) => warnings.push(format!(
                "worktree setup and remaining hydration are running in the background; output: {}; `tm git worktree add {slug}` waits for them",
                service.setup_log_path(&managed.managed_worktree_id).display()
            )),
            Err(error) => warnings.push(format!(
                "setup deferred ({error:#}): retry with `tm git worktree add {slug}`"
            )),
        }
    }
    Ok(EnsuredWorktree {
        managed,
        operation_id: receipt.operation_id,
        reused: false,
        warnings,
    })
}

/// Finish a checkout's pending install without holding the caller: a detached
/// `tm git worktree _setup` runs the tree's recorded setup after `add` or a launch
/// has returned. It is keyed by worktree id and never creates a tree, it runs
/// without the caller's session so it never attaches that session, and
/// concurrent copies serialize on the tree's setup lock. A failed setup stays
/// durable in the receipt for the next explicit re-add.
pub(crate) fn start_background_setup(
    service: &GitOperations,
    cwd: &Path,
    worktree_id: &str,
) -> Result<()> {
    // unit tests re-enter the test harness, not `tm`
    if cfg!(test) {
        return Ok(());
    }
    use std::os::unix::fs::OpenOptionsExt;
    use std::process::{Command, Stdio};
    let log_path = service.setup_log_path(worktree_id);
    fs::create_dir_all(log_path.parent().context("setup log has no parent")?)?;
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&log_path)
        .with_context(|| format!("open worktree setup log {}", log_path.display()))?;
    let exe = std::env::current_exe().context("locate the tm binary")?;
    let mut command = Command::new(exe);
    command
        .args(["git", "worktree", "_setup", worktree_id, "--project"])
        .arg(cwd)
        .current_dir(cwd)
        .env_remove("TM_SESSION")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log));
    // its own session via mark_detached in entrypoint(): the install
    // outlives the launching command without forcing fork() before exec.
    crate::process_env::mark_detached(&mut command);
    let child = command
        .spawn()
        .context("start the background dependency install")?;
    crate::reaper::reap_detached(child);
    Ok(())
}

pub(crate) fn live_managed_for_slug(
    service: &GitOperations,
    slug: &str,
) -> Result<Option<ManagedWorktree>> {
    let name = worktree_lifecycle::directory_name(service.project_name(), slug);
    for managed in service.list_managed()? {
        if managed.lifecycle != ManagedLifecycle::Active {
            continue;
        }
        let path = Path::new(&managed.canonical_path);
        // creation suffixes the record's own id tail when the plain name was
        // already taken, so that exact suffix is the same slug's tree too.
        let id = &managed.managed_worktree_id;
        let suffixed = format!("{name}-{}", &id[id.len().saturating_sub(8)..]);
        let base = path.file_name().and_then(|value| value.to_str());
        if (base == Some(name.as_str()) || base == Some(suffixed.as_str())) && path.is_dir() {
            return Ok(Some(managed));
        }
    }
    Ok(None)
}

/// Refuse a new tree once the caller's lane already holds
/// `worktree.max_per_lane` live trees in this project. Configured lane roots
/// and children of configured lane parents stop ancestry at the nearest boundary;
/// otherwise use the spawn root.
/// A launch with no calling session has no lane and is not capped.
fn refuse_past_lane_cap(
    cwd: &Path,
    service: &GitOperations,
    slug: &str,
    caller: Option<&str>,
) -> Result<()> {
    let config = crate::config::Config::load_for_cwd(cwd).context("load worktree lane limit")?;
    let Some(max) = config.worktree.max_per_lane else {
        return Ok(());
    };
    let Some(caller) = caller else {
        return Ok(());
    };
    let roots = config.worktree.lane_roots.as_deref().unwrap_or_default();
    let parents = config
        .worktree
        .lane_root_parents
        .as_deref()
        .unwrap_or_default();
    let lane = lane_root(caller, roots, parents);
    let held = lane_trees(&service.list_managed()?, |holder| {
        lane_root(holder, roots, parents) == lane
    });
    if held.len() < max {
        return Ok(());
    }
    bail!(
        "lane {lane} already holds {} worktrees in this project (worktree.max_per_lane = {max}); \
         join one with --cwd <path> --in-place instead of creating {slug}: {}",
        held.len(),
        held.join(", ")
    )
}

/// Paths of active, attached (non-detached) trees a live lane member created or
/// holds. A tree whose holders have all finished no longer needs a slot.
fn lane_trees(managed: &[ManagedWorktree], in_lane: impl Fn(&str) -> bool) -> Vec<String> {
    managed
        .iter()
        .filter(|tree| tree.lifecycle == ManagedLifecycle::Active && !tree.branch.is_empty())
        .filter(|tree| {
            tree.creator_session
                .iter()
                .chain(tree.attached_sessions.iter())
                .any(|id| in_lane(id) && holder_is_live(id))
        })
        .filter(|tree| Path::new(&tree.canonical_path).is_dir())
        .map(|tree| tree.canonical_path.clone())
        .collect()
}

/// A local holder counts while its control socket answers; a remote holder
/// cannot be checked from here, so it keeps counting.
fn holder_is_live(holder: &str) -> bool {
    if holder.contains('@') || !crate::session_id::is_canonical(holder) {
        return true;
    }
    // no local record means the owner is remote or unknown, never proven finished.
    crate::session::load_record(holder)
        .map_or(true, |record| crate::session::is_record_live_fresh(&record))
}

/// Follow readable parents until a configured boundary or the spawn root.
fn lane_root(session: &str, roots: &[String], parents: &[String]) -> String {
    let mut current = session.to_string();
    let mut seen = std::collections::HashSet::new();
    let mut child: Option<String> = None;
    while seen.insert(current.clone()) {
        let record = crate::session::load_record(&current);
        // the child record proves an id boundary even if the parent is remote or missing.
        if let Some(child) = child.as_ref()
            && parents.iter().any(|parent| {
                parent == &current
                    || record
                        .as_ref()
                        .is_ok_and(|record| record.slug.as_deref() == Some(parent.as_str()))
            })
        {
            return child.clone();
        }
        let Ok(record) = record else {
            break;
        };
        if roots
            .iter()
            .any(|root| root == &record.id || record.slug.as_deref() == Some(root.as_str()))
        {
            break;
        }
        let Some(parent) = record.parent_id else {
            break;
        };
        child = Some(current);
        current = parent;
    }
    current
}

fn recorded_root(managed: &ManagedWorktree) -> Result<PathBuf> {
    if let Some(root) = &managed.managed_root {
        return crate::worktree_lifecycle::validate_managed_root(Path::new(root));
    }
    Path::new(&managed.canonical_path)
        .parent()
        .map(Path::to_path_buf)
        .context("managed worktree has no root")
}

fn same_directory(left: &Path, right: &Path) -> bool {
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn new_request_id() -> String {
    format!(
        "tm-worktree-add-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    )
}

fn remove(target: &str, machine: Option<&str>, json: bool) -> Result<i32> {
    if let Some(machine) = machine {
        let local_id =
            crate::machine::this_machine_id().context("local machine identity is unavailable")?;
        let local =
            crate::commands::federated::resolve_machine_id(machine)?.as_deref() == Some(&local_id);
        let now = crate::session::now_ms();
        let command_id = crate::fleet::new_command_id(now);
        let request = serde_json::json!({
            "target": target,
            "machine": machine,
            "command_id": command_id,
            "expires_at_ms": now.saturating_add(crate::fleet::CommandKind::WorktreeRemove.default_expiry_ms()),
        });
        let client = crate::commands::federated::DaemonClient::load()?;
        let response: Result<ReleaseReport> = if local {
            client.post_json_with_timeout(
                "/api/worktrees/remove",
                &request,
                std::time::Duration::from_secs(135),
            )
        } else {
            client.post_json_idempotent_with_timeout(
                "/api/worktrees/remove",
                &request,
                std::time::Duration::from_secs(135),
            )
        };
        let report = response.map_err(|error| {
            if !local
                && error.chain().any(|cause| {
                    cause.downcast_ref::<reqwest::Error>().is_some()
                        || cause
                            .downcast_ref::<crate::fleet::FleetError>()
                            .is_some_and(|error| {
                                error.code == crate::fleet::FleetErrorCode::DeadlineExceeded
                            })
                })
            {
                error.context(format!(
                    "remote worktree removal outcome is unconfirmed; {}",
                    crate::fleet::command_recovery_guidance(&command_id)
                ))
            } else {
                error
            }
        })?;
        return print_remove_report(&report, json);
    }
    // stderr, so --json output stays a single document on stdout.
    static STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    STARTED.get_or_init(std::time::Instant::now);
    worktree_lifecycle::report_phases_with(|phase| {
        let elapsed = STARTED
            .get()
            .map_or(0.0, |start| start.elapsed().as_secs_f64());
        eprintln!("worktree: +{elapsed:.3}s {phase}...");
    });
    worktree_lifecycle::phase("resolving worktree removal target");
    let path = resolve_remove_target(target)?;
    let session = acting_session()
        .map(|id| tree_owner(&id))
        .unwrap_or_else(|| "cli".to_string());
    let report = match explicit_remove_report(&session, &path) {
        Ok(report) => report,
        // the tree vanished after resolution (a finished-session cleanup
        // removed it first): the failure came from observing a source that no
        // longer exists, so decide again from the now-missing path. a tree
        // that still exists keeps its original error and every hold.
        Err(error) if path_is_missing(&path) => {
            explicit_remove_report(&session, &path).map_err(|_| error)?
        }
        Err(error) => return Err(error),
    };
    print_remove_report(&report, json)
}

fn print_remove_report(report: &ReleaseReport, json: bool) -> Result<i32> {
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{:?}: {} ({})", report.action, report.path, report.detail);
    }
    Ok(
        if matches!(report.action, ReleaseAction::Kept)
            && report.detail != worktree_lifecycle::OWN_PROCESSES_HOLD
        {
            1
        } else {
            0
        },
    )
}

/// true only for a definite NotFound; a permission or other IO failure on the
/// path is not proof the tree is gone and must not reroute a refusal.
fn path_is_missing(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
}

fn explicit_remove_report(session: &str, path: &Path) -> Result<ReleaseReport> {
    match worktree_lifecycle::on_explicit_remove(session, path)? {
        Some(report) => Ok(report),
        None if path_is_missing(path) => worktree_lifecycle::retire_vanished(
            &open_service(&std::env::current_dir()?)?,
            session,
            path,
        )?
        .context("path is not a git worktree"),
        None => bail!("path is not a git worktree"),
    }
}

fn list(project: Option<&str>, all: bool, json: bool) -> Result<i32> {
    let cwd = resolve_project_cwd(project)?;
    let machine_id = machine::this_machine_id().context("local machine identity is unavailable")?;
    // listing reads the common-directory ledger. resolving the primary's
    // display name would scan every worktree and can time out before this read.
    let service = GitOperations::resolve(
        ProjectRecord::derive(&cwd, Some(&machine_id)),
        &machine_id,
        "tm-worktree",
    )?;
    let rows = if all {
        service.list_managed()?
    } else {
        service.list_current_managed()?
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(0);
    }
    for managed in rows {
        println!(
            "{}\t{}\t{}\t{}",
            managed.managed_worktree_id,
            lifecycle_label(&managed),
            managed.branch,
            managed.canonical_path
        );
    }
    Ok(0)
}

fn prune(
    all: bool,
    entry: Option<&Path>,
    apply: bool,
    budget_secs: u64,
    scheduled: Option<worktree_lifecycle::prune::ScheduledPass>,
    drain_width: usize,
    json: bool,
) -> Result<i32> {
    static STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let started = STARTED.get_or_init(std::time::Instant::now);
    // keep progress on stderr so stdout remains one complete JSON plan.
    worktree_lifecycle::report_phases_with(|phase| {
        let elapsed = STARTED
            .get()
            .map_or(0.0, |start| start.elapsed().as_secs_f64());
        eprintln!("worktree: +{elapsed:.3}s {phase}...");
    });
    let report = if let Some(entry) = entry {
        anyhow::ensure!(!all, "--entry cannot be combined with --all");
        worktree_lifecycle::prune_retired_entry(entry, apply)?
    } else {
        worktree_lifecycle::prune::run(apply, all, budget_secs, scheduled, drain_width)?
    };
    eprintln!(
        "worktree: +{:.3}s plan complete ({} rows)",
        started.elapsed().as_secs_f64(),
        report.rows.len()
    );
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        if report.rows.is_empty() {
            println!("no managed worktrees to prune");
        }
        for row in &report.rows {
            println!("{:?}\t{}\t{}", row.action, row.path, row.detail);
        }
        if let Some(resume_after) = &report.resume_after {
            println!("{resume_after}");
        }
        if !apply {
            println!("dry-run; pass --apply to perform removals");
        }
    }
    Ok(0)
}

fn lifecycle_label(managed: &ManagedWorktree) -> &'static str {
    match managed.lifecycle {
        ManagedLifecycle::Planned => "planned",
        ManagedLifecycle::Active => "active",
        ManagedLifecycle::ArchivePending => "archive_pending",
        ManagedLifecycle::Archived => "archived",
        ManagedLifecycle::NeedsRecovery => "needs_recovery",
    }
}

fn resolve_project_cwd(project: Option<&str>) -> Result<PathBuf> {
    if let Some(project) = project {
        let path = PathBuf::from(crate::paths::expand_home(project));
        if !path.is_dir() {
            bail!("project path is not a directory: {}", path.display());
        }
        return Ok(path);
    }
    std::env::current_dir().context("resolve current directory")
}

fn resolve_remove_target(target: &str) -> Result<PathBuf> {
    if let Some((tree, peer)) = target.split_once('@')
        && !peer.is_empty()
        && !tree.is_empty()
        && !target.starts_with('/')
    {
        bail!(
            "remote worktree target `{target}` names peer `{peer}`; remove it on `{peer}` with `tm run --wait --machine {peer} -- tm git worktree remove {tree}`"
        );
    }
    if let Some((peer, tree)) = target.split_once(':')
        && !peer.is_empty()
        && !tree.is_empty()
        && !target.starts_with('/')
        && !peer.contains('/')
    {
        bail!(
            "remote worktree reference `{target}` names peer `{peer}`; remove it on `{peer}` with `tm run --wait --machine {peer} -- tm git worktree remove {tree}`"
        );
    }
    let path = PathBuf::from(crate::paths::expand_home(target));
    if path.exists() {
        let canonical =
            fs::canonicalize(&path).with_context(|| format!("canonicalize {}", path.display()))?;
        if let Ok(cwd) = std::env::current_dir()
            && let Ok(service) = open_service(&cwd)
            && let Ok(Some(managed)) = service.find_managed_by_path(&canonical)
            && managed.machine_id != service.machine_id()
        {
            bail!(
                "managed worktree `{target}` resides on remote machine `{}`; remove it on `{}` with `tm run --wait --machine {} -- tm git worktree remove {target}`",
                managed.machine_id,
                managed.machine_id,
                managed.machine_id,
            );
        }
        return Ok(canonical);
    }
    let cwd = std::env::current_dir()?;
    let service = open_service(&cwd)?;
    // a slug names exactly the directory `tm git worktree add <slug>` made; a
    // suffix match would pick a co-tenant's `<project>-<other>-<slug>` tree
    let directory = worktree_lifecycle::directory_name(service.project_name(), target);
    for managed in service.list_managed()? {
        if names_remove_target(
            &managed.managed_worktree_id,
            &managed.canonical_path,
            &path.to_string_lossy(),
            &directory,
        ) {
            if managed.machine_id != service.machine_id() {
                bail!(
                    "managed worktree `{target}` resides on remote machine `{}`; remove it on `{}` with `tm run --wait --machine {} -- tm git worktree remove {target}`",
                    managed.machine_id,
                    managed.machine_id,
                    managed.machine_id,
                );
            }
            return Ok(PathBuf::from(managed.canonical_path));
        }
    }
    bail!("unknown worktree {target}")
}

fn names_remove_target(id: &str, canonical_path: &str, target: &str, directory: &str) -> bool {
    // a full path still names its record after the tree itself is gone
    id == target
        || canonical_path == target
        || Path::new(canonical_path)
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name == target || name == directory)
}

pub(crate) fn open_service(cwd: &Path) -> Result<GitOperations> {
    let machine_id = machine::this_machine_id().context("local machine identity is unavailable")?;
    let mut project = ProjectRecord::derive(cwd, Some(&machine_id));
    if let Some(root) = project.git_root.as_deref().map(Path::new) {
        match crate::git::try_primary_worktree(root) {
            Ok(Some(primary)) => {
                if let Some(name) = worktree_project_name(&primary) {
                    project.name = name;
                }
            }
            // a linked tree that kept its own directory name would miss its
            // slug's record and then try to create the tree it already is.
            Err(error) if root.join(".git").is_file() => {
                return Err(error).with_context(|| {
                    format!(
                        "cannot find the primary checkout of {}: `git worktree list` failed; run the command again",
                        root.display()
                    )
                });
            }
            Ok(None) if root.join(".git").is_file() => bail!(
                "cannot find the primary checkout of {}: `git worktree list` listed no worktree",
                root.display()
            ),
            Ok(None) | Err(_) => {}
        }
    }
    GitOperations::open(project, &machine_id, "tm-worktree")
}

/// The name managed trees carry is the primary checkout's, so a tree made
/// from inside another linked tree does not nest that tree's name. A symlink
/// beside the primary that points at it (`~/example-app` while the checkout
/// lives at `~/example-app.old-move`) is the name agents use, so it wins over the
/// directory's own. Links are read, never followed, so a dead volume link in
/// the parent cannot stall this.
fn worktree_project_name(primary: &Path) -> Option<String> {
    let parent = primary.parent()?;
    let alias = fs::read_dir(parent)
        .ok()?
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_symlink()))
        .filter(|entry| {
            fs::read_link(entry.path())
                .is_ok_and(|target| parent.join(target).components().eq(primary.components()))
        })
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .min_by_key(|name| (name.len(), name.clone()));
    alias.or_else(|| primary.file_name()?.to_str().map(str::to_string))
}

/// Where a worktree for an explicitly named branch starts. A local branch is
/// checked out as it is, fast-forwarded first when the pushed copy is strictly
/// ahead of it (a second machine's stale ref). With no local branch, a pushed
/// one is the base, so the new local branch starts from and tracks it. A
/// name that exists nowhere starts from the caller's base (`fallback_base`,
/// or the usual fetched base when none was passed). A caller that passed a
/// base has said where the tree starts, so the pushed copy is read from the
/// remote-tracking ref already here and nothing waits on the remote.
fn resolve_named_branch(
    cwd: &Path,
    name: &str,
    fallback_base: Option<&str>,
) -> Result<(Option<String>, bool)> {
    let timeout = crate::git_operations::worktree_fetch_timeout();
    let fetched = fallback_base.is_some() || fetch_ok(cwd, name, timeout);
    let rev = |spec: &str| {
        crate::git_operations::run_git_with_timeout(
            cwd,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{spec}^{{commit}}"),
            ],
            timeout,
        )
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
    };
    // an explicitly pinned base (anything but HEAD, which the spawn path uses
    // to mean "no pin") must win or refuse: reopening this name's existing
    // tip instead built a stale tree with rc 0 and no warning. a tip already
    // at the pinned commit reopens the identical tree below, so only a
    // differing tip refuses. with a pinned base nothing waits on the remote,
    // so the pushed copy is read from the tracking ref already here.
    if let Some(pinned) = fallback_base.filter(|base| *base != "HEAD") {
        let oid = rev(pinned).with_context(|| {
            format!("--base {pinned} does not resolve to a commit in this checkout; fetch it first")
        })?;
        if let Some(tip) = rev(&format!("refs/heads/{name}")).filter(|tip| *tip != oid) {
            bail!(
                "branch {name} already exists at {tip}, so --base {pinned} would be ignored: pass --branch to start a fresh branch from that base, or delete the existing branch first"
            );
        }
        if fetched
            && let Some(tip) = rev(&format!("refs/remotes/origin/{name}")).filter(|tip| *tip != oid)
        {
            bail!(
                "branch {name} already exists on origin at {tip}, so --base {pinned} would be ignored: pass --branch to start a fresh branch from that base"
            );
        }
    }
    let remote = if fetched {
        rev(&format!("refs/remotes/origin/{name}"))
    } else {
        None
    };
    let checked_out = crate::git_operations::run_git_with_timeout(
        cwd,
        &["worktree", "list", "--porcelain"],
        timeout,
    )
    .ok()
    .and_then(|output| {
        String::from_utf8_lossy(&output.stdout)
            .split("\n\n")
            .find(|entry| {
                entry
                    .lines()
                    .any(|line| line == format!("branch refs/heads/{name}"))
            })
            .and_then(|entry| {
                entry
                    .lines()
                    .next()?
                    .strip_prefix("worktree ")
                    .map(str::to_string)
            })
    });
    if let Some(path) = checked_out {
        bail!(
            "branch {name} is already checked out at {path}; work there or pick another --branch"
        );
    }
    let Some(local) = rev(&format!("refs/heads/{name}")) else {
        return match remote {
            Some(_) => Ok((Some(format!("origin/{name}")), false)),
            None => Ok((Some(resolve_base(cwd, fallback_base)?), false)),
        };
    };
    if let Some(remote) = remote.filter(|remote| *remote != local) {
        let behind = crate::git_operations::run_git_with_timeout(
            cwd,
            &["merge-base", "--is-ancestor", &local, &remote],
            timeout,
        )
        .is_ok_and(|output| output.status.success());
        if behind {
            // the expected old value makes this refuse if the ref moved since
            let _ = crate::git_operations::run_git_with_timeout(
                cwd,
                &["update-ref", &format!("refs/heads/{name}"), &remote, &local],
                timeout,
            );
        } else {
            eprintln!(
                "worktree: local {name} has diverged from origin/{name}; opening the local branch"
            );
        }
    }
    Ok((None, true))
}

fn resolve_base(cwd: &Path, base: Option<&str>) -> Result<String> {
    match base {
        Some("HEAD") => Ok("HEAD".into()),
        Some(value) => Ok(value.to_string()),
        None => {
            let branch = crate::config::Config::load_for_cwd(cwd)
                .context("load worktree base branch")?
                .worktree
                .base_branch;
            if crate::git::origin_url(cwd).is_none() {
                return Ok(branch.unwrap_or_else(|| "HEAD".into()));
            }
            let branch = branch.as_deref().unwrap_or("main");
            // A stalled fetch hung `tm git worktree add` silently for an hour with
            // no tree created. Bound it, announce it, and fail fast.
            let timeout = crate::git_operations::worktree_fetch_timeout();
            worktree_lifecycle::phase(&format!("fetching origin/{branch} for the worktree base"));
            eprintln!(
                "worktree: fetching origin/{branch} for base (timeout {}s)...",
                timeout.as_secs()
            );
            match fetch_branch_base_or_reason(cwd, branch, timeout)? {
                Ok(base) => Ok(base),
                // the cause is the point: a fetch that timed out on a slow
                // volume and one that git refused call for different fixes.
                Err(reason) => bail!(
                    "could not fetch origin/{branch}: {reason}; inspect the remote with `git ls-remote origin refs/heads/{branch}` in this checkout"
                ),
            }
        }
    }
}

/// restrict negotiation and connectivity to upstream branch history. main
/// gives the first fetch of a new branch a common ancestor.
pub(crate) fn base_fetch_scope(cwd: &Path, branch: &str) -> Vec<String> {
    let tracking = format!("refs/remotes/origin/{branch}");
    let anchor = std::iter::once(tracking.as_str())
        .chain((branch != "main").then_some("refs/remotes/origin/main"))
        .find_map(|reference| {
            resolve_commit_oid(cwd, reference)
                .ok()
                .map(|oid| (reference, oid))
        });
    let mut args = Vec::new();
    if let Some((reference, _)) = &anchor {
        args.extend([
            "-c".into(),
            "fetch.hideRefs=refs/".into(),
            "-c".into(),
            "fetch.hideRefs=HEAD".into(),
            "-c".into(),
            format!("fetch.hideRefs=!{reference}"),
        ]);
    }
    args.extend([
        "fetch".into(),
        "--no-tags".into(),
        "--no-write-fetch-head".into(),
        "--no-recurse-submodules".into(),
        "--no-auto-maintenance".into(),
        "--no-write-commit-graph".into(),
    ]);
    if let Some((_, oid)) = anchor {
        args.push(format!("--negotiation-tip={oid}"));
    }
    args
}

/// the fetched base, or why the fetch gave none.
fn fetch_branch_base_or_reason(
    cwd: &Path,
    branch: &str,
    timeout: std::time::Duration,
) -> Result<std::result::Result<String, String>> {
    let fetched_ref = format!("refs/team-machine/worktree-bases/{}", new_request_id());
    let refspec = format!("refs/heads/{branch}:{fetched_ref}");
    // each request owns its fetched ref. neither another fetch nor a tracking-ref
    // update can substitute its base; leave shared tracking and fetch_head alone.
    let mut args = base_fetch_scope(cwd, branch);
    args.extend(["--quiet", "--refmap=", "origin", &refspec].map(String::from));
    let fetched = crate::git_operations::run_git_with_timeout(
        cwd,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
        timeout,
    );
    let base = match fetched {
        Ok(output) if output.status.success() => resolve_commit_oid(cwd, &fetched_ref).map(Ok),
        Ok(output) => Ok(Err(format!(
            "git fetch exited {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))),
        Err(error) => Ok(Err(format!("{error:#}"))),
    };
    // clean up even when fetch or resolution failed, including a timed-out fetch
    // that committed its ref before its process returned. the base is already
    // resolved, so a stalled volume must not fail the launch over a leftover
    // request-unique ref: warn and leave it (t-mvqyqzk9-1sog0).
    match crate::git_operations::run_git_with_timeout(
        cwd,
        &["update-ref", "-d", &fetched_ref],
        std::time::Duration::from_secs(10),
    ) {
        Ok(removed) if removed.status.success() => {}
        Ok(removed) => eprintln!(
            "worktree: left fetched base {fetched_ref}: {}",
            String::from_utf8_lossy(&removed.stderr).trim()
        ),
        Err(error) => eprintln!("worktree: left fetched base {fetched_ref}: {error:#}"),
    }
    base
}

fn resolve_commit_oid(cwd: &Path, spec: &str) -> Result<String> {
    let output = crate::git_operations::run_git_with_timeout(
        cwd,
        &[
            "--no-lazy-fetch",
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{spec}^{{commit}}"),
        ],
        std::time::Duration::from_secs(10),
    )?;
    if !output.status.success() {
        bail!("could not resolve commit {spec}");
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(sha)
    } else {
        bail!("invalid commit sha {sha}");
    }
}

fn fetch_ok(cwd: &Path, branch: &str, timeout: std::time::Duration) -> bool {
    let mut args = base_fetch_scope(cwd, branch);
    args.extend([
        "--quiet".into(),
        "origin".into(),
        format!("refs/heads/{branch}"),
    ]);
    match crate::git_operations::run_git_with_timeout(
        cwd,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
        timeout,
    ) {
        Ok(output) => output.status.success(),
        Err(error) => {
            eprintln!("worktree: fetch origin/{branch} failed: {error:#}");
            false
        }
    }
}

/// the agent a worktree command acts for. `tm exec` on the tree's machine runs
/// as a shell child of the agent that asked, and remote peer-exec and detached
/// waits forward TM_WAIT_SESSION for attribution without presenting incomplete
/// credentials. a tree added from there still belongs to that agent: with no
/// owner recorded the sweep archives it once it has been idle past the clean
/// grace, between the agent's jobs (t-mvgt4ks4-3i0).
fn acting_session() -> Option<String> {
    crate::authorization::current_session().or_else(|| {
        std::env::var("TM_WAIT_SESSION")
            .ok()
            .filter(|session| !session.is_empty())
    })
}

/// the session that owns a tree created by `current`. a `tm exec` or shell
/// helper runs one command for the agent that sent it, so that agent owns
/// what the command creates and the tree outlives the command.
pub(crate) fn tree_owner(current: &str) -> String {
    crate::session::load_record(current)
        .ok()
        .and_then(|record| owner_of(current, &record))
        .unwrap_or_else(|| current.to_string())
}

fn owner_of(current: &str, record: &crate::session::SessionRecord) -> Option<String> {
    (!record.harness.has_conversation_turns())
        .then(|| record.parent_id.clone())
        .flatten()
        .filter(|parent| parent != current)
}

#[cfg(test)]
mod owner_tests {
    use super::names_remove_target;
    use crate::worktree_lifecycle;

    #[test]
    fn a_remove_slug_never_names_a_co_tenant_tree_sharing_its_suffix() {
        let directory = worktree_lifecycle::directory_name("example-app", "swift-dispatch-land");
        let theirs = "/Users/alex/.worktrees/example-app-demo-app-swift-dispatch-land";
        let mine = "/Users/alex/.worktrees/example-app-swift-dispatch-land";
        assert!(!names_remove_target(
            "wt-theirs",
            theirs,
            "swift-dispatch-land",
            &directory
        ));
        assert!(names_remove_target(
            "wt-mine",
            mine,
            "swift-dispatch-land",
            &directory
        ));
        assert!(names_remove_target(
            "wt-mine",
            mine,
            "example-app-swift-dispatch-land",
            &directory
        ));
        assert!(names_remove_target(
            "wt-theirs",
            theirs,
            "wt-theirs",
            &directory
        ));
        // a full path names only its own record, even once its tree is gone
        let by_path = worktree_lifecycle::directory_name("example-app", mine);
        assert!(names_remove_target("wt-mine", mine, mine, &by_path));
        assert!(!names_remove_target("wt-theirs", theirs, mine, &by_path));
    }

    #[test]
    fn resolve_base_keeps_fetched_oid_when_shared_tracking_moves() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let upstream = root.path().join("upstream");
        let downstream = root.path().join("downstream");
        std::fs::create_dir(&upstream).unwrap();
        let git = |cwd: &std::path::Path, args: &[&str]| {
            let output = tm_machine::git::command("git")
                .current_dir(cwd)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        };
        git(&upstream, &["init", "-b", "main"]);
        git(&upstream, &["config", "user.email", "test@example.com"]);
        git(&upstream, &["config", "user.name", "Test"]);
        git(&upstream, &["config", "commit.gpgsign", "false"]);
        git(
            &upstream,
            &["commit", "--allow-empty", "-m", "published first"],
        );
        git(
            root.path(),
            &[
                "clone",
                upstream.to_str().unwrap(),
                downstream.to_str().unwrap(),
            ],
        );
        git(&downstream, &["config", "user.email", "test@example.com"]);
        git(&downstream, &["config", "user.name", "Test"]);
        git(&downstream, &["config", "commit.gpgsign", "false"]);
        git(
            &downstream,
            &["commit", "--allow-empty", "-m", "unpublished"],
        );
        let unpublished = git(&downstream, &["rev-parse", "HEAD"]);
        git(
            &upstream,
            &["commit", "--allow-empty", "-m", "published second"],
        );
        let published = git(&upstream, &["rev-parse", "HEAD"]);
        assert_ne!(unpublished, published);

        let hooks = downstream.join(".git/hooks");
        git(
            &downstream,
            &["config", "core.hooksPath", hooks.to_str().unwrap()],
        );
        let hook = hooks.join("reference-transaction");
        // a co-tenant changes only shared tracking after this fetch commits its refs.
        std::fs::write(
            &hook,
            format!(
                r#"#!/bin/sh
[ "$1" = committed ] || exit 0
while read old new ref; do
case "$ref" in
refs/remotes/origin/main|refs/team-machine/worktree-bases/*)
printf '%s\n' "$ref" >> .git/rsi-fetch-hook
git -c core.hooksPath=/dev/null update-ref refs/remotes/origin/main {unpublished} || exit $?
;;
esac
done
"#
            ),
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let fetch_head = downstream.join(".git/FETCH_HEAD");
        std::fs::write(&fetch_head, "another caller's fetch receipt\n").unwrap();

        let chosen = super::resolve_base(&downstream, None).unwrap();
        assert_eq!(
            chosen, published,
            "shared tracking must not substitute an unpublished base"
        );
        assert_eq!(
            git(&downstream, &["rev-parse", "refs/remotes/origin/main"]),
            unpublished
        );
        assert_eq!(git(&downstream, &["rev-parse", "HEAD"]), unpublished);
        assert!(
            !std::fs::read_to_string(downstream.join(".git/rsi-fetch-hook"))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            std::fs::read_to_string(&fetch_head).unwrap(),
            "another caller's fetch receipt\n"
        );
        assert!(
            super::fetch_branch_base_or_reason(
                &downstream,
                "absent",
                std::time::Duration::from_secs(10)
            )
            .unwrap()
            .is_err()
        );
        assert!(
            git(
                &downstream,
                &[
                    "for-each-ref",
                    "--format=%(refname)",
                    "refs/team-machine/worktree-bases/"
                ]
            )
            .is_empty()
        );
    }

    #[test]
    fn explicit_base_refuses_a_diverged_default_branch() {
        use std::path::Path;

        let root = tempfile::tempdir().unwrap();
        let upstream = root.path().join("upstream");
        let downstream = root.path().join("downstream");
        std::fs::create_dir(&upstream).unwrap();
        let git = |cwd: &Path, args: &[&str]| {
            let output = tm_machine::git::command("git")
                .current_dir(cwd)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        };
        git(&upstream, &["init", "-b", "main"]);
        git(&upstream, &["config", "user.email", "test@example.com"]);
        git(&upstream, &["config", "user.name", "Test"]);
        git(&upstream, &["config", "commit.gpgsign", "false"]);
        std::fs::write(upstream.join("file.txt"), "first\n").unwrap();
        git(&upstream, &["add", "file.txt"]);
        git(&upstream, &["commit", "-m", "first"]);
        let stale = git(&upstream, &["rev-parse", "HEAD"]);
        git(
            root.path(),
            &[
                "clone",
                upstream.to_str().unwrap(),
                downstream.to_str().unwrap(),
            ],
        );
        // origin/main advances past the leftover branch tip, like the report.
        std::fs::write(upstream.join("file.txt"), "second\n").unwrap();
        git(&upstream, &["commit", "-am", "second"]);
        let pinned = git(&upstream, &["rev-parse", "HEAD"]);
        assert_ne!(stale, pinned);
        git(&downstream, &["fetch", "origin"]);
        // a retired tree left its default branch behind at the stale tip.
        git(&downstream, &["branch", "tm/stale", &stale]);
        git(&downstream, &["branch", "tm/exact", &pinned]);

        // a diverged local branch must refuse, not silently build its tip.
        assert!(super::resolve_named_branch(&downstream, "tm/stale", Some(&pinned)).is_err());
        // an unresolvable base must refuse too, not open the branch instead.
        assert!(super::resolve_named_branch(&downstream, "tm/stale", Some("deadbeef")).is_err());
        // a branch already at the pinned tip reopens the identical tree.
        let (base, existing) =
            super::resolve_named_branch(&downstream, "tm/exact", Some(&pinned)).unwrap();
        assert!(existing, "matching tip must reopen, got base {base:?}");
        assert!(base.is_none());
        // a fresh name starts from the pinned base.
        let (base, existing) =
            super::resolve_named_branch(&downstream, "tm/fresh", Some(&pinned)).unwrap();
        assert!(!existing);
        assert_eq!(base.as_deref(), Some(pinned.as_str()));

        // a pushed branch at another tip must refuse as well.
        git(&upstream, &["branch", "tm/pushed", &stale]);
        git(&upstream, &["branch", "tm/pushed-exact", &pinned]);
        git(&downstream, &["fetch", "origin"]);
        assert!(super::resolve_named_branch(&downstream, "tm/pushed", Some(&pinned)).is_err());
        let (base, existing) =
            super::resolve_named_branch(&downstream, "tm/pushed-exact", Some(&pinned)).unwrap();
        assert!(!existing);
        assert_eq!(base.as_deref(), Some("origin/tm/pushed-exact"));

        // the spawn path (HEAD) and the default base keep reopening.
        let (_, existing) =
            super::resolve_named_branch(&downstream, "tm/stale", Some("HEAD")).unwrap();
        assert!(existing, "HEAD must keep reopening the branch");
        let (_, existing) = super::resolve_named_branch(&downstream, "tm/stale", None).unwrap();
        assert!(existing, "default base must keep reopening the branch");
    }
}
