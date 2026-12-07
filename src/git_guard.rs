//! The shared-checkout git guard: a `git` shim first on every agent session's
//! PATH that refuses commands which would throw away uncommitted work in a
//! primary checkout (`git_guard.sh` holds the rules).
//!
//! Command-text policy cannot do this: it never knows which directory git will
//! really run in, and a chain like `cd <gone-worktree> && git fetch; git
//! checkout -f --detach origin/main` lands in the shared checkout. The shim runs
//! as git itself, so it sees the real cwd and arguments.
//!
//! The shim cannot recurse: the outer invocation exports its resolved git
//! (`TM_GIT_GUARD_REAL_GIT`) for nested invocations (hooks, helpers, aliases)
//! to use directly, the PATH scan skips its own pathname by string as well as
//! inode, and a depth cap fails closed past legitimate nesting.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

const SHIM: &str = include_str!("git_guard.sh");
const FRONT: &str = include_str!("git_guard_front.sh");

fn dir() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join("git-guard"))
}

/// The snippet that puts the guard back first after shell startup reorders
/// PATH. `tm setup shell` sources it from the tail of `~/.zshenv` and
/// `~/.zlogin`; `_session` writes it.
pub(crate) fn front_script() -> Result<PathBuf> {
    Ok(dir()?.join("front.sh"))
}

/// install the guards before a shell startup file can source their PATH snippet.
pub(crate) fn install_shims() -> Result<PathBuf> {
    let dir = dir()?;
    let disk_dir = crate::paths::state_dir()?.join("disk-guard");
    let quoted = format!("'{}'", dir.to_string_lossy().replace('\'', "'\\''"));
    let disk_quoted = format!("'{}'", disk_dir.to_string_lossy().replace('\'', "'\\''"));
    let shims_quoted = crate::process_env::mise_shims_dir()
        .map(|shims| format!("'{}'", shims.to_string_lossy().replace('\'', "'\\''")))
        .unwrap_or_else(|| "''".to_string());
    install(&dir.join("git"), SHIM, 0o755)?;
    install(&disk_dir.join("git"), SHIM, 0o755)?;
    install(&dir.join("du"), include_str!("du_guard.sh"), 0o755)?;
    install(&disk_dir.join("du"), include_str!("du_guard.sh"), 0o755)?;
    for name in [
        "sudo",
        "doas",
        "su",
        "osascript",
        "diskutil",
        "umount",
        "emulator",
        "xcrun",
    ] {
        install(&dir.join(name), include_str!("command_guard.sh"), 0o755)?;
    }
    // the same first-on-PATH dir carries the `open` shim that records pages a
    // session opens in a browser (src/agent_tabs.rs).
    install(&dir.join("open"), &crate::agent_tabs::open_shim()?, 0o755)?;
    install(
        &front_script()?,
        &FRONT
            .replace("@GUARD_DIR@", &quoted)
            .replace("@MISE_SHIMS_DIR@", &shims_quoted)
            .replace("@DISK_GUARD_DIR@", &disk_quoted)
            .replace("@SSH_OWNER@", &crate::ssh_owner::startup()?),
        0o644,
    )?;
    Ok(dir)
}

/// return the guards shared by the agent PTY and harness tool shells.
pub(crate) fn session_env(base: Option<&OsStr>) -> Result<[(String, OsString); 2]> {
    let dir = install_shims()?;
    let rest = base
        .map(|path| {
            std::env::split_paths(path)
                .filter(|entry| *entry != dir)
                .collect::<Vec<PathBuf>>()
        })
        .unwrap_or_default();
    let path =
        std::env::join_paths(std::iter::once(dir).chain(rest)).context("build the session PATH")?;
    Ok([
        ("PATH".to_string(), path),
        ("BASH_ENV".to_string(), front_script()?.into_os_string()),
    ])
}

