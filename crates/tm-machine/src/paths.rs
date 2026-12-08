use std::fs;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};

static PRIVATE_WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// atomically replace one owner-only file without exposing partial or group-readable bytes. credential
/// stores and generated harness homes share this path so permission and fsync behavior cannot drift.
pub fn atomic_write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    atomic_write_with_mode(path, bytes, 0o600)
}

pub fn read_json_opt<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .with_context(|| format!("parse {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

pub fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))
}

pub fn atomic_write_json_private(path: &Path, value: &impl serde::Serialize) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    atomic_write_private(path, &bytes)
}

/// the one temp-file, fsync and rename implementation behind every atomic write. `mode` applies on unix
/// regardless of the process umask.
pub fn atomic_write_with_mode(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    let counter = PRIVATE_WRITE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("private-file");
    let temp = path.with_file_name(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        counter
    ));
    let written = (|| -> Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(mode);
        }
        let mut file = options
            .open(&temp)
            .with_context(|| format!("create {}", temp.display()))?;
        #[cfg(unix)]
        file.set_permissions(fs::Permissions::from_mode(mode))
            .with_context(|| format!("chmod {}", temp.display()))?;
        #[cfg(not(unix))]
        let _ = mode;
        file.write_all(bytes)
            .with_context(|| format!("write {}", temp.display()))?;
        file.sync_all()
            .with_context(|| format!("sync {}", temp.display()))?;
        fs::rename(&temp, path).with_context(|| format!("replace {}", path.display()))
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
        return written;
    }
    fs::File::open(parent)
        .and_then(|dir| dir.sync_all())
        .with_context(|| format!("sync {}", parent.display()))
}

/// home-directory children macOS gates behind a privacy (TCC) prompt. touching any path inside one,
/// even a `stat` of a would-be `.git`, prompts the user, and the daemon walks the filesystem unattended.
/// nothing Team Machine walks on its own may enter these, so every walker shares this list.
pub const MACOS_PRIVATE_HOME_DIRS: [&str; 7] = [
    "Desktop",
    "Documents",
    "Downloads",
    "Library",
    "Movies",
    "Music",
    "Pictures",
];

/// home directory recorded for the current uid by the operating system. spawn policy uses this instead
/// of `HOME` or `TM_HOME`, which a child process can replace before invoking `tm`.
#[cfg(unix)]
pub fn login_home_dir() -> Result<PathBuf> {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStringExt;

    let uid = unsafe { libc::geteuid() };
    let suggested = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
    let mut buffer = vec![0_u8; suggested.max(16_384) as usize];
    loop {
        let mut password = std::mem::MaybeUninit::<libc::passwd>::zeroed();
        let mut result = std::ptr::null_mut();
        let status = unsafe {
            libc::getpwuid_r(
                uid,
                password.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut result,
            )
        };
        if status == libc::ERANGE {
            buffer.resize(buffer.len() * 2, 0);
            continue;
        }
        if status != 0 {
            return Err(std::io::Error::from_raw_os_error(status))
                .context("resolve login home directory");
        }
        if result.is_null() {
            bail!("no login account found for uid {uid}");
        }
        let bytes = unsafe { CStr::from_ptr((*result).pw_dir) }.to_bytes();
        if bytes.is_empty() {
            bail!("login account for uid {uid} has no home directory");
        }
        return Ok(PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec())));
    }
}

#[cfg(not(unix))]
pub fn login_home_dir() -> Result<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .context("login home directory is not set")
}

pub fn home_dir() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("TM_HOME") {
        return Ok(PathBuf::from(path));
    }

    #[cfg(any(test, feature = "test-support"))]
    {
        static TEST_HOME: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
        let home = TEST_HOME.get_or_init(|| tempfile::tempdir().expect("create the test TM_HOME"));
        Ok(home.path().to_path_buf())
    }

    #[cfg(not(any(test, feature = "test-support")))]
    {
        let home = std::env::var_os("HOME").context("HOME is not set")?;
        Ok(PathBuf::from(home).join(".team-machine"))
    }
}

pub fn daemon_runtime_path_at(root: &Path, name: &str) -> Result<PathBuf> {
    Ok(root.join("runtime/daemon").join(name))
}

pub fn daemon_runtime_path(name: &str) -> Result<PathBuf> {
    let path = daemon_runtime_path_at(&state_dir()?, name)?;
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    Ok(path)
}

pub fn config_dir() -> Result<PathBuf> {
    Ok(home_dir()?.join("config"))
}

pub fn config_file(name: &str) -> Result<PathBuf> {
    Ok(config_dir()?.join(name))
}

pub fn state_dir() -> Result<PathBuf> {
    home_dir()
}

