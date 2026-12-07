//! daemon-supervised headless Zero cloud writer.

use std::collections::{BTreeSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rand::{TryRngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};

const PID_FILE: &str = "cloud-writer.pid";
const LOCK_FILE: &str = "cloud-writer.lock";
/// the supervisor rotates the live log to `<log>.1` past this size, keeping
/// one previous generation so the log stays bounded without a retention clock.
const LOG_ROTATE_BYTES: u64 = 32 * 1024 * 1024;
const OWNER_VERSION: u8 = 1;
// the subcommand path the supervisor re-execs itself through. a CLI regroup
// that misses this leaves the writer unable to respawn, and nothing reports it
// until the fleet stops publishing, so `supervise_argv_reaches_supervise`
// parses this exact prefix.
pub(crate) const SUPERVISE_ARGV: [&str; 4] = ["app", "relay", "writer", "supervise"];
pub(crate) const SUPERVISOR_ARGV_MARKER: &str = "team-machine-cloud-writer";
// a pre-rename supervisor can outlive the daemon that launched it.
const LEGACY_SUPERVISOR_ARGV_MARKER: &str = "agentbus-cloud-writer";
const SUPERVISOR_ARGV_MARKERS: &[&str] = &[SUPERVISOR_ARGV_MARKER, LEGACY_SUPERVISOR_ARGV_MARKER];
const WRITER_SOURCE: &str = "server/src/service-runtime.ts";
const WRITER_BUNDLE_PREFIX: &str = "cloud-writer-";

pub(crate) fn bun_program() -> PathBuf {
    if let Some(path) = std::env::var_os("BUN") {
        return PathBuf::from(path);
    }
    let mut candidates = Vec::new();
    for home in [
        std::env::var_os("HOME").map(PathBuf::from),
        crate::paths::login_home_dir().ok(),
    ]
    .into_iter()
    .flatten()
    {
        candidates.push(home.join(".bun/bin/bun"));
        candidates.push(home.join(".local/bin/bun"));
        candidates.push(home.join(".local/share/mise/shims/bun"));
    }
    candidates.push(PathBuf::from("/opt/homebrew/bin/bun"));
    candidates.push(PathBuf::from("/usr/local/bin/bun"));
    candidates
        .into_iter()
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| PathBuf::from("bun"))
}

/// `$PATH` for the writer runtime, with the directory of the bun it actually
/// runs on guaranteed to be on it.
///
/// The supervisor already resolves bun to an absolute path, so the runtime
/// always starts. Anything the runtime then spawns by bare name does not: a
/// fleet loop probe is `["bun", "scripts/ops/production-smoke.ts"]`, and
/// `Bun.spawn` resolves that through `$PATH`. The runtime inherits whatever
/// `$PATH` its spawner happened to have, so the probe worked only by accident
/// of who started the writer. Started by the launchd daemon it inherited the
/// plist's captured login PATH (has `~/.bun/bin`, probes ran); restarted from a
/// non-login ssh shell it inherited `/usr/bin:/bin:/usr/sbin:/sbin` and every
/// probe on that machine died with `Executable not found in $PATH: "bun"`
/// before it could run. Prepending bun's own directory makes the runtime's view
/// of bun the same as the supervisor's, whoever started it.
fn runtime_path(bun: &Path, inherited: Option<&OsStr>) -> Option<OsString> {
    let dir = bun.parent().filter(|dir| !dir.as_os_str().is_empty())?;
    let mut dirs = vec![dir.to_path_buf()];
    if let Some(inherited) = inherited {
        dirs.extend(std::env::split_paths(inherited).filter(|entry| entry != dir));
    }
    std::env::join_paths(dirs).ok()
}

fn writer_bundle_name(git_sha: &str) -> Result<String> {
    if git_sha.len() != 40 || !git_sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("cloud writer runtime requires an exact 40-character build SHA");
    }
    Ok(format!("{WRITER_BUNDLE_PREFIX}{git_sha}.js"))
}

fn writer_runtime_in(dir: &Path) -> Result<PathBuf> {
    Ok(dir.join(writer_bundle_name(&crate::build_info::current().git_sha)?))
}

pub(crate) fn writer_runtime_for_build(executable: &Path, git_sha: &str) -> Result<PathBuf> {
    let executable = executable.canonicalize().with_context(|| {
        format!(
            "canonicalize Team Machine executable {}",
            executable.display()
        )
    })?;
    let dir = executable
        .parent()
        .context("Team Machine executable has no parent directory")?;
    Ok(dir.join(writer_bundle_name(git_sha)?))
}

fn selected_writer_runtime(executable: &Path, git_sha: &str) -> Result<PathBuf> {
    let executable = executable
        .canonicalize()
        .context("canonicalize writer executable")?;
    let dir = executable
        .parent()
        .context("writer executable has no parent")?;
    let source = match fs::read_to_string(dir.join("writer-runtime")) {
        Ok(source) => source,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => git_sha.to_string(),
        Err(error) => return Err(error).context("read installed writer runtime"),
    };
    Ok(dir.join(writer_bundle_name(source.trim())?))
}

fn valid_writer_runtime(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
}

pub(crate) fn check_runtime_for_build(executable: &Path, git_sha: &str) -> Result<()> {
    let runtime = selected_writer_runtime(executable, git_sha)?;
    if !valid_writer_runtime(&runtime) {
        bail!(
            "cloud writer runtime for build {git_sha} is not installed at {}",
            runtime.display()
        );
    }
    Ok(())
}

pub fn check_runtime() -> Result<()> {
    let executable = std::env::current_exe()
        .context("resolve current Team Machine executable")?
        .canonicalize()
        .context("canonicalize current Team Machine executable")?;
    check_runtime_for_build(&executable, &crate::build_info::current().git_sha)
}

pub fn require_runtime_if_configured() -> Result<()> {
    if crate::cloud_outbox::is_configured() {
        check_runtime()?;
    }
    Ok(())
}

pub(crate) fn installed_runtime() -> Result<PathBuf> {
    let executable = std::env::current_exe()
        .context("resolve current Team Machine executable")?
        .canonicalize()
        .context("canonicalize current Team Machine executable")?;
    let runtime = selected_writer_runtime(&executable, &crate::build_info::current().git_sha)?;
    if !valid_writer_runtime(&runtime) {
        bail!(
            "service runtime for build {} is not installed at {}",
            crate::build_info::current().git_sha,
            runtime.display()
        );
    }
    Ok(runtime)
}

fn git_output(source_root: &Path, args: &[&str]) -> Result<String> {
    // t-mvgjoadc-5vh0: these are read-only (rev-parse, status); no index.lock.
    let output = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .current_dir(source_root)
        .arg("--no-optional-locks")
        .args(args)
        .output()
        .with_context(|| format!("run git {} in {}", args.join(" "), source_root.display()))?;
    if !output.status.success() {
        bail!(
            "git {} failed in {}: {}",
            args.join(" "),
            source_root.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)
        .context("git output is not UTF-8")?
        .trim()
        .to_string())
}

