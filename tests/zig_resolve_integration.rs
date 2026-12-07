#![cfg(unix)]
//! behavioral regression for t-mv3sirpy-vig0: the pinned zig must resolve past
//! a stale mise shim to a version-matching compiler, without executing the
//! shim. mismatch and missing controls assert the ambient fallback is
//! preserved, not silently upgraded.

#[path = "../build-support/zig_resolve.rs"]
mod zig_resolve;

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;
use zig_resolve::{mise_shims_dir, resolve_zig};

const REQUIRED: &str = "0.16.0";

struct Layout {
    _root: TempDir,
    home: PathBuf,
    shims: PathBuf,
}

impl Layout {
    fn new() -> Self {
        let root = TempDir::new().expect("disposable fixture root");
        let home = root.path().join("home");
        let shims = mise_shims_dir(&home);
        fs::create_dir_all(&shims).expect("shim dir");
        Self {
            _root: root,
            home,
            shims,
        }
    }

    fn bin(&self, name: &str) -> PathBuf {
        let dir = self.home.join(name).join("bin");
        fs::create_dir_all(&dir).expect("bin dir");
        dir
    }
}

fn write_zig(dir: &Path, version: &str) -> PathBuf {
    let program = dir.join("zig");
    fs::write(
        &program,
        format!("#!/bin/sh\nif [ \"$1\" = version ]; then echo \"{version}\"; else exit 1; fi\n"),
    )
    .expect("fake zig");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("chmod fake zig");
    program
}

/// a fake compiler that answers both `version` and `build` with distinct
/// identities, so a changed child cwd exposes a relative-path mismatch.
fn write_identity_zig(dir: &Path, identity: &str, version: &str) -> PathBuf {
    let program = dir.join("zig");
    fs::write(
        &program,
        format!(
            "#!/bin/sh\ncase \"$1\" in\n version) printf '%s\\n' '{version}' ;;\n build) printf '%s\\n' '{identity}' ;;\n *) exit 73 ;;\nesac\n"
        ),
    )
    .expect("fake zig");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("chmod fake zig");
    program
}

/// a shim dispatcher that must never run: it marks itself and fails fast.
fn write_dispatcher(dir: &Path, name: &str, marker: &Path) -> PathBuf {
    let program = dir.join(name);
    fs::write(
        &program,
        format!("#!/bin/sh\ntouch \"{}\"\nexit 1\n", marker.display()),
    )
    .expect("fake dispatcher");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("chmod dispatcher");
    program
}

#[test]
fn pinned_zig_resolves_past_stale_shim_without_executing_it() {
    let layout = Layout::new();
    let marker = layout.home.join("shim-executed");
    let dispatcher = write_dispatcher(&layout.home, "mise", &marker);
    symlink(&dispatcher, layout.shims.join("zig")).expect("stale shim");
    let real = layout.bin("real");
    let expected = write_zig(&real, REQUIRED);
    // shims lead, exactly the heavy-window order that hung the build.
    let path = std::env::join_paths([&layout.shims, &real]).expect("join path");

    let resolved = resolve_zig(REQUIRED, &path, Some(&layout.shims));

    assert_eq!(resolved.as_deref(), Some(expected.as_path()));
    assert!(
        !marker.exists(),
        "resolver executed the stale shim instead of skipping it"
    );
}