/// canonicalize `path` through its deepest existing ancestor so non-existent paths under symlinked
/// directories (macOS `/tmp` -> `/private/tmp`) compare consistently.
pub fn canonical_or_ancestor(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    let mut missing = Vec::new();
    let mut current = path;
    while let Some(name) = current.file_name() {
        missing.push(name.to_os_string());
        let Some(parent) = current.parent() else {
            break;
        };
        if let Ok(canon) = fs::canonicalize(parent) {
            let mut out = canon;
            for part in missing.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        current = parent;
    }
    path.to_path_buf()
}

pub fn is_default_state_dir() -> Result<bool> {
    let active = state_dir()?;
    let real = login_home_dir()?.join(".team-machine");
    Ok(canonical_or_ancestor(&active) == canonical_or_ancestor(&real))
}

/// bring the state directory into existence: the machine's deliberate bootstrap and the only thing
/// allowed to create it. a state directory missing on a long-running machine is an anomaly, and a stray
/// process recreating it would mint a new machine identity and keypair and split durable state.
pub fn create_state_dir() -> Result<()> {
    ensure_state_dir_at(&state_dir()?)
}

/// the state directory, refusing to continue when it does not exist, so a directory that vanishes under
/// a running system stops the process instead of being rebuilt around a fresh identity.
pub fn require_state_dir() -> Result<PathBuf> {
    let path = state_dir()?;
    if path.is_dir() {
        return Ok(path);
    }
    bail!(
        "state directory {} does not exist. On a new machine, run `tm setup`. \
         On an established one it means the directory moved or was deleted while Team Machine \
         was running: restore it rather than letting a process recreate it, which would mint \
         a second machine identity.",
        path.display()
    )
}

fn ensure_state_dir_at(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder
            .create(path)
            .with_context(|| format!("failed to create {}", path.display()))?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("chmod 0700 {}", path.display()))?;
    }
    #[cfg(not(unix))]
    fs::create_dir_all(path).with_context(|| format!("failed to create {}", path.display()))?;
    Ok(())
}

/// the daemon's stdout log: launchd's `StandardOutPath` and where the tracing subscriber writes. a const
/// because `daemon::render_plist` builds the same path from an explicit state dir.
pub const DAEMON_OUT_LOG_FILE: &str = "daemon.out.log";
pub const DAEMON_ERR_LOG_FILE: &str = "daemon.err.log";

pub const TUNNEL_LOG_FILE: &str = "tunnel.log";

pub fn daemon_out_log_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("logs").join(DAEMON_OUT_LOG_FILE))
}

pub fn daemon_err_log_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("logs").join(DAEMON_ERR_LOG_FILE))
}

pub fn tunnel_log_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("logs").join(TUNNEL_LOG_FILE))
}

/// every append-forever log the daemon owns, so [`crate::log_rotation`] cannot drift from the writers.
/// all are opened `O_APPEND`, which makes copy-truncate rotation safe for them.
pub fn daemon_log_paths() -> Result<Vec<PathBuf>> {
    Ok(vec![
        daemon_out_log_path()?,
        daemon_err_log_path()?,
        tunnel_log_path()?,
    ])
}

/// set beside a replaced `HOME` (an agy account's profile mirror) so `tm` run inside that session still
/// reads the owner's paths.
pub const OWNER_HOME_ENV: &str = "TM_OWNER_HOME";

/// the home that `~` in Team Machine config means: `HOME`, unless a launcher replaced it for the harness
/// and kept the owner's in [`OWNER_HOME_ENV`].
pub fn owner_home() -> Option<std::ffi::OsString> {
    std::env::var_os(OWNER_HOME_ENV).or_else(|| std::env::var_os("HOME"))
}

/// expand a leading `~`/`~/` and any `$HOME` in a config-supplied path to the owner's home; the value is
/// untouched when no home is set or there is nothing to expand.
pub fn expand_home(value: &str) -> String {
    let Some(home) = owner_home().map(|h| h.to_string_lossy().into_owned()) else {
        return value.to_string();
    };
    let value = if value == "~" {
        home.clone()
    } else if let Some(rest) = value.strip_prefix("~/") {
        format!("{home}/{rest}")
    } else {
        value.to_string()
    };
    value.replace("$HOME", &home)
}

pub fn sessions_dir() -> Result<PathBuf> {
    let dir = state_dir()?.join("sessions");
    ensure_dir(&dir)?;
    Ok(dir)
}

pub fn startup_prompt_marker_path(session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    Ok(sessions_dir()?.join(format!("{session_id}.startup-prompt")))
}

/// briefs outlive their sessions, so they live below `sessions_dir()` rather than in it: every session
/// listing walks that directory's entries.
pub fn launch_briefs_dir() -> Result<PathBuf> {
    let dir = sessions_dir()?.join("briefs");
    ensure_dir(&dir)?;
    Ok(dir)
}

pub fn session_locks_dir() -> Result<PathBuf> {
    let dir = sessions_dir()?.join("locks");
    ensure_dir(&dir)?;
    Ok(dir)
}

pub fn launch_brief_path(session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    let path = launch_briefs_dir()?.join(format!("{session_id}.brief"));
    if !path.exists() {
        let legacy = sessions_dir()?.join(format!("{session_id}.brief"));
        if legacy.exists() {
            let _ = std::fs::rename(&legacy, &path);
        }
    }
    Ok(path)
}

