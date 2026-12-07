use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

pub(crate) const ENV: &str = "TM_EXECUTION_TARGET";
pub(crate) fn is_explicit(request: &crate::commands::spawn::SpawnRequest) -> bool {
    request
        .execution_target
        .as_deref()
        .is_some_and(|id| id != "local")
}

pub(crate) fn unattached_managed_tree(cwd: &Path) -> bool {
    let Some(root) = crate::git::toplevel(cwd) else {
        return false;
    };
    let Ok(managed) = crate::worktree_lifecycle::active_managed_root(&root) else {
        return false;
    };
    let creator = managed
        .creator_session
        .as_deref()
        .map(|holder| {
            holder
                .split_once('@')
                .map_or(holder, |(session, _)| session)
        })
        .filter(|id| {
            !managed.attached_sessions.iter().any(|holder| {
                holder
                    .split_once('@')
                    .map_or(holder.as_str(), |(session, _)| session)
                    == *id
            })
        });
    matches!(tree_in_use(&root, creator), Ok(holders) if !holders.in_use)
        && matches!(session_works_in(&root, None), Ok(false))
}

// the repository name a target's adapter keys on: its primary checkout's directory.
pub(crate) fn repo_name(cwd: &std::path::Path) -> Option<String> {
    let output = Command::new("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .current_dir(cwd)
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let common = PathBuf::from(String::from_utf8(output.stdout).ok()?.trim());
    Some(common.parent()?.file_name()?.to_string_lossy().into_owned())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Binding {
    pub id: String,
    #[schema(value_type = String)]
    pub adapter: PathBuf,
    pub config: serde_json::Value,
    pub state: serde_json::Value,
}

impl Binding {
    pub(crate) fn from_env() -> Result<Option<Self>> {
        std::env::var(ENV)
            .ok()
            .map(|raw| serde_json::from_str(&raw))
            .transpose()
            .context("decode execution target binding")
    }
}

pub(crate) fn shell_hook(
    binding: Option<&Binding>,
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
) -> Option<PathBuf> {
    binding
        .map(|target| target.adapter.clone())
        .or_else(|| snapshot.engine.as_ref()?.value.execution.shell_hook_path())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CatalogEntry {
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

pub(crate) fn sample_capacity(
    id: String,
    target: crate::config_engine::ExecutionTarget,
) -> crate::fleet_state::TargetObservation {
    use crate::fleet_state::{TargetHealth, TargetHost, TargetObservation};
    let hosts = (|| {
        let binding = Binding {
            id,
            adapter: crate::config_engine::WindowsSettings::resolve_dispatcher(&target.adapter),
            config: target.config,
            state: serde_json::Value::Null,
        };
        let mut command = Command::new(&binding.adapter);
        command
            .args(["offer", "--json"])
            .env(ENV, serde_json::to_string(&binding).ok()?)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let output =
            crate::session_resources::run_command_with_timeout(command, Duration::from_secs(3))
                .ok()?;
        if !output.status.success() {
            return None;
        }
        serde_json::from_slice::<Vec<TargetHost>>(&output.stdout).ok()
    })();
    let health = match hosts.as_ref() {
        Some(hosts) if hosts.iter().any(|host| host.capacity.is_some()) => TargetHealth::Reachable,
        Some(_) => TargetHealth::Unavailable,
        None => TargetHealth::Unknown,
    };
    TargetObservation {
        label: target.label,
        health,
        hosts,
    }
}

/// an adapter that lets sessions share a workspace keeps this record at the workspace root for
/// as long as the workspace exists. the engine reads which target holds it and its state, and
/// treats live sessions working under that root or holding a registered attachment as users.
const TREE_RECORD: &str = ".tm-execution.json";

#[derive(Deserialize)]
struct TreeRecord {
    target: String,
    #[serde(default)]
    state: Option<String>,
    move_sync: Option<serde::de::IgnoredAny>,
    // records written before states existed
    #[serde(default)]
    finishing: bool,
    #[serde(default)]
    binding: Option<serde_json::Value>,
}

struct Tree {
    root: PathBuf,
    target: String,
    live: bool,
    parked: bool,
    finished: bool,
    local: bool,
    move_pending: bool,
    binding: Option<Binding>,
}

fn tree_of(dir: &Path) -> Option<Tree> {
    let root = dir
        .ancestors()
        .find(|path| path.join(TREE_RECORD).is_file())?;
    let record: TreeRecord =
        serde_json::from_slice(&std::fs::read(root.join(TREE_RECORD)).ok()?).ok()?;
    let state = record.state.unwrap_or_else(|| {
        if record.finishing {
            "finishing"
        } else {
            "live"
        }
        .to_string()
    });
    let binding = record
        .binding
        .and_then(|value| serde_json::from_value::<Binding>(value).ok());
    Some(Tree {
        root: root.to_path_buf(),
        target: record.target,
        live: state == "live",
        parked: state == "parked",
        finished: state == "finished" || state == "local",
        local: state == "local",
        move_pending: record.move_sync.is_some(),
        binding,
    })
}

pub(crate) fn shared_target(dir: &Path) -> Option<String> {
    // a launch into a parked tree prepares it, which resumes its sync.
    tree_of(dir)
        .filter(|tree| tree.live || tree.parked)
        .map(|tree| tree.target)
}

pub(crate) fn ensure_worktree_released(root: &Path) -> Result<()> {
    // a parked host copy has ended its sync into this tree; the builder sweep retires it later.
    if let Some(tree) =
        tree_of(root).filter(|tree| tree.root == root && !tree.finished && !tree.parked)
    {
        bail!(
            "execution target {} still holds its host workspace",
            tree.target
        );
    }
    Ok(())
}

/// launches into a tree hold this from preparation until their session is live, and finish
/// holds it while it decides, so a finish always sees every session that will use the tree.
fn lock_tree(root: &Path) -> Result<std::fs::File> {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(crate::paths::session_locks_dir()?.join(format!(
            "execution-target-{}.lock",
            crate::federation::sha256_hex(root.as_os_str().as_encoded_bytes())
        )))?;
    lock.lock().context("lock execution workspace")?;
    Ok(lock)
}

/// whether another session uses the tree through its cwd or a registered hold.
fn tree_in_use(
    root: &Path,
    except: Option<&str>,
) -> Result<crate::worktree_lifecycle::WorktreeHolders> {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut holders = crate::worktree_lifecycle::registered_holders(&root, except)?;
    if holders.in_use {
        return Ok(holders);
    }
    holders.in_use = session_works_in(&root, except)?;
    Ok(holders)
}

/// whether a live session other than `except` has its cwd in the tree: only such a session runs
/// its shell through the tree's host and needs its sync.
fn session_works_in(root: &Path, except: Option<&str>) -> Result<bool> {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    Ok(
        crate::session::list_stored_live_records(crate::session::ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        })?
        .into_iter()
        .any(|other| {
            Some(other.id.as_str()) != except
                && (other.finished_at_ms.is_none() || other.finish_grace_ms != Some(0))
                && std::fs::canonicalize(&other.cwd)
                    .unwrap_or_else(|_| PathBuf::from(&other.cwd))
                    .starts_with(&root)
                && crate::session::is_record_live_fresh(&other)
        }),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prepared {
    cwd: PathBuf,
    state: serde_json::Value,
    #[serde(default)]
    cleanup_on_failure: bool,
}

pub(crate) fn prepare(
    request: &mut crate::commands::spawn::SpawnRequest,
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
) -> Result<Option<LaunchGuard>> {
    request.env.remove(ENV);
    let mut tree_lock = launch_existing_root(request)
        .map(|root| lock_tree(&root).map(|lock| (root, lock)))
        .transpose()?;
    let has_shell_hook = crate::pty::supports_execution_shell_hook(&request.command);
    if request.execution_target.as_deref() == Some("local") {
        if has_shell_hook
            && let Some((root, _)) = &tree_lock
            && let Some(tree) = tree_of(root).filter(|tree| !tree.local)
        {
            bail!(
                "workspace {} uses execution target {}; use a separate worktree for a local shell",
                root.display(),
                tree.target
            );
        }
        request.execution_target = None;
        return Ok(local_launch_guard(tree_lock));
    }
    if request.execution_target.is_none()
        && request.in_place
        && has_shell_hook
        && let Some(target) = request.cwd.as_deref().and_then(shared_target)
    {
        request.execution_target = Some(target);
    }
    let Some(id) = request.execution_target.as_deref() else {
        return Ok(local_launch_guard(tree_lock.take()));
    };
    // a target binds its whole tree, moving the shell of every session working there.
    let bound_root = tree_lock
        .as_ref()
        .map(|(root, _)| root.clone())
        .or_else(|| {
            (request.in_place && request.worktree.is_none())
                .then(|| request.cwd.as_deref().and_then(crate::git::toplevel))
                .flatten()
        });
    if let Some(root) = bound_root
        && shared_target(&root).is_none()
        && session_works_in(&root, None)?
    {
        bail!(
            "execution target `{id}` would move the shell of every session working in {} to that host; launch the worker in its own tree with --worktree <slug>",
            root.display()
        );
    }
    let target = snapshot
        .engine
        .as_ref()
        .and_then(|engine| engine.value.execution_targets.get(id))
        .with_context(|| format!("unknown execution target `{id}`"))?;
    if !has_shell_hook {
        bail!("execution target `{id}` requires a runner with a shell hook");
    }
    // keep the deploy's selection path, not the generation it resolves to, so a
    // live session's shell hook runs each later adapter deploy.
    let adapter = crate::config_engine::WindowsSettings::resolve_dispatcher(&target.adapter);
    if !adapter.is_file() {
        bail!(
            "execution target `{id}` adapter {} is missing",
            adapter.display()
        );
    }
    let mut binding = Binding {
        id: id.to_string(),
        adapter,
        config: target.config.clone(),
        state: serde_json::Value::Null,
    };
    let cwd = request
        .cwd
        .as_ref()
        .context("execution target requires a working directory")?;
    let input = serde_json::json!({"cwd": cwd, "slug": request.slug, "worktree": request.worktree, "in_place": request.in_place});
    let run = || -> Result<Prepared> {
        let mut child = Command::new(&binding.adapter)
            .arg("prepare")
            .current_dir(cwd)
            .env(ENV, serde_json::to_string(&binding)?)
            .env("TM_EXECUTION_REQUEST", serde_json::to_string(&input)?)
            .env("TM_EXECUTION_PREPARE_BACKGROUND", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("prepare execution target")?;
        // the adapter names each slow step on stderr; relaying them as phases is what lets a
        // stalled launch report where it stopped.
        let stderr = child.stderr.take().context("execution target stderr")?;
        let reader = std::thread::spawn(move || {
            let mut lines = Vec::new();
            for line in
                std::io::BufRead::lines(std::io::BufReader::new(stderr)).map_while(|line| line.ok())
            {
                if !line.trim().is_empty() {
                    crate::worktree_lifecycle::phase(line.trim_start_matches("[remote-shell] "));
                    lines.push(line);
                }
            }
            lines
        });
        let output = child
            .wait_with_output()
            .context("prepare execution target")?;
        let lines = reader.join().unwrap_or_default();
        if !output.status.success() {
            // the launch record is the only place a refused launch is read, so it carries the adapter's own reason
            bail!(
                "execution target `{id}` preparation failed ({}):\n{}",
                output.status,
                lines[lines.len().saturating_sub(40)..].join("\n")
            );
        }
        let prepared: Prepared = serde_json::from_slice(&output.stdout)
            .context("decode execution target preparation")?;
        if !prepared.cwd.is_absolute() || !prepared.cwd.is_dir() {
            bail!("execution target must return an existing absolute cwd");
        }
        Ok(prepared)
    };
    let root = |prepared: &Prepared| {
        tree_of(&prepared.cwd).map_or_else(|| prepared.cwd.clone(), |tree| tree.root)
    };
    let mut prepared = run()?;
    let mut tree = root(&prepared);
    let mut lock = match tree_lock.take() {
        Some((root, lock)) if root == tree => lock,
        Some((_, lock)) => {
            drop(lock);
            lock_tree(&tree)?
        }
        None => lock_tree(&tree)?,
    };
    // a finish that ran between the adapter's answer and this lock ended the tree's remote side;
    // preparing again under the lock rebuilds it.
    if tree_of(&prepared.cwd).is_some_and(|tree| !tree.live) {
        prepared = run()?;
        if root(&prepared) != tree {
            tree = root(&prepared);
            lock = lock_tree(&tree)?;
        }
    }
    let guard = LaunchGuard {
        binding: Some(Binding {
            state: prepared.state.clone(),
            ..binding.clone()
        }),
        tree,
        armed: prepared.cleanup_on_failure,
        lock: Some(lock),
    };
    binding.state = prepared.state;
    request.cwd = Some(prepared.cwd);
    request.worktree = None;
    request.in_place = true;
    request
        .env
        .insert(ENV.to_string(), serde_json::to_string(&binding)?);
    Ok(Some(guard))
}

fn launch_existing_root(request: &crate::commands::spawn::SpawnRequest) -> Option<PathBuf> {
    let cwd = request.cwd.as_deref()?;
    if let Some(slug) = crate::commands::spawn::effective_worktree_slug(request, cwd).ok()? {
        let service = crate::commands::worktree::open_service(cwd).ok()?;
        return crate::commands::worktree::live_managed_for_slug(&service, &slug)
            .ok()?
            .map(|managed| PathBuf::from(managed.canonical_path));
    }
    if let Some(tree) = tree_of(cwd) {
        return Some(tree.root);
    }
    let root = crate::git::toplevel(cwd)?;
    crate::worktree_lifecycle::active_managed_root(&root).ok()?;
    Some(root)
}

fn local_launch_guard(tree_lock: Option<(PathBuf, std::fs::File)>) -> Option<LaunchGuard> {
    tree_lock.map(|(tree, lock)| LaunchGuard {
        binding: None,
        tree,
        armed: false,
        lock: Some(lock),
    })
}

pub(crate) struct LaunchGuard {
    binding: Option<Binding>,
    tree: PathBuf,
    armed: bool,
    lock: Option<std::fs::File>,
}

impl LaunchGuard {
    /// the launched session is live, so it now counts as a user of the tree.
    pub(crate) fn disarm(&mut self) {
        self.armed = false;
        self.lock = None;
    }
}

impl Drop for LaunchGuard {
    fn drop(&mut self) {
        // a session that joined the tree while this launch failed keeps it; an unreadable census keeps it too.
        if self.armed
            && let Some(binding) = &self.binding
            && let Ok(holders) = tree_in_use(&self.tree, None)
            && !holders.in_use
            && let Err(error) = invoke(binding, &self.tree, "abort")
        {
            eprintln!("execution target cleanup: {error:#}");
        }
    }
}

const SWEEP_ADAPTER_TIMEOUT: Duration = Duration::from_secs(60);
const INVOKE_ADAPTER_TIMEOUT: Duration = Duration::from_secs(300);
const HOOK_ADAPTER_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Deserialize)]
struct HookOutput {
    #[serde(rename = "hookSpecificOutput")]
    hook_specific_output: Option<HookSpecificOutput>,
}

#[derive(Deserialize)]
struct HookSpecificOutput {
    #[serde(rename = "localExecution")]
    local_execution: Option<bool>,
    #[serde(rename = "permissionDecision")]
    permission_decision: Option<String>,
    #[serde(rename = "permissionDecisionReason")]
    permission_decision_reason: Option<String>,
    #[serde(rename = "updatedInput")]
    updated_input: Option<HookUpdatedInput>,
}

#[derive(Deserialize)]
struct HookUpdatedInput {
    command: Option<String>,
}

fn active_binding_for_cwd(cwd: &Path) -> Result<Option<Binding>> {
    if std::env::var_os("TM_REMOTE_SHELL").is_some_and(|value| value == "off") {
        return Ok(None);
    }
    let Some(tree) = tree_of(cwd) else {
        return Ok(None);
    };
    if tree.local {
        return Ok(None);
    }
    let from_env = std::env::var(ENV)
        .ok()
        .and_then(|raw| serde_json::from_str::<Binding>(&raw).ok())
        .filter(|binding| binding.id == tree.target)
        .map(|binding| current_binding(&binding, &tree.root));
    let from_session = || {
        crate::authorization::current_session()
            .and_then(|id| crate::session::load_record(&id).ok())
            .and_then(|record| record.execution_target)
            .filter(|binding| binding.id == tree.target)
            .map(|binding| current_binding(&binding, &tree.root))
    };
    let binding = from_env
        .or_else(from_session)
        .or_else(|| configured_binding(&tree.target, &tree.root))
        .or_else(|| {
            tree.binding
                .as_ref()
                .map(|binding| current_binding(binding, &tree.root))
        })
        .with_context(|| {
            format!(
                "cannot resolve execution target `{}` for synced workspace {}; set TM_REMOTE_SHELL=off to run on this machine",
                tree.target,
                tree.root.display()
            )
        })?;
    if !binding.adapter.is_file() {
        bail!(
            "execution target `{}` adapter {} is missing for synced workspace {}; set TM_REMOTE_SHELL=off to run on this machine",
            binding.id,
            binding.adapter.display(),
            tree.root.display()
        );
    }
    Ok(Some(binding))
}

/// route a shell command through the workspace's execution target hook, so
/// commands launched outside the harness shell tool (such as `tm wait --exec`
/// and `tm wait --pid`) keep the same host placement and refusal rules.
pub(crate) fn route_shell_command(
    cwd: &Path,
    command: &str,
    local: bool,
) -> Result<Option<String>> {
    let Some(binding) = active_binding_for_cwd(cwd)? else {
        return Ok(None);
    };
    let payload = serde_json::to_vec(&serde_json::json!({
        "tool_name": "Bash",
        "execution_target_local": local,
        "cwd": cwd,
        "tool_input": { "command": command },
    }))?;
    let mut cmd = Command::new(&binding.adapter);
    cmd.arg("hook")
        .current_dir(cwd)
        .env(ENV, serde_json::to_string(&binding)?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, deadline) =
        crate::session_resources::spawn_with_kill_deadline(&mut cmd, HOOK_ADAPTER_TIMEOUT)
            .with_context(|| format!("execution target {} hook", binding.id))?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(&payload);
    }
    let output = child
        .wait_with_output()
        .with_context(|| format!("execution target {} hook", binding.id))?;
    if deadline.disarm() {
        bail!(
            "execution target {} hook timed out after {}s",
            binding.id,
            HOOK_ADAPTER_TIMEOUT.as_secs()
        );
    }
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "execution target {} hook exited {}: {}",
            binding.id,
            output.status,
            stderr.trim()
        );
    }
    let stdout = String::from_utf8(output.stdout)
        .with_context(|| format!("decode execution target {} hook output", binding.id))?;
    if stdout.trim().is_empty() {
        return Ok(None);
    }
    let parsed: HookOutput = serde_json::from_str(&stdout)
        .with_context(|| format!("parse execution target {} hook output", binding.id))?;
    let Some(specific) = parsed.hook_specific_output else {
        return Ok(None);
    };
    if specific.permission_decision.as_deref() == Some("deny") {
        bail!(
            "{}",
            specific
                .permission_decision_reason
                .as_deref()
                .unwrap_or("execution target denied command")
        );
    }
    if local && !specific.local_execution.unwrap_or(false) {
        return Ok(None);
    }
    Ok(specific
        .updated_input
        .and_then(|input| input.command)
        .filter(|rewritten| rewritten != command))
}

fn invoke(binding: &Binding, cwd: &Path, phase: &str) -> Result<()> {
    invoke_workspace(binding, cwd, phase, None)
}

fn invoke_workspace(
    binding: &Binding,
    cwd: &Path,
    phase: &str,
    transfer: Option<&str>,
) -> Result<()> {
    let output = invoke_output(binding, cwd, phase, |command| {
        if let Some(transfer) = transfer {
            command.env("TM_EXECUTION_MOVE", transfer);
        }
    })?;
    let status = output.status;
    if !status.success() {
        bail!("execution target {} {phase} exited {status}", binding.id);
    }
    Ok(())
}

fn invoke_output(
    binding: &Binding,
    cwd: &Path,
    phase: &str,
    configure: impl FnOnce(&mut Command),
) -> Result<Output> {
    let mut command = Command::new(&binding.adapter);
    command
        .arg(phase)
        .current_dir(cwd)
        .env(ENV, serde_json::to_string(binding)?)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    configure(&mut command);
    let (child, deadline) =
        crate::session_resources::spawn_with_kill_deadline(&mut command, INVOKE_ADAPTER_TIMEOUT)
            .with_context(|| format!("execution target {} {phase}", binding.id))?;
    let output = child
        .wait_with_output()
        .with_context(|| format!("execution target {} {phase}", binding.id))?;
    if deadline.disarm() {
        bail!(
            "execution target {} {phase} timed out after {}s",
            binding.id,
            INVOKE_ADAPTER_TIMEOUT.as_secs()
        );
    }
    Ok(output)
}

fn current_binding(binding: &Binding, cwd: &std::path::Path) -> Binding {
    let adapter = crate::config_engine::runtime_snapshot(cwd)
        .ok()
        .and_then(|snapshot| {
            let target = snapshot
                .engine
                .as_ref()?
                .value
                .execution_targets
                .get(&binding.id)?;
            std::fs::canonicalize(crate::config_engine::WindowsSettings::resolve_dispatcher(
                &target.adapter,
            ))
            .ok()
        })
        .unwrap_or_else(|| binding.adapter.clone());
    let mut updated = binding.clone();
    updated.adapter = adapter;
    updated
}

fn configured_binding(id: &str, cwd: &Path) -> Option<Binding> {
    let snapshot = crate::config_engine::runtime_snapshot(cwd).ok()?;
    let target = snapshot.engine.as_ref()?.value.execution_targets.get(id)?;
    let adapter = crate::config_engine::WindowsSettings::resolve_dispatcher(&target.adapter);
    Some(Binding {
        id: id.to_string(),
        adapter: std::fs::canonicalize(&adapter).unwrap_or(adapter),
        config: target.config.clone(),
        state: serde_json::Value::Null,
    })
}

pub(crate) fn switch_shell(id: &str) -> Result<i32> {
    let session_id = crate::authorization::current_session()
        .context("run tm session shell from the session whose shell you want to switch")?;
    crate::authorization::local_actor(crate::events::now_ms())?;
    let record = crate::session::load_record(&session_id)?;
    if !crate::pty::supports_execution_shell_hook(&record.command)
        || record.finished_at_ms.is_some()
        || !crate::session::is_record_live_fresh(&record)
    {
        bail!("shell switching requires a live session with a shell hook");
    }
    let root = crate::git::toplevel(Path::new(&record.cwd))
        .context("shell switching requires a managed worktree")?;
    let _tree_lock = lock_tree(&root)?;
    let holders = tree_in_use(&root, Some(&session_id))?;
    let managed = crate::worktree_lifecycle::active_managed_root(&root)?;
    if holders.in_use {
        bail!("another session uses this worktree; switch when you are its only user");
    }
    let tree = tree_of(&root);
    let binding = if id == "local" {
        if let Some(tree) = tree.filter(|tree| !tree.local) {
            let binding = record
                .execution_target
                .as_ref()
                .filter(|binding| binding.id == tree.target)
                .map(|binding| current_binding(binding, &root))
                .or_else(|| configured_binding(&tree.target, &root))
                .context("cannot resolve the workspace's execution target")?;
            invoke(&binding, &root, "detach")?;
        }
        None
    } else {
        // agy reads the hook from the environment its process started with.
        if crate::harness::Harness::detect(&record.command) == crate::harness::Harness::Agy
            && crate::process_env::process_env_value(
                record.pid,
                crate::activity::AGY_SHELL_HOOK_ENV.as_bytes(),
            )
            .is_none()
        {
            bail!(
                "{session_id} started without the agy shell hook, so its commands cannot move; nothing changed. Respawn it onto the target: tm session respawn {session_id} --execution-target {id}"
            );
        }
        let mut binding = configured_binding(id, &root)
            .with_context(|| format!("unknown execution target `{id}`"))?;
        let input = serde_json::json!({
            "cwd": root,
            "slug": managed.managed_worktree_id.replace('_', "-"),
            "in_place": true,
        });
        let output = Command::new(&binding.adapter)
            .arg("attach")
            .current_dir(&root)
            .env(ENV, serde_json::to_string(&binding)?)
            .env("TM_EXECUTION_REQUEST", serde_json::to_string(&input)?)
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .output()
            .context("attach execution target")?;
        if !output.status.success() {
            bail!("execution target {id} attach exited {}", output.status);
        }
        let prepared: Prepared =
            serde_json::from_slice(&output.stdout).context("decode execution target attachment")?;
        if prepared.cwd != root {
            bail!("execution target {id} returned a different worktree");
        }
        binding.state = prepared.state;
        Some(binding)
    };
    crate::session::mutate_record(&session_id, |record| record.execution_target = binding)
        .with_context(|| {
            format!("shell switched to {id}; run tm session shell {id} again to update its session record")
        })?;
    println!("Shell now uses {id}. Your session and worktree stay here.");
    Ok(0)
}

pub(crate) fn pressure_offer(session_id: &str) -> Option<String> {
    if crate::windows::local_policy().ok()?.exec_window == Some(crate::windows::WindowKind::Quiet) {
        return None;
    }
    let record = crate::session::load_record(session_id).ok()?;
    if !crate::pty::supports_execution_shell_hook(&record.command)
        || record.execution_target.is_some()
    {
        return None;
    }
    let cwd = Path::new(&record.cwd);
    let root = crate::git::toplevel(cwd)?;
    crate::worktree_lifecycle::active_managed_root(&root).ok()?;
    if tree_of(&root).is_some_and(|tree| tree.local || !tree.finished) {
        return None;
    }
    let repo = repo_name(&root)?;
    let snapshot = crate::config_engine::runtime_snapshot(cwd).ok()?;
    let engine = &snapshot.engine.as_ref()?.value;
    let (id, target) = engine.execution_targets.iter().find(|(_, target)| {
        target
            .auto
            .as_ref()
            .is_some_and(|auto| auto.repos.contains(&repo))
    })?;
    let adapter = crate::config_engine::WindowsSettings::resolve_dispatcher(&target.adapter);
    if std::fs::canonicalize(engine.execution.shell_hook_path()?).ok()?
        != std::fs::canonicalize(&adapter).ok()?
    {
        return None;
    }
    let binding = Binding {
        id: id.clone(),
        adapter,
        config: target.config.clone(),
        state: serde_json::Value::Null,
    };
    let output = Command::new(&binding.adapter)
        .arg("offer")
        .current_dir(root)
        .env(ENV, serde_json::to_string(&binding).ok()?)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let notice = String::from_utf8(output.stdout).ok()?;
    (output.status.success() && !notice.trim().is_empty()).then(|| notice.trim().to_string())
}

/// the trees a finish locked or ended. `preflight_finish` verifies and syncs
/// every tree without tearing down its remote side, so a later finish refusal
/// never has to rebuild a workspace; `commit` tears them down once finish
/// checks pass, and `restore_on_drop` rebuilds any ended tree if the final
/// record write fails.
pub(crate) struct ExecutionFinish {
    _locks: Vec<std::fs::File>,
    pending: Vec<(Binding, PathBuf)>,
    ended: Vec<(Binding, PathBuf)>,
    pub(crate) restore_on_drop: bool,
}

impl ExecutionFinish {
    pub(crate) fn commit(&mut self) -> Result<()> {
        let pending = std::mem::take(&mut self.pending);
        for (binding, root) in pending {
            if let Err(error) = invoke(&binding, &root, "finish") {
                self.restore_on_drop = true;
                return Err(error);
            }
            self.ended.push((binding, root));
        }
        Ok(())
    }
}

impl Drop for ExecutionFinish {
    fn drop(&mut self) {
        if !self.restore_on_drop {
            return;
        }
        for (binding, root) in &self.ended {
            if let Err(error) = restore(binding, root) {
                eprintln!(
                    "execution target {} could not rebuild {} after the refused finish: {error:#}",
                    binding.id,
                    root.display()
                );
            }
        }
    }
}

/// prepares an ended tree again, as a resume does, from its record.
fn restore(binding: &Binding, root: &Path) -> Result<()> {
    let input = serde_json::json!({"cwd": root, "in_place": true});
    let output = invoke_output(binding, root, "prepare", |command| {
        command
            .env("TM_EXECUTION_REQUEST", input.to_string())
            .stdout(Stdio::null());
    })?;
    let status = output.status;
    if !status.success() {
        bail!("prepare exited {status}");
    }
    Ok(())
}

/// flushes and checks every unused execution tree of `record` without tearing
/// down its remote side yet, so a refused finish keeps every workspace warm.
pub(crate) fn preflight_finish(record: &crate::session::SessionRecord) -> Result<ExecutionFinish> {
    let mut roots = crate::worktree_lifecycle::held_worktree_paths(record)?;
    roots.push(PathBuf::from(&record.cwd));
    let mut trees: Vec<_> = roots
        .iter()
        .filter_map(|root| tree_of(root))
        .filter(|tree| !tree.finished && (tree.live || record.execution_target.is_some()))
        .collect();
    trees.sort_by(|a, b| a.root.cmp(&b.root));
    trees.dedup_by(|a, b| a.root == b.root);
    let mut guard = ExecutionFinish {
        _locks: Vec::new(),
        pending: Vec::new(),
        ended: Vec::new(),
        restore_on_drop: true,
    };
    for tree in trees {
        guard._locks.push(lock_tree(&tree.root)?);
        let holders = tree_in_use(&tree.root, Some(&record.id))?;
        if holders.in_use {
            continue;
        }
        let binding = match &record.execution_target {
            Some(binding) if binding.id == tree.target => current_binding(binding, &tree.root),
            _ => match configured_binding(&tree.target, &tree.root) {
                Some(binding) => binding,
                None => continue,
            },
        };
        let output = invoke_output(&binding, &tree.root, "verify-finish", |command| {
            command.stderr(Stdio::piped());
        })?;
        let status = output.status;
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        if !detail.is_empty() && matches!(status.code(), Some(0 | 2 | 3)) {
            eprintln!("{detail}");
        }
        if status.success() {
            guard.pending.push((binding, tree.root));
        } else if status.code() == Some(2) {
            invoke(&binding, &tree.root, "finish")?;
            guard.ended.push((binding, tree.root));
        } else if status.code() == Some(3) {
            // finish custody already let these files stay: keep the host copy for whoever holds them.
            invoke(&binding, &tree.root, "park")?;
            guard.ended.push((binding, tree.root));
        } else {
            if !detail.is_empty() {
                let detail: String = detail.chars().take(2048).collect();
                bail!(
                    "execution target {} verify-finish exited {status}:\n{detail}",
                    binding.id
                );
            }
            bail!(
                "execution target {} verify-finish exited {status}",
                binding.id
            );
        }
    }
    guard.restore_on_drop = false;
    Ok(guard)
}

/// ends the remote side of the session's trees when no other live session holds them. the
/// tree's record decides, so a session launched without a binding into a target's tree both
/// keeps the tree alive and, as its last user, ends it.
pub(crate) fn finish(record: &crate::session::SessionRecord) -> Result<ExecutionFinish> {
    let mut guard = preflight_finish(record)?;
    guard.commit()?;
    Ok(guard)
}

/// reopens any `state == "finished"` execution workspace held by `record` when
/// grace-window activity cancels its finish; explicit `"local"` trees stay local.
pub(crate) fn reopen_finished(record: &crate::session::SessionRecord) -> Result<()> {
    let mut roots = crate::worktree_lifecycle::held_worktree_paths(record).unwrap_or_default();
    roots.push(PathBuf::from(&record.cwd));
    let mut trees: Vec<_> = roots
        .iter()
        .filter_map(|root| tree_of(root))
        .filter(|tree| tree.finished && !tree.local)
        .collect();
    trees.sort_by(|a, b| a.root.cmp(&b.root));
    trees.dedup_by(|a, b| a.root == b.root);
    for tree in trees {
        let _lock = lock_tree(&tree.root)?;
        let Some(current) =
            tree_of(&tree.root).filter(|current| current.finished && !current.local)
        else {
            continue;
        };
        let binding = match &record.execution_target {
            Some(binding) if binding.id == current.target => current_binding(binding, &tree.root),
            _ => match configured_binding(&current.target, &tree.root) {
                Some(binding) => binding,
                None => continue,
            },
        };
        restore(&binding, &tree.root)?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) enum MoveWorkspace {
    Prepare,
    Relinquish,
    Complete,
}

pub(crate) fn snapshot_for_move(record: &crate::session::SessionRecord) -> Result<()> {
    let cwd = Path::new(&record.cwd);
    if let Some(tree) = tree_of(cwd).filter(|tree| tree.live) {
        let _lock = lock_tree(&tree.root)?;
        invoke(
            &move_binding(&tree, Some(record))?,
            &tree.root,
            "snapshot-for-move",
        )?;
    }
    Ok(())
}

pub(crate) fn release_for_move<T>(
    record: &crate::session::SessionRecord,
    stop: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let cwd = Path::new(&record.cwd);
    let Some(tree) = tree_of(cwd) else {
        return stop();
    };
    // keep the sweep from finishing the host workspace between stop and release.
    let _lock = lock_tree(&tree.root)?;
    let Some(tree) = tree_of(cwd).filter(|tree| !tree.finished) else {
        return stop();
    };
    if tree_in_use(&tree.root, Some(&record.id))?.in_use {
        bail!(
            "another session holds this execution workspace; move its last user after the others release it"
        );
    }
    let binding = move_binding(&tree, Some(record))?;
    let stopped = stop()?;
    invoke_workspace(&binding, &tree.root, "finish", Some("release"))?;
    Ok(stopped)
}

pub(crate) fn move_workspace(
    cwd: &Path,
    record: Option<&crate::session::SessionRecord>,
    transfer: MoveWorkspace,
) -> Result<()> {
    if let Some(tree) = tree_of(cwd) {
        let _lock = lock_tree(&tree.root)?;
        if let Some(tree) = tree_of(cwd).filter(|tree| tree.move_pending) {
            let binding = move_binding(&tree, record)?;
            let finish = match transfer {
                MoveWorkspace::Prepare if tree.live => return Ok(()),
                MoveWorkspace::Prepare => return restore(&binding, &tree.root),
                MoveWorkspace::Relinquish => "relinquish",
                MoveWorkspace::Complete => "complete",
            };
            invoke_workspace(&binding, &tree.root, "finish", Some(finish))?;
        }
    }
    Ok(())
}

pub(crate) fn suspend_failed_move(
    root: &Path,
    record: &crate::session::SessionRecord,
) -> Result<()> {
    let _lock = lock_tree(root)?;
    let Some(tree) =
        tree_of(root).filter(|tree| tree.root == root && tree.move_pending && tree.live)
    else {
        return Ok(());
    };
    if session_works_in(root, None)? {
        return Ok(());
    }
    let binding = move_binding(&tree, Some(record))?;
    invoke(&binding, root, "suspend-move")
}

fn move_binding(tree: &Tree, record: Option<&crate::session::SessionRecord>) -> Result<Binding> {
    record
        .and_then(|record| record.execution_target.as_ref())
        .filter(|binding| binding.id == tree.target)
        .map(|binding| current_binding(binding, &tree.root))
        .or_else(|| configured_binding(&tree.target, &tree.root))
        .context("cannot resolve execution target for move")
}

fn run_sweep_adapter(binding: &Binding, home: &Path, timeout: Duration) -> Result<Vec<PathBuf>> {
    let mut command = Command::new(&binding.adapter);
    command
        .arg("sweep")
        .current_dir(home)
        .env(ENV, serde_json::to_string(binding)?)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let (child, deadline) =
        crate::session_resources::spawn_with_kill_deadline(&mut command, timeout)
            .with_context(|| format!("execution target {} sweep", binding.id))?;
    let output = child
        .wait_with_output()
        .with_context(|| format!("execution target {} sweep", binding.id))?;
    if deadline.disarm() {
        bail!(
            "execution target {} sweep timed out after {}s",
            binding.id,
            timeout.as_secs()
        );
    }
    if !output.status.success() {
        bail!(
            "execution target {} sweep exited {}",
            binding.id,
            output.status
        );
    }
    serde_json::from_slice(&output.stdout)
        .with_context(|| format!("execution target {} sweep output", binding.id))
}

/// ends the remote side of every tree no live session works in. a session that exits without
/// `tm finish` (a crash, a kill, a failed harness) never reaches `finish`, and the tree's sync
/// keeps watching its files for as long as the Mac runs. each adapter names the trees it still
/// syncs and ends the syncs no live tree owns; those trees park: a clean one finishes as
/// `tm finish` would, and one with uncommitted host work keeps its host tree for its owner while
/// its sync ends.
pub(crate) fn sweep() -> Result<()> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME")?;
    let snapshot = crate::config_engine::runtime_global_snapshot()?;
    let Some(engine) = snapshot.engine.as_ref() else {
        return Ok(());
    };
    if let Err(error) = crate::session_move::suspend_failed_execution_imports() {
        eprintln!("execution target sweep of failed imports: {error:#}");
    }
    for id in engine.value.execution_targets.keys() {
        let Some(binding) = configured_binding(id, &home) else {
            continue;
        };
        let roots = match run_sweep_adapter(&binding, &home, SWEEP_ADAPTER_TIMEOUT) {
            Ok(roots) => roots,
            Err(error) => {
                eprintln!("{error:#}");
                continue;
            }
        };
        for root in roots {
            if let Err(error) = park_unused_tree(&root, Some(&binding)) {
                eprintln!(
                    "execution target {id} sweep of {}: {error:#}",
                    root.display()
                );
            }
        }
    }
    Ok(())
}

/// finish the host checkout once release has checked local holders. keep the
/// workspace locked through the local retirement so a launch cannot reopen it.
pub(crate) fn finish_removed_tree(
    root: &Path,
    except: Option<&str>,
) -> Result<Option<std::fs::File>> {
    let Some(tree) = tree_of(root).filter(|tree| !tree.finished && tree.root == root) else {
        return Ok(None);
    };
    let Some(binding) = configured_binding(&tree.target, root) else {
        return Ok(None);
    };
    let lock = lock_tree(root)?;
    let holders = tree_in_use(root, except)?;
    if !holders.in_use && tree_of(root).is_some_and(|current| !current.finished) {
        // uncommitted host files are flushed into this tree, whose retirement snapshots them, so
        // the host copy parks instead of refusing the removal.
        let verify = invoke_output(&binding, root, "verify-finish", |command| {
            command.stderr(Stdio::piped());
        })?;
        let dirty = verify.status.code() == Some(3);
        invoke(&binding, root, if dirty { "park" } else { "finish" })?;
    }
    Ok(Some(lock))
}

pub(crate) fn park_unused_tree(cwd: &Path, binding: Option<&Binding>) -> Result<()> {
    let Some(tree) = tree_of(cwd) else {
        return Ok(());
    };
    let root = tree.root;
    let _lock = lock_tree(&root)?;
    let Some(tree) = tree_of(&root).filter(|tree| {
        tree.root == root
            && !tree.finished
            && !tree.parked
            && !tree.move_pending
            && binding.is_none_or(|binding| binding.id == tree.target)
    }) else {
        return Ok(());
    };
    // a registered hold keeps the Mac worktree, not the host side: a lead that made the tree for a
    // worker holds it long after the worker exits, and its sync watched the files all that time.
    if session_works_in(&root, None)? {
        return Ok(());
    }
    let binding = binding
        .cloned()
        .or_else(|| {
            tree.binding
                .as_ref()
                .map(|binding| current_binding(binding, &root))
        })
        .or_else(|| configured_binding(&tree.target, &root));
    if let Some(binding) = binding {
        invoke(&binding, &root, "park")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn execution_routes_only_bound_workspaces_and_supported_harnesses() {
        {
            use std::os::unix::fs::PermissionsExt;

            let home = crate::machine::TempStateHome::new();
            let tree = home.path().join("target-tree");
            std::fs::create_dir(&tree).unwrap();
            let adapter = home.path().join("adapter");
            std::fs::write(
            &adapter,
            r#"#!/bin/sh
set -eu
case "$1:${TM_EXECUTION_MOVE-}" in
    prepare:) printf '%s' '{"target":"builder","state":"live","move_sync":"pending"}' > .tm-execution.json ;;
    finish:complete)
        grep -q '"state":"live"' .tm-execution.json
        printf '%s' '{"target":"builder","state":"live"}' > .tm-execution.json ;;
    *) exit 1 ;;
esac
"#,
        )
        .unwrap();
            std::fs::set_permissions(&adapter, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::write(
                home.path().join("config/engine.yaml"),
                serde_json::json!({
                    "schema": 1,
                    "execution_targets": {"builder": {"label": "Builder", "adapter": adapter}},
                })
                .to_string(),
            )
            .unwrap();
            std::fs::write(
                tree.join(TREE_RECORD),
                r#"{"target":"builder","state":"moving","move_sync":"pending"}"#,
            )
            .unwrap();

            move_workspace(&tree, None, MoveWorkspace::Prepare).unwrap();
            assert_eq!(shared_target(&tree).as_deref(), Some("builder"));
            move_workspace(&tree, None, MoveWorkspace::Complete).unwrap();
            assert!(!tree_of(&tree).unwrap().move_pending);
        }

        {
            use crate::commands::spawn::{LaunchSpec, SpawnRequest};
            use std::os::unix::fs::PermissionsExt;

            let (_env, dir) = crate::test_env::EnvGuard::isolated_home();
            let tree = dir.path().join("tree");
            std::fs::create_dir(&tree).unwrap();
            std::fs::write(
                tree.join(TREE_RECORD),
                r#"{"target":"builder","state":"live"}"#,
            )
            .unwrap();

            let adapter = dir.path().join("adapter.sh");
            let prepared = serde_json::json!({"cwd": tree, "state": null});
            std::fs::write(
                &adapter,
                format!("#!/bin/sh\ncat <<'JSON'\n{prepared}\nJSON\n"),
            )
            .unwrap();
            std::fs::set_permissions(&adapter, std::fs::Permissions::from_mode(0o700)).unwrap();
            let config = serde_json::json!({
                "schema": 1,
                "launch": {},
                "execution_targets": {"builder": {"label": "Builder", "adapter": adapter}},
            });
            std::fs::write(dir.path().join("engine.yaml"), config.to_string()).unwrap();
            let snapshot = crate::config_engine::load_from_roots(dir.path(), None)
                .snapshot
                .expect("load config");

            let request = SpawnRequest {
                launch: LaunchSpec {
                    in_place: true,
                    ..Default::default()
                },
                cwd: Some(tree.clone()),
                machine: Some("mac".into()),
                command: vec!["/bin/sh".into(), "-c".into(), "true".into()],
                ..Default::default()
            };
            let mut local = request.clone();
            prepare(&mut local, &snapshot).expect("allow plain command on the selected machine");
            assert_eq!(local.cwd.as_deref(), Some(tree.as_path()));
            assert!(local.execution_target.is_none());
            assert!(!local.env.contains_key(ENV));

            let mut explicit = request.clone();
            explicit.execution_target = Some("builder".into());
            let Err(error) = prepare(&mut explicit, &snapshot) else {
                panic!("plain command explicitly requesting a remote shell must be refused");
            };
            assert_eq!(
                error.to_string(),
                "execution target `builder` requires a runner with a shell hook"
            );

            let mut agent = request;
            agent.command = vec!["agy".into()];
            let mut pinned_local = agent.clone();
            pinned_local.execution_target = Some("local".into());
            let Err(error) = prepare(&mut pinned_local, &snapshot) else {
                panic!("the shared workspace cannot run a local agent shell");
            };
            assert!(error.to_string().contains("use a separate worktree"));

            let _guard = prepare(&mut agent, &snapshot)
                .expect("prepare the inherited target")
                .expect("lock the bound tree");
            assert_eq!(agent.execution_target.as_deref(), Some("builder"));
            let binding: Binding = serde_json::from_str(&agent.env[ENV]).unwrap();
            assert_eq!(binding.id, "builder");
        }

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
  *"deny-me"*)
    printf '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"workspace is finished"}}\n'
    ;;
  *"stay-local"*)
    ;;
  *)
    printf '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow","updatedInput":{"command":"routed-on-target"}}}\n'
    ;;