pub fn build_runtime(source_root: &Path, target_dir: &Path) -> Result<i32> {
    let build = crate::build_info::current();
    let source_sha = git_output(source_root, &["rev-parse", "HEAD"])?;
    if source_sha != build.git_sha {
        bail!(
            "cloud writer source SHA mismatch: binary {}, source {source_sha}",
            build.git_sha
        );
    }
    let dirty = git_output(
        source_root,
        &[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--",
            ".",
            ":(exclude)gui/node_modules",
        ],
    )?;
    if !dirty.is_empty() {
        bail!(
            "cloud writer source checkout {} is dirty",
            source_root.display()
        );
    }
    let gui_root = source_root.join("gui");
    let source = gui_root.join(WRITER_SOURCE);
    if !source.is_file() {
        bail!("cloud writer source is missing at {}", source.display());
    }
    fs::create_dir_all(target_dir).with_context(|| format!("create {}", target_dir.display()))?;
    let runtime = writer_runtime_in(target_dir)?;
    let staged = target_dir.join(format!(
        ".{}.{}.next",
        writer_bundle_name(&build.git_sha)?,
        std::process::id()
    ));
    let _ = fs::remove_file(&staged);
    let output = Command::new(bun_program())
        .current_dir(&gui_root)
        .args(["scripts/bundle-cloud-writer.ts", "--outfile"])
        .arg(&staged)
        .args(["--metafile"])
        .arg(target_dir.join("writer-inputs.json"))
        .output()
        .context("bundle cloud writer runtime")?;
    if !output.status.success() {
        let _ = fs::remove_file(&staged);
        bail!(
            "cloud writer bundle failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    if !valid_writer_runtime(&staged) {
        let _ = fs::remove_file(&staged);
        bail!("cloud writer bundle produced no runtime");
    }
    fs::rename(&staged, &runtime)
        .with_context(|| format!("promote cloud writer runtime {}", runtime.display()))?;
    crate::paths::atomic_write_private(
        &target_dir.join("writer-runtime"),
        build.git_sha.as_bytes(),
    )?;
    println!(
        "installed cloud writer runtime for {} at {}",
        build.git_sha,
        runtime.display()
    );
    Ok(0)
}

pub(crate) const RELEASE_RUNTIME: Option<&[u8]> = match option_env!("TM_RELAY_RUNTIME") {
    Some(_) => Some(include_bytes!(concat!(
        env!("OUT_DIR"),
        "/release-writer.js"
    ))),
    None => None,
};

pub fn prepare_installed_runtime(running: &Path, installed: &Path) -> Result<()> {
    if let Some(bytes) = RELEASE_RUNTIME {
        install_transferred_runtime(
            installed,
            &crate::build_info::current().git_sha,
            bytes,
            &crate::federation::sha256_hex(bytes),
        )?;
        return Ok(());
    }
    if running == installed {
        let runtime = selected_writer_runtime(installed, &crate::build_info::current().git_sha)?;
        if valid_writer_runtime(&runtime) {
            return Ok(());
        }
    }
    let source_root = PathBuf::from(crate::build_info::current().source_cwd);
    let target_dir = installed
        .parent()
        .context("installed Team Machine binary has no parent directory")?;
    build_runtime(&source_root, target_dir)?;
    Ok(())
}

pub(crate) fn install_transferred_runtime(
    executable: &Path,
    git_sha: &str,
    bytes: &[u8],
    expected_sha256: &str,
) -> Result<PathBuf> {
    if bytes.is_empty() {
        bail!("cloud writer runtime is empty");
    }
    let actual_sha256 = crate::federation::sha256_hex(bytes);
    if !actual_sha256.eq_ignore_ascii_case(expected_sha256.trim()) {
        bail!(
            "cloud writer runtime sha256 mismatch: expected {}, got {actual_sha256}",
            expected_sha256.trim()
        );
    }
    let runtime = writer_runtime_for_build(executable, git_sha)?;
    if valid_writer_runtime(&runtime) {
        let installed_sha256 = crate::federation::sha256_hex(
            &fs::read(&runtime).with_context(|| format!("read {}", runtime.display()))?,
        );
        if installed_sha256.eq_ignore_ascii_case(expected_sha256.trim()) {
            crate::paths::atomic_write_private(
                &runtime
                    .parent()
                    .context("writer runtime has no parent")?
                    .join("writer-runtime"),
                git_sha.as_bytes(),
            )?;
            return Ok(runtime);
        }
    }
    let parent = runtime
        .parent()
        .context("cloud writer runtime has no parent directory")?;
    let staged = parent.join(format!(
        ".{}.{}.next",
        runtime
            .file_name()
            .and_then(|name| name.to_str())
            .context("cloud writer runtime name is not valid UTF-8")?,
        std::process::id()
    ));
    match fs::remove_file(&staged) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("remove stale {}", staged.display()));
        }
    }
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&staged)
        .with_context(|| format!("create {}", staged.display()))?;
    if let Err(error) = file
        .write_all(bytes)
        .with_context(|| format!("write {}", staged.display()))
        .and_then(|()| {
            file.sync_all()
                .with_context(|| format!("sync {}", staged.display()))
        })
        .and_then(|()| {
            drop(file);
            fs::rename(&staged, &runtime).with_context(|| format!("replace {}", runtime.display()))
        })
        .and_then(|()| {
            File::open(parent)
                .with_context(|| format!("open {}", parent.display()))?
                .sync_all()
                .with_context(|| format!("sync {}", parent.display()))
        })
    {
        let _ = fs::remove_file(&staged);
        return Err(error);
    }
    crate::paths::atomic_write_private(&parent.join("writer-runtime"), git_sha.as_bytes())?;
    Ok(runtime)
}

#[derive(Clone, Debug)]
struct WriterPaths {
    state_dir: PathBuf,
    pid: PathBuf,
    lock: PathBuf,
    config: PathBuf,
    sidecar_token: PathBuf,
    mode: WriterMode,
}

/// what the writer runtime does on this machine. the supervisor record keeps
/// it, so a policy change replaces a supervisor running the other mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum WriterMode {
    /// replicate the outbox, run fleet loops and approve enrollments.
    #[default]
    Full,
    /// publish only the route lease and serve commands and capability
    /// fetches: no outbox replication, loops or enrollment approvals.
    RouteOnly,
    /// run this machine's fleet loops against the federation coordinator's
    /// leases (`fleet_loop_leases`); nothing reaches the cloud.
    LoopsOnly,
}

impl WriterPaths {
    fn load() -> Result<Self> {
        let state_dir = crate::paths::state_dir()?;
        fs::create_dir_all(&state_dir)
            .with_context(|| format!("create {}", state_dir.display()))?;
        Ok(Self {
            pid: state_dir.join(PID_FILE),
            lock: state_dir.join(LOCK_FILE),
            config: crate::cloud_outbox::config_path()?,
            sidecar_token: crate::cloud_outbox::sidecar_token_path()?,
            mode: WriterMode::Full,
            state_dir,
        })
    }

    fn process_paths_match(&self, pid: u32) -> Result<bool> {
        Ok(supervisor_identity(pid)?.is_some_and(|identity| {
            identity.state_dir == self.state_dir.as_os_str().as_encoded_bytes()
        }))
    }
}

#[derive(Debug, PartialEq, Eq)]
struct SupervisorIdentity {
    state_dir: Vec<u8>,
    owner_token: Vec<u8>,
    runtime: Option<Vec<u8>>,
}

fn supervisor_identity(pid: u32) -> Result<Option<SupervisorIdentity>> {
    let arguments = match crate::process_env::process_arguments(pid) {
        Ok(arguments) => arguments,
        // kern_procargs2 reports EINVAL when a process exits between the ps
        // scan and this read.
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                || matches!(error.raw_os_error(), Some(libc::ESRCH) | Some(libc::EINVAL)) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error).context("read cloud writer process arguments"),
    };
    let Some(marker) = arguments.iter().position(|argument| {
        SUPERVISOR_ARGV_MARKERS
            .iter()
            .any(|marker| argument == marker.as_bytes())
    }) else {
        return Ok(None);
    };
    let (Some(state_dir), Some(owner_token)) =
        (arguments.get(marker + 1), arguments.get(marker + 2))
    else {
        return Ok(None);
    };
    Ok(Some(SupervisorIdentity {
        state_dir: state_dir.clone(),
        owner_token: owner_token.clone(),
        runtime: arguments.get(marker + 5).cloned(),
    }))
}

struct LifecycleLock(File);

impl LifecycleLock {
    fn acquire(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("open {}", path.display()))?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("lock {}", path.display()));
        }
        Ok(Self(file))
    }
}

impl Drop for LifecycleLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SupervisorRecord {
    version: u8,
    pid: u32,
    owner_token: String,
    #[serde(default)]
    mode: WriterMode,
}

impl SupervisorRecord {
    fn validates(&self, paths: &WriterPaths) -> Result<bool> {
        Ok(supervisor_pid_is_valid(self.pid)?
            && self.version == OWNER_VERSION
            && supervisor_identity(self.pid)?.is_some_and(|identity| {
                identity.state_dir == paths.state_dir.as_os_str().as_encoded_bytes()
                    && identity.owner_token == self.owner_token.as_bytes()
            }))
    }
}

#[derive(Debug)]
struct Inspection {
    owned: Option<SupervisorRecord>,
    local_unowned: Vec<u32>,
    foreign: Vec<u32>,
}

fn read_record(path: &Path) -> Result<Option<SupervisorRecord>> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    if let Ok(record) = serde_json::from_str::<SupervisorRecord>(&raw) {
        return Ok(Some(record));
    }
    fs::remove_file(path).with_context(|| format!("remove invalid {}", path.display()))?;
    Ok(None)
}

