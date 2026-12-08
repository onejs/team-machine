//! managed checkout creation can explicitly skip donor hydration and setup.
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

mod support;

fn isolated_command(program: &str, home: &Path, cwd: &Path) -> Command {
    let mut command = Command::new(program);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("TM_") || key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    command
        .env("HOME", home)
        .env("TM_HOME", home.join("state"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .current_dir(cwd)
        .stdin(Stdio::null());
    command
}

fn git(home: &Path, repo: &Path, args: &[&str]) {
    let output = isolated_command("git", home, repo)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

fn add(home: &Path, repo: &Path, slug: &str, no_hydrate: bool) -> Output {
    add_at(home, repo, slug, no_hydrate, None)
}

fn add_at(home: &Path, repo: &Path, slug: &str, no_hydrate: bool, root: Option<&str>) -> Output {
    let mut command = isolated_command(env!("CARGO_BIN_EXE_tm"), home, repo);
    command.args(["git", "worktree", "add", slug, "--base", "HEAD", "--json"]);
    if no_hydrate {
        command.arg("--no-hydrate");
    }
    if let Some(root) = root {
        command.args(["--root", root]);
    }
    command.output().unwrap()
}

fn worktree_inventory(home: &Path, repo: &Path) -> String {
    let inventory = isolated_command("git", home, repo)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .unwrap();
    assert!(inventory.status.success(), "{inventory:?}");
    String::from_utf8_lossy(&inventory.stdout).into_owned()
}

fn created_path(output: &Output) -> PathBuf {
    assert!(output.status.success(), "{output:?}");
    let row: Value = serde_json::from_slice(&output.stdout).expect("add stdout is JSON");
    assert_eq!(row["reused"], false);
    PathBuf::from(row["path"].as_str().unwrap())
}

fn fixture_repo(home: &Path) -> PathBuf {
    let state = home.join("state");
    support::install_local_operator_authority(&state, "worker");
    let repo = home.join("repo");
    fs::create_dir(&repo).unwrap();
    git(&home, &repo, &["init", "-q"]);
    git(&home, &repo, &["config", "user.name", "Fixture"]);
    git(
        &home,
        &repo,
        &["config", "user.email", "fixture@example.invalid"],
    );
    git(&home, &repo, &["config", "commit.gpgsign", "false"]);
    fs::create_dir(repo.join(".team-machine")).unwrap();
    fs::write(repo.join("tracked.txt"), b"tracked checkout\n").unwrap();
    fs::write(repo.join(".gitignore"), ".env\nsetup.marker\n").unwrap();
    fs::write(repo.join(".worktreeinclude"), ".env\n").unwrap();
    fs::write(
        repo.join(".team-machine/config.yaml"),
        serde_json::to_vec(&json!({"worktree": {"setup": ["printf setup > setup.marker"]}}))
            .unwrap(),
    )
    .unwrap();
    git(
        &home,
        &repo,
        &[
            "add",
            "tracked.txt",
            ".gitignore",
            ".worktreeinclude",
            ".team-machine/config.yaml",
        ],
    );
    git(&home, &repo, &["commit", "-qm", "fixture"]);
    repo
}

#[test]
fn pinned_creation_defers_setup_and_hydration_preserves_caller_output() {
    let temp = tempfile::tempdir().unwrap();
    let home = fs::canonicalize(temp.path()).unwrap();
    let repo = fixture_repo(&home);
    fs::write(
        repo.join(".gitignore"),
        ".env\nsetup.marker\nnode_modules\n",
    )
    .unwrap();
    fs::write(
        repo.join(".worktreeinclude"),
        ".env\nnode_modules\ngui/node_modules\n",
    )
    .unwrap();
    git(&home, &repo, &["add", "."]);
    git(&home, &repo, &["commit", "-qm", "hydration fixture"]);
    for path in [
        "node_modules",
        "gui/node_modules",
        "promo/video/node_modules",
        "demo/node_modules",
    ] {
        fs::create_dir_all(repo.join(path).join("pkg")).unwrap();
        fs::write(repo.join(path).join("pkg/index.js"), path).unwrap();
    }
    let tree = created_path(&add(&home, &repo, "deferred-hydration", false));
    assert!(!tree.join("setup.marker").exists());
    assert!(!tree.join("promo/video/node_modules").exists());
    fs::create_dir_all(tree.join("demo/node_modules")).unwrap();
    fs::write(tree.join("demo/node_modules/caller.txt"), b"caller output").unwrap();

    let finished = add(&home, &repo, "deferred-hydration", false);
    assert!(finished.status.success(), "{finished:?}");
    assert!(tree.join("setup.marker").is_file());
    assert_eq!(
        fs::read(tree.join("node_modules/pkg/index.js")).unwrap(),
        b"node_modules"
    );
    assert_eq!(
        fs::read(tree.join("gui/node_modules/pkg/index.js")).unwrap(),
        b"gui/node_modules"
    );
    assert_eq!(
        fs::read(tree.join("promo/video/node_modules/pkg/index.js")).unwrap(),
        b"promo/video/node_modules"
    );
    assert_eq!(
        fs::read(tree.join("demo/node_modules/caller.txt")).unwrap(),
        b"caller output"
    );
    assert!(!tree.join("demo/node_modules/pkg").exists());
    assert_eq!(fs::read(tree.join("setup.marker")).unwrap(), b"setup");
}

fn set_machine_policy(home: &Path, machines: Value) {
    let config = home.join("state/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("engine.yaml"),
        serde_json::to_vec(&json!({"schema": 1, "machines": machines})).unwrap(),
    )
    .unwrap();
    support::tree_fixture::convert(&config);
}

fn policy(home: &Path, repo: &Path) -> Value {
    let output = isolated_command(env!("CARGO_BIN_EXE_tm"), home, repo)
        .args(["machine", "policy", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn managed_creation_uses_resolved_machine_root_and_preserves_recorded_roots() {
    let temp = tempfile::tempdir().unwrap();
    let home = fs::canonicalize(temp.path()).unwrap().join("home");
    fs::create_dir(&home).unwrap();
    let repo = fixture_repo(&home);
    let original = created_path(&add(&home, &repo, "original", true));
    let store = repo.join(".git/team-machine/git-operations/worktrees");
    let records: Vec<_> = fs::read_dir(&store)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let bytes = fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect();
    assert!(!records.is_empty());
    let external = fs::canonicalize(temp.path())
        .unwrap()
        .join("external-volume/trees");
    fs::create_dir_all(&external).unwrap();
    set_machine_policy(
        &home,
        json!({"defaults": {"minimum_free_disk_gib": 0, "worktree_root": external}}),
    );
    let resolved = policy(&home, &repo);
    assert_eq!(resolved["worktree_root"], json!(external));
    let created = created_path(&add(&home, &repo, "external", true));
    assert_eq!(created.parent(), Some(external.as_path()));
    assert_eq!(
        fs::read(created.join("tracked.txt")).unwrap(),
        b"tracked checkout\n"
    );
    assert_eq!(
        fs::read(original.join("tracked.txt")).unwrap(),
        b"tracked checkout\n"
    );
    for (path, bytes) in &records {
        assert_eq!(
            fs::read(path).unwrap(),
            *bytes,
            "config changed existing record"
        );
    }

    // reuse addresses the durable original path, regardless of the new root.
    let reused = add(&home, &repo, "original", false);
    assert!(reused.status.success(), "{reused:?}");
    let reused: Value = serde_json::from_slice(&reused.stdout).unwrap();
    assert_eq!(reused["reused"], true);
    assert_eq!(reused["path"], json!(original));

    for (key, slug) in [("label", "by-label"), ("machine_id", "by-machine-id")] {
        let override_root = home.join(slug);
        let mut machines =
            json!({"defaults": {"minimum_free_disk_gib": 0, "worktree_root": external}});
        machines[resolved[key].as_str().unwrap()] = json!({"worktree_root": override_root});
        set_machine_policy(&home, machines);
        let created = created_path(&add(&home, &repo, slug, true));
        assert_eq!(created.parent(), Some(override_root.as_path()));
    }

    set_machine_policy(
        &home,
        json!({"defaults": {"minimum_free_disk_gib": 0, "worktree_root": "~/expanded-trees"}}),
    );
    let expanded = created_path(&add(&home, &repo, "expanded", true));
    assert_eq!(
        expanded.parent(),
        Some(home.join("expanded-trees").as_path())
    );

    set_machine_policy(
        &home,
        json!({"defaults": {
            "minimum_free_disk_gib": 0,
            "worktree_root": external,
            "storage_fallback_root": "~/fallback",
        }}),
    );
    let report = home.join("state/stalled-volumes.json");
    fs::write(
        &report,
        json!([{"path": external, "first_seen_ms": 1}]).to_string(),
    )
    .unwrap();
    let fallback = created_path(&add(&home, &repo, "stalled", true));
    assert_eq!(
        fallback.parent(),
        Some(home.join("fallback/worktrees").as_path())
    );
    fs::write(report, "[]").unwrap();
    let recovered = created_path(&add(&home, &repo, "recovered", true));
    assert_eq!(recovered.parent(), Some(external.as_path()));
}

#[test]
fn managed_creation_refuses_invalid_roots_before_creating_a_checkout() {
    let temp = tempfile::tempdir().unwrap();
    let home = fs::canonicalize(temp.path()).unwrap();
    let repo = fixture_repo(&home);
    let file = home.join("plain-file");
    fs::write(&file, b"keep file").unwrap();
    let outside = home.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("sentinel"), b"keep directory").unwrap();
    let link = home.join("root-link");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let invalid = [
        "relative-root".to_owned(),
        home.join("new/../escape").to_string_lossy().into_owned(),
        format!("{}/./dot-root", home.display()),
        file.to_string_lossy().into_owned(),
        link.to_string_lossy().into_owned(),
    ];
    for (index, root) in invalid.iter().enumerate() {
        set_machine_policy(
            &home,
            json!({"defaults": {"minimum_free_disk_gib": 0, "worktree_root": root}}),
        );
        let output = add(&home, &repo, &format!("invalid-{index}"), true);
        assert!(!output.status.success(), "accepted {root}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("worktree root"),
            "{output:?}"
        );
        let inventory = isolated_command("git", &home, &repo)
            .args(["worktree", "list", "--porcelain"])
            .output()
            .unwrap();
        assert!(inventory.status.success());
        assert_eq!(
            String::from_utf8_lossy(&inventory.stdout)
                .lines()
                .filter(|line| line.starts_with("worktree "))
                .count(),
            1
        );
        assert!(
            !home.join("state/worktrees").exists(),
            "invalid config fell back"
        );
    }
    assert_eq!(fs::read(&file).unwrap(), b"keep file");
    assert_eq!(
        fs::read(outside.join("sentinel")).unwrap(),
        b"keep directory"
    );
    assert!(link.is_symlink());
    assert!(!home.join("new").exists());
}

#[test]
fn managed_creation_reopens_the_default_branch_a_retired_tree_left() {
    let temp = tempfile::tempdir().unwrap();
    let home = fs::canonicalize(temp.path()).unwrap();
    let repo = fixture_repo(&home);
    // a retired tree's tm/<slug> branch outlives its checkout, with its work.
    git(&home, &repo, &["checkout", "-q", "-b", "tm/lane"]);
    fs::write(repo.join("lane.txt"), b"lane work\n").unwrap();
    git(&home, &repo, &["add", "lane.txt"]);
    git(&home, &repo, &["commit", "-qm", "lane work"]);
    git(&home, &repo, &["checkout", "-q", "-"]);

    let output = isolated_command(env!("CARGO_BIN_EXE_tm"), &home, &repo)
        .args(["git", "worktree", "add", "lane", "--json"])
        .output()
        .unwrap();
    let path = created_path(&output);
    assert_eq!(fs::read(path.join("lane.txt")).unwrap(), b"lane work\n");
    let head = isolated_command("git", &home, &path)
        .args(["symbolic-ref", "HEAD"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&head.stdout).trim(),
        "refs/heads/tm/lane"
    );
}

#[test]
fn explicit_root_creates_under_the_requested_directory_and_refuses_a_mismatch() {
    let temp = tempfile::tempdir().unwrap();
    let home = fs::canonicalize(temp.path()).unwrap().join("home");
    fs::create_dir(&home).unwrap();
    let repo = fixture_repo(&home);
    let donor = b"donor secret\n";
    fs::write(repo.join(".env"), donor).unwrap();
    let default_root = fs::canonicalize(temp.path()).unwrap().join("default-trees");
    fs::create_dir(&default_root).unwrap();
    set_machine_policy(
        &home,
        json!({"defaults": {"minimum_free_disk_gib": 0, "worktree_root": default_root}}),
    );
    let resolved = policy(&home, &repo);
    assert_eq!(resolved["worktree_root"], json!(default_root));

    let created = created_path(&add_at(
        &home,
        &repo,
        "home-style",
        true,
        Some("~/.worktrees"),
    ));
    let requested = fs::canonicalize(home.join(".worktrees")).unwrap();
    assert_eq!(created.parent(), Some(requested.as_path()));
    assert_ne!(created.parent(), Some(default_root.as_path()));
    assert_eq!(
        fs::read(created.join("tracked.txt")).unwrap(),
        b"tracked checkout\n"
    );
    assert!(!created.join(".env").exists(), "donor contents were copied");
    assert!(!created.join("setup.marker").exists(), "setup ran");
    assert_eq!(fs::read(repo.join(".env")).unwrap(), donor);

    let store = repo.join(".git/team-machine/git-operations/worktrees");
    let record = fs::read_dir(&store)
        .unwrap()
        .map(|entry| {
            let bytes = fs::read(entry.unwrap().path()).unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        })
        .find(|row| row["canonical_path"] == json!(created))
        .expect("registry row");
    assert_eq!(record["lifecycle"], "active");
    assert_eq!(record["managed_root"], json!(requested));
    assert_eq!(record["creator_actor"], "tm-worktree");
    assert_eq!(record["ownership_version"], 1);
    assert!(!record["machine_id"].as_str().unwrap().is_empty());
    assert!(!record["git_dir"].as_str().unwrap().is_empty());
    assert!(!record["managed_worktree_id"].as_str().unwrap().is_empty());
    let inventory = worktree_inventory(&home, &repo);
    assert!(
        inventory.contains(&format!("worktree {}", created.display())),
        "{inventory}"
    );

    let defaulted = created_path(&add(&home, &repo, "policy", true));
    assert_eq!(
        defaulted.parent(),
        Some(fs::canonicalize(&default_root).unwrap().as_path())
    );
    let default_record = fs::read_dir(&store)
        .unwrap()
        .map(|entry| {
            serde_json::from_slice::<Value>(&fs::read(entry.unwrap().path()).unwrap()).unwrap()
        })
        .find(|row| row["canonical_path"] == json!(defaulted))
        .expect("default registry row");
    assert!(default_record.get("managed_root").is_none());
    assert_eq!(policy(&home, &repo)["worktree_root"], json!(default_root));

    let other = fs::canonicalize(temp.path()).unwrap().join("other-root");
    fs::create_dir(&other).unwrap();
    let preserved = fs::read(created.join("tracked.txt")).unwrap();
    let mismatch = add_at(
        &home,
        &repo,
        "home-style",
        false,
        Some(other.to_str().unwrap()),
    );
    assert!(!mismatch.status.success(), "{mismatch:?}");
    assert!(
        String::from_utf8_lossy(&mismatch.stderr).contains("already exists"),
        "{mismatch:?}"
    );
    assert_eq!(fs::read(created.join("tracked.txt")).unwrap(), preserved);
    assert!(created.is_dir());
    assert_eq!(fs::read_dir(&other).unwrap().count(), 0);
    let after_mismatch = worktree_inventory(&home, &repo);
    assert!(after_mismatch.contains(&format!("worktree {}", created.display())));
    assert!(!after_mismatch.contains(&format!("worktree {}", other.display())));

    let reused = add_at(&home, &repo, "home-style", false, Some("~/.worktrees"));
    assert!(reused.status.success(), "{reused:?}");
    let reused: Value = serde_json::from_slice(&reused.stdout).unwrap();
    assert_eq!(reused["reused"], true);
    assert_eq!(reused["path"], json!(created));

    let file = home.join("plain-file");
    fs::write(&file, b"keep file").unwrap();
    let link = home.join("root-link");
    std::os::unix::fs::symlink(&other, &link).unwrap();
    let invalid = [
        "relative-root".to_owned(),
        home.join("new/../escape").to_string_lossy().into_owned(),
        format!("{}/./dot-root", home.display()),
        file.to_string_lossy().into_owned(),
        link.to_string_lossy().into_owned(),
    ];
    let before = worktree_inventory(&home, &repo)
        .lines()
        .filter(|line| line.starts_with("worktree "))
        .count();
    for (index, root) in invalid.iter().enumerate() {
        let output = add_at(&home, &repo, &format!("invalid-{index}"), true, Some(root));
        assert!(!output.status.success(), "accepted {root}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("worktree root"),
            "{output:?}"
        );
    }
    let after = worktree_inventory(&home, &repo)
        .lines()
        .filter(|line| line.starts_with("worktree "))
        .count();
    assert_eq!(before, after);
    assert_eq!(fs::read(&file).unwrap(), b"keep file");
    assert!(link.is_symlink());
    assert!(!home.join("new").exists());
    assert!(defaulted.join("tracked.txt").is_file());
    assert_eq!(fs::read_dir(&default_root).unwrap().count(), 1);
}
