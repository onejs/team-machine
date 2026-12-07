//! Integration test proving real git post-commit hook and activity adapter
//! dirty-owner tracking, preservation of co-tenant dirt across partial commits,
//! and clean clearing via the candidate debug CLI.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;

use team_machine::activity::{ActivitySink, ClaudeNativeAdapter};
use team_machine::events::EventLog;
use team_machine::policy::load_dirty_owners;

fn tm_exe() -> PathBuf {
    fs::canonicalize(env!("CARGO_BIN_EXE_tm")).expect("resolve candidate tm binary")
}

struct TestFixture {
    _root: tempfile::TempDir,
    repo: PathBuf,
    bin_dir: PathBuf,
    home: PathBuf,
    tm_home: PathBuf,
}

impl TestFixture {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let home = root.path().join("home");
        let tm_home = root.path().join("tm_home");
        let bin_dir = root.path().join("bin");
        let repo = root.path().join("primary_repo");
        let global_config = root.path().join("gitconfig_global");

        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&tm_home).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&repo).unwrap();
        fs::write(&global_config, "").unwrap();

        // Install candidate debug CLI as `tm` in bin_dir
        let tm_bin = bin_dir.join("tm");
        fs::copy(tm_exe(), &tm_bin).expect("copy candidate tm binary");
        fs::set_permissions(&tm_bin, fs::Permissions::from_mode(0o755)).unwrap();

        let fixture = Self {
            _root: root,
            repo,
            bin_dir,
            home,
            tm_home,
        };

        // Initialize git repo with isolated config
        fixture.git(&["init", "-q", "-b", "main"]);
        fixture.git(&["config", "user.name", "Test User"]);
        fixture.git(&["config", "user.email", "test@test.local"]);
        fixture.git(&["config", "commit.gpgsign", "false"]);

        // Install real hooks via candidate CLI `tm setup git`
        let setup_out = fixture
            .tm_command(None)
            .args([
                "setup",
                "git",
                "--repo",
                fixture.repo.to_str().unwrap(),
                "--yes",
            ])
            .output()
            .expect("run tm setup git");
        assert!(
            setup_out.status.success(),
            "tm setup git failed: {}",
            String::from_utf8_lossy(&setup_out.stderr)
        );

        fixture
    }

    fn path_env(&self) -> String {
        let current_path = std::env::var("PATH").unwrap_or_default();
        format!("{}:{}", self.bin_dir.display(), current_path)
    }

    fn tm_command(&self, session: Option<&str>) -> Command {
        let mut cmd = Command::new(self.bin_dir.join("tm"));
        cmd.current_dir(&self.repo)
            .env("PATH", self.path_env())
            .env("HOME", &self.home)
            .env("TM_HOME", &self.tm_home)
            .env(
                "GIT_CONFIG_GLOBAL",
                self._root.path().join("gitconfig_global"),
            );
        if let Some(s) = session {
            cmd.env("TM_SESSION", s);
        } else {
            cmd.env_remove("TM_SESSION");
        }
        cmd
    }

    fn git(&self, args: &[&str]) {
        self.git_with_session(args, None);
    }

    fn git_with_session(&self, args: &[&str], session: Option<&str>) {
        let mut cmd = Command::new("git");
        cmd.current_dir(&self.repo)
            .args(args)
            .env("PATH", self.path_env())
            .env("HOME", &self.home)
            .env("TM_HOME", &self.tm_home)
            .env(
                "GIT_CONFIG_GLOBAL",
                self._root.path().join("gitconfig_global"),
            );
        if let Some(s) = session {
            cmd.env("TM_SESSION", s);
        } else {
            cmd.env_remove("TM_SESSION");
        }
        let output = cmd.output().unwrap_or_else(|e| panic!("git {args:?}: {e}"));
        assert!(
            output.status.success(),
            "git {args:?} failed: {}\nstdout: {}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout),
        );
    }
}

