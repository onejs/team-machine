//! Running a provider CLI headless outside the session wrappers: a PATH with
//! Team Machine's shims removed, the login shell's toolchain PATH, and a
//! minimal isolated Claude home for Team Machine-owned headless runs.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Directories holding Team Machine's generated CLI shims (`tm setup-shell`
/// writes one wrapper per harness into `~/.team-machine/bin`). A headless run
/// must never resolve its `claude`/`codex`/`opencode` through one of these: the
/// shim re-wraps the CLI as a tracked session.
fn team_machine_wrapper_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = std::env::var_os("TM_BIN_DIR") {
        dirs.push(PathBuf::from(dir));
    }
    if let Ok(state) = crate::paths::state_dir() {
        dirs.push(state.join("bin"));
    }
    dirs
}

/// `$PATH` with every Team Machine wrapper dir removed. `None` when `$PATH` is
/// unset — leave the child's inherited PATH untouched in that case.
pub(crate) fn path_without_wrappers() -> Option<OsString> {
    let path = std::env::var_os("PATH")?;
    Some(strip_wrapper_dirs(&path, &team_machine_wrapper_dirs()))
}

/// Pure core of [`path_without_wrappers`]: drop `wrappers` entries from a
/// PATH-shaped value, comparing canonicalized directories so symlinks and
/// trailing slashes don't let a shim dir slip through.
fn strip_wrapper_dirs(path: &OsStr, wrappers: &[PathBuf]) -> OsString {
    let kept: Vec<PathBuf> = std::env::split_paths(path)
        .filter(|dir| !wrappers.iter().any(|w| same_dir(dir, w)))
        .collect();
    std::env::join_paths(kept).unwrap_or_else(|_| path.to_os_string())
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Resolve a CLI name to a concrete executable using a wrapper-free
/// PATH, so the spawn can't land on a Team Machine shim. A name that already
/// contains a path separator is trusted as-is; an unresolved name is returned
/// unchanged so the spawn surfaces a clear "not found" error.
pub(crate) fn resolve_real_cli(cli: &str, clean_path: Option<&OsStr>) -> OsString {
    if cli.contains('/') {
        return OsString::from(cli);
    }
    match clean_path {
        Some(path) => resolve_in_path(cli, path),
        None => OsString::from(cli),
    }
}

/// Resolve a harness CLI and the PATH its child should inherit.
///
/// The caller's wrapper-free PATH is consulted first. It can legitimately miss
/// a harness, though: a `tm _session` agent inherits a sanitized PATH that need
/// not contain `/opt/homebrew/bin`, where Homebrew installs codex. Falling back
/// to the login shell is not enough on its own — codex is a
/// `#!/usr/bin/env node` script, so the child must also get the PATH that found
/// it. Both the resolution and the returned child PATH come from the same
/// source for exactly that reason.
pub(crate) fn resolve_real_cli_with_login_path(
    cli: &str,
    clean_path: Option<&OsStr>,
) -> (OsString, Option<OsString>) {
    let resolved = resolve_real_cli(cli, clean_path);
    if cli.contains('/') || resolved != cli {
        return (resolved, clean_path.map(OsString::from));
    }
    let login = std::env::var_os("HOME")
        .map(PathBuf::from)
        .and_then(|home| login_shell_path(&home));
    resolve_real_cli_with_optional_login(cli, clean_path, login.as_deref())
}

/// Pure core of [`resolve_real_cli_with_login_path`]; split out so the fallback
/// is testable without spawning a shell or reading process environment.
fn resolve_real_cli_with_optional_login(
    cli: &str,
    clean_path: Option<&OsStr>,
    login_path: Option<&OsStr>,
) -> (OsString, Option<OsString>) {
    let resolved = resolve_real_cli(cli, clean_path);
    let Some(login_path) = login_path else {
        return (resolved, clean_path.map(OsString::from));
    };
    if cli.contains('/') || resolved != cli {
        return (resolved, clean_path.map(OsString::from));
    }
    let login_clean = strip_wrapper_dirs(login_path, &team_machine_wrapper_dirs());
    let resolved = resolve_real_cli(cli, Some(login_clean.as_os_str()));
    (resolved, Some(login_clean))
}

/// The shell to ask for a login PATH. macOS has guaranteed `/bin/zsh` since
/// Catalina; Linux distributions vary, so use the account's own login shell and
/// fall back to bash, which is present on every distribution this daemon runs on.
pub(crate) fn login_shell() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        PathBuf::from("/bin/zsh")
    }
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("SHELL")
            .map(PathBuf::from)
            .filter(|shell| shell.is_absolute() && shell.exists())
            .unwrap_or_else(|| PathBuf::from("/bin/bash"))
    }
}