fn write_record(path: &Path, record: &SupervisorRecord) -> Result<()> {
    let tmp = path.with_extension(format!("pid.{}.tmp", std::process::id()));
    let bytes = serde_json::to_vec(record)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .with_context(|| format!("create {}", tmp.display()))?;
    file.write_all(&bytes)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::rename(&tmp, path).with_context(|| format!("replace {}", path.display()))?;
    if let Some(parent) = path.parent() {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}

fn remove_record_if_owned(path: &Path, owner: &SupervisorRecord) -> Result<()> {
    if read_record(path)?.as_ref() == Some(owner) {
        fs::remove_file(path).with_context(|| format!("remove {}", path.display()))?;
    }
    Ok(())
}

fn supervisor_pids() -> Result<BTreeSet<u32>> {
    Ok(crate::process_env::same_user_pids()
        .context("list cloud writer supervisor candidates")?
        .into_iter()
        .filter(|pid| supervisor_pid_is_valid(*pid).unwrap_or(false))
        .collect())
}

fn supervisor_pid_is_valid(pid: u32) -> Result<bool> {
    if !crate::session::pid_is_live(pid) {
        return Ok(false);
    }
    let pid_i32 = i32::try_from(pid).context("cloud writer pid exceeds pid_t")?;
    if unsafe { libc::getpgid(pid_i32) } != pid_i32 {
        return Ok(false);
    }
    Ok(supervisor_identity(pid)?.is_some())
}

fn inspect(paths: &WriterPaths) -> Result<Inspection> {
    let supervisors = supervisor_pids()?;
    let mut local = BTreeSet::new();
    for pid in &supervisors {
        if paths.process_paths_match(*pid)? {
            local.insert(*pid);
        }
    }

    let owned = match read_record(&paths.pid)? {
        Some(record) if record.validates(paths)? => Some(record),
        Some(_) => {
            fs::remove_file(&paths.pid)
                .with_context(|| format!("remove stale {}", paths.pid.display()))?;
            None
        }
        None => None,
    };
    let owned_pid = owned.as_ref().map(|owner| owner.pid);
    let local_unowned = local
        .iter()
        .copied()
        .filter(|pid| Some(*pid) != owned_pid)
        .collect();
    let foreign = supervisors.difference(&local).copied().collect();
    Ok(Inspection {
        owned,
        local_unowned,
        foreign,
    })
}

fn pid_list(pids: &[u32]) -> String {
    pids.iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
fn ensure_running_at(
    paths: &WriterPaths,
    expected_runtime: Option<&Path>,
    spawn: impl FnOnce(&WriterPaths) -> Result<()>,
) -> Result<bool> {
    let _lock = LifecycleLock::acquire(&paths.lock)?;
    ensure_running_at_locked(paths, expected_runtime, spawn)
}

fn ensure_running_at_locked(
    paths: &WriterPaths,
    expected_runtime: Option<&Path>,
    spawn: impl FnOnce(&WriterPaths) -> Result<()>,
) -> Result<bool> {
    let state = inspect(paths)?;
    if !state.local_unowned.is_empty() {
        bail!(
            "cloud writer supervisor ownership is missing or inconsistent (pids {}); refusing to start a duplicate",
            pid_list(&state.local_unowned)
        );
    }
    if let Some(owner) = state.owned {
        let current = expected_runtime.is_none_or(|expected| {
            supervisor_identity(owner.pid)
                .ok()
                .flatten()
                .and_then(|identity| identity.runtime)
                .is_some_and(|runtime| runtime == expected.as_os_str().as_encoded_bytes())
        });
        if current && owner.mode == paths.mode {
            return Ok(false);
        }
        if !signal_owned(&owner, paths, libc::SIGTERM)? {
            bail!("cloud writer ownership changed before runtime replacement");
        }
        if !wait_for_exit(owner.pid, Duration::from_secs(2)) {
            if !signal_owned(&owner, paths, libc::SIGKILL)? {
                bail!("cloud writer ownership changed during runtime replacement");
            }
            if !wait_for_exit(owner.pid, Duration::from_secs(1)) {
                bail!(
                    "outdated cloud writer supervisor pid {} did not exit",
                    owner.pid
                );
            }
        }
        remove_record_if_owned(&paths.pid, &owner)?;
        let remaining = inspect(paths)?;
        if !remaining.local_unowned.is_empty() {
            bail!(
                "cloud writer supervisor ownership changed during runtime replacement (pids {})",
                pid_list(&remaining.local_unowned)
            );
        }
    }
    spawn(paths)?;
    Ok(true)
}

/// the machine policy's `cloud_writer` switch: a build host is configured
/// off and keeps its writer down whatever enrollment files it holds.
fn configured_off() -> Result<bool> {
    Ok(!crate::windows::configured_local_policy()?.cloud_writer)
}

/// the machine policy's `cloud_route` switch: with the writer off, the runtime
/// still publishes the route lease so peers can reach this machine. It reads
/// the retained credentials in place; the daemon stays unconfigured as a cloud
/// producer, so nothing is queued for replication.
fn route_credentials(paths: &WriterPaths) -> Result<Option<PathBuf>> {
    let policy = crate::windows::configured_local_policy()?;
    route_credentials_for_policy(paths, &policy)
}

fn route_credentials_for_policy(
    paths: &WriterPaths,
    policy: &crate::config_engine::MachinePolicy,
) -> Result<Option<PathBuf>> {
    if policy.cloud_writer || !policy.cloud_route {
        return Ok(None);
    }
    retained_credentials(paths)
}

/// with the writer off by policy and no route lease, a machine that installs
/// fleet loop definitions still runs them, leased by the federation
/// coordinator. the runtime reads the network id and content keyring from the
/// retained credentials; it opens no cloud connection.
fn loop_credentials(paths: &WriterPaths) -> Result<Option<PathBuf>> {
    let definitions = paths.state_dir.join("fleet-loops");
    let defines_loops = match fs::read_dir(&definitions) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok())
            .any(|entry| entry.path().extension().is_some_and(|ext| ext == "json")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(error).with_context(|| format!("read {}", definitions.display()));
        }
    };
    if !defines_loops {
        return Ok(None);
    }
    retained_credentials(paths)
}

