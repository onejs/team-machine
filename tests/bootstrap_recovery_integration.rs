//! recovery discovery must work even when the session cannot start git.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

#[test]
fn recovery_reads_checkout_metadata_without_git() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("primary");
    let tree = tmp.path().join("linked");
    let admin = primary.join(".git/worktrees/linked");
    let bin = tmp.path().join("bin");
    let home = tmp.path().join("home");
    for dir in [
        &admin,
        &bin,
        &home.join("state/config"),
        &primary.join(".team-machine"),
        &tree.join("nested"),
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    // ordinary Git metadata, including relative gitdir and commondir pointers.
    fs::write(
        tree.join(".git"),
        "gitdir: ../primary/.git/worktrees/linked\n",
    )
    .unwrap();
    fs::write(admin.join("commondir"), "../..\n").unwrap();
    // git answers only the root-commit query that trusting the repository needs
    let root = "0123456789abcdef0123456789abcdef01234567";
    fs::write(
        bin.join("git"),
        format!("#!/bin/sh\n[ \"$3\" = rev-list ] && echo {root} && exit 0\nexit 99\n"),
    )
    .unwrap();
    fs::set_permissions(bin.join("git"), fs::Permissions::from_mode(0o755)).unwrap();
    let path =
        std::env::join_paths([bin.as_path(), Path::new("/usr/bin"), Path::new("/bin")]).unwrap();
    let configure_roots = |roots: &[&Path]| {
        fs::write(
            home.join("state/settings.json"),
            serde_json::json!({"projects": {"roots": roots, "trusted": {"probe": root}}})
                .to_string(),
        )
        .unwrap();
    };
    configure_roots(&[&primary]);
    let check = |cwd: &Path| -> Output {
        Command::new(env!("CARGO_BIN_EXE_tm"))
            .env_clear()
            .env("HOME", &home)
            .env("TM_HOME", home.join("state"))
            .env("PATH", &path)
            .args(["context", "check", "--json", "--cwd"])
            .arg(cwd)
            .output()
            .unwrap()
    };
    let result = check(&tree.join("nested"));
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        Path::new(report["project_root"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        primary.join(".team-machine").canonicalize().unwrap()
    );

    // an absorbed submodule is its own project, not its superproject's config.
    fs::remove_file(admin.join("commondir")).unwrap();
    fs::create_dir(tree.join(".team-machine")).unwrap();
    let result = check(&tree);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        Path::new(report["project_root"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        tree.join(".team-machine").canonicalize().unwrap()
    );

    // broken metadata must refuse rather than silently using the tree's config.
    fs::write(admin.join("commondir"), "missing\n").unwrap();
    assert!(!check(&tree).status.success());

    // a separate gitstore has no backlink proving the original primary.
    // refusing that ambiguity must beat loading policy from the gitstore.
    let git = |args: &[&str]| {
        let result = Command::new("/usr/bin/git")
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args([
                "-c",
                "user.name=Probe",
                "-c",
                "user.email=probe@invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    };
    {
        let layout = tmp.path().join("separate-store");
        fs::create_dir_all(&layout).unwrap();
        let separate_primary = layout.join("primary");
        let store = layout.join("gitstore");
        fs::create_dir_all(store.parent().unwrap()).unwrap();
        let linked = layout.join("linked");
        git(&[
            "init",
            "-q",
            "--separate-git-dir",
            store.to_str().unwrap(),
            separate_primary.to_str().unwrap(),
        ]);
        git(&[
            "-C",
            separate_primary.to_str().unwrap(),
            "commit",
            "--allow-empty",
            "-qm",
            "probe",
        ]);
        git(&[
            "-C",
            separate_primary.to_str().unwrap(),
            "worktree",
            "add",
            "--detach",
            linked.to_str().unwrap(),
        ]);
        fs::create_dir(separate_primary.join(".team-machine")).unwrap();
        let unrelated_policy = store.parent().unwrap().join(".team-machine");
        fs::create_dir_all(&unrelated_policy).unwrap();
        fs::write(
            unrelated_policy.join("config.json"),
            r#"{"worktree":{"setup":["unrelated-owner"]}}"#,
        )
        .unwrap();
        assert!(check(&separate_primary).status.success());
        fs::remove_file(home.join("state/settings.json")).unwrap();
        let result = check(&linked);
        assert!(
            !result.status.success(),
            "an unproven gitstore selected project policy"
        );
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("cannot identify a primary checkout")
        );

        // an explicit primary with a matching .git pointer proves ownership,
        // regardless of the common directory's name. git remains unusable here.
        configure_roots(&[&primary, &separate_primary]);
        let result = check(&linked);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(
            Path::new(report["project_root"].as_str().unwrap())
                .canonicalize()
                .unwrap(),
            separate_primary
                .join(".team-machine")
                .canonicalize()
                .unwrap()
        );
        // configuring a linked tree cannot promote its private admin directory
        // to ownership of the shared primary policy.
        configure_roots(&[&primary, &linked]);
        assert!(!check(&linked).status.success());
        configure_roots(&[&primary]);
    }
}
