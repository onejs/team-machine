//! `tm exec` with closed caller input is noninteractive.
//!
//! A remote prompt must see EOF instead of hanging until the command
//! deadline: the exec session owns a PTY, so a `read` on an open-but-empty
//! terminal blocks even when the caller launched with stdin at /dev/null.
//! Every case below runs with caller stdin at null through an isolated
//! daemon and must finish well before its `--timeout`.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[path = "support/daemon.rs"]
mod daemon_support;
mod support;

fn command_home() -> tempfile::TempDir {
    // command wrappers bind unix sockets; nested build tmpdirs can exceed SUN_LEN.
    let home = tempfile::Builder::new()
        .prefix("xo-exec-stdin-")
        .tempdir_in("/tmp")
        .unwrap();
    let socket = home
        .path()
        .canonicalize()
        .unwrap()
        .join("sessions/m001.sock");
    assert!(
        socket.as_os_str().len() < 104,
        "fixture socket path: {socket:?}"
    );
    home
}

fn startup_diagnostics(home: &Path) -> String {
    let Ok(entries) = std::fs::read_dir(home.join("scopes/home/logs")) else {
        return "no fixture startup logs".into();
    };
    let mut logs = String::new();
    for entry in entries.flatten() {
        if !entry.file_name().as_encoded_bytes().ends_with(b".run.log") {
            continue;
        }
        let mut bytes = Vec::new();
        if let Ok(file) = std::fs::File::open(entry.path()) {
            file.take(8192).read_to_end(&mut bytes).unwrap();
        }
        logs.push_str(&format!(
            "\n{}: {}",
            entry.path().display(),
            String::from_utf8_lossy(&bytes)
        ));
    }
    logs
}