fn retained_credentials(paths: &WriterPaths) -> Result<Option<PathBuf>> {
    for candidate in [
        paths.config.clone(),
        crate::cloud_outbox::disabled_config_path_at(&paths.config)?,
    ] {
        if crate::cloud_outbox::CloudWriterConfig::load_at(&candidate)?.is_some() {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

/// whether this machine can send fleet commands through the cloud sidecar: a
/// configured producer, or a route-only source whose retained credentials the
/// route lease runs on. producers keep `cloud_outbox::is_configured`; only
/// outbound transport accepts the route-only credentials, so replication
/// stays off.
pub(crate) fn command_transport_available() -> bool {
    crate::cloud_outbox::is_configured()
        || WriterPaths::load()
            .and_then(|paths| route_credentials(&paths))
            .is_ok_and(|credentials| credentials.is_some())
}

pub fn ensure_running() -> Result<bool> {
    let mut paths = WriterPaths::load()?;
    let _lock = LifecycleLock::acquire(&paths.lock)?;
    let partial = match route_credentials(&paths)? {
        Some(credentials) => Some((credentials, WriterMode::RouteOnly)),
        None if configured_off()? => {
            loop_credentials(&paths)?.map(|credentials| (credentials, WriterMode::LoopsOnly))
        }
        None => None,
    };
    if let Some((credentials, mode)) = partial {
        paths.config = credentials;
        paths.mode = mode;
        let runtime = installed_runtime()?;
        crate::supervisor::require_no_failure_for_runtime(
            &paths.state_dir,
            "cloud-writer",
            Some(&runtime),
        )?;
        return ensure_running_at_locked(&paths, Some(&runtime), |paths| {
            spawn_detached(paths, &runtime)
        });
    }
    if configured_off()? {
        if let StopOutcome::Stopped { pid, .. } = stop_at_locked(&paths)? {
            crate::sync::writer::bump_cloud_lifecycle_generation();
            eprintln!(
                "[tm serve] stopped cloud writer (was supervisor pid {pid}); off by machine policy"
            );
        } else if crate::cloud_outbox::CloudWriterConfig::load_installed()?.is_some() {
            eprintln!(
                "[tm serve] cloud writer is off by machine policy (machines.<this machine>.cloud_writer: false)"
            );
        }
        return Ok(false);
    }
    if crate::cloud_outbox::CloudWriterConfig::load_installed()?.is_none() {
        return Ok(false);
    }
    let runtime = installed_runtime()?;
    crate::supervisor::require_no_failure_for_runtime(
        &paths.state_dir,
        "cloud-writer",
        Some(&runtime),
    )?;
    let started = ensure_running_at_locked(&paths, Some(&runtime), |paths| {
        spawn_detached(paths, &runtime)
    })?;
    if started {
        crate::sync::writer::bump_cloud_lifecycle_generation();
    }
    Ok(started)
}

pub fn start(foreground: bool, build_sha: &str) -> Result<i32> {
    if configured_off()? {
        bail!(
            "machine policy turns the cloud writer off here (machines.<this machine>.cloud_writer: false); change the engine config to run it"
        );
    }
    let paths = WriterPaths::load()?;
    let _lock = LifecycleLock::acquire(&paths.lock)?;
    let restored = crate::cloud_outbox::restore_disabled_config_at(&paths.config)?;
    if !paths.config.is_file() {
        bail!(
            "cloud writer is not configured at {} or {}",
            paths.config.display(),
            crate::cloud_outbox::disabled_config_path_at(&paths.config)?.display()
        );
    }
    crate::cloud_outbox::CloudWriterConfig::load_installed()?
        .context("cloud writer is not configured")?;
    crate::supervisor::clear_failure(&paths.state_dir, "cloud-writer")?;
    let executable = std::env::current_exe()
        .context("resolve current Team Machine executable")?
        .canonicalize()
        .context("canonicalize current Team Machine executable")?;
    let runtime = selected_writer_runtime(&executable, build_sha)?;
    if !valid_writer_runtime(&runtime) {
        bail!(
            "cloud writer runtime not installed at {}",
            runtime.display()
        );
    }
    if foreground {
        crate::cloud_outbox::sidecar_token()?;
        let bun = bun_program();
        let path = runtime_path(&bun, std::env::var_os("PATH").as_deref());
        let mut command = Command::new(bun);
        command.arg(&runtime);
        if let Some(path) = &path {
            command.env("PATH", path);
        }
        command
            .env("TM_CLOUD_CONFIG", &paths.config)
            .env("TM_CLOUD_SIDECAR_TOKEN_FILE", &paths.sidecar_token)
            .env("TM_HOME", &paths.state_dir);
        eprintln!(
            "[team-machine cloud-writer] running runtime in foreground: {}",
            runtime.display()
        );
        crate::sync::writer::bump_cloud_lifecycle_generation();
        let status = command
            .status()
            .context("run cloud writer runtime in foreground")?;
        return Ok(status.code().unwrap_or(1));
    }
    if ensure_running_at_locked(&paths, Some(&runtime), |paths| {
        spawn_detached(paths, &runtime)
    })? {
        crate::sync::writer::bump_cloud_lifecycle_generation();
        eprintln!(
            "cloud writer {}started",
            if restored { "enabled and " } else { "" }
        );
    } else {
        crate::sync::writer::bump_cloud_lifecycle_generation();
        eprintln!("cloud writer is already running");
    }
    Ok(0)
}

/// Request a pending reset; the daemon performs it on its next start.
///
/// The reset itself cannot happen here. The outbox is single-writer and the
/// daemon holds that lock for its entire life, so a CLI that opened the log
/// directly would be refused, or would race launchd's relaunch for the lock.
/// Dropping a marker and letting the one legitimate writer consume it at open
/// keeps the single-writer invariant intact.
pub fn reset_pending() -> Result<i32> {
    let config = crate::cloud_outbox::CloudWriterConfig::load_installed()?
        .context("cloud writer is not configured")?;
    let machine = crate::machine::Machine::load_or_init()?;
    let marker = crate::paths::state_dir()?
        .join("cloud-outbox")
        .join(&config.network_id)
        .join(format!("{}.reset-pending", machine.id()));
    let dir = marker
        .parent()
        .context("cloud outbox directory is missing")?;
    if !dir.is_dir() {
        anyhow::bail!("cloud outbox {} does not exist", dir.display());
    }
    fs::write(&marker, b"").with_context(|| format!("write reset marker {}", marker.display()))?;
    println!(
        "requested a cloud outbox pending reset: {}",
        marker.display()
    );
    println!("restart the daemon to perform it: tm daemon restart");
    println!("the prior log is preserved automatically before the rewrite");
    Ok(0)
}

/// Queue removal of pending rows this machine cannot publish.
///
/// Recovery for a pending region the edge refuses on ownership, which is not
/// repairable in place: correcting such a row would mean writing another
/// machine's row, which is the thing the edge is right to refuse. Unlike
/// `reset-pending` this keeps every other queued row, so timeline history for
/// sessions whose window has passed still reaches the cloud.
pub fn drop_unowned() -> Result<i32> {
    let config = crate::cloud_outbox::CloudWriterConfig::load_installed()?
        .context("cloud writer is not configured")?;
    let machine = crate::machine::Machine::load_or_init()?;
    let marker = crate::paths::state_dir()?
        .join("cloud-outbox")
        .join(&config.network_id)
        .join(format!("{}.drop-unowned", machine.id()));
    let dir = marker
        .parent()
        .context("cloud outbox directory is missing")?;
    if !dir.is_dir() {
        anyhow::bail!("cloud outbox {} does not exist", dir.display());
    }
    fs::write(&marker, b"").with_context(|| format!("write drop marker {}", marker.display()))?;
    println!(
        "requested removal of unpublishable pending rows: {}",
        marker.display()
    );
    println!("restart the daemon to perform it: tm daemon restart");
    println!("every removed row is logged with its identity; the prior log is preserved first");
    Ok(0)
}

/// Force this source onto a new sequence-numbering generation.
///
/// The recovery for the state where the edge has consumed sequence numbers this
/// source is about to reuse: it answers those batches "already seen", stores
/// nothing, and the writer acknowledges rows no reader will ever get. Rotating
/// tells the edge the old numbers no longer describe anything, so it restarts
/// its cursor for this machine.
///
/// DISCARDS THE PENDING QUEUE. It is the same operation as `reset-pending`
/// plus the epoch stamp that makes the edge accept the re-projection, and the
/// two share one implementation.
///
/// Restarting the edge's cursor is NOT by itself recovery, and reading it that
/// way cost a fleet outage: the queue left over from the old generation holds
/// message rows whose session rows were acknowledged and compacted away, the
/// edge refuses them because nothing can establish their ownership, and the
/// writer crash-loops. Recovery is the re-projection from durable state that
/// follows, which the reconcile tick performs for live sessions.
pub fn rotate_sequence_epoch() -> Result<i32> {
    let config = crate::cloud_outbox::CloudWriterConfig::load_installed()?
        .context("cloud writer is not configured")?;
    let machine = crate::machine::Machine::load_or_init()?;
    let marker = crate::paths::state_dir()?
        .join("cloud-outbox")
        .join(&config.network_id)
        .join(format!("{}.rotate-epoch", machine.id()));
    let dir = marker
        .parent()
        .context("cloud outbox directory is missing")?;
    if !dir.is_dir() {
        anyhow::bail!("cloud outbox {} does not exist", dir.display());
    }
    fs::write(&marker, b"").with_context(|| format!("write rotate marker {}", marker.display()))?;
    println!(
        "requested a cloud sequence epoch rotation: {}",
        marker.display()
    );
    println!("restart the daemon to perform it: tm daemon restart");
    println!("no queued rows are discarded; the edge restarts its cursor for this machine");
    Ok(0)
}

pub fn status(json: bool) -> Result<i32> {
    let paths = WriterPaths::load()?;
    let _lock = LifecycleLock::acquire(&paths.lock)?;
    let state = inspect(&paths)?;
    let failed = crate::supervisor::failure_path(&paths.state_dir, "cloud-writer");
    if json {
        let policy = crate::windows::configured_local_policy()?;
        let failure_build = fs::read(&failed)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .and_then(|marker| {
                marker
                    .get("buildSha")
                    .and_then(|value| value.as_str())
                    .map(str::to_string)
            });
        println!(
            "{}",
            serde_json::json!({
                "supervisor_stopped": state.owned.is_none()
                    && state.local_unowned.is_empty()
                    && state.foreign.is_empty(),
                "crash_marker": failed.is_file(),
                "failure_build": failure_build,
                "configured": paths.config.try_exists()?
                    || crate::cloud_outbox::disabled_config_path_at(&paths.config)?.try_exists()?,
                "disabled": crate::cloud_outbox::is_disabled_at(&paths.config)?,
                "cloud_writer": policy.cloud_writer,
                "route_only": route_credentials_for_policy(&paths, &policy)?.is_some(),
            })
        );
        return Ok(0);
    }
    let mut code = match &state.owned {
        Some(owner) => {
            if owner.mode == WriterMode::RouteOnly {
                println!(
                    "cloud route lease running, no replication (supervisor pid {})",
                    owner.pid
                );
            } else if owner.mode == WriterMode::LoopsOnly {
                println!(
                    "fleet loops running on federation coordinator leases, cloud off (supervisor pid {})",
                    owner.pid
                );
            } else {
                println!("cloud writer running (supervisor pid {})", owner.pid);
            }
            0
        }
        None if state.local_unowned.is_empty() => {
            // "stopped" alone reads as a deliberate choice, which is how a
            // writer disabled by mistake survived every look at this command.
            // Say which of the two it is, and name the one command that undoes it.
            if route_credentials(&paths)?.is_some() {
                println!(
                    "cloud route lease stopped (machines.<this machine>.cloud_route: true); the daemon restarts it within a minute"
                );
            } else if configured_off()? {
                println!(
                    "cloud writer stopped (off by machine policy; `tm app relay on` re-enables it)"
                );
            } else if crate::cloud_outbox::is_disabled_at(&paths.config)? {
                println!(
                    "cloud writer stopped and DISABLED (credentials retained at {})",
                    crate::cloud_outbox::disabled_config_path_at(&paths.config)?.display()
                );
                println!(
                    "this machine publishes nothing to the fleet; `tm app relay writer start` re-enables it"
                );
            } else {
                println!("cloud writer stopped");
            }
            1
        }
        None => {
            println!(
                "cloud writer ownership missing or invalid (supervisor pids {})",
                pid_list(&state.local_unowned)
            );
            1
        }
    };
    if state.owned.is_some() && !state.local_unowned.is_empty() {
        println!(
            "cloud writer has unowned duplicate supervisors (pids {})",
            pid_list(&state.local_unowned)
        );
        code = 1;
    }
    if !state.foreign.is_empty() {
        println!(
            "other cloud writer supervisors are running outside {} (pids {})",
            paths.state_dir.display(),
            pid_list(&state.foreign)
        );
        code = 1;
    }
    if failed.is_file() {
        if let Ok(bytes) = fs::read(&failed) {
            if let Ok(marker) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                if let Some(last_failure) = marker.get("lastFailure").and_then(|v| v.as_str()) {
                    println!(
                        "cloud writer crash-loop marker: {} ({last_failure})",
                        failed.display()
                    );
                } else {
                    println!("cloud writer crash-loop marker: {}", failed.display());
                }
            } else {
                println!("cloud writer crash-loop marker: {}", failed.display());
            }
        } else {
            println!("cloud writer crash-loop marker: {}", failed.display());
        }
        code = 1;
    }
    Ok(code)
}

/// Turn the cloud writer on or off for every machine: `machines.defaults.cloud_writer`
/// in the tree's `fleet.json`, published through the context writer when there is one.
pub fn set_fleet_cloud(enabled: bool) -> Result<i32> {
    let repo = crate::global_context::context_repo()?;
    let managed = repo.is_dir().then_some(());
    let target = if managed.is_some() {
        let writer = crate::global_context::credential_writer()?;
        if crate::machine::Machine::load_or_init()?.id() != writer {
            bail!("change fleet cloud policy on the context writer {writer}");
        }
        repo.join(crate::account_credentials::REGISTRY_SOURCE)
    } else {
        crate::paths::config_dir()?.join(crate::account_credentials::REGISTRY_SOURCE)
    };
    let mut document: serde_json::Value = match fs::read(&target) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("read {}", target.display()))?
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(error) => return Err(error).with_context(|| format!("read {}", target.display())),
    };
    crate::tree::merge(
        &mut document,
        serde_json::json!({ "machines": { "defaults": { "cloud_writer": enabled } } }),
    );
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    fs::write(&target, serde_json::to_vec_pretty(&document)?)
        .with_context(|| format!("write {}", target.display()))?;
    if managed.is_some() {
        let commit = crate::global_context::publish()?;
        println!("published context {commit}");
        crate::commands::context_manager::run(crate::cli::GlobalContextRequest {
            git_lock_fd: None,
            source_commit: None,
            source_repository: None,
            command: crate::cli::GlobalContextCommand::Deploy {
                machine: None,
                all: true,
                commit: None,
                overwrite_target: Vec::new(),
                reviewed_sha256: Vec::new(),
            },
        })?;
    }
    let _ = ensure_running();
    crate::sync::writer::bump_cloud_lifecycle_generation();
    println!(
        "cloud is {} fleet-wide (machines.defaults.cloud_writer: {enabled})",
        if enabled { "on" } else { "off" }
    );
    Ok(0)
}

