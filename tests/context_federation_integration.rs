//! isolated context deployment over the authenticated federation channel.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::Value;
use sha2::{Digest, Sha256};

fn tm_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tm"))
}

fn sandbox(prefix: &str) -> PathBuf {
    let root = PathBuf::from(format!("/tmp/ab-context-{}-{}", prefix, std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn tm(home: &Path, args: &[&str]) -> String {
    let output = Command::new(tm_exe())
        .args(args)
        .env("TM_HOME", home)
        .env("HOME", home)
        .env_remove("TM_SESSION")
        .env_remove("TM_TOKEN")
        .env("CODEX_HOME", home.join("codex"))
        .env("CODEX_HOME", home.join("codex"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "tm {:?}: {}{}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

struct Daemon {
    child: Child,
    port: u16,
}

const FIXTURE_BEARER: &str = "context-fixture-bearer";

impl Daemon {
    fn spawn(home: &Path) -> Self {
        let id = machine_id(home);
        fs::create_dir_all(home.join("permissions")).unwrap();
        fs::create_dir_all(home.join("principals")).unwrap();
        fs::write(
            home.join("permissions/context-federation.yaml"),
            "schema: 1\ngrants:\n  - action: network.admin\n    scope: network\n  - action: fleet.observe\n    scope: network\n  - action: policy.write\n    scope: network\n",
        )
        .unwrap();
        fs::write(
            home.join("principals/daemon-client.yaml"),
            format!(
                "schema: 1\nkind: service\nsubject: daemon-client@{id}\npermissions: global:context-federation\n"
            ),
        )
        .unwrap();
        let child = Command::new(tm_exe())
            .args([
                "daemon",
                "serve",
                "--isolated",
                "--bind",
                "127.0.0.1",
                "--port",
                "0",
                "--token",
                FIXTURE_BEARER,
            ])
            .env("TM_HOME", home)
            .env("HOME", home)
            .env("CODEX_HOME", home.join("codex"))
            .env("CODEX_HOME", home.join("codex"))
            .env_remove("TM_SESSION")
            .env_remove("TM_TOKEN")
            .env_remove("TM_AGENT")
            .env_remove("TM_LAUNCH_ACCOUNT_JSON")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let started = Instant::now();
        let port = loop {
            if let Ok(bytes) =
                fs::read(tm_machine::paths::daemon_runtime_path_at(&home, "serve.info").unwrap())
                && let Ok(info) = serde_json::from_slice::<Value>(&bytes)
                && let Some(addr) = info.get("addr").and_then(Value::as_str)
                && let Ok(addr) = addr.parse::<std::net::SocketAddr>()
            {
                break addr.port();
            }
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "daemon did not write serve.info within 10s"
            );
            thread::sleep(Duration::from_millis(50));
        };
        let daemon = Self { child, port };
        daemon.wait_ready();
        daemon
    }

    fn wait_ready(&self) {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(10) {
            if let Ok(output) = Command::new("curl")
                .args(["-fsS", &format!("http://127.0.0.1:{}/health", self.port)])
                .output()
                && output.status.success()
            {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
        panic!("daemon did not become ready on {}", self.port);
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn post_json(&self, path: &str, body: &Value) -> (u16, Value) {
        let output = Command::new("curl")
            .args([
                "-sS",
                "-w",
                "\n%{http_code}",
                "-X",
                "POST",
                "-H",
                "content-type: application/json",
                "-H",
                &format!("Authorization: Bearer {FIXTURE_BEARER}"),
                "--data-binary",
                &body.to_string(),
                &self.url(path),
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "curl POST {path}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output = String::from_utf8(output.stdout).unwrap();
        let (body, status) = output.rsplit_once('\n').unwrap();
        (status.parse().unwrap(), serde_json::from_str(body).unwrap())
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn machine_id(home: &Path) -> String {
    let bytes = fs::read(home.join("machine.json")).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    value["id"].as_str().unwrap().to_string()
}

fn pair(coordinator: &Path, participant: &Path) {
    let invite = tm(
        coordinator,
        &[
            "machine",
            "network",
            "invite",
            "--label",
            "context-peer",
            "--no-qr",
        ],
    );
    let join_url = invite
        .lines()
        .find_map(|line| line.trim().strip_prefix("tm machine network join "))
        .unwrap()
        .trim();
    tm(participant, &["machine", "network", "join", join_url]);
}

fn wait_peer_online(coordinator: &Daemon, peer_id: &str) {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(10) {
        if let Ok(output) = Command::new("curl")
            .args([
                "-fsS",
                "-H",
                &format!("Authorization: Bearer {FIXTURE_BEARER}"),
                &coordinator.url("/api/machines"),
            ])
            .output()
            && output.status.success()
            && let Ok(value) = serde_json::from_slice::<Value>(&output.stdout)
            && value.as_array().is_some_and(|machines| {
                machines.iter().any(|machine| {
                    machine["machine_id"].as_str() == Some(peer_id)
                        && machine["online"].as_bool() == Some(true)
                })
            })
        {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
    panic!("peer {peer_id} did not become online");
}

fn write_context(coordinator: &Path, home: &Path) {
    let repo = coordinator.join("context");
    fs::create_dir_all(home.join("claude")).unwrap();
    fs::create_dir_all(home.join("codex")).unwrap();
    fs::create_dir_all(repo.join("prompts")).unwrap();
    fs::create_dir_all(repo.join("skills/team-machine")).unwrap();
    fs::create_dir_all(repo.join("sets")).unwrap();
    fs::write(repo.join("prompts/global.md"), b"fleet global\n").unwrap();
    fs::write(repo.join("skills/team-machine/SKILL.md"), b"fleet skill\n").unwrap();
    fs::write(
        repo.join("sets/base.toml"),
        b"prompts = [\"global\"]\nskills = [\"team-machine\"]\n",
    )
    .unwrap();
    fs::write(
        repo.join("context.toml"),
        b"version = 1\n[[targets]]\nid = \"claude-global\"\nharness = \"claude\"\nrequired = true\n\n[[targets]]\nid = \"codex-global\"\nharness = \"codex\"\nrequired = true\n",
    )
    .unwrap();
    fs::create_dir_all(home.join("context-state")).unwrap();
    fs::write(
        home.join("context-state/targets.json"),
        serde_json::to_vec(&serde_json::json!([
            {"id": "claude-global", "home": home.join("claude")},
            {"id": "codex-global", "home": home.join("codex")}
        ]))
        .unwrap(),
    )
    .unwrap();
    tm(coordinator, &["machine", "show", "--json"]);
    let id = machine_id(coordinator);
    fs::create_dir_all(repo.join("machines")).unwrap();
    fs::write(
        repo.join(format!("machines/{id}.toml")),
        b"label = \"test\"\nsets = [\"base\"]\n",
    )
    .unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "context@test"]);
    git(&repo, &["config", "user.name", "context test"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "initial context"]);
}

fn write_peer_targets(participant: &Path) {
    fs::create_dir_all(participant.join("claude")).unwrap();
    fs::create_dir_all(participant.join("codex")).unwrap();
    fs::create_dir_all(participant.join("context-state")).unwrap();
    fs::write(
        participant.join("context-state/targets.json"),
        serde_json::to_vec(&serde_json::json!([
            {"id": "claude-global", "home": participant.join("claude")},
            {"id": "codex-global", "home": participant.join("codex")}
        ]))
        .unwrap(),
    )
    .unwrap();
    tm(participant, &["machine", "show", "--json"]);
}

fn enable_writer_auto_commit(coordinator: &Path, writer_machine: &str) {
    let path = coordinator.join("context/context.toml");
    let existing = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        format!(
            "version = 1\n[git]\nwriter_machine = \"{writer_machine}\"\nauto_commit = true\nauto_push = false\nauto_deploy = false\ndebounce_seconds = 1\n\n{}",
            existing
                .strip_prefix("version = 1\n")
                .unwrap_or(&existing)
        ),
    )
    .unwrap();
    git(&coordinator.join("context"), &["add", "."]);
    git(
        &coordinator.join("context"),
        &["commit", "-qm", "enable writer"],
    );
}

#[test]
fn signed_context_bundle_deploys_over_federation_and_tamper_is_rejected() {
    let coordinator = sandbox("coord");
    let participant = sandbox("part");
    write_context(&coordinator, &coordinator);
    let writer_id = machine_id(&coordinator);
    let manifest = coordinator.join("context/context.toml");
    let original = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        format!(
            "version = 1\n[git]\nwriter_machine = \"{writer_id}\"\n\n{}",
            original.strip_prefix("version = 1\n").unwrap()
        ),
    )
    .unwrap();
    git(&coordinator.join("context"), &["add", "context.toml"]);
    git(
        &coordinator.join("context"),
        &["commit", "-qm", "select writer"],
    );
    tm(&coordinator, &["context", "apply"]);
    write_peer_targets(&participant);
    let coordinator_daemon = Daemon::spawn(&coordinator);
    pair(&coordinator, &participant);
    let _participant_daemon = Daemon::spawn(&participant);
    let participant_id = machine_id(&participant);
    fs::write(
        coordinator.join(format!("context/machines/{participant_id}.toml")),
        b"label = \"peer\"\nsets = [\"base\"]\n",
    )
    .unwrap();
    git(&coordinator.join("context"), &["add", "machines"]);
    git(
        &coordinator.join("context"),
        &["commit", "-qm", "add peer selection"],
    );
    let initial_commit = git(&coordinator.join("context"), &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    wait_peer_online(&coordinator_daemon, &participant_id);

    let plan = tm(&coordinator, &["context", "plan", "--all"]);
    assert!(plan.contains(&format!("deploy\t{participant_id}")));
    // these peer files have never been managed. the preliminary unreviewed
    // request must refuse, then forward all exact reviews to the same peer.
    let unowned = [
        ("claude-global/CLAUDE.md", "claude/CLAUDE.md"),
        ("codex-global/AGENTS.md", "codex/AGENTS.md"),
        (
            "claude-global/skills/team-machine/SKILL.md",
            "claude/skills/team-machine/SKILL.md",
        ),
    ];
    for (_, relative) in unowned {
        let path = participant.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"unowned peer bytes\n").unwrap();
    }
    let unowned_hash = sha256_hex(b"unowned peer bytes\n");
    let mut reviewed_args = vec!["context", "deploy", "--machine", &participant_id];
    for (target, _) in unowned {
        reviewed_args.extend([
            "--overwrite-target",
            target,
            "--reviewed-sha256",
            &unowned_hash,
        ]);
    }
    tm(&coordinator, &reviewed_args);
    assert_eq!(
        fs::read(participant.join("claude/CLAUDE.md")).unwrap(),
        b"fleet global\n"
    );
    assert_eq!(
        fs::read(participant.join("codex/AGENTS.md")).unwrap(),
        b"fleet global\n"
    );
    assert_eq!(
        fs::read(participant.join("claude/skills/team-machine/SKILL.md")).unwrap(),
        b"fleet skill\n"
    );
    assert!(
        !participant.join("context").exists(),
        "peer deployment must not require a Git checkout"
    );
    let peer_status: Value =
        serde_json::from_str(&tm(&participant, &["context", "status", "--json"])).unwrap();
    assert_eq!(peer_status[0]["state"], "clean");
    assert_eq!(peer_status[0]["source"], "authenticated-bundle");
    let writer_record: Value = serde_json::from_slice(
        &fs::read(coordinator.join(format!("context-state/applied/{participant_id}.json")))
            .unwrap(),
    )
    .unwrap();
    assert!(
        writer_record["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| {
                entry["path"]
                    == participant
                        .join("claude/CLAUDE.md")
                        .to_string_lossy()
                        .as_ref()
            })
    );

    let peer_prompt = participant.join("claude/CLAUDE.md");
    fs::write(&peer_prompt, b"peer edit\n").unwrap();
    let refused = Command::new(tm_exe())
        .args(["context", "deploy", "--machine", &participant_id])
        .env("TM_HOME", &coordinator)
        .env("HOME", &coordinator)
        .env_remove("TM_SESSION")
        .env_remove("TM_TOKEN")
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let refusal = String::from_utf8_lossy(&refused.stderr);
    assert!(refusal.contains("peer edit"), "{refusal}");
    assert!(refusal.contains("tm context adopt --machine"), "{refusal}");
    let bad_hash = sha256_hex(b"wrong bytes");
    let rejected = Command::new(tm_exe())
        .args([
            "context",
            "deploy",
            "--machine",
            &participant_id,
            "--overwrite-target",
            "claude-global/CLAUDE.md",
            "--reviewed-sha256",
            &bad_hash,
        ])
        .env("TM_HOME", &coordinator)
        .env("HOME", &coordinator)
        .env_remove("TM_SESSION")
        .env_remove("TM_TOKEN")
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert_eq!(fs::read(&peer_prompt).unwrap(), b"peer edit\n");
    let reviewed_hash = sha256_hex(b"peer edit\n");
    tm(
        &coordinator,
        &[
            "context",
            "deploy",
            "--machine",
            &participant_id,
            "--overwrite-target",
            "claude-global/CLAUDE.md",
            "--reviewed-sha256",
            &reviewed_hash,
        ],
    );
    assert_eq!(fs::read(&peer_prompt).unwrap(), b"fleet global\n");
    assert_eq!(
        fs::read_dir(participant.join("context-state/overwrites"))
            .unwrap()
            .count(),
        4
    );

    fs::write(&peer_prompt, b"adopted peer edit\n").unwrap();
    tm(
        &coordinator,
        &[
            "context",
            "adopt",
            "--machine",
            &participant_id,
            "claude-global/CLAUDE.md",
        ],
    );
    assert_eq!(
        fs::read(coordinator.join("context/prompts/global.md")).unwrap(),
        b"adopted peer edit\n"
    );
    git(&coordinator.join("context"), &["add", "prompts/global.md"]);
    git(
        &coordinator.join("context"),
        &["commit", "-qm", "adopt peer edit"],
    );
    tm(
        &coordinator,
        &["context", "deploy", "--machine", &participant_id],
    );

    // Re-drifting after approval must cause deploy to refuse again
    fs::write(&peer_prompt, b"re-drift\n").unwrap();
    let redrift_refused = Command::new(tm_exe())
        .args([
            "context",
            "deploy",
            "--machine",
            &participant_id,
            "--overwrite-target",
            "claude-global/CLAUDE.md",
            "--reviewed-sha256",
            &reviewed_hash,
        ])
        .env("TM_HOME", &coordinator)
        .env("HOME", &coordinator)
        .env_remove("TM_SESSION")
        .env_remove("TM_TOKEN")
        .output()
        .unwrap();
    assert!(!redrift_refused.status.success());
    assert_eq!(fs::read(&peer_prompt).unwrap(), b"re-drift\n");

    // Quoted target string is accepted and overwrites exact reviewed bytes
    let redrift_hash = sha256_hex(b"re-drift\n");
    tm(
        &coordinator,
        &[
            "context",
            "deploy",
            "--machine",
            &participant_id,
            "--overwrite-target",
            "'claude-global/CLAUDE.md'",
            "--reviewed-sha256",
            &redrift_hash,
        ],
    );
    assert_eq!(fs::read(&peer_prompt).unwrap(), b"adopted peer edit\n");

    // Peer edit with secret is rejected and leaves coordinator context unmodified
    fs::write(
        &peer_prompt,
        b"OPENAI_API_KEY=sk-abcdefghijklmnopqrstuvwxyz123456\n",
    )
    .unwrap();
    let adopt_secret = Command::new(tm_exe())
        .args([
            "context",
            "adopt",
            "--machine",
            &participant_id,
            "claude-global/CLAUDE.md",
        ])
        .env("TM_HOME", &coordinator)
        .env("HOME", &coordinator)
        .env_remove("TM_SESSION")
        .env_remove("TM_TOKEN")
        .output()
        .unwrap();
    assert!(!adopt_secret.status.success());
    let stderr = String::from_utf8_lossy(&adopt_secret.stderr);
    assert!(stderr.contains("secret material"), "{stderr}");
    assert_eq!(
        fs::read(coordinator.join("context/prompts/global.md")).unwrap(),
        b"adopted peer edit\n"
    );
    // Restore clean prompt
    fs::write(&peer_prompt, b"adopted peer edit\n").unwrap();

    fs::write(
        coordinator.join("context/prompts/global.md"),
        b"fleet global v2\n",
    )
    .unwrap();
    git(&coordinator.join("context"), &["add", "prompts/global.md"]);
    git(
        &coordinator.join("context"),
        &["commit", "-qm", "update context"],
    );
    tm(
        &coordinator,
        &["context", "deploy", "--machine", &participant_id],
    );
    assert_eq!(
        fs::read(participant.join("claude/CLAUDE.md")).unwrap(),
        b"fleet global v2\n"
    );

    tm(
        &coordinator,
        &[
            "context",
            "deploy",
            "--machine",
            &participant_id,
            "--commit",
            &initial_commit,
        ],
    );
    assert_eq!(
        fs::read(participant.join("claude/CLAUDE.md")).unwrap(),
        b"fleet global\n"
    );
    let rolled_back_status: Value =
        serde_json::from_str(&tm(&participant, &["context", "status", "--json"])).unwrap();
    assert_eq!(rolled_back_status[0]["desired"], initial_commit);
    assert_eq!(rolled_back_status[0]["applied"], initial_commit);

    // the bundles dir also holds the coordinator's own apply bundle, so pick
    // the participant's bundle explicitly. an arbitrary pick hits the
    // coordinator bundle on some filesystems and the deploy is refused as a
    // machine mismatch (400) before the peer is ever asked.
    let mut bundle_paths: Vec<_> = fs::read_dir(coordinator.join("context-state/bundles"))
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    bundle_paths.sort();
    let bundle_path = bundle_paths
        .into_iter()
        .find(|path| {
            serde_json::from_slice::<Value>(&fs::read(path).unwrap())
                .ok()
                .and_then(|bundle| {
                    bundle
                        .get("machine_id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                == Some(participant_id.clone())
        })
        .expect("participant bundle must be stored");
    let mut bundle: Value = serde_json::from_slice(&fs::read(&bundle_path).unwrap()).unwrap();
    bundle["target_files"][0]["bytes"] = Value::String("dGFtcGVyZWQ=".to_string());
    let body_path = coordinator.join("tampered-bundle.json");
    fs::write(
        &body_path,
        serde_json::to_vec(&serde_json::json!({
            "machine_id": participant_id,
            "bundle": bundle,
        }))
        .unwrap(),
    )
    .unwrap();
    let output = Command::new("curl")
        .args([
            "-sS",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}",
            "-X",
            "POST",
            "-H",
            "content-type: application/json",
            "-H",
            &format!("Authorization: Bearer {FIXTURE_BEARER}"),
            "--data-binary",
            &format!("@{}", body_path.display()),
            &coordinator_daemon.url("/api/context/deploy"),
        ])
        .output()
        .unwrap();
    // the peer rejects the tampered bytes, which the coordinator surfaces as
    // a gateway failure; the participant's file stays untouched.
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "502");
    assert_eq!(
        fs::read(participant.join("claude/CLAUDE.md")).unwrap(),
        b"fleet global\n"
    );
}

#[test]
fn offline_peer_applies_pending_bundle_after_reconnect() {
    let coordinator = sandbox("offline-coord");
    let participant = sandbox("offline-part");
    write_context(&coordinator, &coordinator);
    write_peer_targets(&participant);
    let coordinator_daemon = Daemon::spawn(&coordinator);
    pair(&coordinator, &participant);
    let participant_daemon = Daemon::spawn(&participant);
    let participant_id = machine_id(&participant);
    fs::write(
        coordinator.join(format!("context/machines/{participant_id}.toml")),
        b"label = \"offline-peer\"\nsets = [\"base\"]\n",
    )
    .unwrap();
    git(&coordinator.join("context"), &["add", "machines"]);
    git(
        &coordinator.join("context"),
        &["commit", "-qm", "add offline peer selection"],
    );
    wait_peer_online(&coordinator_daemon, &participant_id);
    tm(
        &coordinator,
        &["context", "deploy", "--machine", &participant_id],
    );

    drop(participant_daemon);
    fs::write(
        coordinator.join("context/prompts/global.md"),
        b"offline desired\n",
    )
    .unwrap();
    git(&coordinator.join("context"), &["add", "prompts/global.md"]);
    git(
        &coordinator.join("context"),
        &["commit", "-qm", "publish offline desired context"],
    );
    let desired_commit = git(&coordinator.join("context"), &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    let deploy = Command::new(tm_exe())
        .args(["context", "deploy", "--machine", &participant_id])
        .env("TM_HOME", &coordinator)
        .env("HOME", &coordinator)
        .env_remove("TM_SESSION")
        .env_remove("TM_TOKEN")
        .output()
        .unwrap();
    let deploy_text = format!(
        "{}{}",
        String::from_utf8_lossy(&deploy.stdout),
        String::from_utf8_lossy(&deploy.stderr)
    );
    // an unreviewed bundle for a peer that never answered lags, it does not
    // fail the fleet deploy, whether the fleet view still lists the peer online
    // (the daemon answers 504) or already offline (skipped).
    assert!(
        deploy.status.success()
            && (deploy_text.contains("skipped offline machine")
                || deploy_text.contains("lagging machine")),
        "unexpected deploy output: {deploy_text}"
    );
    assert!(
        coordinator
            .join(format!("context-state/pending/{participant_id}.json"))
            .is_file()
    );

    fs::remove_file(tm_machine::paths::daemon_runtime_path_at(&participant, "serve.info").unwrap())
        .unwrap();
    let _participant_daemon = Daemon::spawn(&participant);
    wait_peer_online(&coordinator_daemon, &participant_id);
    let started = Instant::now();
    let pending = coordinator.join(format!("context-state/pending/{participant_id}.json"));
    while started.elapsed() < Duration::from_secs(10)
        && (fs::read(participant.join("claude/CLAUDE.md")).unwrap() != b"offline desired\n"
            || pending.exists())
    {
        thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(
        fs::read(participant.join("claude/CLAUDE.md")).unwrap(),
        b"offline desired\n"
    );
    assert!(!pending.exists());
    let status: Value =
        serde_json::from_str(&tm(&participant, &["context", "status", "--json"])).unwrap();
    assert_eq!(status[0]["state"], "clean");
    assert_eq!(status[0]["desired"], desired_commit);
    assert_eq!(status[0]["applied"], desired_commit);
}

#[test]
fn context_proposal_route_rejects_unsafe_fields_and_accepts_valid_proposal() {
    let coordinator = sandbox("proposal-validation");
    write_context(&coordinator, &coordinator);
    let writer_machine = machine_id(&coordinator);
    enable_writer_auto_commit(&coordinator, &writer_machine);
    tm(&coordinator, &["context", "apply"]);
    let daemon = Daemon::spawn(&coordinator);
    let applied_commit = git(&coordinator.join("context"), &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    let proposed_bytes = b"fleet global\naccepted peer edit\n";
    let proposed_hash = sha256_hex(proposed_bytes);
    let valid_id = format!("{writer_machine}-{}", &proposed_hash[..12]);
    let valid = serde_json::json!({
        "id": valid_id,
        "peer_machine_id": writer_machine,
        "source_path": "prompts/global.md",
        "applied_commit": applied_commit,
        "bytes": BASE64.encode(proposed_bytes),
        "sha256": proposed_hash,
        "note": "integration test",
        "created_at_ms": 1,
    });

    let mut parent_path = valid.clone();
    parent_path["id"] = Value::String("bad-parent-source".to_string());
    parent_path["source_path"] = Value::String("../x".to_string());
    let mut absolute_path = valid.clone();
    absolute_path["id"] = Value::String("bad-absolute-source".to_string());
    absolute_path["source_path"] = Value::String("/tmp/x".to_string());
    let mut git_path = valid.clone();
    git_path["id"] = Value::String("bad-git-source".to_string());
    git_path["source_path"] = Value::String(".git/hooks/pre-commit".to_string());
    let mut unowned_path = valid.clone();
    unowned_path["id"] = Value::String("bad-unowned-source".to_string());
    unowned_path["source_path"] = Value::String("prompts/unowned.md".to_string());
    // ownership is what the writer deploys to the proposing machine.
    let mut undeployed_peer = valid.clone();
    undeployed_peer["id"] = Value::String("bad-undeployed-peer".to_string());
    undeployed_peer["peer_machine_id"] = Value::String("mc-test-peer".to_string());
    let mut unsafe_id = valid.clone();
    unsafe_id["id"] = Value::String("../../evil".to_string());
    let mut option_commit = valid.clone();
    option_commit["id"] = Value::String("bad-option-commit".to_string());
    option_commit["applied_commit"] = Value::String("--output=evil".to_string());

    for proposal in [
        parent_path,
        absolute_path,
        git_path,
        unowned_path,
        undeployed_peer,
        unsafe_id,
        option_commit,
    ] {
        let (status, response) = daemon.post_json(
            "/api/context/propose",
            &serde_json::json!({
                "machine_id": writer_machine,
                "proposal": proposal,
            }),
        );
        assert_eq!(status, 400, "unexpected response: {response}");
        let proposals_dir = coordinator.join("context-state/proposals");
        assert!(
            !proposals_dir.exists() || fs::read_dir(&proposals_dir).unwrap().next().is_none(),
            "rejected proposal wrote a file"
        );
        assert!(!coordinator.join("evil.json").exists());
    }

    let (status, response) = daemon.post_json(
        "/api/context/propose",
        &serde_json::json!({
            "machine_id": writer_machine,
            "proposal": valid,
        }),
    );
    assert_eq!(status, 200, "unexpected response: {response}");
    assert_eq!(response["id"], valid_id);
    assert!(tm(&coordinator, &["context", "proposals"]).contains(&valid_id));
    tm(&coordinator, &["context", "accept", &valid_id]);
    assert_eq!(
        fs::read(coordinator.join("context/prompts/global.md")).unwrap(),
        proposed_bytes
    );
    assert!(
        !coordinator
            .join(format!("context-state/proposals/{valid_id}.json"))
            .exists()
    );
}
