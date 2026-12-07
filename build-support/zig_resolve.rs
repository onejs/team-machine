//! resolve the pinned zig past stale mise shims.
//!
//! build.rs and tests/zig_resolve_integration.rs share this file via `#[path]`;
//! it stays std-only so the build script needs no new dependency.
//!
//! why: `tm window run` prepends the mise shims to PATH, and this checkout's
//! build shells out to bare `zig`. when the shims hold a stale dispatcher for
//! an unmanaged tool (shims/zig with no zig pin), mise resolves it to
//! registry-latest and walks auto-install/metadata instead of execing the
//! pinned compiler later on PATH, hanging the build (t-mv3sirpy-vig0). the one
//! rule here: a version-matching compiler outside the shims wins, anything
//! else falls back to ambient `zig` and the existing refusal.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// mise's per-user shim directory under `home`. mirrors
/// `crate::process_env::mise_shims_dir`, which build.rs cannot call.
pub fn mise_shims_dir(home: &Path) -> PathBuf {
    home.join(".local/share/mise/shims")
}

/// first `zig` on `path_env` whose `version` is exactly `required`, skipping
/// the shims dir and anything dispatched through the mise binary.
///
/// None keeps the old behavior: the caller runs ambient `zig`, so zig managed
/// through the shims still resolves and a wrong or missing compiler still hits
/// the existing refusal. the resolver never executes a shim.
///
/// relative entries anchor to the starting cwd before probing or returning:
/// build.rs invokes the result under `source_dir`, so a relative return would
/// probe one executable and run another. empty entries anchor the same way.
pub fn resolve_zig(required: &str, path_env: &OsStr, shims_dir: Option<&Path>) -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok();
    let anchor = |path: &Path| -> Option<PathBuf> {
        if path.is_absolute() {
            Some(path.to_path_buf())
        } else {
            cwd.as_ref().map(|cwd| cwd.join(path))
        }
    };
    let shims_anchored = shims_dir.and_then(anchor);
    std::env::split_paths(path_env)
        .filter_map(|dir| anchor(dir.as_path()))
        .filter(|dir| shims_anchored.as_deref().is_none_or(|shims| dir != shims))
        .map(|dir| dir.join("zig"))
        .filter(|candidate| !is_mise_shim(candidate))
        .filter(|candidate| is_executable_file(candidate))
        .find(|candidate| probe_version(candidate).as_deref() == Some(required))
}

/// trimmed stdout of `program version`, None unless it exits successfully.
fn probe_version(program: &Path) -> Option<String> {
    let output = std::process::Command::new(program)
        .arg("version")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// true when `candidate` is a symlink onto the mise binary: a shim dispatcher,
/// not a compiler. probing one would run mise's resolve path (auto-install,
/// registry metadata) instead of asking a compiler its version.
fn is_mise_shim(candidate: &Path) -> bool {
    std::fs::read_link(candidate).is_ok_and(|target| {
        target
            .file_name()
            .is_some_and(|name| name == OsStr::new("mise"))
    })
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.is_file()
        && path
            .metadata()
            .is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}
