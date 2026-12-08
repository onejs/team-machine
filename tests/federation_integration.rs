//! A remote machine pin must resolve the caller's project identity before launch.

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

fn tm_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tm"))
}

fn isolated_tm_command(home: &Path) -> Command {
    support::tree_fixture::convert_if_legacy(&home.join("config"));
    let mut command = Command::new(tm_exe());
    support::clear_tm_environment(&mut command);
    command
        .current_dir(home)
        .env("TM_HOME", home)
        .env("HOME", home)
        .env("CODEX_HOME", home.join("codex-empty"));
    command
}

fn install_federation_authority(home: &Path) {
    fs::create_dir_all(home.join("config/permissions")).unwrap();
    fs::create_dir_all(home.join("config/principals")).unwrap();
    fs::write(
        home.join("config/permissions/federation-controller.yaml"),
        "schema: 1\ngrants:\n  - action: network.admin\n    scope: network\n  - action: fleet.observe\n    scope: network\n  - action: workspace.read\n    scope: network\n  - action: session.content.read\n    scope: network\n  - action: session.summary.read\n    scope: network\n  - action: session.send\n    scope: network\n  - action: session.send.urgent\n    scope: network\n  - action: session.control\n    scope: network\n  - action: session.interrupt\n    scope: network\n  - action: session.spawn\n    scope: network\n  - action: session.stop\n    scope: network\n",
    )
    .unwrap();
    fs::write(
        home.join("config/principals/local.yaml"),
        "schema: 1\nkind: local_cli\npermissions: global:federation-controller\n",
    )
    .unwrap();
}

fn install_daemon_client_principal(home: &Path, machine_id: &str, file_name: &str) {
    fs::write(
        home.join("config/principals").join(file_name),
        format!(
            "schema: 1\nkind: service\nsubject: daemon-client@{machine_id}\npermissions: global:federation-controller\n"
        ),
    )
    .unwrap();
}

fn install_paired_machine_principals(home: &Path, machine_id: &str) {
    install_daemon_client_principal(home, machine_id, &format!("peer-{machine_id}.yaml"));
    fs::write(
        home.join("config/principals")
            .join(format!("machine-{machine_id}.yaml")),
        format!(
            "schema: 1\nkind: service\nsubject: {machine_id}\npermissions: global:federation-controller\n"
        ),
    )
    .expect("write paired-machine principal");
}

fn unique_port(base: u16) -> u16 {
    use std::sync::atomic::{AtomicU16, Ordering};
    static NEXT: AtomicU16 = AtomicU16::new(0);
    base + NEXT.fetch_add(1, Ordering::SeqCst)
}

/// A running `tm serve` daemon (coordinator or participant).
struct Daemon {
    child: Child,
    port: u16,
}

