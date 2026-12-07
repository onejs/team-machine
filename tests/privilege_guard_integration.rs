use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn isolated(home: &Path, runner: &str, model: &str, effort: &str, role: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tm"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("TM_") {
            command.env_remove(key);
        }
    }
    command
        .env("HOME", home)
        .env("TM_HOME", home)
        .env("TM_SESSION", "p90001")
        .env("TM_RUNNER", runner)
        .env("TM_PERMISSIONS", role)
        .env(
            "TM_RUNNER_OPTIONS",
            serde_json::json!({"model": model, "effort": effort}).to_string(),
        )
        .current_dir(home);
    // the privilege gate reads size from the daemon-written record only, so
    // the fixture stamps the same launch facts there, as the daemon would at
    // spawn; the env above is caller-controlled and carries no authority.
    let sessions = home.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(
        sessions.join("p90001.json"),
        serde_json::json!({
            "id": "p90001",
            "permissions": role,
            "runner": runner,
            "runner_options": {"model": model, "effort": effort},
        })
        .to_string(),
    )
    .unwrap();
    // install a fixed policy for the isolated home.
    let policy_d = home.join("config/hooks.d");
    std::fs::create_dir_all(&policy_d).unwrap();
    std::fs::write(
        policy_d.join("10-fleet.yaml"),
        serde_yaml::to_string(
            &tm_policy::hooks::convert_legacy_policy(
                include_str!("fixtures/example-policy.toml"),
                "fixture",
            )
            .unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    command
}

fn hook(mut command: Command, text: &str) -> serde_json::Value {
    use std::io::Write;
    let mut child = command
        .args(["_policy-check", "--event", "PreToolUse", "--tool", "Bash"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success(), "{result:?}");
    serde_json::from_slice(&result.stdout).unwrap()
}

fn shims(home: &Path) -> String {
    let guard = home.join("guard");
    let real = home.join("real");
    std::fs::create_dir(&guard).unwrap();
    std::fs::create_dir(&real).unwrap();
    symlink(env!("CARGO_BIN_EXE_tm"), guard.join("tm")).unwrap();
    for name in ["sudo", "doas", "su", "osascript"] {
        let path = guard.join(name);
        std::fs::write(&path, include_str!("../src/command_guard.sh")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = real.join(name);
        std::fs::write(&path, "#!/bin/sh\nprintf 'fixture executed\\n'\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    format!("{}:{}:/usr/bin:/bin", guard.display(), real.display())
}

fn shim(mut command: Command, home: &Path, path: &str, name: &str, args: &[&str]) -> Output {
    command.env("PATH", path);
    // use the same isolated environment for the shim process, without ever
    // invoking a real privilege-escalating binary.
    let mut shell = Command::new(home.join("guard").join(name));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("TM_") {
            shell.env_remove(key);
        }
    }
    for (key, value) in command.get_envs() {
        match value {
            Some(value) => {
                shell.env(key, value);
            }
            None => {
                shell.env_remove(key);
            }
        }
    }
    shell.current_dir(home).args(args).output().unwrap()
}

#[test]
fn synthetic_privilege_model_size_controls_hook_and_shim_without_changing_session_role() {
    for (model, effort, role, large) in [
        ("gpt-6.1-alpha", "high", "global:worker", true),
        ("claude-beta-5-5", "medium", "global:worker", true),
        ("fixture-gamma-contributor", "max", "global:worker", true),
        ("gpt-6.1-alpha", "low", "global:manager", false),
        ("claude-sonnet-5-5", "medium", "global:admin", false),
    ] {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path();
        let path = shims(home);
        for (name, args) in [
            ("sudo", &["-n", "true"][..]),
            ("doas", &["true"][..]),
            ("su", &["root", "-c", "true"][..]),
            (
                "osascript",
                &[
                    "-e",
                    "do shell script \"true\" with administrator privileges",
                ][..],
            ),
        ] {
            let text = if name == "osascript" {
                "osascript -e 'do shell script \"true\" with administrator privileges'".to_string()
            } else {
                format!("{name} {}", args.join(" "))
            };
            let call = || isolated(home, "codex", model, effort, role);
            let first = hook(call(), &text);
            assert_eq!(first["decision"], "block", "{model}/{effort}: {first}");
            let second = hook(call(), &text);
            assert_eq!(second["decision"], if large { "allow" } else { "block" });
            let result = shim(call(), home, &path, name, args);
            assert_eq!(
                result.status.success(),
                large,
                "{model}/{effort}: {result:?}"
            );
            assert_eq!(result.stdout.is_empty(), !large);
            if large {
                assert_eq!(result.stdout, b"fixture executed\n");
                assert_eq!(hook(call(), &text)["decision"], "block");
            }
        }
        let plain = shim(
            isolated(home, "codex", model, effort, role),
            home,
            &path,
            "osascript",
            &["-e", "return 1"],
        );
        assert!(plain.status.success(), "{plain:?}");
    }
}

#[test]
fn synthetic_privilege_multiline_hook_confirmation_is_exact_and_single_use() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path();
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let text = format!("sudo -n true\n{at}\tsudo -n false");
    let call = || isolated(home, "codex", "gpt-6.1-alpha", "high", "global:worker");
    assert_eq!(hook(call(), &text)["decision"], "block");
    assert_eq!(hook(call(), "sudo -n false")["decision"], "block");
    assert_eq!(hook(call(), &text)["decision"], "allow");
    assert_eq!(hook(call(), &text)["decision"], "block");
}

#[test]
fn synthetic_privilege_hookless_large_model_confirms_at_the_shim() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path();
    let path = shims(home);
    let call = || {
        isolated(
            home,
            "shim-fixture",
            "gpt-6.1-alpha",
            "high",
            "global:worker",
        )
    };
    let first = shim(call(), home, &path, "sudo", &["-n", "true"]);
    assert_eq!(first.status.code(), Some(1));
    assert!(first.stdout.is_empty());
    assert!(String::from_utf8_lossy(&first.stderr).contains("Rerun"));
    let second = shim(call(), home, &path, "sudo", &["-n", "true"]);
    assert!(second.status.success(), "{second:?}");
    assert_eq!(second.stdout, b"fixture executed\n");
    assert_eq!(
        shim(call(), home, &path, "sudo", &["-n", "true"])
            .status
            .code(),
        Some(1)
    );
}

#[test]
fn synthetic_privilege_missing_record_with_forged_env_stays_refused() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path();
    let path = shims(home);
    // the same forged-large env as a recorded caller, but the session record
    // is absent: size must not come from the env, so hook and shim refuse
    // twice with no confirmation path.
    let call = || {
        let command = isolated(home, "codex", "gpt-6.1-alpha", "high", "global:worker");
        std::fs::remove_file(home.join("sessions").join("p90001.json")).unwrap();
        command
    };
    assert_eq!(hook(call(), "sudo -n true")["decision"], "block");
    assert_eq!(hook(call(), "sudo -n true")["decision"], "block");
    for _ in 0..2 {
        let result = shim(call(), home, &path, "sudo", &["-n", "true"]);
        assert_eq!(result.status.code(), Some(1));
        assert!(result.stdout.is_empty());
    }
}
