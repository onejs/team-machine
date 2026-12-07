use std::process::Command;

#[path = "support/daemon.rs"]
mod daemon_support;

const SHARED_TASK_PERMISSIONS: &str = "schema: 1\ngrants:\n  - action: task.read\n    scope: network\n  - action: task.write\n    scope: network\n";

struct TaskDaemon(std::process::Child);

impl TaskDaemon {
    fn spawn(home: &std::path::Path, repo: &std::path::Path, permissions: &str) -> Self {
        use std::process::Stdio;
        use std::time::{Duration, Instant};

        std::fs::create_dir_all(home.join("config/permissions")).unwrap();
        std::fs::create_dir_all(home.join("config/principals")).unwrap();
        std::fs::write(home.join("config/permissions/launcher.yaml"), permissions).unwrap();
        std::fs::write(
            home.join("config/principals/local.yaml"),
            "schema: 1\nkind: local_cli\npermissions: global:launcher\n",
        )
        .unwrap();
        let log = std::fs::File::create(home.join("test-daemon.log")).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_tm"));
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("TM_")
                || key.to_string_lossy().starts_with("GIT_CONFIG_")
            {
                command.env_remove(key);
            }
        }
        let child = command
            .args([
                "daemon",
                "serve",
                "--isolated",
                "--bind",
                "127.0.0.1",
                "--port",
                "0",
            ])
            .env("HOME", home)
            .env("TM_HOME", home)
            .env("CODEX_HOME", home.join("codex-empty"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env(
                "TM_TEST_MACHINE_LOAD_JSON",
                daemon_support::TEST_MACHINE_LOAD_JSON,
            )
            .current_dir(repo)
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .expect("start isolated task daemon");
        let mut daemon = Self(child);
        let deadline = Instant::now() + Duration::from_secs(30);
        while !tm_machine::paths::daemon_runtime_path_at(&home, "serve.info")
            .unwrap()
            .exists()
        {
            assert!(
                daemon.0.try_wait().unwrap().is_none(),
                "task daemon exited: {}",
                std::fs::read_to_string(home.join("test-daemon.log")).unwrap_or_default()
            );
            assert!(
                Instant::now() < deadline,
                "task daemon did not start: {}",
                std::fs::read_to_string(home.join("test-daemon.log")).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        daemon_support::install_daemon_client_authority(home);
        daemon
    }
}

impl Drop for TaskDaemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn offline_task_creation_reuses_the_client_id_when_replayed() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path();
    let _daemon = TaskDaemon::spawn(home, home, SHARED_TASK_PERMISSIONS);
    let info: serde_json::Value = serde_json::from_slice(
        &std::fs::read(tm_machine::paths::daemon_runtime_path_at(home, "serve.info").unwrap())
            .unwrap(),
    )
    .unwrap();
    let url = format!("http://{}/api/tasks", info["addr"].as_str().unwrap());
    let token = std::fs::read_to_string(home.join("serve-token")).unwrap();
    let client = reqwest::blocking::Client::new();
    let id = "t-offline-create";
    let create = |title: &str| {
        client
            .post(&url)
            .bearer_auth(token.trim())
            .json(&serde_json::json!({ "request_id": id, "title": title }))
            .send()
            .unwrap()
    };
    for _ in 0..2 {
        let record: serde_json::Value = create("Original")
            .error_for_status()
            .unwrap()
            .json()
            .unwrap();
        assert_eq!(record["id"], id);
    }
    assert!(create("Other").status().is_client_error());
}

/// Await asynchronous lane convergence on the remote: detached and
/// foreground syncs race for the lane lock, and an explicit `_task-sync`
/// returns once *a* sync carries the write, so the remote may lag it by
/// seconds. Polls `cat-file` until the ref carries the marker.
fn await_remote_contains(
    isolated: &impl Fn(&str) -> Command,
    remote: &std::path::Path,
    target: &str,
    marker: &str,
    what: &str,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let output = isolated("git")
            .args([
                "--git-dir",
                remote.to_str().unwrap(),
                "cat-file",
                "-p",
                target,
            ])
            .output()
            .unwrap();
        let body = String::from_utf8_lossy(&output.stdout).into_owned();
        if body.contains(marker) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{what}: remote {target} never carried {marker:?} (last body: {body:?})"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Ordinary CLI updates return once durable with explicit queued
/// publication, while claims keep the synchronous receipt against the same
/// disposable refusing remote.
#[test]
fn ordinary_cli_update_queues_while_claims_stay_acked() {
    let fixture = tempfile::tempdir().expect("disposable task lane");
    let home = fixture.path().join("home");
    let repo = fixture.path().join("repo");
    let remote = fixture.path().join("remote.git");
    std::fs::create_dir(&home).unwrap();
    std::fs::create_dir(&repo).unwrap();
    std::fs::create_dir_all(home.join("config")).unwrap();
    std::fs::write(
        home.join("config/engine.yaml"),
        "schema: 1\ntasks: {store: git}\n",
    )
    .unwrap();
    let _daemon = TaskDaemon::spawn(&home, &repo, SHARED_TASK_PERMISSIONS);
    let isolated = |program: &str| {
        let mut command = Command::new(program);
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("TM_")
                || key.to_string_lossy().starts_with("GIT_CONFIG_")
            {
                command.env_remove(key);
            }
        }
        command
            .env("HOME", &home)
            .env("TM_HOME", &home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .current_dir(&repo);
        command
    };
    let git = |args: &[&str]| {
        let output = isolated("git").args(args).output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    git(&["init", "--quiet", "--bare", remote.to_str().unwrap()]);
    git(&["init", "--quiet"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("README.md"), "fixture\n").unwrap();
    git(&["add", "README.md"]);
    git(&["commit", "-qm", "fixture"]);
    git(&["remote", "add", "origin", remote.to_str().unwrap()]);
    git(&["push", "-qu", "origin", "HEAD:main"]);
    // `created <id> — <title>`: the id is the second token.
    let created = isolated(env!("CARGO_BIN_EXE_tm"))
        .args(["task", "create", "queued cli"])
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");
    let id = String::from_utf8_lossy(&created.stdout)
        .split_whitespace()
        .nth(1)
        .expect("created line carries the id")
        .to_string();
    let target = format!("refs/team-machine/tasks/{id}");
    // creation queues publication; converge once so the refusal below starts
    // from a published ref.
    let initial = isolated(env!("CARGO_BIN_EXE_tm"))
        .args(["_task-sync", "--git-dir"])
        .arg(repo.join(".git"))
        .args(["--remote", "origin"])
        .output()
        .unwrap();
    assert!(initial.status.success(), "{initial:?}");
    await_remote_contains(
        &isolated,
        &remote,
        &target,
        "queued cli",
        "the lane sync converges the queued create",
    );

    let hook = remote.join("hooks").join("pre-receive");
    std::fs::write(&hook, "#!/bin/sh\ncat >/dev/null\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // an ordinary body update succeeds locally and says it is queued.
    let updated = isolated(env!("CARGO_BIN_EXE_tm"))
        .args(["task", "update", &id, "--body", "queued cli body marker"])
        .output()
        .unwrap();
    assert!(updated.status.success(), "{updated:?}");
    assert!(
        String::from_utf8_lossy(&updated.stdout).contains(&format!("updated {id}")),
        "{updated:?}"
    );
    let stderr = String::from_utf8_lossy(&updated.stderr).into_owned();
    assert!(
        stderr.contains("the lane sync publishes it in the background"),
        "a local-only success must name its queued publication: {stderr:?}"
    );
    assert!(
        !stderr.contains("not published"),
        "queued success must not read as a publication failure: {stderr:?}"
    );
    let shown = isolated(env!("CARGO_BIN_EXE_tm"))
        .args(["task", "show", &id])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&shown.stdout).contains("queued cli body marker"),
        "the queued write is durable locally: {shown:?}"
    );
    // provenance is durable metadata, not an ownership transition.
    let commit = git(&["rev-parse", "HEAD"]);
    let linked = isolated(env!("CARGO_BIN_EXE_tm"))
        .args(["task", "link", &id, "--commit", &commit])
        .output()
        .unwrap();
    assert!(linked.status.success(), "{linked:?}");
    assert!(
        String::from_utf8_lossy(&linked.stderr)
            .contains("the lane sync publishes it in the background"),
        "an unpublished provenance link must report queued: {linked:?}"
    );
    let shown = isolated(env!("CARGO_BIN_EXE_tm"))
        .args(["task", "show", &id, "--json"])
        .output()
        .unwrap();
    let local: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert!(
        local["commits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|sha| sha == &commit)
    );
    assert!(
        !git(&[
            "--git-dir",
            remote.to_str().unwrap(),
            "cat-file",
            "-p",
            &target
        ])
        .contains(&commit),
        "the refused remote must not contain the locally queued commit"
    );
    // status edits also save locally when the remote refuses publication.
    let blocked = isolated(env!("CARGO_BIN_EXE_tm"))
        .args(["task", "update", &id, "--status", "blocked"])
        .output()
        .unwrap();
    assert!(blocked.status.success(), "{blocked:?}");
    assert!(
        String::from_utf8_lossy(&blocked.stderr)
            .contains("the lane sync publishes it in the background"),
        "{blocked:?}"
    );
    let remote_before_sync = git(&[
        "--git-dir",
        remote.to_str().unwrap(),
        "cat-file",
        "-p",
        &target,
    ]);
    let header = remote_before_sync
        .strip_prefix("---\n")
        .unwrap()
        .split("\n---")
        .next()
        .unwrap();
    let persisted: serde_yaml::Value = serde_yaml::from_str(header).unwrap();
    assert_eq!(
        persisted["status"].as_str(),
        Some("open"),
        "local status success must not imply remote acceptance"
    );
    // the next normal sync converges everything once origin accepts.
    std::fs::remove_file(&hook).unwrap();
    let synced = isolated(env!("CARGO_BIN_EXE_tm"))
        .args(["_task-sync", "--git-dir"])
        .arg(repo.join(".git"))
        .args(["--remote", "origin"])
        .output()
        .unwrap();
    assert!(synced.status.success(), "{synced:?}");
    await_remote_contains(
        &isolated,
        &remote,
        &target,
        &commit,
        "normal lane sync must converge the provenance link",
    );
    await_remote_contains(
        &isolated,
        &remote,
        &target,
        "queued cli body marker",
        "origin converges the queued write",
    );
    // claims keep their synchronous cross-machine contract: the first
    // holder wins and the stale second claimant is refused by name.
    let first = isolated(env!("CARGO_BIN_EXE_tm"))
        .args([
            "task",
            "update",
            &id,
            "--claim",
            "--session",
            "tq001",
            "--assignee",
            "tq001",
            "--owner-status",
            "needs: original owner",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(first.status.success(), "{first:?}");
    let accepted: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(accepted["owner_status"]["text"], "original owner");
    let second = isolated(env!("CARGO_BIN_EXE_tm"))
        .args([
            "task",
            "update",
            &id,
            "--claim",
            "--session",
            "tq002",
            "--assignee",
            "tq002",
            "--unassign",
            "tq001",
            "--owner-status",
            "needs: transfer pending",
        ])
        .output()
        .unwrap();
    assert!(!second.status.success(), "{second:?}");
    assert!(
        String::from_utf8_lossy(&second.stderr).contains("claimed by tq001"),
        "{second:?}"
    );
    let shown = isolated(env!("CARGO_BIN_EXE_tm"))
        .args(["task", "show", &id, "--json"])
        .output()
        .unwrap();
    let after: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(after["claimed_by"], "tq001");
    assert_eq!(after["assignees"], serde_json::json!(["tq001"]));
    assert_eq!(after["owner_status"]["text"], "original owner");

    let other = isolated(env!("CARGO_BIN_EXE_tm"))
        .args(["task", "create", "second batch task", "--json"])
        .output()
        .unwrap();
    assert!(other.status.success(), "{other:?}");
    let other: serde_json::Value = serde_json::from_slice(&other.stdout).unwrap();
    let other_id = other["id"].as_str().unwrap();
    let batch = isolated(env!("CARGO_BIN_EXE_tm"))
        .args([
            "task",
            "update",
            &id,
            other_id,
            "--label",
            "batch-proof",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(batch.status.success(), "{batch:?}");
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&batch.stdout).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], id);
    assert_eq!(rows[1]["id"], other_id);
    assert!(rows.iter().all(|row| {
        row["labels"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("batch-proof"))
    }));
}

/// `tm task create` returns once durable with the id on stdout (JSON when
/// requested); a refusing remote queues publication to the detached sync
/// instead of failing the command with empty stdout (t-mv7yqqk3-1g2c0).
#[test]
fn task_create_returns_durable_id_with_queued_publication() {
    let fixture = tempfile::tempdir().expect("disposable task lane");
    let home = fixture.path().join("home");
    let repo = fixture.path().join("repo");
    let remote = fixture.path().join("remote.git");
    std::fs::create_dir(&home).unwrap();
    std::fs::create_dir(&repo).unwrap();
    std::fs::create_dir_all(home.join("config")).unwrap();
    std::fs::write(
        home.join("config/engine.yaml"),
        "schema: 1\ntasks: {store: git}\n",
    )
    .unwrap();
    let _daemon = TaskDaemon::spawn(&home, &repo, SHARED_TASK_PERMISSIONS);
    let isolated = |program: &str| {
        let mut command = Command::new(program);
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("TM_")
                || key.to_string_lossy().starts_with("GIT_CONFIG_")
            {
                command.env_remove(key);
            }
        }
        command
            .env("HOME", &home)
            .env("TM_HOME", &home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .current_dir(&repo);
        command
    };
    let git = |args: &[&str]| {
        let output = isolated("git").args(args).output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    git(&["init", "--quiet", "--bare", remote.to_str().unwrap()]);
    git(&["init", "--quiet"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("README.md"), "fixture\n").unwrap();
    git(&["add", "README.md"]);
    git(&["commit", "-qm", "fixture"]);
    git(&["remote", "add", "origin", remote.to_str().unwrap()]);
    git(&["push", "-qu", "origin", "HEAD:main"]);
    // origin refuses every push from here on; creation must still succeed
    // locally with its id on stdout.
    let hook = remote.join("hooks").join("pre-receive");
    std::fs::write(&hook, "#!/bin/sh\ncat >/dev/null\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // JSON creation carries the id on stdout despite the refused publish.
    let created = isolated(env!("CARGO_BIN_EXE_tm"))
        .args(["task", "create", "queued create json marker", "--json"])
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");
    let value: serde_json::Value =
        serde_json::from_slice(&created.stdout).expect("requested JSON carries the created task");
    let id = value["id"].as_str().expect("created JSON names its id");
    assert!(!id.is_empty(), "{created:?}");
    let stderr = String::from_utf8_lossy(&created.stderr).into_owned();
    assert!(
        stderr.contains("the lane sync publishes it in the background"),
        "a local-only create must name its queued publication: {stderr:?}"
    );
    assert!(
        !stderr.contains("not published"),
        "queued success must not read as a publication failure: {stderr:?}"
    );
    // text creation does the same, including with an assignee (ownership at
    // creation is an initial value, not a contested transition).
    let text = isolated(env!("CARGO_BIN_EXE_tm"))
        .args([
            "task",
            "create",
            "queued create text marker",
            "--assignee",
            "tq001",
        ])
        .output()
        .unwrap();
    assert!(text.status.success(), "{text:?}");
    let text_id = String::from_utf8_lossy(&text.stdout)
        .split_whitespace()
        .nth(1)
        .expect("created line carries the id")
        .to_string();
    assert!(
        String::from_utf8_lossy(&text.stderr)
            .contains("the lane sync publishes it in the background"),
        "{text:?}"
    );
    for (wanted, marker) in [
        (id, "queued create json marker"),
        (text_id.as_str(), "queued create text marker"),
    ] {
        let shown = isolated(env!("CARGO_BIN_EXE_tm"))
            .args(["task", "show", wanted, "--json"])
            .output()
            .unwrap();
        let local: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
        assert_eq!(
            local["title"], marker,
            "the queued create is durable locally"
        );
        let target = format!("refs/team-machine/tasks/{wanted}");
        let remote_content = isolated("git")
            .args([
                "--git-dir",
                remote.to_str().unwrap(),
                "cat-file",
                "-p",
                &target,
            ])
            .output()
            .unwrap();
        assert!(
            !String::from_utf8_lossy(&remote_content.stdout).contains(marker),
            "the refused remote must not contain the locally queued create"
        );
    }
    // the next normal sync converges the queued creates once origin accepts.
    std::fs::remove_file(&hook).unwrap();
    let synced = isolated(env!("CARGO_BIN_EXE_tm"))
        .args(["_task-sync", "--git-dir"])
        .arg(repo.join(".git"))
        .args(["--remote", "origin"])
        .output()
        .unwrap();
    assert!(synced.status.success(), "{synced:?}");
    // hold background reconciliation so this create must validate the parent
    // from its own refs, rather than racing a worker that restores the cache.
    let lane_lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(repo.join(".git/team-machine/tasks/.lane-sync.lock"))
        .unwrap();
    use std::os::fd::AsRawFd;
    assert_eq!(
        unsafe { libc::flock(lane_lock.as_raw_fd(), libc::LOCK_EX) },
        0
    );
    std::fs::remove_file(repo.join(format!(".git/team-machine/tasks/{id}.md"))).unwrap();
    let child = isolated(env!("CARGO_BIN_EXE_tm"))
        .args([
            "task",
            "create",
            "ref-only parent child",
            "--parent",
            id,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(child.status.success(), "{child:?}");
    let child: serde_json::Value = serde_json::from_slice(&child.stdout).unwrap();
    assert_eq!(child["parent_id"], id);
    drop(lane_lock);
    for (wanted, marker) in [
        (id, "queued create json marker"),
        (text_id.as_str(), "queued create text marker"),
    ] {
        let target = format!("refs/team-machine/tasks/{wanted}");
        await_remote_contains(
            &isolated,
            &remote,
            &target,
            marker,
            "origin converges the queued create",
        );
    }
}

#[test]
fn solo_task_board() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().join("home");
    let repo = fixture.path().join("repo");
    let worktree = fixture.path().join("worktree");
    let remote = fixture.path().join("remote.git");
    let plain = fixture.path().join("plain");
    for dir in [&home, &repo, &plain] {
        std::fs::create_dir(dir).unwrap();
    }
    let run = |program: &str, cwd: &std::path::Path, args: &[&str]| {
        let mut command = Command::new(program);
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("TM_")
                || key.to_string_lossy().starts_with("GIT_CONFIG_")
            {
                command.env_remove(key);
            }
        }
        let output = command
            .args(args)
            .env("HOME", &home)
            .env("TM_HOME", &home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .current_dir(cwd)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let git = |args: &[&str]| run("git", &repo, args);
    let task = |cwd: &std::path::Path, args: &[&str]| -> serde_json::Value {
        serde_json::from_str(&run(env!("CARGO_BIN_EXE_tm"), cwd, args)).unwrap()
    };
    git(&["init", "-q"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "-c",
        "core.hooksPath=/dev/null",
        "commit",
        "--allow-empty",
        "-qm",
        "seed",
    ]);
    let _daemon = TaskDaemon::spawn(
        &home,
        &repo,
        "schema: 1\ngrants:\n  - { action: fleet.observe, scope: network }\n  - { action: inbox.read, scope: network }\n  - { action: workspace.read, scope: network }\n  - { action: task.read, scope: network }\n  - { action: task.write, scope: machine }\n  - { action: session.content.read, scope: network }\n",
    );
    let original = task(
        &repo,
        &[
            "task",
            "create",
            "Work offline",
            "--assignee",
            "solo-worker",
            "--json",
        ],
    );
    let id = original["id"].as_str().unwrap();
    assert_eq!(original["assignees"], serde_json::json!(["solo-worker"]));

    git(&["init", "-q", "--bare", remote.to_str().unwrap()]);
    git(&["remote", "add", "origin", remote.to_str().unwrap()]);
    git(&["config", "team-machine.tasksRemote", "origin"]);
    git(&[
        "worktree",
        "add",
        "-q",
        "--detach",
        worktree.to_str().unwrap(),
    ]);
    task(
        &worktree,
        &["task", "update", id, "--status", "done", "--json"],
    );
    assert_eq!(
        task(&repo, &["task", "show", id, "--json"])["status"],
        "done"
    );
    let global = task(
        &plain,
        &["task", "create", "Personal", "--global", "--json"],
    );
    let tasks = task(&repo, &["task", "list", "--all", "--json"]);
    assert!(
        tasks
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == global["id"])
    );
    assert!(tasks.as_array().unwrap().iter().any(|row| row["id"] == id));
    assert!(git(&["status", "--porcelain"]).is_empty());
    assert!(git(&["for-each-ref", "refs/team-machine/tasks"]).is_empty());
    assert!(run("git", &remote, &["for-each-ref", "refs/team-machine/tasks"]).is_empty());
}
