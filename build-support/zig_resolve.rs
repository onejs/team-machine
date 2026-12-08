//! resolve the pinned zig past stale mise shims. shared by build.rs and
//! tests/zig_resolve_integration.rs via `#[path]`, so std-only.
//!
//! `tm window run` prepends mise shims to PATH; a stale dispatcher for an unpinned `zig` makes
//! mise walk auto-install instead of exec'ing the pinned compiler, hanging the build. a
//! version-matching compiler outside the shims wins; otherwise fall back to ambient `zig`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

pub fn mise_shims_dir(home: &Path) -> PathBuf {
    home.join(".local/share/mise/shims")
}

/// first `zig` on `path_env` whose `version` is exactly `required`, skipping the shims dir and
/// mise dispatchers. `None` keeps ambient `zig`; the resolver never executes a shim.
/// relative and empty entries anchor to the starting cwd, because build.rs runs the result
/// under `source_dir`.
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

/// a symlink onto the mise binary is a shim dispatcher; probing it would run mise's resolve path.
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