/// the deferred first prompt of an idle start (`tm session respawn --idle`): consumed and prepended
/// exactly once by the replacement's first submitted send.
pub fn pending_context_path(session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    Ok(sessions_dir()?.join(format!("{session_id}.pending-context")))
}

pub fn owner_status_digest_path(session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    Ok(sessions_dir()?.join(format!("{session_id}.owner-status-digest")))
}

pub fn scopes_dir() -> Result<PathBuf> {
    let dir = state_dir()?.join("scopes");
    ensure_dir(&dir)?;
    Ok(dir)
}

pub fn scope_dir(scope: &str) -> Result<PathBuf> {
    validate_scope_component(scope)?;
    let dir = scopes_dir()?.join(scope);
    ensure_dir(&dir)?;
    Ok(dir)
}

pub fn scope_logs_dir(scope: &str) -> Result<PathBuf> {
    let dir = scope_dir(scope)?.join("logs");
    ensure_dir(&dir)?;
    Ok(dir)
}

pub fn scope_summaries_dir(scope: &str) -> Result<PathBuf> {
    let dir = scope_dir(scope)?.join("summaries");
    ensure_dir(&dir)?;
    Ok(dir)
}

pub fn scope_sessions_dir(scope: &str) -> Result<PathBuf> {
    let dir = scope_dir(scope)?.join("sessions");
    ensure_dir(&dir)?;
    Ok(dir)
}

pub fn scope_artifacts_dir(scope: &str) -> Result<PathBuf> {
    let dir = scope_dir(scope)?.join("artifacts");
    ensure_dir(&dir)?;
    Ok(dir)
}

pub fn scope_artifact_manifests_dir(scope: &str) -> Result<PathBuf> {
    let dir = scope_artifacts_dir(scope)?.join("manifests");
    ensure_dir(&dir)?;
    Ok(dir)
}

/// where `handoff --full` parks a source session's complete denoised transcript, so the recipient reads
/// the file instead of having the history inlined into its first prompt.
pub fn scope_handoffs_dir(scope: &str) -> Result<PathBuf> {
    let dir = scope_artifacts_dir(scope)?.join("handoffs");
    ensure_dir(&dir)?;
    Ok(dir)
}

pub fn scope_workflow_runs_dir(scope: &str) -> Result<PathBuf> {
    let dir = scope_dir(scope)?.join("workflow-runs");
    ensure_dir(&dir)?;
    Ok(dir)
}

pub fn artifact_manifest_path(scope: &str, session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    Ok(scope_artifact_manifests_dir(scope)?.join(format!("{session_id}.json")))
}

/// the one-way sync narrowing a lead applies to a session after launch. it lives beside the manifests,
/// not inside one, so manifest rewrites by the running wrapper can never drop it.
pub fn artifact_sync_narrowing_path(scope: &str, session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    Ok(scope_artifacts_dir(scope)?
        .join("narrowing")
        .join(format!("{session_id}.json")))
}

pub fn raw_session_dir(scope: &str, session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    let dir = scope_dir(scope)?.join("raw").join(session_id);
    ensure_dir(&dir)?;
    Ok(dir)
}

pub fn checkpoint_dir(scope: &str, checkpoint_id: &str) -> Result<PathBuf> {
    validate_checkpoint_id(checkpoint_id)?;
    let dir = scope_dir(scope)?.join("checkpoints").join(checkpoint_id);
    ensure_dir(&dir)?;
    Ok(dir)
}

pub fn checkpoints_root(scope: &str) -> Result<PathBuf> {
    Ok(scope_dir(scope)?.join("checkpoints"))
}

pub fn record_path(session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    Ok(sessions_dir()?.join(format!("{session_id}.json")))
}

/// filename (within `sessions_dir()`) of a session's control socket: the one owner of the `<id>.sock`
/// naming, so the orphan-socket reaper's keep-names cannot drift.
pub fn socket_file_name(session_id: &str) -> String {
    format!("{session_id}.sock")
}

pub fn socket_path(session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    session_socket_path(socket_file_name(session_id))
}

fn session_socket_location(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    #[cfg(unix)]
    if path.as_os_str().len()
        >= size_of::<libc::sockaddr_un>() - std::mem::offset_of!(libc::sockaddr_un, sun_path)
    {
        use aws_lc_rs::digest::{SHA256, digest};

        let hash = digest(&SHA256, dir.as_os_str().as_encoded_bytes());
        let key = u128::from_be_bytes(hash.as_ref()[..16].try_into().unwrap());
        // safety: geteuid has no inputs and does not mutate state.
        let uid = unsafe { libc::geteuid() };
        return PathBuf::from(format!("/tmp/tm-sessions-{uid}-{key:032x}/s")).join(name);
    }
    path
}