/// child probe for relative anchoring; spawned with cwd=fixture root so the
/// parent never calls `set_current_dir` and parallel tests cannot race.
/// returns early unless RSI_ZIG_CHILD=1, so normal runs are unaffected.
#[test]
fn zig_relative_child_probe() {
    if std::env::var_os("RSI_ZIG_CHILD").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return;
    }
    let out = PathBuf::from(std::env::var_os("RSI_ZIG_CHILD_OUT").expect("child out"));
    let source = PathBuf::from(std::env::var_os("RSI_ZIG_CHILD_SOURCE").expect("child source"));
    let shims_abs = PathBuf::from(std::env::var_os("RSI_ZIG_CHILD_SHIMS").expect("child shims"));
    // relative "bin" must anchor to the starting cwd before probing.
    let selected = resolve_zig(REQUIRED, std::ffi::OsStr::new("bin"), Some(&shims_abs))
        .expect("relative bin must resolve");
    let cache = Command::new(&selected)
        .arg("version")
        .output()
        .expect("probe cache")
        .stdout;
    let build = Command::new(&selected)
        .current_dir(&source)
        .arg("build")
        .output()
        .expect("probe build")
        .stdout;
    // empty entry anchors to cwd/zig through the same path.
    let empty = resolve_zig(REQUIRED, std::ffi::OsStr::new(""), Some(&shims_abs))
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "NONE".to_string());
    // relative shims dir anchors before the skip comparison.
    let rel_shims = Path::new("home/.local/share/mise/shims");
    let rel_path = std::env::join_paths([rel_shims, Path::new("bin")]).expect("join relative");
    let relshims = resolve_zig(REQUIRED, &rel_path, Some(rel_shims))
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "NONE".to_string());
    fs::write(
        &out,
        format!(
            "selected={}\nabsolute={}\ncache={}\nbuild={}\nempty={empty}\nrelshims={relshims}\n",
            selected.display(),
            selected.is_absolute(),
            String::from_utf8_lossy(&cache).trim(),
            String::from_utf8_lossy(&build).trim(),
        ),
    )
    .expect("write child report");
}

#[test]
fn relative_path_entries_anchor_to_starting_cwd() {
    // build.rs probes `version` in the starting cwd then runs `build` under
    // source_dir; a relative return probes pinned and runs wrong. the child
    // runs with cwd=fixture root so this test never mutates process cwd.
    let root = TempDir::new().expect("disposable fixture root");
    let root_path = root.path();
    let bin = root_path.join("bin");
    fs::create_dir_all(&bin).expect("bin dir");
    write_identity_zig(&bin, "PINNED", REQUIRED);
    let source = root_path.join("vendor/source");
    fs::create_dir_all(source.join("bin")).expect("source bin");
    write_identity_zig(&source.join("bin"), "WRONG", "0.15.2");
    write_identity_zig(root_path, "PINNED-EMPTY", REQUIRED);
    let home = root_path.join("home");
    let shims = mise_shims_dir(&home);
    fs::create_dir_all(&shims).expect("shim dir");
    write_identity_zig(&shims, "SHIM-DECOY", REQUIRED);
    let out = root_path.join("child-report.txt");
    let output = Command::new(std::env::current_exe().expect("test exe"))
        .arg("--exact")
        .arg("zig_relative_child_probe")
        .arg("--nocapture")
        .env("RSI_ZIG_CHILD", "1")
        .env("RSI_ZIG_CHILD_OUT", &out)
        .env("RSI_ZIG_CHILD_SOURCE", &source)
        .env("RSI_ZIG_CHILD_SHIMS", &shims)
        .current_dir(root_path)
        .output()
        .expect("spawn child probe");
    assert!(
        output.status.success(),
        "child probe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = fs::read_to_string(&out).expect("read child report");
    let get = |key: &str| {
        report
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{key}=")))
            .unwrap_or("")
            .to_string()
    };
    assert_eq!(get("absolute"), "true");
    assert_eq!(get("cache"), REQUIRED);
    assert_eq!(get("build"), "PINNED");
    let selected = PathBuf::from(get("selected"));
    let parent_build = Command::new(&selected)
        .current_dir(&source)
        .arg("build")
        .output()
        .expect("parent build probe");
    assert_eq!(
        String::from_utf8_lossy(&parent_build.stdout).trim(),
        "PINNED"
    );
    let empty = get("empty");
    assert_ne!(empty, "NONE");
    assert!(Path::new(&empty).is_absolute());
    let relshims = get("relshims");
    assert_ne!(relshims, "NONE");
    assert!(Path::new(&relshims).is_absolute());
    let relshims_build = Command::new(&relshims)
        .current_dir(&source)
        .arg("build")
        .output()
        .expect("relshims build probe");
    assert_eq!(
        String::from_utf8_lossy(&relshims_build.stdout).trim(),
        "PINNED"
    );
}