/// PATH from the user's login shell, queried with a system PATH so a caller's
/// wrappers and temporary provider directories cannot leak back through shell
/// startup files. The shell is interactive as well as login: toolchain dirs
/// such as Homebrew's keg-only openjdk are added in `~/.zshrc`, which a plain
/// `-lc` skips, so a daemon-launched or respawned session lacked them
/// (t-mwchogjb-1b8e0). stdin is closed and stderr dropped for rc-file noise.
pub(crate) fn login_shell_path(home: &Path) -> Option<OsString> {
    if std::env::var_os(LOGIN_PATH_HOME_ENV).is_some_and(|probed| Path::new(&probed) == home)
        && let Some(path) = std::env::var_os(LOGIN_PATH_ENV).filter(|path| !path.is_empty())
    {
        return Some(path);
    }
    let mut command = std::process::Command::new(login_shell());
    // an interactive shell in a background terminal group can stop its caller.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let output = command
        .args(["-ilc", "printf '\\0PATH=%s\\0' \"$PATH\""])
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    parse_login_shell_path(&output.stdout)
}

// the daemon's probe, inherited by its sessions, scheduled scripts and their
// tm calls. the interactive shell costs about 200ms, and sweeps that start a
// tm per entry each paid it.
const LOGIN_PATH_ENV: &str = "TM_LOGIN_SHELL_PATH";

const LOGIN_PATH_HOME_ENV: &str = "TM_LOGIN_SHELL_PATH_HOME";

/// Probe the login PATH once and export it for every descendant.
///
/// # Safety
/// The caller must still be single-threaded: this sets environment variables.
pub(crate) unsafe fn export_login_shell_path() {
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    if let Some(path) = login_shell_path(Path::new(&home)) {
        unsafe {
            std::env::set_var(LOGIN_PATH_HOME_ENV, &home);
            std::env::set_var(LOGIN_PATH_ENV, path);
        }
    }
}

/// This process's PATH followed by the login shell's entries it lacks, asked
/// once per process. Worktree git (lfs hooks) and setup commands (bun) need
/// the user's toolchain, and a caller from plain ssh has only the system dirs;
/// the caller's own entries stay first so an activated toolchain still wins.
pub(crate) fn path_with_login_tools() -> Option<&'static OsStr> {
    static PATH: std::sync::OnceLock<Option<OsString>> = std::sync::OnceLock::new();
    PATH.get_or_init(|| {
        let current = std::env::var_os("PATH").unwrap_or_default();
        let login = login_shell_path(&PathBuf::from(std::env::var_os("HOME")?))?;
        append_missing_path_entries(&current, &login)
    })
    .as_deref()
}

/// `current` plus the entries of `login` it lacks, in login order, placed just
/// before the first system dir in `current`. Everything the caller listed ahead
/// of the system dirs (activated toolchains, wrapper guards) keeps precedence,
/// while login toolchains such as keg-only openjdk beat the macOS `/usr/bin/java`
/// stub instead of trailing it (t-mwchogjb-1b8e0).
fn append_missing_path_entries(current: &OsStr, login: &OsStr) -> Option<OsString> {
    const SYSTEM_DIRS: [&str; 4] = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"];
    let mut entries: Vec<PathBuf> = std::env::split_paths(current).collect();
    let at = entries
        .iter()
        .position(|entry| SYSTEM_DIRS.iter().any(|dir| entry == Path::new(dir)))
        .unwrap_or(entries.len());
    let missing: Vec<PathBuf> = std::env::split_paths(login)
        .filter(|entry| !entries.contains(entry))
        .collect();
    entries.splice(at..at, missing);
    let mut seen = std::collections::HashSet::new();
    entries.retain(|entry| seen.insert(entry.clone()));
    std::env::join_paths(entries).ok()
}

/// Pure core of [`login_shell_path`]: NUL-delimited fields, take `PATH=`.
fn parse_login_shell_path(stdout: &[u8]) -> Option<OsString> {
    stdout
        .split(|byte| *byte == 0)
        .find_map(|field| field.strip_prefix(b"PATH="))
        .map(|path| OsString::from(String::from_utf8_lossy(path).into_owned()))
        .filter(|path| !path.is_empty())
}

fn resolve_in_path(cli: &str, path: &OsStr) -> OsString {
    for dir in std::env::split_paths(path) {
        let candidate = dir.join(cli);
        if is_executable_file(&candidate) {
            return candidate.into_os_string();
        }
    }
    OsString::from(cli)
}

fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

pub(crate) const NO_WRAP_ENV: &str = "TM_NO_WRAP";

pub(crate) fn bootstrap_isolated_claude_home(
    source_config_dir: &Path,
    target: &Path,
    cwd: &Path,
) -> Result<()> {
    ensure_private_dir(target)
        .with_context(|| format!("create isolated claude home {}", target.display()))?;
    let source = source_config_dir.join(".claude.json");
    materialize_claude_credentials(&source, target, Some(source_config_dir))?;
    crate::scripts::run_module_json(
        &crate::scripts::package_dir()?.join("providers/lib/claude-home.ts"),
        serde_json::json!({ "source": source, "target": target, "cwd": cwd }),
        std::time::Duration::from_secs(10),
    )
}

/// Remove the login-keychain item an older build wrote for an isolated home.
/// Nothing writes these any more (see [`materialize_claude_credentials`]);
/// this reclaims the ones already on disk.
pub(crate) fn cleanup_isolated_claude_home(target: &Path) {
    let _ = crate::scripts::harness_credentials(
        "claude",
        &crate::scripts::HarnessCredentialsRequest {
            action: Some(crate::scripts::HarnessCredentialsAction::CleanupKeychain),
            home: Some(target),
            ..Default::default()
        },
    );
}

/// Bring claude's OAuth credentials into the isolated home so a
/// custom `CLAUDE_CONFIG_DIR` is authenticated. Source precedence: a file-based
/// `.credentials.json` next to the source config (Linux/CI), then the macOS
/// login keychain (resolved by `config/scripts/harness/claude.ts`).
/// Best-effort — if no source is found we leave any existing credentials in place
/// (claude can refresh via a stored token).
///
/// The token is written ONLY to the target's `.credentials.json`. It used to
/// also be written into that dir's macOS login-keychain item, on the belief
/// that claude reads OAuth from the keychain and not the file. Measured
/// against claude 2.1.241 on 2026-08-23: with the keychain item deleted and
/// only the file present, `claude auth status` reports `loggedIn: true` and a
/// real `claude -p` call completes. So the keychain write bought nothing, and
/// it cost a login-keychain item per home — this machine had accumulated 200
/// of them, each holding a copy of a live OAuth envelope for a directory that
/// mostly no longer exists. See [`cleanup_isolated_claude_home`], which now
/// exists to reclaim them.
fn materialize_claude_credentials(
    source_config: &Path,
    target: &Path,
    account_dir: Option<&Path>,
) -> Result<()> {
    let creds: Option<String> = source_config
        .parent()
        .map(|dir| dir.join(".credentials.json"))
        .filter(|path| path.exists())
        .and_then(|path| fs::read_to_string(path).ok())
        .or_else(|| {
            use base64::Engine as _;
            let result = crate::scripts::harness_credentials(
                "claude",
                &crate::scripts::HarnessCredentialsRequest {
                    action: Some(crate::scripts::HarnessCredentialsAction::Read),
                    home: account_dir,
                    file: Some(".credentials.json"),
                    ..Default::default()
                },
            )
            .ok()
            .flatten()?;
            let blob = result.primary?;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(blob.content_base64)
                .ok()?;
            String::from_utf8(bytes).ok()
        });
    let creds = creds.filter(|value| value.trim_start().starts_with('{'));
    let Some(creds) = creds else {
        return Ok(());
    };
    write_bytes_secure(&target.join(".credentials.json"), creds.as_bytes())?;
    // Any item a previous build wrote for this same home is now dead weight
    // holding a live token, so tearing it down is part of writing the file.
    cleanup_isolated_claude_home(target);
    Ok(())
}

fn ensure_private_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).with_context(|| format!("create {}", path.display()))?;
    set_private_dir_permissions(path)
}

fn write_bytes_secure(path: &Path, bytes: &[u8]) -> Result<()> {
    crate::paths::atomic_write_private(path, bytes)
}