pub fn fleet_status(json: bool) -> Result<i32> {
    let fleet_cloud_writer = crate::cloud_outbox::fleet_policy_on();
    if json {
        let paths = WriterPaths::load()?;
        let _lock = LifecycleLock::acquire(&paths.lock)?;
        let state = inspect(&paths)?;
        let policy = crate::windows::configured_local_policy()?;
        let machines = crate::commands::federated::DaemonClient::load_fleet()
            .and_then(|client| client.get_json::<Vec<serde_json::Value>>("/api/machines"))
            .ok();
        println!(
            "{}",
            serde_json::json!({
                "fleet_cloud_writer": fleet_cloud_writer,
                "local_cloud_writer": policy.cloud_writer,
                "local_route_only": route_credentials_for_policy(&paths, &policy)?.is_some(),
                "supervisor_stopped": state.owned.is_none()
                    && state.local_unowned.is_empty()
                    && state.foreign.is_empty(),
                "configured": paths.config.try_exists()?
                    || crate::cloud_outbox::disabled_config_path_at(&paths.config)?.try_exists()?,
                "disabled": crate::cloud_outbox::is_disabled_at(&paths.config)?,
                "machines": machines,
            })
        );
        return Ok(0);
    }
    println!(
        "fleet cloud policy: {} (machines.defaults.cloud_writer: {fleet_cloud_writer}; `{}` {})",
        if fleet_cloud_writer { "on" } else { "off" },
        if fleet_cloud_writer {
            "tm app relay off"
        } else {
            "tm app relay on"
        },
        if fleet_cloud_writer {
            "turns it off"
        } else {
            "re-enables it"
        }
    );
    let _ = status(false)?;
    Ok(0)
}

/// Read the supervised writer state without printing or mutating it. Fleet
/// reads use this to distinguish a stopped writer from a healthy supervisor
/// whose loopback registration has not arrived yet.
pub(crate) fn supervisor_is_ready() -> Result<bool> {
    supervisor_is_ready_at(&WriterPaths::load()?)
}

fn supervisor_is_ready_at(paths: &WriterPaths) -> Result<bool> {
    // lifecycle operations replace the record atomically. their lock also covers
    // status scans, so lock contention says nothing about writer availability.
    if crate::supervisor::failure_path(&paths.state_dir, "cloud-writer").is_file() {
        return Ok(false);
    }
    let bytes = match fs::read(&paths.pid) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).with_context(|| format!("read {}", paths.pid.display())),
    };
    let owner: SupervisorRecord =
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", paths.pid.display()))?;
    owner.validates(paths)
}

#[derive(Debug, PartialEq, Eq)]
enum StopOutcome {
    NotRunning {
        foreign: Vec<u32>,
    },
    RefusedUnowned {
        pids: Vec<u32>,
        foreign: Vec<u32>,
    },
    Stopped {
        pid: u32,
        remaining_unowned: Vec<u32>,
        foreign: Vec<u32>,
    },
}

fn wait_for_exit(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !crate::session::pid_is_live(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    !crate::session::pid_is_live(pid)
}

fn signal_owned(owner: &SupervisorRecord, paths: &WriterPaths, signal: i32) -> Result<bool> {
    if !owner.validates(paths)? {
        return Ok(false);
    }
    let pid = i32::try_from(owner.pid).context("cloud writer pid exceeds pid_t")?;
    if unsafe { libc::getpgid(pid) } != pid {
        return Ok(false);
    }
    if unsafe { libc::kill(-pid, signal) } == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(true)
    } else {
        Err(error).context("signal cloud writer process group")
    }
}

#[cfg(test)]
fn stop_at(paths: &WriterPaths) -> Result<StopOutcome> {
    let _lock = LifecycleLock::acquire(&paths.lock)?;
    stop_at_locked(paths)
}

fn stop_at_locked(paths: &WriterPaths) -> Result<StopOutcome> {
    let state = inspect(paths)?;
    let Some(owner) = state.owned else {
        return if state.local_unowned.is_empty() {
            Ok(StopOutcome::NotRunning {
                foreign: state.foreign,
            })
        } else {
            Ok(StopOutcome::RefusedUnowned {
                pids: state.local_unowned,
                foreign: state.foreign,
            })
        };
    };
    let pid = owner.pid;
    if !signal_owned(&owner, paths, libc::SIGTERM)? {
        bail!("cloud writer ownership changed before stop; no signal was sent");
    }
    if !wait_for_exit(pid, Duration::from_secs(2)) {
        if !signal_owned(&owner, paths, libc::SIGKILL)? {
            bail!("cloud writer ownership changed during stop; SIGKILL was not sent");
        }
        if !wait_for_exit(pid, Duration::from_secs(1)) {
            bail!("cloud writer supervisor pid {pid} did not exit");
        }
    }
    remove_record_if_owned(&paths.pid, &owner)?;
    let remaining = inspect(paths)?;
    Ok(StopOutcome::Stopped {
        pid,
        remaining_unowned: remaining.local_unowned,
        foreign: remaining.foreign,
    })
}

fn stop_and_disable_at(paths: &WriterPaths) -> Result<StopOutcome> {
    let _lock = LifecycleLock::acquire(&paths.lock)?;
    let configured = crate::cloud_outbox::can_disable_config_at(&paths.config)?;
    let outcome = stop_at_locked(paths)?;
    if !matches!(outcome, StopOutcome::RefusedUnowned { .. }) && configured {
        crate::cloud_outbox::disable_config_at(&paths.config)?;
        crate::sync::writer::bump_cloud_lifecycle_generation();
    }
    Ok(outcome)
}

fn print_foreign_supervisors(paths: &WriterPaths, pids: &[u32]) {
    if !pids.is_empty() {
        eprintln!(
            "other cloud writer supervisors remain outside {} (pids {}); no signal was sent to them",
            paths.state_dir.display(),
            pid_list(pids)
        );
    }
}

pub fn stop() -> Result<i32> {
    let paths = WriterPaths::load()?;
    let outcome = stop_and_disable_at(&paths)?;
    match outcome {
        StopOutcome::NotRunning { foreign } => {
            eprintln!("cloud writer is stopped and disabled");
            print_foreign_supervisors(&paths, &foreign);
            Ok(if foreign.is_empty() { 0 } else { 1 })
        }
        StopOutcome::RefusedUnowned { pids, foreign } => {
            eprintln!(
                "cloud writer supervisor ownership is missing or invalid (pids {}); refusing to signal an unowned process group",
                pid_list(&pids)
            );
            print_foreign_supervisors(&paths, &foreign);
            Ok(1)
        }
        StopOutcome::Stopped {
            pid,
            remaining_unowned,
            foreign,
        } => {
            eprintln!("cloud writer stopped (was supervisor pid {pid})");
            print_foreign_supervisors(&paths, &foreign);
            if remaining_unowned.is_empty() && foreign.is_empty() {
                Ok(0)
            } else {
                if !remaining_unowned.is_empty() {
                    eprintln!(
                        "unowned cloud writer supervisors remain (pids {}); no signal was sent to them",
                        pid_list(&remaining_unowned)
                    );
                }
                Ok(1)
            }
        }
    }
}

fn terminate_spawn_failure(child: &mut Child) {
    let pid = child.id() as i32;
    unsafe {
        libc::kill(-pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        if child.try_wait().ok().flatten().is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
    let _ = child.wait();
}

fn reap_supervisor(
    mut child: Child,
    pid_path: PathBuf,
    lock_path: PathBuf,
    owner: SupervisorRecord,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let _ = child.wait();
        if let Ok(_lock) = LifecycleLock::acquire(&lock_path) {
            let _ = remove_record_if_owned(&pid_path, &owner);
        }
    })
}

