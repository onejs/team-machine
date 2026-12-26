//! An agent session's `git` is the shared-checkout guard (src/git_guard.sh):
//! `tm _session` puts the shim first on the PATH it hands the agent, and the
//! lines `tm setup shell` adds put it back first after shell startup reorders
//! PATH (macOS path_helper in login shells, `brew shellenv` in dotfiles).

mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

fn tm(bin: &Path, home: &Path, tm_home: &Path) -> Command {
    let mut command = Command::new(bin);
    command
        .env_clear()
        .env("HOME", home)
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("TM_HOME", tm_home)
        .stdin(Stdio::null());
    command
}

#[test]
fn agent_session_git_resolves_to_the_guard_in_every_shell_form() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let tm_home = tmp.path().join("tm");
    let cwd = tmp.path().join("work");
    fs::create_dir_all(&cwd).unwrap();
    support::install_local_spawn_authority(&tm_home, "guard");

    // dotfiles that put another git ahead of whatever PATH they inherit.
    let decoy = home.join("decoy");
    fs::create_dir_all(&decoy).unwrap();
    fs::write(decoy.join("git"), "#!/bin/sh\nexec /usr/bin/git \"$@\"\n").unwrap();
    fs::set_permissions(decoy.join("git"), fs::Permissions::from_mode(0o755)).unwrap();
    let prepend = format!("export PATH=\"{}:$PATH\"\n", decoy.display());
    fs::write(home.join(".zshenv"), &prepend).unwrap();
    fs::write(home.join(".bash_profile"), &prepend).unwrap();

    // setup shell installs the binary it runs as, and refuses to from a
    // linked worktree's target dir; a copy outside any checkout installs as is.
    let source = tmp.path().join("tm-source");
    support::copy_fixture_executable(Path::new(env!("CARGO_BIN_EXE_tm")), &source);
    support::install_fixture_executables(&source, tmp.path());
    let bin = tmp.path().join("bin/tm");
    let setup = tm(&bin, &home, &tm_home)
        .args(["setup", "shell", "--yes", "--shell", "zsh"])
        .output()
        .unwrap();
    assert!(setup.status.success(), "{setup:?}");

    let shim = tm_home.join("git-guard/git");
    for (shell, flag) in [
        ("/bin/zsh", "-c"),
        ("/bin/zsh", "-lc"),
        ("/bin/bash", "-c"),
        ("/bin/bash", "-lc"),
    ] {
        let out = cwd.join("git-path");
        let _ = fs::remove_file(&out);
        let output = tm(&bin, &home, &tm_home)
            .args(["_session", "--cwd"])
            .arg(&cwd)
            .arg("--config-cwd")
            .arg(&cwd)
            .args(["--permissions", "global:guard", "--harness", "shell"])
            .args(["--no-summarizer", "--", shell, flag])
            .arg(format!("command -v git > '{}'", out.display()))
            .current_dir(&cwd)
            .stdout(Stdio::null())
            .output()
            .unwrap();
        let resolved = fs::read_to_string(&out).unwrap_or_else(|_| {
            panic!(
                "{shell} {flag}: session never ran: {}",
                String::from_utf8_lossy(&output.stderr)
            )
        });
        assert_eq!(resolved.trim(), shim.to_str().unwrap(), "{shell} {flag}");
    }
}
