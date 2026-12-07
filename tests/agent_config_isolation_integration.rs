use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;

const AGENT: &str = "---
schema: 1
permissions: global:worker
runner: fixture
spawn_parenting: owned
lifecycle:
  activation: manual
  placement: project
  restart: never
  auto_reap: false
  project_activity: true
workspace:
  kind: project
presentation:
  label: Fixture
---
Disposable configuration fixture.
";

struct Fixture {
    state: PathBuf,
    project: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn run(&self, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tm"));
        command.args(args).current_dir(&self.project);
        command.env_clear();
        command
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.home)
            .env("TM_HOME", &self.state)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null())
            .output()
            .expect("run tm")
    }

    fn check(&self) -> Value {
        let output = self.run(&["context", "check", "--json"]);
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn preview(&self, reference: &str, error_path: Option<&Path>) {
        let output = self.run(&[
            "run",
            "--here",
            "--profile",
            reference,
            "--in-place",
            "--no-summarizer",
            "--dry-run",
            "--json",
        ]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        match error_path {
            None => assert!(output.status.success(), "{reference}: {output:?}"),
            Some(path) => {
                assert!(!output.status.success(), "{reference} should be refused");
                assert!(
                    stderr.contains(path.to_str().unwrap()),
                    "{reference}: {stderr}"
                );
                assert!(stderr.contains("configuration is invalid"), "{stderr}");
            }
        }
    }
}

fn write(root: &Path, relative: &str, body: &str) -> PathBuf {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, body).unwrap();
    path
}

fn warns(report: &Value, paths: &[&Path], needle: &str) -> bool {
    report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|warning| {
            paths
                .iter()
                .any(|path| warning["path"] == path.to_str().unwrap())
                && warning["message"]
                    .as_str()
                    .unwrap()
                    .to_lowercase()
                    .contains(&needle.to_lowercase())
        })
}

#[test]
fn config_engine_broken_global_agents_do_not_block_unrelated_configuration() {
    // /tmp keeps socket paths short
    let directory = tempfile::Builder::new()
        .prefix("tm-agent-config-")
        .tempdir_in("/tmp")
        .unwrap();
    let fx = Fixture {
        home: directory.path().to_path_buf(),
        state: directory.path().join("state"),
        project: directory.path().join("project"),
    };
    fs::create_dir(&fx.project).unwrap();
    let config_root = fx.state.join("config");
    let state = config_root.as_path();
    let project = fx.project.as_path();

    write(
        state,
        "engine.yaml",
        &format!(
            "schema: 1\nprojects:\n  roots: [{:?}]\n",
            project.to_str().unwrap()
        ),
    );
    write(
        state,
        "permissions/worker.yaml",
        "schema: 1\ndelegable_to_repository: true\ngrants: []\n",
    );
    write(
        state,
        "permissions/launcher.yaml",
        "schema: 1\ngrants:\n  - action: session.spawn\n    scope: network\n",
    );
    write(
        state,
        "principals/local.yaml",
        "schema: 1\nkind: local_cli\npermissions: global:launcher\n",
    );
    write(
        state,
        "runners/fixture.yaml",
        "schema: 1\nadapter: shell\ncommand: [/bin/sh]\nmode: terminal\ncapture_provider_raw: false\npresentation:\n  label: Fixture\n",
    );
    write(state, "profiles/good/profile.md", AGENT);
    let incomplete = state.join("profiles/incomplete/profile.md");
    fs::create_dir_all(incomplete.parent().unwrap()).unwrap();

    let report = fx.check();
    assert!(
        warns(&report, &[&incomplete], "missing profile.md"),
        "{report}"
    );
    write(
        state,
        "teams/dependent/team.yaml",
        "schema: 1\nplacement: project\nstartup: parallel\nmembers:\n  worker:\n    agent: global:incomplete\n    count: 1\npresentation:\n  label: Dependent\n",
    );
    fx.check();
    let diagnostics = fx.run(&["context", "check"]);
    assert!(
        String::from_utf8_lossy(&diagnostics.stdout).contains(incomplete.to_str().unwrap()),
        "{diagnostics:?}"
    );
    write(
        project,
        ".team-machine/workflows/dependent/workflow.yaml",
        "schema: 1\ntitle: Dependent\ncontext:\n  session: none\nlimits:\n  timeout_seconds: 30\n  max_concurrent_agents: 1\n  max_total_agents: 1\n  exclusive: none\nallowed_worker_selectors:\n  - agent: incomplete\nhost_calls: [agent.spawn]\n",
    );
    write(
        project,
        ".team-machine/workflows/dependent/workflow.js",
        "return {};\n",
    );
    fx.check();
    fx.preview("good", None);
    fx.preview("incomplete", Some(&incomplete));
    fx.preview("global:incomplete", Some(&incomplete));

    let semantic_body = AGENT.replace("runner: fixture", "runner: missing");
    let cases = [
        ("syntax", "---\nschema: [\n---\nPrompt.\n", "YAML"),
        ("semantic", semantic_body.as_str(), "runner"),
        ("bad id", AGENT, "id"),
    ];
    for (name, body, diagnostic) in cases {
        let path = write(state, &format!("profiles/{name}/profile.md"), body);
        let report = fx.check();
        assert!(
            warns(&report, &[&path, path.parent().unwrap()], diagnostic),
            "{name}: {report}"
        );
        let refused = if name == "bad id" {
            path.parent().unwrap()
        } else {
            &path
        };
        fx.preview(&format!("global:{name}"), Some(refused));
    }
    let unreadable = state.join("profiles/unreadable/profile.md");
    fs::create_dir_all(unreadable.parent().unwrap()).unwrap();
    fs::write(&unreadable, b"\xff").unwrap();
    let report = fx.check();
    assert!(warns(&report, &[&unreadable], "UTF-8"), "{report}");
    fx.preview("unreadable", Some(&unreadable));
    fx.preview("good", None);

    // a valid project definition shadows a broken global one; broken project
    // definitions must still refuse bare-name launches rather than fall through.
    write(project, ".team-machine/profiles/semantic/profile.md", AGENT);
    fx.preview("semantic", None);
    fx.preview(
        "global:semantic",
        Some(&state.join("profiles/semantic/profile.md")),
    );
    let broken_local = write(
        project,
        ".team-machine/profiles/good/profile.md",
        "---\nschema: [\n---\nPrompt.\n",
    );
    fx.preview("good", Some(&broken_local));
    fx.preview("global:good", None);
    fx.preview("project:semantic", None);

    // the next command observes a completed delivery without a daemon restart.
    let before = fx.check()["revision"].clone();
    fs::write(&incomplete, AGENT).unwrap();
    let report = fx.check();
    assert_ne!(report["revision"], before);
    assert!(!warns(&report, &[&incomplete], ""), "{report}");
    fx.preview("incomplete", None);
}