fn spawn_detached(paths: &WriterPaths, runtime: &Path) -> Result<()> {
    let executable = std::env::current_exe()
        .context("resolve current Team Machine executable")?
        .canonicalize()
        .context("canonicalize current Team Machine executable")?;
    if !valid_writer_runtime(runtime) {
        bail!(
            "cloud writer runtime not installed at {}",
            runtime.display()
        );
    }
    crate::cloud_outbox::sidecar_token()?;
    let log_path = crate::home_layout::prepare_writer_log(&paths.state_dir)?;
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("open {}", log_path.display()))?;
    let mut owner_bytes = [0_u8; 16];
    OsRng
        .try_fill_bytes(&mut owner_bytes)
        .expect("operating-system CSPRNG failed");
    let owner_token: String = owner_bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let mut command = Command::new(&executable);
    crate::process_env::mark_independent(&mut command);
    command
        .current_dir(&paths.state_dir)
        .args(SUPERVISE_ARGV)
        .arg(SUPERVISOR_ARGV_MARKER)
        .arg(&paths.state_dir)
        .arg(&owner_token)
        .arg(bun_program())
        .arg(&paths.config)
        .arg(runtime)
        .env("TM_CLOUD_CONFIG", &paths.config)
        .env("TM_CLOUD_SIDECAR_TOKEN_FILE", &paths.sidecar_token)
        .env("TM_HOME", &paths.state_dir)
        .env_remove("TM_CLOUD_WRITER_ROUTE_ONLY")
        .env_remove("TM_CLOUD_WRITER_LOOPS_ONLY")
        .stdin(Stdio::null())
        .stdout(log.try_clone().context("clone cloud writer log")?)
        .stderr(log);
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    match paths.mode {
        WriterMode::Full => {}
        WriterMode::RouteOnly => {
            command.env("TM_CLOUD_WRITER_ROUTE_ONLY", "1");
        }
        WriterMode::LoopsOnly => {
            command.env("TM_CLOUD_WRITER_LOOPS_ONLY", "1");
        }
    }
    let mut child = command.spawn().context("spawn cloud writer supervisor")?;
    let record = SupervisorRecord {
        version: OWNER_VERSION,
        pid: child.id(),
        owner_token,
        mode: paths.mode,
    };
    if let Err(error) = write_record(&paths.pid, &record) {
        terminate_spawn_failure(&mut child);
        return Err(error).context("write cloud writer ownership");
    }
    let owner = record;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !owner.validates(paths)? {
        if !crate::session::pid_is_live(owner.pid) || Instant::now() >= deadline {
            terminate_spawn_failure(&mut child);
            remove_record_if_owned(&paths.pid, &owner)?;
            bail!("cloud writer supervisor exited before ownership could be verified");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(reap_supervisor(
        child,
        paths.pid.clone(),
        paths.lock.clone(),
        owner,
    ));
    Ok(())
}

fn extract_failure_detail(lines: &VecDeque<String>) -> Option<String> {
    for line in lines.iter().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("at ") {
            continue;
        }
        return Some(trimmed.to_string());
    }
    None
}

/// the supervisor's log. the sink owns the open file, and the runtime's
/// stdout and stderr pumps and the supervisor's own messages all write through
/// it, so the size bound covers every byte that reaches the log.
struct LogSink {
    path: PathBuf,
    limit: u64,
    state: Mutex<LogSinkState>,
}

struct LogSinkState {
    file: File,
    written: u64,
    /// bytes at which a failed rotation may be tried again.
    retry_at: u64,
}

impl LogSink {
    fn open_append(path: &Path, truncate: bool) -> Result<File> {
        OpenOptions::new()
            .create(true)
            .truncate(truncate)
            .write(true)
            .custom_flags(libc::O_APPEND)
            .mode(0o644)
            .open(path)
            .with_context(|| format!("open {}", path.display()))
    }

    fn new(path: PathBuf, limit: u64) -> Result<Self> {
        let file = Self::open_append(&path, false)?;
        let written = file.metadata().map(|meta| meta.len()).unwrap_or(0);
        Ok(Self {
            path,
            limit,
            state: Mutex::new(LogSinkState {
                file,
                written,
                retry_at: 0,
            }),
        })
    }

    fn write_line(&self, line: &str) {
        let mut state = self.state.lock().unwrap();
        if state.written >= self.limit.max(state.retry_at) {
            match self.rotate() {
                Ok(file) => {
                    *state = LogSinkState {
                        file,
                        written: 0,
                        retry_at: 0,
                    }
                }
                Err(error) => {
                    // the old file stays the live log; look again after
                    // another stretch of output rather than failing per line.
                    state.retry_at = state.written + self.limit / 32;
                    let _ = writeln!(
                        state.file,
                        "[team-machine cloud-writer] log rotation failed: {error:#}"
                    );
                }
            }
        }
        let _ = writeln!(state.file, "{line}");
        state.written += line.len() as u64 + 1;
    }

    /// moves the full file to `<log>.1` and returns a fresh file at the log
    /// path. the caller swaps it in only on success, so every failure leaves
    /// the old file open, named as before and still the one written to.
    fn rotate(&self) -> Result<File> {
        let mut fresh_path = self.path.as_os_str().to_owned();
        fresh_path.push(".new");
        let fresh_path = PathBuf::from(fresh_path);
        let mut previous = self.path.as_os_str().to_owned();
        previous.push(".1");
        let previous = PathBuf::from(previous);
        // `.new` is never held open after a rotation, so truncating a
        // leftover one cannot touch a live file.
        let fresh = Self::open_append(&fresh_path, true)?;
        if let Err(error) = fs::rename(&self.path, &previous) {
            let _ = fs::remove_file(&fresh_path);
            return Err(error).with_context(|| format!("rename {}", self.path.display()));
        }
        if let Err(error) = fs::rename(&fresh_path, &self.path) {
            let restored = fs::rename(&previous, &self.path);
            let _ = fs::remove_file(&fresh_path);
            return Err(error).with_context(|| match restored {
                Ok(()) => format!("rename {}", fresh_path.display()),
                Err(restore) => format!(
                    "rename {} (restoring {} also failed: {restore})",
                    fresh_path.display(),
                    self.path.display()
                ),
            });
        }
        Ok(fresh)
    }
}

/// forwards one child stream into the shared log. stderr lines get an epoch
/// millis stamp and are returned through `keep` for failure detail.
fn pump_runtime_stream(
    pipe: impl std::io::Read,
    sink: &LogSink,
    stamp: bool,
    mut keep: impl FnMut(String),
) {
    use std::io::{BufRead, BufReader};
    for line in BufReader::new(pipe).lines().map_while(Result::ok) {
        // The runtime stamps no time; without one the log
        // cannot date a stall or a death. Epoch millis
        // matches the supervisor's own start line.
        if stamp {
            sink.write_line(&format!("{} {line}", crate::session::now_ms()));
        } else {
            sink.write_line(&line);
        }
        keep(line);
    }
}