fn session_socket_path(name: String) -> Result<PathBuf> {
    let dir = sessions_dir()?;
    let path = session_socket_location(&dir, &name);
    #[cfg(unix)]
    if let Some(alias) = path.parent().filter(|parent| *parent != dir) {
        let parent = alias.parent().context("missing socket alias directory")?;
        if let Err(error) = fs::DirBuilder::new().mode(0o700).create(parent)
            && error.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(error).with_context(|| format!("create {}", parent.display()));
        }
        let meta = fs::symlink_metadata(parent)?;
        anyhow::ensure!(
            meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
            "socket alias directory {} is not private",
            parent.display()
        );
        let target = std::path::absolute(dir)?;
        if let Err(error) = std::os::unix::fs::symlink(&target, alias)
            && (error.kind() != std::io::ErrorKind::AlreadyExists
                || fs::read_link(alias)? != target)
        {
            return Err(error).with_context(|| format!("link {}", alias.display()));
        }
    }
    Ok(path)
}

/// per-session registry of sites exposed by `tm share <port>`, read by the daemon for `/api/sites`.
/// its own dir, not `sessions_dir()`, which is scanned for session records.
pub fn sites_dir() -> Result<PathBuf> {
    let dir = state_dir()?.join("state/sites");
    ensure_dir(&dir)?;
    Ok(dir)
}

/// per-session explicit share registry: one retained file per `tm share <url
/// file
/// folder>`. file and
/// folder deliveries stay available for 30 days from the owning session's recorded exit; URL shares
/// track the live session that owns them.
pub fn shares_dir() -> Result<PathBuf> {
    let dir = state_dir()?.join("shares");
    ensure_dir(&dir)?;
    Ok(dir)
}

/// captured bytes for file shares, one directory per share id holding the file under its original
/// name, so the share stops depending on a path the agent is free to delete (scratch or `test-results`
/// directories get wiped). folder shares are not captured: browsing one reads a live tree.
pub fn share_blob_dir(share_id: &str) -> Result<PathBuf> {
    validate_path_id("share id", share_id)?;
    Ok(share_blobs_dir()?.join(share_id))
}

pub fn share_blobs_dir() -> Result<PathBuf> {
    let dir = state_dir()?.join("share-blobs");
    ensure_dir(&dir)?;
    Ok(dir)
}

/// finder-facing folder of explicit shares, rebuilt by `tm share open` from local captured blobs and URL
/// weblocs. file bodies are not copied: local files are linked, remote bodies stay on the originating
/// machine until `tm share open <id>`.
pub fn share_library_dir() -> Result<PathBuf> {
    let dir = state_dir()?.join("library");
    ensure_dir(&dir)?;
    Ok(dir)
}

pub fn tasks_dir(project_root: &Path) -> PathBuf {
    project_root.join(".team-machine").join("tasks")
}

/// optional global task lane (`~/.team-machine/tasks/`) for cross-project todos with no repo. REST-created
/// tasks with no project land here, and the daemon scans it beside every project's task dir.
pub fn global_tasks_dir() -> Result<PathBuf> {
    let dir = state_dir()?.join("tasks");
    ensure_dir(&dir)?;
    Ok(dir)
}

/// path of a single task's markdown file inside `dir`; validates the id as a safe path component.
pub fn task_record_path(dir: &Path, task_id: &str) -> Result<PathBuf> {
    validate_task_id(task_id)?;
    Ok(dir.join(format!("{task_id}.md")))
}

pub fn validate_task_id(task_id: &str) -> Result<()> {
    validate_path_id("task id", task_id)
}

pub fn site_record_path(session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    Ok(sites_dir()?.join(format!("{session_id}.json")))
}

pub fn share_record_path(session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    Ok(shares_dir()?.join(format!("{session_id}.json")))
}

/// scratch directory for the native activity transports' per-session regular files. not
/// `sessions_dir()`, which is scanned for `*.json` session records: a transport's settings file there
/// would be misread as a session. unix sockets live beside the session records.
pub fn transport_dir() -> Result<PathBuf> {
    let dir = state_dir()?.join("transport");
    ensure_dir(&dir)?;
    Ok(dir)
}

pub fn attachments_dir() -> Result<PathBuf> {
    let dir = state_dir()?.join("attachments");
    ensure_dir(&dir)?;
    Ok(dir)
}

pub fn app_feedback_dir() -> Result<PathBuf> {
    let dir = state_dir()?.join("state/support/app-feedback");
    ensure_dir(&dir)?;
    Ok(dir)
}

pub fn device_log_path(device: &str) -> Result<PathBuf> {
    validate_path_id("device id", device)?;
    let dir = state_dir()?.join("logs/device-logs");
    ensure_dir(&dir)?;
    Ok(dir.join(format!("{device}.jsonl")))
}

pub fn sidecar_homes_dir() -> Result<PathBuf> {
    let dir = state_dir()?.join("sidecar-homes");
    ensure_dir(&dir)?;
    Ok(dir)
}

pub fn sidecar_home_dir(cli: &str) -> Result<PathBuf> {
    let dir = sidecar_homes_dir()?.join(sidecar_home_name(cli));
    ensure_dir(&dir)?;
    Ok(dir)
}