fn install(path: &Path, content: &str, mode: u32) -> Result<()> {
    if fs::read(path).ok().as_deref() == Some(content.as_bytes()) {
        return Ok(());
    }
    let parent = path.parent().context("guard file has no directory")?;
    fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    // sessions launch concurrently, and a half-written or non-executable shim
    // would make PATH lookup skip to the unguarded git: stage a complete copy,
    // then rename it into place.
    let staged = parent.join(format!(".guard.{}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(&staged)
        .with_context(|| format!("create {}", staged.display()))?;
    file.write_all(content.as_bytes())
        .with_context(|| format!("write {}", staged.display()))?;
    fs::rename(&staged, path).with_context(|| format!("install {}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    /// Runs the shim as `git` in scratch repos. Each case gets fresh dirt:
    /// f1/f2 carry uncommitted edits and u.txt is untracked.
    struct Scratch {
        _temp: tempfile::TempDir,
        root: PathBuf,
        shim: PathBuf,
    }

    impl Scratch {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let shim = root.join("guard/git");
            fs::create_dir_all(root.join("guard")).unwrap();
            fs::write(&shim, SHIM).unwrap();
            fs::set_permissions(&shim, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                .unwrap();
            let primary = root.join("primary");
            fs::create_dir_all(primary.join("src")).unwrap();
            real_git(&primary, &["init", "-q", "-b", "main"]);
            for (key, value) in [
                ("user.email", "t@t"),
                ("user.name", "t"),
                ("commit.gpgsign", "false"),
            ] {
                real_git(&primary, &["config", key, value]);
            }
            fs::write(primary.join("f1.txt"), "base\n").unwrap();
            fs::write(primary.join("f2.txt"), "base\n").unwrap();
            fs::write(primary.join("src/a.txt"), "base\n").unwrap();
            fs::write(primary.join("src/[id].txt"), "base\n").unwrap();
            real_git(&primary, &["add", "."]);
            real_git(&primary, &["commit", "-qm", "base"]);
            real_git(&primary, &["branch", "feature"]);
            real_git(&primary, &["worktree", "add", "-q", "../wt", "feature"]);
            Self {
                _temp: temp,
                root,
                shim,
            }
        }
    }

    /// The scratch setup's own git. Inside an agent session the live guard is
    /// first on PATH and would refuse `dirty`'s forced reset of the scratch
    /// primary, so skip guard dirs the way the shim does.
    fn real_git(dir: &Path, args: &[&str]) {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let unguarded = std::env::join_paths(
            std::env::split_paths(&path).filter(|d| !d.ends_with("git-guard")),
        )
        .unwrap();
        let status = Command::new("git")
            .env("PATH", unguarded)
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(status.status.success(), "git {args:?}: {status:?}");
    }

    #[test]
    fn a_depth_fetch_into_a_repository_with_history_reads_no_object() {
        // a partial clone whose borrowed object store is gone fetches every
        // object it reads from the promisor remote: the guard's own history
        // check once spent 399s doing that (t-mw4mvswp-1w460) and left the
        // pulled history in the checkout. refs and HEAD answer it unread.
        let scratch = Scratch::new();
        let root = &scratch.root;
        real_git(
            &root.join("primary"),
            &["config", "uploadpack.allowFilter", "true"],
        );
        real_git(
            &root.join("primary"),
            &["config", "uploadpack.allowAnySHA1InWant", "true"],
        );
        real_git(root, &["clone", "-q", "-s", "primary", "borrower"]);
        let borrower = root.join("borrower");
        for (key, value) in [
            ("remote.origin.promisor", "true"),
            ("remote.origin.partialclonefilter", "blob:none"),
            ("extensions.partialClone", "origin"),
            ("core.repositoryFormatVersion", "1"),
        ] {
            real_git(&borrower, &["config", key, value]);
        }
        let gone = root.join("gone/objects");
        fs::write(
            borrower.join(".git/objects/info/alternates"),
            format!("{}\n", gone.display()),
        )
        .unwrap();
        let depth_fetch = |dir: &Path, remote: &str| {
            let output = Command::new(&scratch.shim)
                .args(["fetch", "--depth", "1", remote, "main"])
                .current_dir(dir)
                .output()
                .unwrap();
            (
                output.status.success(),
                String::from_utf8_lossy(&output.stderr).into_owned(),
            )
        };

        let (ran, stderr) = depth_fetch(&borrower, "origin");
        assert!(
            !ran && stderr.starts_with("Team Machine refused"),
            "{stderr}"
        );
        assert!(stderr.contains(&gone.display().to_string()), "{stderr}");
        assert_eq!(
            fs::read_dir(borrower.join(".git/objects/pack"))
                .map(|packs| packs.count())
                .unwrap_or(0),
            0,
            "the check fetched objects into the checkout"
        );

        // a detached HEAD with no ref is history too (init, fetch a sha,
        // check it out); a fresh init has none, so its first fetch may be shallow.
        let detached = root.join("detached");
        real_git(root, &["init", "-q", "detached"]);
        real_git(&detached, &["fetch", "-q", "../primary", "main"]);
        real_git(&detached, &["checkout", "-q", "--detach", "FETCH_HEAD"]);
        let (ran, stderr) = depth_fetch(&detached, "../primary");
        assert!(
            !ran && stderr.starts_with("Team Machine refused"),
            "{stderr}"
        );
        let fresh = root.join("fresh");
        real_git(root, &["init", "-q", "fresh"]);
        let (ran, stderr) = depth_fetch(&fresh, "../primary");
        assert!(ran, "{stderr}");
    }

    /// A PATH holding only this guard copy: nothing for a scan to find.
    fn guard_only_path(temp: &tempfile::TempDir) -> (PathBuf, PathBuf) {
        let bin = temp.path().join("git-guard");
        fs::create_dir(&bin).unwrap();
        let shim = bin.join("git");
        fs::write(&shim, SHIM).unwrap();
        fs::set_permissions(&shim, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        (bin, shim)
    }

    /// A fake real git: logs its argv, answers nothing, exits 0.
    fn logging_git(temp: &tempfile::TempDir, name: &str) -> (PathBuf, PathBuf) {
        let log = temp.path().join(format!("{name}.log"));
        let fake = temp.path().join(name);
        fs::write(
            &fake,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\nexit 0\n",
                log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        (fake, log)
    }

    #[test]
    fn git_guard_checks_the_real_binary_without_recursive_resolution() {
        {
            // the nested invocation still enforces policy, but every inspection
            // child is the exported real git by absolute path — never another
            // PATH lookup that could fork a guard again.
            let temp = tempfile::tempdir().unwrap();
            let (bin, shim) = guard_only_path(&temp);
            let (fake, log) = logging_git(&temp, "real-git");
            let output = Command::new(&shim)
                .args(["fetch", "origin"])
                .current_dir(temp.path())
                .env("PATH", &bin)
                .env_remove("BASH_ENV")
                .env("TM_GIT_GUARD_ACTIVE", "1")
                .env("TM_GIT_GUARD_REAL_GIT", &fake)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "nested `fetch` must run through the exported git: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let logged = fs::read_to_string(&log).unwrap();
            assert!(
                logged.contains("rev-parse") && logged.contains("fetch origin"),
                "inspection and the command both use the exported git: {logged:?}"
            );
        }

        {
            // two guard copies outside any `git-guard` dir: distinct inodes the
            // `-ef` self-skip cannot tell apart, on a PATH with no real git. the
            // string skip does not stop these (different paths); only the depth
            // cap fails them closed instead of exec-looping forever.
            let temp = tempfile::tempdir().unwrap();
            let mut path = Vec::new();
            for name in ["guard-a", "guard-b"] {
                let bin = temp.path().join(name);
                fs::create_dir(&bin).unwrap();
                let shim = bin.join("git");
                fs::write(&shim, SHIM).unwrap();
                fs::set_permissions(&shim, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                    .unwrap();
                path.push(bin);
            }
            let path = std::env::join_paths(&path).unwrap();
            let mut child = Command::new("/bin/sh")
                .args(["-c", "git --version"])
                .env("PATH", &path)
                .env_remove("BASH_ENV")
                .env_remove("TM_GIT_GUARD_ACTIVE")
                .env_remove("TM_GIT_GUARD_REAL_GIT")
                .env_remove("TM_GIT_GUARD_DEPTH")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let start = std::time::Instant::now();
            let status = loop {
                match child.try_wait().unwrap() {
                    Some(status) => break Some(status),
                    None if start.elapsed() > std::time::Duration::from_secs(10) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break None;
                    }
                    None => std::thread::sleep(std::time::Duration::from_millis(20)),
                }
            };
            assert!(
                status.is_some(),
                "two guard copies exec-looped past 10s instead of failing closed"
            );
            assert!(
                !status.unwrap().success(),
                "a guard with no real git anywhere must fail, never run"
            );
        }
    }

    #[test]
    fn init_refuses_to_flip_an_existing_non_bare_repository_bare() {
        let scratch = Scratch::new();
        let primary = scratch.root.join("primary");
        let worktree_git_dir = primary.join(".git/worktrees/wt");
        let is_bare = || {
            let unguarded = std::env::join_paths(
                std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                    .filter(|d| !d.ends_with("git-guard")),
            )
            .unwrap();
            let out = Command::new("git")
                .env("PATH", unguarded)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .args([
                    "-C",
                    primary.to_str().unwrap(),
                    "rev-parse",
                    "--is-bare-repository",
                ])
                .output()
                .unwrap();
            assert!(out.status.success());
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };

        let staging = scratch.root.join("staging");
        let fresh = scratch.root.join("fresh");
        fs::create_dir_all(&staging).unwrap();
        fs::create_dir_all(&fresh).unwrap();

        for (cwd, git_dir, args) in [
            (&staging, Some(&worktree_git_dir), vec!["init", "-q"]),
            (
                &scratch.root,
                Some(&worktree_git_dir),
                vec!["init", "-q", fresh.to_str().unwrap()],
            ),
            (
                &staging,
                Some(&worktree_git_dir),
                vec!["init", "-q", "--bare"],
            ),
            (
                &primary,
                Some(&worktree_git_dir),
                vec!["init", "-q", "--bare", "."],
            ),
            (&primary, None, vec!["init", "-q", "--bare"]),
            (
                &scratch.root,
                None,
                vec![
                    "init",
                    "-q",
                    "--bare",
                    primary.join(".git").to_str().unwrap(),
                ],
            ),
        ] {
            let mut cmd = Command::new(&scratch.shim);
            cmd.current_dir(cwd)
                .args(&args)
                .env_remove("BASH_ENV")
                .env_remove("GIT_WORK_TREE");
            if let Some(dir) = git_dir {
                cmd.env("GIT_DIR", dir);
            } else {
                cmd.env_remove("GIT_DIR");
            }
            let out = cmd.output().unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                !out.status.success(),
                "{args:?} unexpectedly succeeded: {stderr}"
            );
            assert!(
                stderr.starts_with("Team Machine refused"),
                "{args:?}: {stderr}"
            );
            assert_eq!(is_bare(), "false", "{args:?} flipped primary bare");
            assert!(
                !primary.join("HEAD").exists(),
                "{args:?} created primary/HEAD"
            );
        }

        let sub = primary.join("sub");
        let sub_bare = primary.join("sub-bare");
        let fresh_bare = scratch.root.join("fresh-bare");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(&sub_bare).unwrap();
        fs::create_dir_all(&fresh_bare).unwrap();

        for (cwd, git_dir, args, marker) in [
            (&sub, None, vec!["init", "-q"], sub.join(".git")),
            (
                &sub_bare,
                None,
                vec!["init", "-q", "--bare"],
                sub_bare.join("HEAD"),
            ),
            (
                &scratch.root,
                Some(&worktree_git_dir),
                vec!["init", "-q", "--bare", fresh_bare.to_str().unwrap()],
                fresh_bare.join("HEAD"),
            ),
        ] {
            let mut cmd = Command::new(&scratch.shim);
            cmd.current_dir(cwd)
                .args(&args)
                .env_remove("BASH_ENV")
                .env_remove("GIT_WORK_TREE");
            if let Some(dir) = git_dir {
                cmd.env("GIT_DIR", dir);
            } else {
                cmd.env_remove("GIT_DIR");
            }
            let out = cmd.output().unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{args:?} failed: {stderr}");
            assert!(
                marker.exists(),
                "{args:?} did not initialize {}",
                marker.display()
            );
            assert_eq!(is_bare(), "false", "{args:?} affected primary bare state");
        }
    }

    #[test]
    fn cat_file_batch_check_disables_lazy_fetch_by_default() {
        let temp = tempfile::tempdir().unwrap();
        let (bin, shim) = guard_only_path(&temp);
        let fake = temp.path().join("env-git");
        let log = temp.path().join("env.log");
        fs::write(
            &fake,
            format!(
                "#!/bin/sh\nprintf 'lazy=%s args=%s\\n' \"${{GIT_NO_LAZY_FETCH-unset}}\" \"$*\" > {}\n",
                log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

        let run = |args: &[&str], env_val: Option<&str>| {
            let mut cmd = Command::new(&shim);
            cmd.args(args)
                .env("PATH", &bin)
                .env_remove("BASH_ENV")
                .env("TM_GIT_GUARD_ACTIVE", "1")
                .env("TM_GIT_GUARD_REAL_GIT", &fake);
            match env_val {
                Some(v) => {
                    cmd.env("GIT_NO_LAZY_FETCH", v);
                }
                None => {
                    cmd.env_remove("GIT_NO_LAZY_FETCH");
                }
            }
            let out = cmd.output().unwrap();
            assert!(
                out.status.success(),
                "{args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            fs::read_to_string(&log).unwrap()
        };

        assert!(run(&["cat-file", "--batch-check"], None).starts_with("lazy=1 "));
        assert!(run(&["cat-file", "--batch-check=%(objectname)"], None).starts_with("lazy=1 "));
        assert!(run(&["cat-file", "--batch-check"], Some("0")).starts_with("lazy=0 "));
        assert!(run(&["cat-file", "-t", "deadbeef1234"], None).starts_with("lazy=1 "));
        assert!(run(&["cat-file", "-s", "deadbeef1234"], None).starts_with("lazy=1 "));
        assert!(run(&["cat-file", "-t", "HEAD:Cargo.toml"], None).starts_with("lazy=unset "));
        assert!(run(&["cat-file", "--batch"], None).starts_with("lazy=unset "));
    }
}