impl Daemon {
    fn spawn(home: &Path, port: u16) -> Self {
        if !home.join("machine.json").exists() {
            let output = isolated_tm_command(home)
                .args(["machine", "show", "--json"])
                .output()
                .expect("initialize isolated machine identity");
            assert!(
                output.status.success(),
                "initialize isolated machine identity: {}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let machine_id = machine_id_of(home);
        install_daemon_client_principal(home, &machine_id, "daemon-client.yaml");
        let args = vec![
            "daemon".to_string(),
            "serve".to_string(),
            "--isolated".to_string(),
            "--bind".to_string(),
            "127.0.0.1".to_string(),
            "--port".to_string(),
            port.to_string(),
        ];
        let mut cmd = isolated_tm_command(home);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        let child = cmd.spawn().expect("spawn tm serve");
        let me = Daemon { child, port };
        me.wait_ready();
        me
    }

    fn wait_ready(&self) {
        let url = format!("http://127.0.0.1:{}/health", self.port);
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(10) {
            if let Ok(out) = Command::new("curl")
                .args(["-fsS", "-m", "1", &url])
                .output()
                && out.status.success()
                && out.stdout.starts_with(b"ok")
            {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
        panic!("daemon on port {} never answered /health", self.port);
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Run a `tm` subcommand under `home`, returning stdout.
fn tm(home: &Path, args: &[&str]) -> String {
    let out = isolated_tm_command(home)
        .args(args)
        .output()
        .expect("run tm");
    assert!(
        out.status.success(),
        "tm {args:?} failed: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn machine_id_of(home: &Path) -> String {
    let json: Value =
        serde_json::from_slice(&fs::read(home.join("machine.json")).expect("read machine.json"))
            .expect("parse machine.json");
    json["id"].as_str().expect("machine.json id").to_string()
}

fn join_from_invite(coord_home: &Path, part_home: &Path, label: &str) {
    let invite_out = tm(
        coord_home,
        &["machine", "network", "invite", "--label", label, "--no-qr"],
    );
    let join_url = invite_out
        .lines()
        .find_map(|l| l.trim().strip_prefix("tm machine network join "))
        .expect("invite output should contain a join URL")
        .trim()
        .to_string();
    let parsed = reqwest::Url::parse(&join_url).expect("parse join URL");
    assert!(
        parsed.query_pairs().all(|(key, _)| key == "network_id"),
        "the QR payload must carry no device key material: {join_url}"
    );
    tm(part_home, &["machine", "network", "join", &join_url]);
    let coordinator_id = machine_id_of(coord_home);
    let participant_id = machine_id_of(part_home);
    install_paired_machine_principals(part_home, &coordinator_id);
    install_paired_machine_principals(coord_home, &participant_id);
}

/// An explicit `--machine` pin carries the caller's project identity; the
/// target must land in its own checkout of *that* project or refuse. It must
/// never fall back to the home-relative path and launch in a different repo
/// that happens to sit there — two machines on the same user home (most of
/// the fleet runs as `/Users/alex`) can hold unrelated repos at the same
/// relative path.
#[test]
fn machine_pin_refuses_a_foreign_repo_at_the_mapped_path() {
    let fixture = tempfile::tempdir().unwrap();
    let coord_home = fixture.path().join("coord");
    let peer_home = fixture.path().join("peer");
    let seed = fixture.path().join("seed");
    fs::create_dir(&seed).unwrap();
    for home in [&coord_home, &peer_home] {
        install_federation_authority(home);
    }
    let git = |repo: &Path, args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let commit = |repo: &Path, message: &str| {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                message,
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git commit: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&seed, &["init", "-q", "-b", "main"]);
    fs::write(seed.join("readme.txt"), "seed\n").unwrap();
    git(&seed, &["add", "readme.txt"]);
    commit(&seed, "seed");

    // caller checkout: the seed project, at `<coord home>/repo`.
    let caller_repo = coord_home.join("repo");
    let output = Command::new("git")
        .args([
            "clone",
            "-q",
            seed.to_str().unwrap(),
            caller_repo.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git clone: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // peer checkout: an *unrelated* repo at the same home-relative `repo`, so
    // a home-relative mapping lands on the wrong project.
    let peer_repo = peer_home.join("repo");
    git(&peer_home, &["init", "-q", "-b", "main", "repo"]);
    fs::write(peer_repo.join("readme.txt"), "unrelated\n").unwrap();
    git(&peer_repo, &["add", "readme.txt"]);
    commit(&peer_repo, "unrelated");

    for (home, root) in [(&coord_home, &caller_repo), (&peer_home, &peer_repo)] {
        fs::write(
            home.join("config/engine.yaml"),
            format!("schema: 1\nprojects:\n  roots:\n    - {}\n", root.display()),
        )
        .unwrap();
        fs::create_dir_all(home.join("config/runners")).unwrap();
        fs::write(
            home.join("config/runners/placement-shell.yaml"),
            "schema: 1\nadapter: shell\ncommand: [/bin/bash]\nmode: terminal\ncapture_provider_raw: false\npresentation:\n  label: Placement shell\n",
        )
        .unwrap();
    }

    let _coordinator = Daemon::spawn(&coord_home, unique_port(19460));
    join_from_invite(&coord_home, &peer_home, "pin-wrong-peer");
    let _peer = Daemon::spawn(&peer_home, unique_port(19480));
    let peer_id = machine_id_of(&peer_home);

    let out = isolated_tm_command(&coord_home)
        .args([
            "run",
            "--machine",
            &peer_id,
            "--cwd",
            caller_repo.to_str().unwrap(),
            "--permissions",
            "global:federation-controller",
            "--in-place",
            "--profile",
            "placement-shell",
            "--quiet",
            "--",
            "-c",
            "echo READY; sleep 30",
        ])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "a foreign repo at the mapped path must never receive the spawn: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no checkout"),
        "refusal names the missing checkout: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // nothing was launched in the foreign checkout.
    let landed = fs::read_dir(peer_home.join("sessions"))
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.path().extension().and_then(|s| s.to_str()) == Some("json"))
                .count()
        })
        .unwrap_or(0);
    assert_eq!(landed, 0, "a refused spawn writes no session record");
}