fn sidecar_home_name(cli: &str) -> String {
    let base = Path::new(cli)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(cli)
        .trim();
    let sanitized: String = base
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let sanitized = sanitized.trim_matches('.');
    if sanitized.is_empty() {
        "sidecar".to_string()
    } else {
        sanitized.to_string()
    }
}

/// a short, stable hex token derived from a session id, for unix socket filenames so the full
/// `sockaddr_un` path stays under the ~104-byte `SUN_LEN` limit even under deep temp-dir HOMEs. FNV-1a
/// suffices: collisions need two live sessions hashing equal.
fn short_token(session_id: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in session_id.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{:08x}", (hash ^ (hash >> 32)) as u32)
}

/// filename (within `sessions_dir()`) of a session's hook socket; like [`socket_file_name`], the single
/// owner of the naming so the orphan-socket reaper's keep-names stay in lockstep.
pub fn hook_socket_file_name(session_id: &str) -> String {
    format!("{}.hk.sock", short_token(session_id))
}

pub fn hook_socket_path(session_id: &str) -> Result<PathBuf> {
    session_socket_path(hook_socket_file_name(session_id))
}

/// per-session `--settings` JSON registering the claude hook shim, a regular file kept in `transport_dir()`.
pub fn hook_settings_path(session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    Ok(transport_dir()?.join(format!("{session_id}.claude-hooks.json")))
}

/// per-session socket for the Codex TUI ↔ app-server relay: live deltas flow through it while durable
/// activity is observed by tailing the Codex session JSONL.
pub fn codex_relay_socket_path(session_id: &str) -> Result<PathBuf> {
    session_socket_path(format!("{}.cx.sock", short_token(session_id)))
}

/// per-session grok policy-guard plugin directory named in the ACP `session/new` (and `session/resume`)
/// `_meta.pluginDirs`. grok discovers `hooks/hooks.json` inside; removed when the session ends.
pub fn grok_guard_plugin_dir(session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    Ok(transport_dir()?.join(format!("{session_id}.grok-guard")))
}

/// per-session OpenCode plugin directory injected through `OPENCODE_CONFIG_CONTENT`. v2 only loads a
/// configured plugin path that is a directory, so the module lives at `index.mjs` inside.
pub fn opencode_capture_plugin_dir(session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    Ok(transport_dir()?.join(format!("{session_id}.opencode-plugin")))
}

pub fn opencode_capture_path(session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    Ok(transport_dir()?.join(format!("{session_id}.opencode-capture.jsonl")))
}

/// per-session OpenCode data root (`XDG_DATA_HOME`) holding snapshots, shell output, logs and the
/// session's auth copy; the transport removes it at exit.
pub fn opencode_data_dir(session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    Ok(transport_dir()?.join(format!("{session_id}.opencode-data")))
}

pub fn muse_session_config_dir(session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    Ok(transport_dir()?.join(format!("{session_id}.muse-config")))
}

pub struct SessionRecordPaths {
    pub socket: PathBuf,
    pub pty_log: PathBuf,
    pub events: PathBuf,
    pub summary: PathBuf,
}

pub fn session_record_paths(scope: &str, session_id: &str) -> Result<SessionRecordPaths> {
    validate_scope_component(scope)?;
    validate_session_id(session_id)?;
    let root = state_dir()?;
    let scope = root.join("scopes").join(scope);
    let logs = scope.join("logs");
    Ok(SessionRecordPaths {
        socket: session_socket_location(&root.join("sessions"), &socket_file_name(session_id)),
        pty_log: logs.join(format!("{session_id}.pty.log")),
        events: logs.join(format!("{session_id}.events.jsonl")),
        summary: scope.join("summaries").join(format!("{session_id}.md")),
    })
}

pub fn pty_log_path(scope: &str, session_id: &str) -> Result<PathBuf> {
    let paths = session_record_paths(scope, session_id)?;
    scope_logs_dir(scope)?;
    Ok(paths.pty_log)
}

pub fn events_path(scope: &str, session_id: &str) -> Result<PathBuf> {
    let paths = session_record_paths(scope, session_id)?;
    scope_logs_dir(scope)?;
    Ok(paths.events)
}

pub fn artifact_sync_log_path(scope: &str, session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    Ok(scope_logs_dir(scope)?.join(format!("{session_id}.artifact-sync.log")))
}

pub fn streaming_text_path(scope: &str, session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    Ok(scope_logs_dir(scope)?.join(format!("{session_id}.stream.jsonl")))
}

/// per-session stderr from the codex backend behind the remote tui. the tui does not render backend
/// startup failures, so this is the durable diagnostic for a launch that never becomes ready.
pub fn codex_app_server_log_path(scope: &str, session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    Ok(scope_logs_dir(scope)?.join(format!("{session_id}.codex-app-server.log")))
}

