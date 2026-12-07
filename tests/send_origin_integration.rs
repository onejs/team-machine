use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::net::UnixListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

type Seen = Arc<Mutex<Vec<(String, Option<String>, Option<String>)>>>;

fn serve_rejecting(listener: TcpListener, seen: Seen) {
    for stream in listener.incoming().flatten() {
        let seen = seen.clone();
        thread::spawn(move || {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            reader.read_line(&mut request).unwrap_or(0);
            let path = request.split_whitespace().nth(1).unwrap_or("").to_string();
            let (mut actor, mut token, mut length) = (None, None, 0usize);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
                let Some((name, value)) = line.split_once(':') else {
                    continue;
                };
                let value = value.trim().to_string();
                match name.to_ascii_lowercase().as_str() {
                    "x-team-machine-actor-id" => actor = Some(value),
                    "x-team-machine-actor-token" => token = Some(value),
                    "content-length" => length = value.parse().unwrap_or(0),
                    _ => {}
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).ok();
            seen.lock().unwrap().push((path, actor, token));
            let mut stream = stream;
            stream
                .write_all(
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .ok();
        });
    }
}

struct Case {
    name: &'static str,
    args: &'static [&'static str],
    env: &'static [(&'static str, &'static str)],
    keep_identity: bool,
    tagged: bool,
    agent: bool,
    exited: bool,
    refused: bool,
}

