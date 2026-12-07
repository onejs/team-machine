use std::{path::Path, process::Command};
use tm_policy::{Action, CanonicalEvent, Policy, PolicyInput};

#[test]
fn explicit_scratch_parent_allows_whole_fixture_checkout_only() {
    let policy = Policy::from_guards(
        Path::new("tool-call.guards.json"),
        serde_json::from_str(include_str!("../../../config/rules/tool-call.guards.json")).unwrap(),
    )
    .unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let parent = scratch.path().join("session/episode");
    let app = parent.join("app");
    std::fs::create_dir_all(app.join("src")).unwrap();
    std::fs::create_dir_all(parent.join("build")).unwrap();
    std::fs::write(app.join("src/main.rs"), "fixture").unwrap();
    for args in [["init", "-q"].as_slice(), ["add", "src"].as_slice()] {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&app)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let eval = |cwd: &Path, command: &str| {
        policy
            .evaluate(&PolicyInput {
                event: CanonicalEvent::PreToolUse,
                tool: Some("exec_command"),
                command: Some(command),
                cwd: cwd.to_str(),
            })
            .action
    };
    assert_eq!(eval(&parent, "rm -r -- app build"), Action::Allow);
    assert_eq!(eval(&app, "rm -r -- src"), Action::Block);
    assert_eq!(eval(&parent, "rm -r -- app/src"), Action::Block);
    assert_eq!(eval(&parent, "rm -r -- ."), Action::Block);
    assert_eq!(eval(&parent, "rm -r -- ../other-session"), Action::Block);
    assert_eq!(eval(&parent, "rm -r -- $UNKNOWN"), Action::Block);
    assert_eq!(eval(&parent, "rm -r -- app/*"), Action::Block);
    assert_eq!(eval(&app, "cd .. && rm -r -- app"), Action::Block);
    std::fs::create_dir(app.join("src/.git")).unwrap();
    assert_eq!(eval(&app, "rm -r -- src"), Action::Block);
    assert_eq!(eval(&parent, "rm -r -- app/src"), Action::Block);
    assert_eq!(eval(&parent, "rm -r -- app/src/main.rs"), Action::Block);
    assert_eq!(eval(&parent, "rm -r -- app"), Action::Allow);
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(app.join("src"))
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(eval(&parent, "rm -r -- app/src"), Action::Block);
    assert_eq!(eval(&parent, "rm -r -- app/src/main.rs"), Action::Block);
    for root in [
        "/tmp",
        "/private/tmp",
        "/var/folders",
        "/private/var/folders",
    ] {
        assert_eq!(eval(Path::new(root), "rm -r -- session"), Action::Block);
        assert_eq!(eval(&parent, &format!("rm -r -- {root}")), Action::Block);
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(scratch.path(), parent.join("escape")).unwrap();
        assert_eq!(eval(&parent, "rm -r -- escape"), Action::Block);
    }
    // evaluation never executes the deletion, including the allowed case.
    assert!(app.join("src/main.rs").exists());
}