#[test]
fn real_git_post_commit_hook_and_activity_adapter_dirty_ownership_lifecycle() {
    let fixture = TestFixture::new();
    let repo = &fixture.repo;

    // 1. Initial tracked files
    fs::write(repo.join("foreign.txt"), "base content\n").unwrap();
    fixture.git(&["add", "foreign.txt"]);
    fixture.git(&["commit", "-qm", "initial base commit"]);

    let events_a = fixture._root.path().join("session_a.events.jsonl");
    let sink_a = ActivitySink::new(EventLog::create(events_a).unwrap())
        .with_session_id("session_a".to_string())
        .with_cwd(repo.clone());

    let events_b = fixture._root.path().join("session_b.events.jsonl");
    let sink_b = ActivitySink::new(EventLog::create(events_b).unwrap())
        .with_session_id("session_b".to_string())
        .with_cwd(repo.clone());

    // 2. Production activity parser/adapter parses Actor A's hook payload and records ownership
    fs::write(repo.join("foreign.txt"), "base content\nactor A edit\n").unwrap();
    let payload_a_json = serde_json::json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Edit",
        "tool_input": {
            "file_path": "foreign.txt"
        },
        "session_id": "session_a"
    });
    let payload_a = ClaudeNativeAdapter::parse_hook(payload_a_json.to_string().as_bytes())
        .expect("parse claude hook payload for actor A");
    for act in ClaudeNativeAdapter::decode_hook_activity(&payload_a) {
        sink_a.emit(act);
    }

    let owners_after_a = load_dirty_owners(repo);
    assert_eq!(
        owners_after_a.get("foreign.txt"),
        Some(&vec!["session_a".to_string()]),
        "Activity adapter into sink must record Actor A's ownership in dirty-owners.json"
    );

    // Actor A stages its change
    fixture.git(&["add", "foreign.txt"]);

    // 3. Actor B makes uncommitted edit to the same file (mixed write)
    fs::write(
        repo.join("foreign.txt"),
        "base content\nactor A edit\nactor B uncommitted dirt\n",
    )
    .unwrap();
    let payload_b_json = serde_json::json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Edit",
        "tool_input": {
            "file_path": "foreign.txt"
        },
        "session_id": "session_b"
    });
    let payload_b = ClaudeNativeAdapter::parse_hook(payload_b_json.to_string().as_bytes())
        .expect("parse claude hook payload for actor B");
    for act in ClaudeNativeAdapter::decode_hook_activity(&payload_b) {
        sink_b.emit(act);
    }

    let owners_mixed = load_dirty_owners(repo);
    assert_eq!(
        owners_mixed.get("foreign.txt"),
        Some(&vec!["session_a".to_string(), "session_b".to_string()]),
        "Mixed write must record both session_a and session_b as dirty owners"
    );

    fixture.git_with_session(
        &["commit", "-m", "Actor A partial commit"],
        Some("session_a"),
    );

    // Verify:
    // The installed post-commit hook ran and invoked `tm _clear-dirty-owner --session session_a foreign.txt`.
    // Actor B's ownership MUST be preserved in dirty-owners.json!
    let owners_after_partial = load_dirty_owners(repo);
    assert_eq!(
        owners_after_partial.get("foreign.txt"),
        Some(&vec!["session_b".to_string()]),
        "Actor B's ownership must be preserved after Actor A's partial commit"
    );

    fs::write(repo.join("unrelated.txt"), "non-agent file\n").unwrap();
    fixture.git(&["add", "unrelated.txt"]);
    fixture.git_with_session(&["commit", "-m", "Non-agent commit"], None);

    let owners_after_non_agent = load_dirty_owners(repo);
    assert_eq!(
        owners_after_non_agent.get("foreign.txt"),
        Some(&vec!["session_b".to_string()]),
        "Non-agent commit must not drop Actor B's dirty ownership receipt"
    );

    // 7. Clean commit: Actor B commits remaining dirt cleanly
    fixture.git(&["add", "foreign.txt"]);
    fixture.git_with_session(&["commit", "-m", "Actor B clean commit"], Some("session_b"));

    // Verify real post-commit hook cleared the receipt for foreign.txt completely
    let owners_after_clean = load_dirty_owners(repo);
    assert!(
        owners_after_clean.get("foreign.txt").is_none(),
        "Clean commit must completely clear dirty ownership receipt from dirty-owners.json: {owners_after_clean:?}"
    );

    // Reconciliation must use this repository even if the caller exported
    // another repository's common directory.
    let caller = fixture._root.path().join("caller");
    fs::create_dir_all(&caller).unwrap();
    let init = tm_machine::git::command("git")
        .arg("-C")
        .arg(&caller)
        .args(["init", "-q"])
        .output()
        .unwrap();
    assert!(init.status.success());
    team_machine::policy::record_dirty_owner(repo, "foreign.txt", "other-session").unwrap();
    let output = fixture
        .tm_command(None)
        .args(["_clear-dirty-owner", "--post-commit"])
        .env("GIT_COMMON_DIR", caller.join(".git"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "post-commit reconciliation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!load_dirty_owners(repo).contains_key("foreign.txt"));
}
