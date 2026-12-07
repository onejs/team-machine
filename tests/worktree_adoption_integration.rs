use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

fn run(program: &str, args: &[&str], dir: &Path, home: &Path) -> Output {
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("TM_HOME", home.join(".team-machine"))
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap()
}

#[test]
fn foreign_unconfirmed_worktree_owner_survives_native_removal() {
    let scratch = tempfile::tempdir().unwrap();
    let base = scratch.path().canonicalize().unwrap();
    let home = base.join("home");
    fs::create_dir_all(home.join(".team-machine")).unwrap();
    let repo = base.join("repo");
    fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = run("git", args, &repo, &home);
        assert!(output.status.success(), "git {args:?}: {output:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "fixture@example.test"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "commit.gpgsign", "false"]);
    fs::write(repo.join("source.txt"), "source\n").unwrap();
    git(&["add", "source.txt"]);
    git(&["commit", "-qm", "fixture"]);
    let remote = base.join("origin.git");
    git(&["init", "--bare", "-q", remote.to_str().unwrap()]);
    git(&["remote", "add", "origin", remote.to_str().unwrap()]);
    git(&["push", "-qu", "origin", "main"]);

    let tm = env!("CARGO_BIN_EXE_tm");
    let created = run(
        tm,
        &[
            "worktree",
            "add",
            "legacy-owner",
            "--project",
            repo.to_str().unwrap(),
            "--no-hydrate",
            "--json",
        ],
        &repo,
        &home,
    );
    assert!(created.status.success(), "{created:?}");
    let output: Value = serde_json::from_slice(&created.stdout).unwrap();
    let path = Path::new(output["path"].as_str().unwrap());
    let ledger = repo
        .join(".git/team-machine/git-operations/worktrees")
        .join(format!("{}.json", output["worktree_id"].as_str().unwrap()));
    let mut record: Value = serde_json::from_slice(&fs::read(&ledger).unwrap()).unwrap();
    record["attached_sessions"] = serde_json::json!(["r99999@mc-unconfirmed-owner"]);
    record["ownership_version"] = (record["ownership_version"].as_u64().unwrap() + 1).into();
    fs::write(&ledger, record.to_string()).unwrap();

    let removed = run(
        tm,
        &[
            "git",
            "worktree",
            "remove",
            path.to_str().unwrap(),
            "--json",
        ],
        &repo,
        &home,
    );
    assert_eq!(removed.status.code(), Some(1), "{removed:?}");
    assert!(path.exists(), "{removed:?}");
    let report: Value = serde_json::from_slice(&removed.stdout).unwrap();
    assert_eq!(report["action"], "kept", "{report}");
    assert_eq!(fs::read(path.join("source.txt")).unwrap(), b"source\n");
}