pub fn summary_path(scope: &str, session_id: &str) -> Result<PathBuf> {
    let paths = session_record_paths(scope, session_id)?;
    scope_summaries_dir(scope)?;
    Ok(paths.summary)
}

pub fn archived_record_path(scope: &str, session_id: &str) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    Ok(scope_sessions_dir(scope)?.join(format!("{session_id}.json")))
}

pub fn latest_pointer_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("state/sessions/latest"))
}

/// where `tm serve` advertises its bound address and auth token so local clients can find a running daemon.
pub fn serve_info_path() -> Result<PathBuf> {
    daemon_runtime_path("serve.info")
}

/// the daemon's bearer token, user-only: kept off the serve argv, where any local process can read it,
/// and outliving serve.info, which a stopped daemon removes.
pub fn serve_token_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("serve-token"))
}

pub fn placement_cache_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("placement_cache.json"))
}

pub fn heavy_refusals_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("heavy_refusals.count"))
}

pub fn heavy_overrides_log_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("heavy_overrides.log"))
}

pub fn pid_is_alive(pid: u32) -> bool {
    let ret = unsafe { libc::kill(pid as libc::pid_t, 0) };
    ret == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

pub fn is_daemon_alive() -> bool {
    let Ok(info_path) = serve_info_path() else {
        return false;
    };
    let Ok(raw) = std::fs::read(&info_path) else {
        return false;
    };
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&raw) else {
        return false;
    };
    let Some(pid) = val.get("pid").and_then(|p| p.as_u64()) else {
        return false;
    };
    pid_is_alive(pid as u32)
}

pub fn record_heavy_refusal() {
    let Ok(path) = heavy_refusals_path() else {
        return;
    };
    let count = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let _ = std::fs::write(&path, (count + 1).to_string());
}

pub fn read_heavy_refusals() -> u64 {
    let Ok(path) = heavy_refusals_path() else {
        return 0;
    };
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

pub fn log_heavy_override(command: &str, cwd: Option<&str>) {
    let Ok(path) = heavy_overrides_log_path() else {
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let session = std::env::var("TM_SESSION").unwrap_or_else(|_| "-".to_string());
    let cwd_str = cwd.unwrap_or("-");
    let line = format!("{now} session={session} cwd={cwd_str} command={command}\n");
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = file.write_all(line.as_bytes());
    }
}

/// where a booting `tm serve` publishes its phase and step counter (`src/startup_progress.rs`). it exists
/// before the listener does, so a deployment can tell a slow rehydration from a wedged boot.
pub fn startup_progress_path() -> Result<PathBuf> {
    daemon_runtime_path("startup.progress")
}

/// where a gracefully stopping `tm serve` leaves the ids it still lists as live, so the next boot can tell
/// a session that died while the daemon was down from one already gone. a crash leaves no snapshot,
/// which reads as no claim.
pub fn shutdown_snapshot_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("state/sessions/shutdown-live.json"))
}

pub fn reboot_shutdown_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("state/sessions/reboot-shutdown.json"))
}

/// this machine's stable identity (`src/machine.rs`): `machine_id`, label and the ed25519 keypair, mode 0600.
pub fn machine_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("machine.json"))
}

/// durable per-machine session sequence, advanced before an id is returned so a crash may leave a gap
/// but never reuses an id.
pub fn session_sequence_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("session-sequence.json"))
}

pub fn session_sequence_lock_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("session-sequence.lock"))
}

/// volatile cursor over an id range the durable sequence already covers; meaningful within one OS
/// boot only (see `session_id::Lease`).
pub fn session_lease_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("session-lease.json"))
}

pub fn session_lease_lock_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("session-lease.lock"))
}

/// coordinator-owned machine-prefix assignments. entries are never removed, even after a peer is
/// revoked: reusing a prefix would make its historical session ids ambiguous.
pub fn session_prefixes_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("session-prefixes.json"))
}

pub fn session_prefixes_lock_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("session-prefixes.lock"))
}

/// the network this machine joined as a participant: coordinator URL, shared network id and the bearer
/// `machine_token`. absent unless a participant. mode 0600, the bearer must never leak.
pub fn network_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("network.json"))
}

/// directory of per-peer records on a coordinator: `<machine-id>.json` (label, pubkey, token-hash) and
/// `<machine-id>.cursor.json` (last-seq seen per session).
pub fn peers_dir() -> Result<PathBuf> {
    let dir = state_dir()?.join("peers");
    ensure_dir(&dir)?;
    Ok(dir)
}

/// sibling identity snapshot pushed by the coordinator, separate from `peers/` so a participant never
/// treats a sibling as a paired peer.
pub fn direct_peers_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("direct-peers.json"))
}

pub fn direct_peer_skip_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("direct-peer-skip.json"))
}

pub fn peer_record_path(machine_id: &str) -> Result<PathBuf> {
    validate_machine_id(machine_id)?;
    Ok(peers_dir()?.join(format!("{machine_id}.json")))
}