pub fn supervise(
    marker: &str,
    state_dir: &Path,
    _owner_token: &str,
    bun: &Path,
    config: &Path,
    runtime: &Path,
) -> Result<i32> {
    if marker != SUPERVISOR_ARGV_MARKER {
        bail!("invalid cloud writer supervisor marker");
    }
    let shutdown = Arc::new(AtomicBool::new(false));
    let child_pid = Arc::new(AtomicU32::new(0));
    install_supervisor_signal_handler(Arc::clone(&shutdown), Arc::clone(&child_pid))?;
    let mut budget = crate::supervisor::CrashBudget::new();
    let mut backoff = 1u64;
    // A prior daemon may still own its writer briefly after this build starts.
    // Key readiness to the runtime's build so a stale successful cycle cannot
    // certify the replacement before its first drain.
    let ready = crate::home_layout::prepare_writer_readiness(state_dir)?.join(format!(
        "{}.ready",
        runtime
            .file_stem()
            .context("writer runtime has no filename")?
            .to_string_lossy()
    ));

    let log = crate::home_layout::CLOUD_WRITER_LOG.prepare_at(state_dir)?;
    let log_sink = Arc::new(LogSink::new(log, LOG_ROTATE_BYTES)?);
    log_sink.write_line(&format!(
        "[team-machine cloud-writer] supervisor pid={} started_at_ms={}",
        std::process::id(),
        crate::session::now_ms()
    ));
    let path = runtime_path(bun, std::env::var_os("PATH").as_deref());
    while config.is_file() && !shutdown.load(Ordering::SeqCst) {
        let _ = fs::remove_file(&ready);
        let _ = fs::remove_file(ready.with_extension("ready.progress"));
        let started = Instant::now();
        let mut command = Command::new(bun);
        command.arg(runtime);
        command.env("TM_CLOUD_WRITER_READY_FILE", &ready);
        if let Some(path) = &path {
            command.env("PATH", path);
        }
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut failure = match command.spawn() {
            Ok(mut child) => {
                child_pid.store(child.id(), Ordering::SeqCst);
                if shutdown.load(Ordering::SeqCst) {
                    let _ = child.kill();
                }
                let stderr_pipe = child.stderr.take();
                let stdout_pipe = child.stdout.take();
                let captured_err = Arc::new(Mutex::new(VecDeque::<String>::with_capacity(32)));
                let captured_err_clone = Arc::clone(&captured_err);
                let err_sink = Arc::clone(&log_sink);
                let out_sink = Arc::clone(&log_sink);
                let log_writer_handles = [
                    stderr_pipe.map(|pipe| {
                        std::thread::spawn(move || {
                            pump_runtime_stream(pipe, &err_sink, true, |line| {
                                let mut buf = captured_err_clone.lock().unwrap();
                                if buf.len() >= 32 {
                                    buf.pop_front();
                                }
                                buf.push_back(line);
                            })
                        })
                    }),
                    stdout_pipe.map(|pipe| {
                        std::thread::spawn(move || {
                            pump_runtime_stream(pipe, &out_sink, false, |_| {})
                        })
                    }),
                ];
                let waited = child.wait();
                child_pid.store(0, Ordering::SeqCst);
                for handle in log_writer_handles.into_iter().flatten() {
                    let _ = handle.join();
                }
                let status = waited.context("wait for cloud writer runtime")?;
                let _ = fs::remove_file(&ready);
                let _ = fs::remove_file(ready.with_extension("ready.progress"));
                if shutdown.load(Ordering::SeqCst) {
                    log_sink.write_line(
                        "[team-machine cloud-writer] shutdown signaled; stopping supervisor",
                    );
                    return Ok(0);
                }
                if status.success() {
                    log_sink.write_line(&format!("[team-machine cloud-writer] runtime exited cleanly ({status}); stopping supervisor"));
                    return Ok(0);
                }

                let captured = captured_err.lock().unwrap();
                if let Some(detail) = extract_failure_detail(&captured) {
                    format!("runtime exited with {status}: {detail}")
                } else {
                    format!("runtime exited with {status}")
                }
            }
            Err(error) => format!("failed to spawn runtime {}: {error}", runtime.display()),
        };

        // the runtime reads serve.info once at startup and every cloud call it
        // makes needs the daemon answering, so a daemon restart takes it down
        // for a reason it did not cause. charging those exits to the crash
        // budget spends all five inside one boot window (1s/2s/4s/8s backoff
        // reaches the fifth exit about 15s in, against a boot measured near
        // 17s), which stops the writer and pages someone for an outage the
        // deploy itself created. so an exit while the daemon is not serving is
        // a dependency outage: wait the restart out and start the runtime again
        // without spending the budget. classifying after the exit rather than
        // before the spawn is what lets one rule cover both ways the daemon
        // takes the runtime down (the startup ENOENT and a daemon that vanished
        // mid-drain), any number of restarts, and a restart no deploy started.
        // whether the exits that spend the budget below are this writer's fault
        // at all. a daemon that never came back inside our patience still took
        // the writer down for a reason the writer did not cause, so the marker
        // records that and clears itself the next time anything tries to start
        // the writer — otherwise a daemon restart leaves the machine with no
        // fleet projection until a human notices.
        let mut dependency_outage = false;
        if !crate::commands::daemon::is_serving() {
            log_sink.write_line(&format!("[team-machine cloud-writer] {failure}; the local daemon is not serving, so this is a dependency outage rather than a writer crash. waiting for the daemon to bind again"));
            if crate::commands::daemon::wait_for_serving("cloud-writer", &shutdown) {
                backoff = 1;
                continue;
            }
            if shutdown.load(Ordering::SeqCst) {
                log_sink.write_line(
                    "[team-machine cloud-writer] shutdown signaled; stopping supervisor",
                );
                return Ok(0);
            }
            // the daemon is not coming back on its own. stop absorbing the
            // exits so the budget still governs, and say why in the alert.
            failure = format!("{failure}; the local daemon never returned to serving");
            dependency_outage = true;
        }

        // the same rule as the daemon check above, for the other dependency
        // this writer cannot run without. every mutation it makes goes to the
        // cloud, so an exit taken while this machine has no network is that
        // outage rather than a writer crash.
        if budget.record_exit(
            Instant::now(),
            "cloud-writer",
            crate::supervisor::network_is_reachable(),
        ) {
            crate::supervisor::escalate_for_runtime(
                state_dir,
                "cloud-writer",
                &failure,
                dependency_outage,
                Some(runtime),
            )?;
            return Ok(1);
        }
        if started.elapsed() >= crate::supervisor::CRASH_BUDGET_WINDOW {
            backoff = 1;
        }
        log_sink.write_line(&format!(
            "[team-machine cloud-writer] {failure}; restarting in {backoff}s"
        ));
        if !supervisor_sleep(Duration::from_secs(backoff), &shutdown) {
            log_sink
                .write_line("[team-machine cloud-writer] shutdown signaled; stopping supervisor");
            return Ok(0);
        }
        backoff = (backoff * 2).min(32);
    }
    if !config.is_file() {
        log_sink
            .write_line("[team-machine cloud-writer] cloud config removed; stopping supervisor");
    } else {
        log_sink.write_line("[team-machine cloud-writer] shutdown signaled; stopping supervisor");
    }
    Ok(0)
}

