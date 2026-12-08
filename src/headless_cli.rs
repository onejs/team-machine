//! Running a provider CLI headless outside the session wrappers: a PATH with
//! Team Machine's shims removed, the login shell's toolchain PATH, and a
//! minimal isolated Claude home for Team Machine-owned headless runs.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// directories holding Team Machine's generated CLI shims (`tm setup-shell`). a headless run must never
/// resolve its CLI through one: the shim re-wraps it as a tracked session.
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

pub(crate) fn path_without_wrappers() -> Option<OsString> {
    let path = std::env::var_os("PATH")?;
    Some(strip_wrapper_dirs(&path, &team_machine_wrapper_dirs()))
}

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

/// resolve a CLI name to an executable using a wrapper-free PATH. a name containing a path separator is
/// trusted as-is; an unresolved name is returned unchanged so the spawn surfaces "not found".
pub(crate) fn resolve_real_cli(cli: &str, clean_path: Option<&OsStr>) -> OsString {
    if cli.contains('/') {
        return OsString::from(cli);
    }
    match clean_path {
        Some(path) => resolve_in_path(cli, path),
        None => OsString::from(cli),
    }
}

/// resolve a harness CLI and the PATH its child should inherit. the caller's wrapper-free PATH is tried
/// first; a sanitized `tm _session` PATH can miss `/opt/homebrew/bin`, so fall back to the login shell.
/// codex is a `#!/usr/bin/env node` script, so resolution and the child PATH must come from the same source.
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

/// macOS guarantees `/bin/zsh`; elsewhere use the account's login shell, falling back to bash.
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

/// PATH from the user's login shell, queried with a system PATH so a caller's wrappers and temporary
/// provider directories cannot leak back through startup files. the shell is interactive as well as login:
/// toolchain dirs such as keg-only openjdk are added in `~/.zshrc`, which `-lc` skips. stdin is closed and
/// stderr dropped for rc-file noise.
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

// the daemon's probe, inherited by its sessions, scheduled scripts and their tm calls: the interactive
// shell costs about 200ms, which sweeps starting a tm per entry would each pay.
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

/// this process's PATH followed by the login shell's entries it lacks, asked once per process. worktree
/// git (lfs hooks) and setup commands (bun) need the user's toolchain, and a plain ssh caller has only
/// system dirs; the caller's own entries stay first.
pub(crate) fn path_with_login_tools() -> Option<&'static OsStr> {
    static PATH: std::sync::OnceLock<Option<OsString>> = std::sync::OnceLock::new();
    PATH.get_or_init(|| {
        let current = std::env::var_os("PATH").unwrap_or_default();
        let login = login_shell_path(&PathBuf::from(std::env::var_os("HOME")?))?;
        append_missing_path_entries(&current, &login)
    })
    .as_deref()
}

/// `current` plus the entries of `login` it lacks, placed just before the first system dir in `current`.
/// entries the caller listed ahead of the system dirs keep precedence, while login toolchains such as
/// keg-only openjdk beat the macOS `/usr/bin/java` stub.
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

/// remove the login-keychain item an older build wrote for an isolated home (see
/// [`materialize_claude_credentials`]).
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

/// bring claude's OAuth credentials into the isolated home so a custom `CLAUDE_CONFIG_DIR` is
/// authenticated. source precedence: a file-based `.credentials.json` next to the source config
/// (Linux/CI), then the macOS login keychain (resolved by `config/scripts/harness/claude.ts`).
/// best-effort: with no source, existing credentials stay (claude can refresh via a stored token).
///
/// the token goes only to the target's `.credentials.json`: claude reads the file without the keychain
/// item, and a keychain write cost a login-keychain item per home.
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

/// a random RFC-4122 v4 uuid, the pinned claude `--session-id` (16 random bytes, no uuid dependency).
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

/// locate a pinned claude session transcript below `projects`: claude derives the intermediate project
/// slug, so the session uuid is the only reliable filename.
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
            use std::os::unix::fs::PermissionsExt;
            let tmp = tempfile::tempdir().expect("tempdir");
            let wrapper = tmp.path().join("team-machine-bin");
            let real = tmp.path().join("usr-bin");
            fs::create_dir_all(&wrapper).expect("wrapper dir");
            fs::create_dir_all(&real).expect("real dir");
            for dir in [&wrapper, &real] {
                let bin = dir.join("claude");
                fs::write(&bin, b"#!/bin/sh\n").expect("write claude");
                let mut perms = fs::metadata(&bin).expect("meta").permissions();
                perms.set_mode(0o755);
                fs::set_permissions(&bin, perms).expect("chmod");
            }

            let full = std::env::join_paths([&wrapper, &real]).expect("join path");
            let clean = strip_wrapper_dirs(&full, std::slice::from_ref(&wrapper));

            let kept: Vec<PathBuf> = std::env::split_paths(&clean).collect();
            assert!(!kept.contains(&wrapper), "wrapper dir must be stripped");
            assert!(kept.contains(&real), "real dir must remain");

            let resolved = resolve_real_cli("claude", Some(clean.as_os_str()));
            assert_eq!(PathBuf::from(&resolved), real.join("claude"));
        }

        {
            // a `tm _session` agent inherits a sanitized PATH without `/opt/homebrew/bin`: when the caller's PATH
            // misses the CLI, resolve against the login-shell PATH and give the child that same PATH, since codex
            // is a `#!/usr/bin/env node` script that needs node from the directory that found it.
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

            let (program, path) =
                resolve_real_cli_with_optional_login("codex", Some(login.as_os_str()), None);
            assert_eq!(PathBuf::from(&program), codex);
            assert_eq!(path.as_deref(), Some(login.as_os_str()));

            let (program, _) = resolve_real_cli_with_optional_login(
                "codex",
                Some(clean.as_os_str()),
                Some(clean.as_os_str()),
            );
            assert_eq!(PathBuf::from(&program), PathBuf::from("codex"));
        }
    }
}