pub fn peer_cursor_path(machine_id: &str) -> Result<PathBuf> {
    validate_machine_id(machine_id)?;
    Ok(peers_dir()?.join(format!("{machine_id}.cursor.json")))
}

/// a coordinator-side snapshot of a peer's last-known explicit shares: the link flaps, the list must not.
pub fn peer_shares_path(machine_id: &str) -> Result<PathBuf> {
    validate_machine_id(machine_id)?;
    Ok(peers_dir()?.join(format!("{machine_id}.shares.json")))
}

pub fn validate_session_id(session_id: &str) -> Result<()> {
    validate_path_id("session id", session_id)
}

pub fn validate_machine_id(machine_id: &str) -> Result<()> {
    validate_path_id("machine id", machine_id)?;
    if !machine_id.starts_with("mc-") {
        bail!("machine id must start with `mc-`");
    }
    Ok(())
}

pub fn validate_checkpoint_id(checkpoint_id: &str) -> Result<()> {
    validate_path_id("checkpoint id", checkpoint_id)
}

pub fn validate_scope(scope: &str) -> Result<()> {
    validate_scope_component(scope)
}

fn validate_scope_component(scope: &str) -> Result<()> {
    validate_path_component("scope", scope, true)
}

fn validate_path_id(kind: &str, value: &str) -> Result<()> {
    validate_path_component(kind, value, false)
}

fn validate_path_component(kind: &str, value: &str, allow_dot: bool) -> Result<()> {
    if value.is_empty() {
        bail!("{kind} must not be empty");
    }
    if value.len() > 160 {
        bail!("{kind} is too long");
    }
    if value == "." || value == ".." || value.contains('/') || value.contains('\\') {
        bail!("{kind} is not a safe path component");
    }
    let valid = value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || (allow_dot && ch == '.'));
    if !valid {
        bail!("{kind} contains unsupported characters");
    }
    Ok(())
}

pub fn federation_dir() -> Result<PathBuf> {
    let dir = state_dir()?.join("federation");
    ensure_dir(&dir)?;
    Ok(dir)
}

pub fn federation_queue_dir() -> Result<PathBuf> {
    let dir = federation_dir()?.join("queue");
    ensure_dir(&dir)?;
    Ok(dir)
}

pub fn write_latest_pointer(session_id: &str) -> Result<()> {
    require_state_dir()?;
    let path = latest_pointer_path()?;
    atomic_write_private(&path, session_id.as_bytes())?;
    Ok(())
}

pub fn read_latest_pointer() -> Result<Option<String>> {
    require_state_dir()?;
    let path = latest_pointer_path()?;
    match fs::read_to_string(&path) {
        Ok(text) => {
            let trimmed = text.trim().to_string();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed))
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("failed to read latest pointer"),
    }
}

/// create a directory inside the state directory. the state directory itself must already exist:
/// `create_dir_all` would rebuild a moved-away one from underneath, giving the machine a second identity.
fn ensure_dir(path: &Path) -> Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    require_state_dir()?;
    fs::create_dir_all(path).with_context(|| format!("failed to create {}", path.display()))?;
    Ok(())
}

/// locate a directory (e.g. `gui/`, `web/`) in the checkout the running binary sits in, by walking up
/// from the canonicalized binary path (`.deploy/tm` → repo root). compile-time `CARGO_MANIFEST_DIR` goes
/// stale when the release is cut from a throwaway worktree.
pub fn repo_dir(name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    repo_dir_from(&exe, name)
}

fn repo_dir_from(exe: &Path, name: &str) -> Option<PathBuf> {
    exe.ancestors()
        .skip(1)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_dir())
}

/// checkout-relative home of the installed binary, deliberately not under `target/`: cargo rewrites
/// `target/release/tm` on any release build, which overwrote the live daemon in place and made the next
/// restart refuse a dirty build. `scripts/deploy-daemon.sh` promotes into this directory; keep its
/// `install_root` in step with this constant.
pub const INSTALL_DIR_NAME: &str = ".deploy";
pub const BINARY_NAME: &str = "tm";

/// the path a long-lived process should exec to start another copy of itself. on Linux `current_exe()`
/// reads `/proc/self/exe`, and a deploy renames the new build over `.deploy/tm`, so a daemon on the old
/// inode reads back `.../tm (deleted)`, which does not exist. strip the suffix so the spawn resolves the
/// promoted binary at the same path.
pub fn running_binary() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(strip_deleted_suffix(exe))
}

fn strip_deleted_suffix(exe: PathBuf) -> PathBuf {
    const SUFFIX: &str = " (deleted)";
    let Some(text) = exe.to_str().and_then(|text| text.strip_suffix(SUFFIX)) else {
        return exe;
    };
    if exe.exists() {
        return exe;
    }
    PathBuf::from(text)
}

/// nearest ancestor of `exe` that is a Team Machine checkout. both markers are required: a bare `src`
/// dir would match unrelated directories on a host with the binary installed outside any checkout.
fn checkout_root_from(exe: &Path) -> Option<PathBuf> {
    exe.ancestors()
        .skip(1)
        .find(|dir| dir.join("Cargo.toml").is_file() && dir.join("src").is_dir())
        .map(Path::to_path_buf)
}