fn supervisor_sleep(duration: Duration, shutdown: &AtomicBool) -> bool {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        if shutdown.load(Ordering::SeqCst) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

fn install_supervisor_signal_handler(
    shutdown: Arc<AtomicBool>,
    child_pid: Arc<AtomicU32>,
) -> Result<()> {
    use signal_hook::consts::signal::{SIGINT, SIGTERM};
    use signal_hook::iterator::Signals;

    let mut signals = Signals::new([SIGTERM, SIGINT])
        .context("install cloud writer supervisor signal handler")?;
    std::thread::spawn(move || {
        if signals.forever().next().is_some() {
            shutdown.store(true, Ordering::SeqCst);
            let pid = child_pid.load(Ordering::SeqCst);
            if pid != 0 && crate::session::pid_is_live(pid) {
                unsafe {
                    libc::kill(pid as i32, libc::SIGTERM);
                }
            }
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Barrier, Mutex};

    use super::*;

    #[test]
    fn transferred_runtime_rejects_empty_and_mismatched_payloads() {
        let root = tempfile::tempdir().unwrap();
        let executable = root.path().join("tm");
        std::fs::write(&executable, b"executable").unwrap();
        let git_sha = "0123456789abcdef0123456789abcdef01234567";
        let other_sha = "abcdef0123456789abcdef0123456789abcdef01";
        let neighbor = root.path().join(format!("cloud-writer-{other_sha}.js"));
        std::fs::write(&neighbor, b"neighbor-build-runtime").unwrap();

        let runtime_bytes = b"transferred-runtime-payload";
        let runtime_sha256 = crate::federation::sha256_hex(runtime_bytes);
        let target = root.path().join(format!("cloud-writer-{git_sha}.js"));

        assert!(!target.exists());
        install_transferred_runtime(&executable, git_sha, b"", &runtime_sha256).unwrap_err();
        install_transferred_runtime(&executable, git_sha, b"other-bytes", &runtime_sha256)
            .unwrap_err();
        assert!(
            !target.exists(),
            "rejected payloads must not create a runtime"
        );
        assert_eq!(
            std::fs::read(&neighbor).unwrap(),
            b"neighbor-build-runtime",
            "a neighboring build runtime must be preserved"
        );

        // Positive control: the valid payload installs.
        install_transferred_runtime(&executable, git_sha, runtime_bytes, &runtime_sha256).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), runtime_bytes);
        // Reinstalling identical bytes is a no-op.
        install_transferred_runtime(&executable, git_sha, runtime_bytes, &runtime_sha256).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), runtime_bytes);
        assert_eq!(std::fs::read(&neighbor).unwrap(), b"neighbor-build-runtime");
    }

    struct Fixture {
        child: Option<Child>,
        pid: u32,
    }

    impl Fixture {
        fn wait(&mut self) {
            if let Some(mut child) = self.child.take() {
                let _ = child.wait();
            }
        }

        fn is_running(&mut self) -> bool {
            self.child
                .as_mut()
                .is_some_and(|child| child.try_wait().unwrap().is_none())
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            if let Some(mut child) = self.child.take() {
                if child.try_wait().ok().flatten().is_none() {
                    unsafe {
                        libc::kill(-(self.pid as i32), libc::SIGKILL);
                    }
                }
                let _ = child.wait();
            }
        }
    }

    fn test_paths(root: &Path) -> WriterPaths {
        let state_dir = root.join("state");
        fs::create_dir_all(state_dir.join("cloud-outbox")).unwrap();
        let paths = WriterPaths {
            pid: state_dir.join(PID_FILE),
            lock: state_dir.join(LOCK_FILE),
            config: state_dir.join("cloud-writer.json"),
            sidecar_token: state_dir.join("cloud-outbox/writer.token"),
            mode: WriterMode::Full,
            state_dir,
        };
        fs::write(&paths.config, "{}").unwrap();
        fs::write(&paths.sidecar_token, "token").unwrap();
        fs::write(paths.state_dir.join("serve.info"), "{}").unwrap();
        paths
    }

    fn spawn_fixture(paths: &WriterPaths, owner_token: &str, script: &str) -> Fixture {
        spawn_fixture_with_runtime(
            paths,
            owner_token,
            script,
            Some(Path::new("cloud-writer-fixture.js")),
        )
    }

    fn spawn_fixture_with_runtime(
        paths: &WriterPaths,
        owner_token: &str,
        script: &str,
        runtime: Option<&Path>,
    ) -> Fixture {
        spawn_fixture_with_marker(paths, owner_token, script, SUPERVISOR_ARGV_MARKER, runtime)
    }

    fn spawn_fixture_with_marker(
        paths: &WriterPaths,
        owner_token: &str,
        script: &str,
        marker: &str,
        runtime: Option<&Path>,
    ) -> Fixture {
        let fixture_path = paths
            .state_dir
            .join(format!("supervisor-fixture-{owner_token}.sh"));
        fs::write(&fixture_path, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&fixture_path, fs::Permissions::from_mode(0o700)).unwrap();
        let mut command = Command::new(&fixture_path);
        crate::process_env::mark_independent(&mut command);
        command
            .arg(marker)
            .arg(&paths.state_dir)
            .arg(owner_token)
            .arg("bun-fixture")
            .arg(&paths.config);
        if let Some(runtime) = runtime {
            command.arg(runtime);
        }
        command
            .env("TM_CLOUD_CONFIG", &paths.config)
            .env("TM_CLOUD_SIDECAR_TOKEN_FILE", &paths.sidecar_token)
            .env("TM_SERVE_INFO", paths.state_dir.join("serve.info"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        let child = command.spawn().unwrap();
        let pid = child.id();
        let fixture = Fixture {
            child: Some(child),
            pid,
        };
        let owner = SupervisorRecord {
            version: OWNER_VERSION,
            pid,
            owner_token: owner_token.to_string(),
            mode: WriterMode::Full,
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        while !owner.validates(paths).unwrap() {
            assert!(
                Instant::now() < deadline,
                "fixture ownership was never observable"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        fixture
    }

    fn write_fixture_record(paths: &WriterPaths, fixture: &Fixture, token: &str) {
        write_record(
            &paths.pid,
            &SupervisorRecord {
                version: OWNER_VERSION,
                pid: fixture.pid,
                owner_token: token.to_string(),
                mode: WriterMode::Full,
            },
        )
        .unwrap();
    }

    #[test]
    fn writer_readiness_ignores_lifecycle_contention_and_preserves_identity_checks() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        assert!(!supervisor_is_ready_at(&paths).unwrap());
        let mut fixture = spawn_fixture(&paths, "readiness-owner", "while :; do sleep 30; done");
        write_fixture_record(&paths, &fixture, "readiness-owner");
        let original = fs::read(&paths.pid).unwrap();
        assert!(supervisor_is_ready_at(&paths).unwrap());
        let lock = LifecycleLock::acquire(&paths.lock).unwrap();
        assert!(fixture.is_running());
        assert!(supervisor_is_ready_at(&paths).unwrap());
        assert_eq!(fs::read(&paths.pid).unwrap(), original);

        write_fixture_record(&paths, &fixture, "wrong-owner");
        let wrong_owner = fs::read(&paths.pid).unwrap();
        assert!(!supervisor_is_ready_at(&paths).unwrap());
        assert_eq!(fs::read(&paths.pid).unwrap(), wrong_owner);
        write_fixture_record(&paths, &fixture, "readiness-owner");
        let failed = crate::supervisor::failure_path(&paths.state_dir, "cloud-writer");
        fs::write(&failed, "failure marker").unwrap();
        assert!(!supervisor_is_ready_at(&paths).unwrap());
        assert_eq!(fs::read(&paths.pid).unwrap(), original);
        fs::remove_file(&failed).unwrap();
        assert!(supervisor_is_ready_at(&paths).unwrap());
        drop(lock);
        assert!(supervisor_is_ready_at(&paths).unwrap());

        assert!(matches!(
            stop_at(&paths).unwrap(),
            StopOutcome::Stopped { .. }
        ));
        fixture.wait();
        write_fixture_record(&paths, &fixture, "readiness-owner");
        assert!(!supervisor_is_ready_at(&paths).unwrap());
        assert_eq!(fs::read(&paths.pid).unwrap(), original);
        fs::write(&paths.pid, b"malformed ownership record").unwrap();
        assert!(supervisor_is_ready_at(&paths).is_err());
        assert_eq!(fs::read(&paths.pid).unwrap(), b"malformed ownership record");
    }

    #[test]
    fn concurrent_ensure_spawns_one_supervisor() {
        let root = tempfile::tempdir().unwrap();
        let paths = Arc::new(test_paths(root.path()));
        let fixtures = Arc::new(Mutex::new(Vec::new()));
        let barrier = Arc::new(Barrier::new(2));
        let mut threads = Vec::new();
        for index in 0..2 {
            let paths = Arc::clone(&paths);
            let fixtures = Arc::clone(&fixtures);
            let barrier = Arc::clone(&barrier);
            threads.push(std::thread::spawn(move || {
                barrier.wait();
                ensure_running_at(&paths, None, |paths| {
                    let token = format!("owner-{index}");
                    let fixture = spawn_fixture(paths, &token, "while :; do sleep 30; done");
                    write_fixture_record(paths, &fixture, &token);
                    fixtures.lock().unwrap().push(fixture);
                    Ok(())
                })
                .unwrap()
            }));
        }
        let mut outcomes = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect::<Vec<_>>();
        outcomes.sort_unstable();
        assert_eq!(outcomes, vec![false, true]);
        assert_eq!(fixtures.lock().unwrap().len(), 1);

        assert!(matches!(
            stop_at(&paths).unwrap(),
            StopOutcome::Stopped {
                remaining_unowned,
                ..
            } if remaining_unowned.is_empty()
        ));
        fixtures.lock().unwrap()[0].wait();
    }

    #[test]
    fn stop_signals_only_the_validated_owned_group() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        let mut owned = spawn_fixture(&paths, "owned", "while :; do sleep 30; done");
        write_fixture_record(&paths, &owned, "owned");
        let mut unowned = spawn_fixture(&paths, "unowned", "while :; do sleep 30; done");

        assert!(matches!(
            stop_at(&paths).unwrap(),
            StopOutcome::Stopped {
                pid,
                remaining_unowned,
                ..
            } if pid == owned.pid && remaining_unowned == vec![unowned.pid]
        ));
        owned.wait();
        assert!(unowned.is_running());
    }

    #[test]
    fn stop_requires_a_durable_config_transition_before_signaling() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        let config = crate::cloud_outbox::test_config(root.path(), "net-test");
        fs::write(&paths.config, serde_json::to_vec(&config).unwrap()).unwrap();
        fs::set_permissions(&paths.config, fs::Permissions::from_mode(0o600)).unwrap();
        let disabled = crate::cloud_outbox::disabled_config_path_at(&paths.config).unwrap();
        fs::write(&disabled, serde_json::to_vec(&config).unwrap()).unwrap();
        fs::set_permissions(&disabled, fs::Permissions::from_mode(0o600)).unwrap();

        let mut fixture = spawn_fixture(&paths, "owned", "while :; do sleep 30; done");
        write_fixture_record(&paths, &fixture, "owned");
        assert!(stop_and_disable_at(&paths).is_err());
        assert!(fixture.is_running());
        assert!(paths.config.is_file());

        fs::remove_file(&disabled).unwrap();
        assert!(matches!(
            stop_and_disable_at(&paths).unwrap(),
            StopOutcome::Stopped {
                remaining_unowned,
                ..
            } if remaining_unowned.is_empty()
        ));
        fixture.wait();
        assert!(!paths.config.exists());
        assert!(disabled.is_file());
    }

    #[test]
    fn policy_off_refuses_configured_writer_before_runtime_or_supervisor_actions() {
        let (mut env, home) = crate::test_env::EnvGuard::isolated_home();
        env.remove_var("TM_CLOUD_CONFIG");
        env.set_var("TM_STATE_DIR", home.path());
        fs::write(
            home.join("config/engine.yaml"),
            "schema: 1\nmachines:\n  defaults: {cloud_writer: false}\n",
        )
        .unwrap();
        let paths = WriterPaths::load().unwrap();
        let config = crate::cloud_outbox::test_config(home.path(), "net-configured");
        let retained = serde_json::to_vec(&config).unwrap();
        fs::write(&paths.config, &retained).unwrap();
        fs::set_permissions(&paths.config, fs::Permissions::from_mode(0o600)).unwrap();
        let failure = crate::supervisor::failure_path(home.path(), "cloud-writer");
        fs::write(&failure, "retained failure").unwrap();

        assert!(!crate::cloud_outbox::is_configured());
        assert!(
            crate::cloud_outbox::CloudWriterConfig::load()
                .unwrap()
                .is_none()
        );
        assert!(
            crate::cloud_outbox::CloudWriterConfig::load_installed()
                .unwrap()
                .is_some()
        );
        assert!(!command_transport_available());
        let mut fixture = spawn_fixture(&paths, "policy-off-owner", "while :; do sleep 30; done");
        write_fixture_record(&paths, &fixture, "policy-off-owner");
        assert!(fixture.is_running());
        assert!(!ensure_running().unwrap());
        fixture.wait();
        assert!(!fixture.is_running());
        for foreground in [false, true] {
            let error = start(foreground, "").unwrap_err();
            assert!(error.to_string().contains("machine policy"), "{error:#}");
        }
        assert_eq!(fs::read(&paths.config).unwrap(), retained);
        assert!(
            !crate::cloud_outbox::disabled_config_path_at(&paths.config)
                .unwrap()
                .exists()
        );
        assert!(!paths.pid.exists());
        assert!(!paths.sidecar_token.exists());
        assert_eq!(fs::read_to_string(&failure).unwrap(), "retained failure");
    }
}