esac
"#,
        )
        .expect("write adapter");
            let mut perms = std::fs::metadata(&adapter).expect("metadata").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&adapter, perms).expect("chmod");

            let binding = serde_json::json!({
                "id": "linux-builder",
                "adapter": adapter,
                "config": {},
                "state": null,
            });
            std::fs::write(
                tree.join(TREE_RECORD),
                serde_json::to_vec(&serde_json::json!({
                    "target": "linux-builder",
                    "state": "live",
                    "binding": binding,
                }))
                .unwrap(),
            )
            .expect("write live record");

            assert_eq!(
                route_shell_command(&tree, "bun test", false).expect("route live"),
                Some("routed-on-target".to_string())
            );
            assert_eq!(
                route_shell_command(&tree, "stay-local", false).expect("keep local"),
                None
            );
            let denied =
                route_shell_command(&tree, "deny-me", false).expect_err("deny must fail fast");
            assert!(
                denied.to_string().contains("workspace is finished"),
                "{denied:#}"
            );

            // local state skips the adapter completely.
            std::fs::write(
                tree.join(TREE_RECORD),
                r#"{"target":"linux-builder","state":"local"}"#,
            )
            .expect("write local record");
            assert_eq!(
                route_shell_command(&tree, "bun test", false).expect("local state"),
                None
            );

            // live synced tree with no resolvable adapter fails fast.
            std::fs::write(
                tree.join(TREE_RECORD),
                r#"{"target":"missing-target","state":"live"}"#,
            )
            .expect("write missing target record");
            let missing = route_shell_command(&tree, "bun test", false)
                .expect_err("unresolvable target must fail fast");
            assert!(
                missing.to_string().contains("missing-target"),
                "{missing:#}"
            );
        }
    }
}