fn isolated_command(home: &Path) -> Command {
    let mut command = Command::new(home.join("bin/tm"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("TM_") {
            command.env_remove(key);
        }
    }
    command
        .env("TM_HOME", home)
        .env("HOME", home)
        .env("TMPDIR", home)
        .env("CODEX_HOME", home.join("empty-codex"))
        .current_dir(home)
        .stdin(Stdio::null());
    command
}

struct IsolatedDaemon {
    child: std::process::Child,
    home: std::path::PathBuf,
}

impl Drop for IsolatedDaemon {
    fn drop(&mut self) {
        let _ = isolated_command(&self.home)
            .args(["stop", "--all"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn boot_isolated_daemon(home: &Path) -> IsolatedDaemon {
    support::install_fixture_executables(env!("CARGO_BIN_EXE_tm").as_ref(), home);
    support::install_local_operator_authority(home, "worker");
    let child = isolated_command(home)
        .args([
            "daemon",
            "serve",
            "--isolated",
            "--bind",
            "127.0.0.1",
            "--port",
            "0",
        ])
        .env(
            "TM_TEST_MACHINE_LOAD_JSON",
            daemon_support::TEST_MACHINE_LOAD_JSON,
        )
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut daemon = IsolatedDaemon {
        child,
        home: home.to_path_buf(),
    };
    let start = std::time::Instant::now();
    while !tm_machine::paths::daemon_runtime_path_at(&home, "serve.info")
        .unwrap()
        .exists()
    {
        assert!(
            daemon.child.try_wait().unwrap().is_none(),
            "isolated daemon exited during startup"
        );
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "isolated daemon failed to publish readiness"
        );
        thread::sleep(Duration::from_millis(50));
    }
    daemon_support::install_daemon_client_authority(home);
    daemon
}

fn local_machine_id(home: &Path) -> String {
    let raw = std::fs::read_to_string(home.join("machine.json")).expect("machine identity");
    let value: serde_json::Value = serde_json::from_str(&raw).expect("parse machine identity");
    value["id"].as_str().expect("machine id").to_string()
}

/// Run `tm exec` with `stdin` as the caller input and require it to finish
/// well before the deadline: anything that hangs on input fails here instead
/// of at the 10s command timeout. The pipe is closed before waiting, so the
/// remote command always sees EOF after the given bytes.
fn exec_with_stdin(
    home: &Path,
    machine: &str,
    stdin: &[u8],
    args: &[&str],
) -> std::process::Output {
    let start = Instant::now();
    let mut child = isolated_command(home)
        .args(["run", "--wait", "--machine"])
        .arg(machine)
        .args([
            "--permissions",
            "global:worker",
            "--wait-timeout",
            "10s",
            "--",
        ])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tm exec");
    child
        .stdin
        .take()
        .expect("exec stdin pipe")
        .write_all(stdin)
        .expect("write exec stdin");
    let output = child.wait_with_output().expect("wait tm exec");
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(10),
        "exec finished only at the deadline ({elapsed:?}), input hung: {}",
        args.join(" ")
    );
    output
}

/// Run `tm exec` with caller stdin at null and require it to finish well
/// before the deadline: anything that hangs on input fails here instead of
/// at the 10s command timeout.
fn exec_case(home: &Path, machine: &str, args: &[&str]) -> std::process::Output {
    let start = Instant::now();
    let mut command = isolated_command(home);
    command
        .args(["run", "--wait", "--machine"])
        .arg(machine)
        .args([
            "--permissions",
            "global:worker",
            "--wait-timeout",
            "10s",
            "--",
        ])
        .args(args);
    let output = command.output().expect("run tm exec");
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(10),
        "exec finished only at the deadline ({elapsed:?}), input hung: {}",
        args.join(" ")
    );
    output
}

#[test]
fn exec_with_closed_stdin_sees_eof_and_preserves_exit_and_quoting() {
    let home = command_home();
    let _daemon = boot_isolated_daemon(home.path());
    let machine = local_machine_id(home.path());
    let diag = || startup_diagnostics(home.path());

    // the refuting observation: a prompt read sees EOF at once.
    let result = exec_case(
        home.path(),
        &machine,
        &["/bin/sh", "-c", "read -r x; printf 'got=%s\\n' \"$x\""],
    );
    assert_eq!(
        result.status.code(),
        Some(0),
        "read case: {}{}",
        String::from_utf8_lossy(&result.stderr),
        diag()
    );
    assert_eq!(result.stdout, b"got=\n");

    // stdin is not a terminal and holds nothing to read.
    let result = exec_case(
        home.path(),
        &machine,
        &[
            "python3",
            "-c",
            "import sys; print('tty=%s' % sys.stdin.isatty()); print('data=%r' % sys.stdin.read())",
        ],
    );
    assert_eq!(
        result.status.code(),
        Some(0),
        "python case: {}{}",
        String::from_utf8_lossy(&result.stderr),
        diag()
    );
    assert_eq!(result.stdout, b"tty=False\ndata=''\n");

    // ordinary exit codes pass through untouched.
    for (argv, code) in [(vec!["true"], 0), (vec!["false"], 1)] {
        let result = exec_case(home.path(), &machine, &argv);
        assert_eq!(
            result.status.code(),
            Some(code),
            "argv={argv:?}: {}{}",
            String::from_utf8_lossy(&result.stderr),
            diag()
        );
    }

    // multi-word arguments keep their quoting through the fix.
    let result = exec_case(home.path(), &machine, &["printf", "%s|%s\\n", "a b", "c'd"]);
    assert_eq!(
        result.status.code(),
        Some(0),
        "quoting case: {}{}",
        String::from_utf8_lossy(&result.stderr),
        diag()
    );
    assert_eq!(result.stdout, "a b|c'd\n".as_bytes());

    // explicit empty positional arguments survive with position, count, and
    // content intact, alongside spaces and apostrophes.
    let result = exec_case(
        home.path(),
        &machine,
        &[
            "python3",
            "-c",
            "import sys,json;print(json.dumps(sys.argv[1:]))",
            "before",
            "",
            "after",
            "a b",
            "c'd",
        ],
    );
    assert_eq!(
        result.status.code(),
        Some(0),
        "empty-arg case: {}{}",
        String::from_utf8_lossy(&result.stderr),
        diag()
    );
    assert_eq!(
        result.stdout,
        "[\"before\", \"\", \"after\", \"a b\", \"c'd\"]\n".as_bytes()
    );
}

#[test]
fn exec_with_piped_stdin_delivers_bytes_exactly_and_sees_eof() {
    let home = command_home();
    let _daemon = boot_isolated_daemon(home.path());
    let machine = local_machine_id(home.path());
    let diag = || startup_diagnostics(home.path());

    // the defect's heredoc case: a script on stdin runs, then sees EOF.
    let result = exec_with_stdin(
        home.path(),
        &machine,
        b"print(\"stdin-works\")\n",
        &["python3", "-"],
    );
    assert_eq!(
        result.status.code(),
        Some(0),
        "heredoc case: {}{}",
        String::from_utf8_lossy(&result.stderr),
        diag()
    );
    assert_eq!(result.stdout, b"stdin-works\n");

    // bytes cross exactly: the remote command hashes its own stdin and the
    // digest must match the bytes the caller piped. hashing on the target
    // proves input exactness through the ascii-only exec output lens, which
    // renders carriage returns like a terminal would.
    let input: &[u8] =
        b"price: $5 `tick` \"quoted\" 'sq' back\\slash\ttab\x01\x7f\nsecond line\r\n";
    use sha2::Digest as _;
    let mut digest = sha2::Sha256::new();
    digest.update(input);
    let expected = format!("{:x}\n", digest.finalize());
    let result = exec_with_stdin(
        home.path(),
        &machine,
        input,
        &[
            "python3",
            "-c",
            "import sys,hashlib; print(hashlib.sha256(sys.stdin.buffer.read()).hexdigest())",
        ],
    );
    assert_eq!(
        result.status.code(),
        Some(0),
        "exact case: {}{}",
        String::from_utf8_lossy(&result.stderr),
        diag()
    );
    assert_eq!(
        String::from_utf8_lossy(&result.stdout),
        expected,
        "stdin bytes must arrive uninterpolated and unmangled{}",
        diag()
    );

    // shell metacharacters, quotes, a tab and control bytes echo back
    // untouched, and `cat` exits at once on EOF instead of hanging.
    let echo: &[u8] = b"price: $5 `tick` \"quoted\" 'sq' back\\slash\ttab\x01\x7f\n";
    let result = exec_with_stdin(home.path(), &machine, echo, &["cat"]);
    assert_eq!(
        result.status.code(),
        Some(0),
        "echo case: {}{}",
        String::from_utf8_lossy(&result.stderr),
        diag()
    );
    assert_eq!(result.stdout, echo);

    // an empty pipe is still EOF, not a refusal and not a hang.
    let result = exec_with_stdin(
        home.path(),
        &machine,
        b"",
        &["python3", "-c", "import sys; print(repr(sys.stdin.read()))"],
    );
    assert_eq!(
        result.status.code(),
        Some(0),
        "empty case: {}{}",
        String::from_utf8_lossy(&result.stderr),
        diag()
    );
    assert_eq!(result.stdout, b"''\n");
}

#[test]
fn run_with_piped_brief_still_refuses_instead_of_launching() {
    let home = command_home();
    let _daemon = boot_isolated_daemon(home.path());
    let diag = || startup_diagnostics(home.path());

    // the prompt guard `tm exec` bypasses still applies to `tm run`: bytes
    // waiting on stdin are a brief nobody receives, so the launch is refused
    // before anything starts instead of booting a worker with no prompt.
    let mut child = isolated_command(home.path())
        .arg("run")
        .arg("claude")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tm run");
    child
        .stdin
        .take()
        .expect("run stdin pipe")
        .write_all(b"a stray brief\n")
        .expect("write run stdin");
    let output = child.wait_with_output().expect("wait tm run");
    assert!(
        !output.status.success(),
        "piped brief must refuse: {}",
        diag()
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("does not read stdin"),
        "refusal names the stdin contract, got: {stderr}{}",
        diag()
    );
}