/// the stable path this binary is served from: what the launchd plist must name and the shell wrappers
/// must exec. inside a checkout it is always `<checkout>/.deploy/tm`, never `current_exe()`, which could be
/// cargo's output that the next build overwrites. a binary outside any checkout names itself.
pub fn installed_binary() -> Result<PathBuf> {
    let exe = std::env::current_exe()
        .context("failed to resolve the current Team Machine binary")?
        .canonicalize()
        .context("failed to canonicalize the current Team Machine binary")?;
    match checkout_root_from(&exe) {
        Some(checkout) => {
            // a linked worktree's `.git` is a file; the primary checkout's is a directory. installing from a
            // worktree would point launchd and the shell wrappers at a path `git worktree remove` deletes.
            if checkout.join(".git").is_file() {
                bail!(
                    "refusing to install from the linked worktree {}: the installed binary must \
                     live in the primary checkout, which `git worktree remove` cannot delete. \
                     Re-run this from the primary checkout.",
                    checkout.display()
                );
            }
            Ok(checkout.join(INSTALL_DIR_NAME).join(BINARY_NAME))
        }
        None => Ok(exe),
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn managed_paths_confine_private_state_and_preserve_legacy_reads() {
        {
            let _guard = crate::machine::ENV_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let home = tempfile::tempdir().expect("temp home");
            let override_dir = home.path().join("explicit-state");
            let old_home = std::env::var_os("HOME");
            let old_team_machine_home = std::env::var_os("TM_HOME");

            unsafe {
                std::env::set_var("HOME", home.path());
                std::env::remove_var("TM_HOME");
            }
            let fallback = super::state_dir().expect("test fallback state dir");
            assert!(!fallback.starts_with(home.path()), "{}", fallback.display());
            assert_eq!(super::state_dir().expect("stable fallback"), fallback);

            unsafe { std::env::set_var("TM_HOME", &override_dir) };
            assert_eq!(
                super::state_dir().expect("overridden state dir"),
                override_dir
            );

            unsafe {
                match old_home {
                    Some(value) => std::env::set_var("HOME", value),
                    None => std::env::remove_var("HOME"),
                }
                match old_team_machine_home {
                    Some(value) => std::env::set_var("TM_HOME", value),
                    None => std::env::remove_var("TM_HOME"),
                }
            }
        }

        {
            let home = tempfile::tempdir().expect("tempdir");
            let _guard = crate::machine::ENV_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            // safety: ENV_LOCK serializes process-wide env mutation.
            unsafe { std::env::set_var("TM_HOME", home.path()) };

            assert!(super::record_path("ab-test").is_ok());
            assert!(super::record_path("../machine").is_err());
            assert!(super::record_path("ab/test").is_err());
            assert!(super::record_path("ab.test").is_err());
            assert!(super::startup_prompt_marker_path("ab-test").is_ok());
            assert!(super::startup_prompt_marker_path("../machine").is_err());

            assert!(super::peer_record_path("mc-test").is_ok());
            assert!(super::peer_record_path("../network").is_err());
            assert!(super::peer_record_path("ab-test").is_err());

            assert!(super::scope_dir("repo.name").is_ok());
            assert!(super::scope_dir("../repo").is_err());

            assert!(super::checkpoint_dir("repo", "chk-abcdef").is_ok());
            assert!(super::checkpoint_dir("repo", "../chk").is_err());

            // safety: ENV_LOCK serializes process-wide env mutation.
            unsafe { std::env::remove_var("TM_HOME") };
        }

        {
            let home = tempfile::tempdir().expect("tempdir");
            let _guard = crate::machine::ENV_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            // safety: ENV_LOCK serializes process-wide env mutation.
            unsafe { std::env::set_var("TM_HOME", home.path()) };

            let codex = super::sidecar_home_dir("/opt/tools/codex").expect("codex sidecar home");
            let odd = super::sidecar_home_dir("../claude beta").expect("odd sidecar home");

            assert_eq!(codex, home.path().join("sidecar-homes/codex"));
            assert_eq!(odd, home.path().join("sidecar-homes/claude_beta"));
            assert!(codex.is_dir());
            assert!(odd.is_dir());

            // safety: ENV_LOCK serializes process-wide env mutation.
            unsafe { std::env::remove_var("TM_HOME") };
        }
    }

    #[cfg(unix)]
    #[cfg(unix)]
    #[cfg(unix)]
    #[test]
    fn private_atomic_write_repairs_existing_file_permissions() {
        let home = tempfile::tempdir().expect("tempdir");
        let path = home.path().join("credential.json");
        std::fs::write(&path, b"same bytes").expect("write public fixture");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
            .expect("set public fixture mode");

        super::atomic_write_private(&path, b"same bytes").expect("replace private file");

        assert_eq!(std::fs::read(&path).unwrap(), b"same bytes");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