#[test]
fn stripped_agent_environment_cannot_become_an_unverified_sender() {
    let temp = tempfile::Builder::new()
        .prefix("tm-send-origin-")
        .tempdir_in("/tmp")
        .unwrap();
    let root = temp.path();
    let state = root.join("state");
    let sessions = state.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();

    let seen: Seen = Arc::default();
    let receiver = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = receiver.local_addr().unwrap().port();
    let receiver_seen = seen.clone();
    thread::spawn(move || serve_rejecting(receiver, receiver_seen));
    std::fs::write(
        tm_machine::paths::daemon_runtime_path_at(&state, "serve.info").unwrap(),
        serde_json::json!({"pid": std::process::id(), "addr": format!("127.0.0.1:{port}"), "token": "fixture"})
            .to_string(),
    )
    .unwrap();

    let control_path = sessions.join("ab-send-parent.sock");
    let control = UnixListener::bind(&control_path).unwrap();
    thread::spawn(move || {
        for stream in control.incoming().flatten() {
            let mut stream = stream;
            let mut line = String::new();
            if BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap_or(0)
                > 0
            {
                stream.write_all(b"ok\n").ok();
            }
        }
    });

    let cases = [
        Case {
            name: "stripped-agent",
            args: &["--unverified"],
            env: &[],
            keep_identity: false,
            tagged: true,
            agent: true,
            exited: false,
            refused: true,
        },
        Case {
            name: "environment-opt-out",
            args: &[],
            env: &[("TM_SEND_UNVERIFIED", "1")],
            keep_identity: false,
            tagged: true,
            agent: true,
            exited: false,
            refused: true,
        },
        Case {
            name: "agent-claiming-service",
            args: &["--service", "land-queue"],
            env: &[],
            keep_identity: false,
            tagged: true,
            agent: true,
            exited: false,
            refused: true,
        },
        Case {
            name: "intact-agent-opt-out",
            args: &["--unverified"],
            env: &[],
            keep_identity: true,
            tagged: true,
            agent: true,
            exited: false,
            refused: true,
        },
        Case {
            name: "intact-agent",
            args: &[],
            env: &[],
            keep_identity: true,
            tagged: true,
            agent: true,
            exited: false,
            refused: false,
        },
        Case {
            name: "intact-agent-inherited-option",
            args: &[],
            env: &[("TM_SEND_UNVERIFIED", "1")],
            keep_identity: true,
            tagged: true,
            agent: true,
            exited: false,
            refused: false,
        },
        Case {
            name: "sessionless-service",
            args: &["--service", "land-queue"],
            env: &[],
            keep_identity: false,
            tagged: false,
            agent: true,
            exited: false,
            refused: false,
        },
        Case {
            name: "sessionless-shell",
            args: &["--unverified"],
            env: &[],
            keep_identity: false,
            tagged: false,
            agent: true,
            exited: false,
            refused: false,
        },
        Case {
            name: "wrapped-shell",
            args: &["--unverified"],
            env: &[],
            keep_identity: false,
            tagged: true,
            agent: false,
            exited: false,
            refused: false,
        },
        Case {
            name: "exited-agent",
            args: &["--unverified"],
            env: &[],
            keep_identity: false,
            tagged: true,
            agent: true,
            exited: true,
            refused: false,
        },
    ];
    let now_ms = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    };
    for case in &cases {
        let out = root.join("send.stderr");
        let mut command = Command::new(std::env::current_exe().unwrap());
        // the re-run test binary is the recorded agent process; the tm it starts is its descendant
        command
            .args(["--exact", "send_origin_parent_helper", "--nocapture"])
            .current_dir(root)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", root)
            .env("TM_HOME", &state)
            .env("SEND_ORIGIN_OUT", &out)
            .env("SEND_ORIGIN_ARGS", case.args.join("\n"))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if case.keep_identity {
            command.env("KEEP", "1");
        }
        if case.tagged {
            command
                .env("TM_SESSION", "ab-send-parent")
                .env("TM_TOKEN", "fixture-actor");
        }
        command.envs(case.env.iter().copied());
        let mut parent = command.spawn().unwrap();
        let mut record = serde_json::json!({
            "id": "ab-send-parent", "pid": parent.id(), "command": ["fixture-agent"],
            "cwd": root, "scope": "fixture",
            "harness": if case.agent { "codex" } else { "shell" },
            "kind": "worker", "headless": true,
            "state": if case.exited { "exited" } else { "running" },
            "started_at_ms": now_ms(), "socket_path": control_path,
            "pty_log_path": root.join("pty"), "events_path": root.join("events"),
            "summary_path": root.join("summary"),
        });
        if case.agent {
            record["agent"] = "global:fixture".into();
        }
        if case.exited {
            record["exited_at_ms"] = now_ms().into();
        }
        std::fs::write(sessions.join("ab-send-parent.json"), record.to_string()).unwrap();
        seen.lock().unwrap().clear();
        writeln!(parent.stdin.take().unwrap()).unwrap();
        let output = parent.wait_with_output().unwrap();
        let stderr = std::fs::read_to_string(&out).unwrap_or_default();
        let requests = seen.lock().unwrap().clone();
        assert!(!output.status.success(), "{}: {output:?}", case.name);
        if case.refused {
            assert!(
                requests.is_empty(),
                "{}: agent reached receiver {requests:?} {stderr}",
                case.name
            );
            assert!(
                stderr.contains("agent process ancestry"),
                "{}: {stderr}",
                case.name
            );
        } else {
            assert!(
                requests
                    .iter()
                    .any(|(path, _, _)| path == "/api/sessions/fixture-target/send"),
                "{}: {requests:?} {stderr}",
                case.name
            );
            assert!(
                !stderr.contains("agent process ancestry"),
                "{}: {stderr}",
                case.name
            );
            if case.keep_identity {
                assert!(
                    requests.iter().any(|(_, actor, token)| actor.as_deref()
                        == Some("ab-send-parent")
                        && token.as_deref() == Some("fixture-actor")),
                    "{}: {requests:?}",
                    case.name
                );
            }
        }
    }
}

/// parent half of the test above: runs only when re-executed by it, as the agent process
/// whose descendant is `tm send`.
#[test]
fn send_origin_parent_helper() {
    let Some(out) = std::env::var_os("SEND_ORIGIN_OUT") else {
        return;
    };
    let mut go = String::new();
    std::io::stdin().read_line(&mut go).unwrap();
    let args = std::env::var("SEND_ORIGIN_ARGS").unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_tm"));
    command
        .arg("send")
        .args(args.split('\n').filter(|arg| !arg.is_empty()))
        .args(["fixture-target", "fixture"])
        .env_remove("SEND_ORIGIN_OUT")
        .env_remove("SEND_ORIGIN_ARGS")
        .env_remove("KEEP");
    if std::env::var_os("KEEP").is_none() {
        command.env_remove("TM_SESSION").env_remove("TM_TOKEN");
    }
    let output = command.output().unwrap();
    std::fs::write(out, &output.stderr).unwrap();
    std::process::exit(output.status.code().unwrap_or(1));
}