#[cfg(unix)]
fn set_private_dir_permissions(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = fs::metadata(path)
        .with_context(|| format!("stat {}", path.display()))?
        .permissions();
    permissions.set_mode(0o700);
    fs::set_permissions(path, permissions)
        .with_context(|| format!("chmod 0700 {}", path.display()))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_private_dir_permissions(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(not(unix))]
fn set_user_only_permissions(path: &Path) -> Result<()> {
    let mut permissions = fs::metadata(path)
        .with_context(|| format!("stat {}", path.display()))?
        .permissions();
    permissions.set_readonly(false);
    fs::set_permissions(path, permissions)
        .with_context(|| format!("set private file permissions {}", path.display()))?;
    Ok(())
}

/// A random RFC-4122 v4 uuid — the pinned claude `--session-id` (the crate
/// has no uuid dependency; 16 random bytes + version/variant bits).
pub(crate) fn generate_uuid_v4() -> String {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::rng().fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}

/// locate a pinned claude session transcript below its config directory's
/// `projects` directory. claude derives the intermediate project slug, so the
/// stable session uuid is the only reliable filename.
pub(crate) fn locate_claude_transcript(projects_dir: &Path, session_uuid: &str) -> Option<PathBuf> {
    let name = format!("{session_uuid}.jsonl");
    let dirs = fs::read_dir(projects_dir).ok()?;
    for dir in dirs.flatten() {
        let candidate = dir.path().join(&name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_cli_resolves_the_native_binary_without_using_a_wrapper() {
        {
            // a headless run must never resolve its CLI through a `tm setup-shell`
            // wrapper: the wrapper re-wraps the CLI as a tracked session.
            use std::os::unix::fs::PermissionsExt;
            let tmp = tempfile::tempdir().expect("tempdir");
            let wrapper = tmp.path().join("team-machine-bin");
            let real = tmp.path().join("usr-bin");
            fs::create_dir_all(&wrapper).expect("wrapper dir");
            fs::create_dir_all(&real).expect("real dir");
            // both dirs hold an executable `claude`; only the wrapper one is a shim
            for dir in [&wrapper, &real] {
                let bin = dir.join("claude");
                fs::write(&bin, b"#!/bin/sh\n").expect("write claude");
                let mut perms = fs::metadata(&bin).expect("meta").permissions();
                perms.set_mode(0o755);
                fs::set_permissions(&bin, perms).expect("chmod");
            }

            let full = std::env::join_paths([&wrapper, &real]).expect("join path");
            let clean = strip_wrapper_dirs(&full, std::slice::from_ref(&wrapper));

            // wrapper dir is gone, real dir survives
            let kept: Vec<PathBuf> = std::env::split_paths(&clean).collect();
            assert!(!kept.contains(&wrapper), "wrapper dir must be stripped");
            assert!(kept.contains(&real), "real dir must remain");

            // resolution lands on the real binary, never the shim
            let resolved = resolve_real_cli("claude", Some(clean.as_os_str()));
            assert_eq!(PathBuf::from(&resolved), real.join("claude"));
        }

        {
            // Regression: a `tm _session` agent inherits a sanitized PATH without
            // `/opt/homebrew/bin`, so the codex account probe resolved nothing and
            // died with ENOENT. When the caller's PATH misses the CLI, resolve
            // against the login-shell PATH and give the child that same PATH —
            // codex is a `#!/usr/bin/env node` script, so it needs node from the
            // directory that found it, not just the binary path.
            use std::os::unix::fs::PermissionsExt;
            let tmp = tempfile::tempdir().expect("tempdir");
            let bare = tmp.path().join("usr-bin");
            let homebrew = tmp.path().join("homebrew-bin");
            fs::create_dir_all(&bare).expect("bare dir");
            fs::create_dir_all(&homebrew).expect("homebrew dir");
            let codex = homebrew.join("codex");
            fs::write(&codex, b"#!/bin/sh\n").expect("write codex");
            let mut perms = fs::metadata(&codex).expect("meta").permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&codex, perms).expect("chmod");

            let clean = std::env::join_paths([&bare]).expect("join clean");
            let login = std::env::join_paths([&homebrew]).expect("join login");

            let (program, path) = resolve_real_cli_with_optional_login(
                "codex",
                Some(clean.as_os_str()),
                Some(login.as_os_str()),
            );
            assert_eq!(PathBuf::from(&program), codex);
            assert_eq!(path.as_deref(), Some(login.as_os_str()));

            // A CLI the caller's PATH already sees keeps the caller's PATH; the
            // login shell is not consulted.
            let (program, path) =
                resolve_real_cli_with_optional_login("codex", Some(login.as_os_str()), None);
            assert_eq!(PathBuf::from(&program), codex);
            assert_eq!(path.as_deref(), Some(login.as_os_str()));

            // Unresolvable everywhere stays a bare name so the spawn surfaces a
            // clear "not found" error.
            let (program, _) = resolve_real_cli_with_optional_login(
                "codex",
                Some(clean.as_os_str()),
                Some(clean.as_os_str()),
            );
            assert_eq!(PathBuf::from(&program), PathBuf::from("codex"));
        }
    }
}
