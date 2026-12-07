use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

mod support;

fn isolated_command(program: &str, home: &Path, state: &Path, cwd: &Path) -> Command {
    let mut command = Command::new(program);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("TM_") || key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    command
        .env("HOME", home)
        .env("TM_HOME", state)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .current_dir(cwd)
        .stdin(Stdio::null());
    command
}

fn git(home: &Path, state: &Path, repo: &Path, args: &[&str]) {
    let output = isolated_command("git", home, state, repo)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

#[test]
fn isolated_tm_home_prune_and_remove_preserve_decoy_trees_under_fake_login_root() {
    let temp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(temp.path()).unwrap();
    let fake_login = base.join("fake-login");
    let state = base.join("state");
    let repo = base.join("repo");
    let origin = base.join("origin.git");
    fs::create_dir_all(fake_login.join(".worktrees")).unwrap();
    fs::create_dir_all(state.join("config")).unwrap();
    fs::create_dir_all(&repo).unwrap();

    // Expire archives immediately so any scanned decoy bin would be eligible to prune.
    fs::write(
        state.join("config/config.yaml"),
        "worktree:\n  archive_expire_hours: 0\n  trash_expire_hours: 0\n  clean_idle: 0s\n  dirty_idle: 0s\n",
    )
    .unwrap();
    support::install_local_operator_authority(&state, "worker");

    git(
        &fake_login,
        &state,
        &base,
        &["init", "-q", "--bare", origin.to_str().unwrap()],
    );
    git(&fake_login, &state, &repo, &["init", "-q", "-b", "main"]);
    git(
        &fake_login,
        &state,
        &repo,
        &["config", "user.name", "Fixture"],
    );
    git(
        &fake_login,
        &state,
        &repo,
        &["config", "user.email", "fixture@example.invalid"],
    );
    git(
        &fake_login,
        &state,
        &repo,
        &["config", "commit.gpgsign", "false"],
    );
    fs::write(repo.join("README.md"), b"seed\n").unwrap();
    git(&fake_login, &state, &repo, &["add", "README.md"]);
    git(&fake_login, &state, &repo, &["commit", "-qm", "seed"]);
    git(
        &fake_login,
        &state,
        &repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(
        &fake_login,
        &state,
        &repo,
        &["push", "-q", "origin", "HEAD:refs/heads/main"],
    );

    let tm = env!("CARGO_BIN_EXE_tm");

    // 1. Default managed worktree lands inside TM_HOME, never fake_login/.worktrees.
    let add_out: Output = isolated_command(tm, &fake_login, &state, &repo)
        .args([
            "worktree",
            "add",
            "isolated-one",
            "--base",
            "HEAD",
            "--no-hydrate",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(add_out.status.success(), "{add_out:?}");
    let added: Value = serde_json::from_slice(&add_out.stdout).unwrap();
    let isolated_tree = PathBuf::from(added["path"].as_str().unwrap());
    assert!(
        isolated_tree.starts_with(state.join("worktrees")),
        "isolated tree must live under TM_HOME: {isolated_tree:?}"
    );

    // 2. Plant decoy trees under fake_login/.worktrees that prune --apply would delete if scanned:
    //    - an expired retired check tree
    //    - an expired archive entry whose marker points at a deleted repository
    //    - an unmanaged clean published linked worktree of `repo`
    let decoy_check = fake_login.join(".worktrees/.tm-retired-check-tree-decoy");
    fs::create_dir_all(decoy_check.join("tree")).unwrap();
    fs::write(decoy_check.join("tree/keep.txt"), b"keep check decoy\n").unwrap();

    let decoy_archive = fake_login.join(".worktrees/.archive/decoy-archive-1-1");
    fs::create_dir_all(decoy_archive.join("tree")).unwrap();
    fs::write(decoy_archive.join("tree/keep.txt"), b"keep archive decoy\n").unwrap();
    fs::write(
        decoy_archive.join(".tm-trash"),
        serde_json::to_vec(&json!({
            "version": 2,
            "worktree_id": "wt_decoy",
            "original_path": fake_login.join(".worktrees/decoy-original"),
            "trashed_at_ms": 1,
            "pid": 1,
            "repository_path": base.join("deleted-repo"),
        }))
        .unwrap(),
    )
    .unwrap();

    let decoy_live = fake_login.join(".worktrees/decoy-live");
    git(
        &fake_login,
        &state,
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            decoy_live.to_str().unwrap(),
        ],
    );
    fs::write(decoy_live.join("untracked.txt"), b"keep live decoy\n").unwrap();

    // Also plant a foreign ledger record in `repo` from another machine_id pointing to decoy_archive.
    let foreign_record =
        repo.join(".git/team-machine/git-operations/worktrees/wt_foreign_decoy.json");
    fs::write(
        &foreign_record,
        serde_json::to_vec(&json!({
            "managed_worktree_id": "wt_foreign_decoy",
            "repo_id": "foreign-repo",
            "project_id": "foreign-project",
            "machine_id": "mc-foreign-machine",
            "canonical_path": fake_login.join(".worktrees/decoy-foreign"),
            "git_dir": repo.join(".git/worktrees/decoy-foreign"),
            "branch": "tm/decoy-foreign",
            "requested_base": "HEAD",
            "created_head": "0000000000000000000000000000000000000000",
            "creator_actor": "tm-worktree",
            "creation_operation": "op-foreign",
            "lifecycle": "archived",
            "ownership_version": 1,
            "created_at_ms": 1,
            "updated_at_ms": 1,
            "retirement": {
                "entry_path": decoy_archive,
                "retains_files": false,
                "prepared_at_ms": 1
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // 3. Run prune --apply --all --json from inside `repo`.
    let prune_out = isolated_command(tm, &fake_login, &state, &repo)
        .args(["git", "worktree", "prune", "--apply", "--all", "--json"])
        .output()
        .unwrap();
    assert!(prune_out.status.success(), "{prune_out:?}");
    let report: Value = serde_json::from_slice(&prune_out.stdout).unwrap();
    let rows = report["rows"].as_array().expect("prune rows");
    for row in rows {
        let path = row["path"].as_str().unwrap_or_default();
        assert!(
            !path.contains(&fake_login.to_string_lossy().to_string()),
            "prune touched fake login root: {row}"
        );
    }
    assert!(decoy_check.join("tree/keep.txt").is_file());
    assert!(decoy_archive.join("tree/keep.txt").is_file());
    assert!(decoy_live.join("untracked.txt").is_file());

    // 4. Isolated remove must also refuse unowned trees outside TM_HOME's ledger/roots.
    let remove_out = isolated_command(tm, &fake_login, &state, &repo)
        .args(["git", "worktree", "remove", decoy_live.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        !remove_out.status.success(),
        "isolated remove touched unowned decoy: {remove_out:?}"
    );
    assert!(decoy_live.join("untracked.txt").is_file());
}
