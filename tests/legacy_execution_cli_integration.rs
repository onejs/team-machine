mod support;

use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn contrast_execution_commands_reach_their_original_routes() {
    let home = tempfile::tempdir().unwrap();
    let state = home.path().join("state");
    fs::create_dir_all(state.join("config")).unwrap();
    fs::write(
        state.join("config/engine.yaml"),
        "schema: 1\nexecution:\n  dispatcher: capture-request\n",
    )
    .unwrap();
    support::tree_fixture::convert(&state.join("config"));
    let dispatcher = home.path().join("capture-request");
    fs::write(
        &dispatcher,
        "#!/bin/sh\nprintf '%s\\n' \"$TM_EXEC_REQUEST\" \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(dispatcher, fs::Permissions::from_mode(0o700)).unwrap();

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_tm"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", home.path())
            .env("TM_HOME", &state)
            .current_dir(home.path())
            .args(args)
            .output()
            .unwrap()
    };
    for (flags, kind, local) in [
        (&["--kind", "build-linux"][..], Some("build-linux"), false),
        (&["--local"][..], None, true),
    ] {
        let mut args = vec!["exec"];
        args.extend_from_slice(flags);
        args.extend(["--timeout", "1m", "--", "cmd", "--child-flag"]);
        let output = run(&args);
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        let mut lines = stdout.lines();
        let request: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        assert_eq!(request["kind"].as_str(), kind);
        assert_eq!(request["local"], local);
        assert_eq!(request["timeout_ms"], 60_000);
        assert_eq!(request["local_command_timeout_ms"], 60_000);
        assert_eq!(lines.collect::<Vec<_>>(), ["cmd", "--child-flag"]);
    }

    let peer = run(&[
        "exec",
        "peer",
        "--timeout",
        "1m",
        "--param",
        "wait=invalid",
        "--",
        "cmd",
    ]);
    assert_eq!(peer.status.code(), Some(1), "{peer:?}");
    assert!(String::from_utf8_lossy(&peer.stderr).contains("peer execution parameter wait"));

    for (kind, flags) in [
        ("heavy", &[][..]),
        (
            "heavy",
            &["--narrow", "--local", "--wait", "--timeout", "2m"][..],
        ),
        ("quiet", &["--local", "--timeout", "2m"][..]),
    ] {
        let mut args = vec!["window", "run", kind];
        args.extend_from_slice(flags);
        args.extend(["--", "/bin/sh"]);
        let output = run(&args);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(&format!("tm run --window {kind}"))
        );
    }

    for args in [
        &["window", "ancestor"][..],
        &["window", "ancestor", "--json"][..],
    ] {
        let ancestor = run(args);
        assert_eq!(ancestor.status.code(), Some(1), "{ancestor:?}");
        assert!(ancestor.stdout.is_empty() && ancestor.stderr.is_empty());
    }
    let status = run(&["window", "status"]);
    assert!(status.status.success(), "{status:?}");
    assert_eq!(status.stdout, b"no windows held or waiting\n");
}
