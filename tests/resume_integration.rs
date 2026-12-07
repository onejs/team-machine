//! End-to-end test for resume *continuity*: relaunching an exited session via
//! its harness's own `--resume` reuses the SAME Team Machine session id, so the
//! event log, pty log and rolling summary continue in place instead of forking
//! a fresh stub.
//!
//! The mechanism lives in `pty::run` (`resolve_adopt_id`): a launch whose argv
//! is a harness-native resume is mapped back to the Team Machine session that owns
//! that native id and adopts it. This test exercises that path directly with a
//! fake `pi` on PATH, so it needs neither a real harness nor the LLM matcher
//! that `tm session resume <query>` uses to pick a session.

#[path = "support/daemon.rs"]
mod daemon_support;
mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

fn tm_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tm"))
}

fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).expect("write script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

struct DaemonGuard(Child);

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_daemon(home: &Path, cwd: &Path, path: &str) -> DaemonGuard {
    start_daemon_exe(home, cwd, path, &tm_exe())
}

fn start_daemon_exe(home: &Path, cwd: &Path, path: &str, executable: &Path) -> DaemonGuard {
    support::install_local_operator_authority(home, "resume");
    let child = Command::new(executable)
        .args([
            "daemon",
            "serve",
            "--isolated",
            "--bind",
            "127.0.0.1",
            "--port",
            "0",
        ])
        .current_dir(cwd)
        .env("TM_HOME", home)
        .env("HOME", home)
        .env("CODEX_HOME", home.join("codex-empty"))
        .env("PATH", path)
        .env_remove("TM_SESSION")
        .env_remove("TM_TOKEN")
        .env_remove("TM_AGENT")
        .env_remove("TM_LAUNCH_ACCOUNT_JSON")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start isolated daemon");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !tm_machine::paths::daemon_runtime_path_at(&home, "serve.info")
        .unwrap()
        .exists()
    {
        assert!(
            Instant::now() < deadline,
            "isolated daemon never became ready"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    daemon_support::install_daemon_client_authority(home);
    DaemonGuard(child)
}

/// The `pi` runner both resume tests point a record at.
///
/// A resume rebuilds the launch from the runner rather than the recorded argv,
/// so a record naming a runner this home does not define cannot be resumed.
fn install_resume_pi_runner(home: &Path) {
    fs::create_dir_all(home.join("config/runners")).unwrap();
    fs::write(
        home.join("config/runners/resume-pi.yaml"),
        "schema: 1\nadapter: pi\ncommand: [pi]\nmode: terminal\ncapture_provider_raw: false\npresentation:\n  label: Pi\n",
    )
    .unwrap();
}

fn sandbox(prefix: &str) -> PathBuf {
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    let tag = format!("{prefix}-{:x}", nanos & 0xffff_ffff);
    let tmp = PathBuf::from(format!("/tmp/ab-{pid}-{tag}"));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    tmp
}

/// Run `tm` to completion (the fake harness exits on its own), returning
/// its captured stderr for diagnostics. Bounded so a wedged child can't hang
/// the suite.
fn run_tm(args: &[&str], cwd: &Path, home: &Path, extra_path: Option<&Path>) -> String {
    assert_eq!(args.first().copied(), Some("_session"));
    support::install_local_operator_authority(home, "resume");
    support::install_fixture_contract(&tm_exe(), home);
    let mut command = Command::new(tm_exe());
    command
        .arg("_session")
        .args([
            "--cwd",
            cwd.to_str().unwrap(),
            "--config-cwd",
            cwd.to_str().unwrap(),
            "--permissions",
            "global:resume",
        ])
        .args(&args[1..])
        .current_dir(cwd)
        .env("TM_HOME", home)
        .env("HOME", home)
        .env_remove("TM_SESSION")
        .env_remove("TM_TOKEN")
        .env_remove("TM_AGENT")
        .env_remove("TM_LAUNCH_ACCOUNT_JSON")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if let Some(dir) = extra_path {
        let path = std::env::var("PATH").unwrap_or_default();
        command.env("PATH", format!("{}:{}", dir.display(), path));
    }
    let mut child = command.spawn().expect("spawn tm run");

    let started = Instant::now();
    loop {
        if let Some(_status) = child.try_wait().expect("try_wait") {
            break;
        }
        if started.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("team-machine {args:?} did not exit within 20s");
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let mut buf = String::new();
    if let Some(mut err) = child.stderr.take() {
        use std::io::Read;
        let _ = err.read_to_string(&mut buf);
    }
    buf
}

/// Every session record JSON under `home` (live dir + per-scope archive).
fn all_record_paths(home: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let live = home.join("sessions");
    if let Ok(entries) = fs::read_dir(&live) {
        for e in entries.flatten() {
            if e.path().extension().and_then(|s| s.to_str()) == Some("json") {
                out.push(e.path());
            }
        }
    }
    let scopes = home.join("scopes");
    if let Ok(scopes) = fs::read_dir(&scopes) {
        for scope in scopes.flatten() {
            let sessions = scope.path().join("sessions");
            if let Ok(entries) = fs::read_dir(&sessions) {
                for e in entries.flatten() {
                    if e.path().extension().and_then(|s| s.to_str()) == Some("json") {
                        out.push(e.path());
                    }
                }
            }
        }
    }
    out
}

/// Worker session records (id, parsed JSON), excluding summarizer sidecars.
fn worker_records(home: &Path) -> Vec<(String, Value)> {
    all_record_paths(home)
        .into_iter()
        .filter_map(|p| {
            let json: Value = serde_json::from_slice(&fs::read(&p).ok()?).ok()?;
            let id = json.get("id")?.as_str()?.to_string();
            let kind = json
                .get("kind")
                .and_then(|k| k.as_str())
                .unwrap_or("worker");
            (kind != "summarizer").then_some((id, json))
        })
        .collect()
}

/// Poll until a new archived-and-exited worker appears beyond `exclude`
/// (whose id must differ), returning its `(id, exited_at_ms)`. Setup-side
/// archiving lags process exit on a loaded box, so starting the next run on a
/// fixed sleep races it and the latest-closed ordering goes nondeterministic.
fn wait_for_new_archived_exited(
    home: &Path,
    exclude: Option<&(String, u64)>,
    timeout: Duration,
) -> (String, u64) {
    let deadline = Instant::now() + timeout;
    loop {
        let mut exited: Vec<(String, u64)> = worker_records(home)
            .into_iter()
            .filter_map(|(id, record)| {
                let ended = record.get("exited_at_ms")?.as_u64()?;
                if exclude.as_ref().is_some_and(|(ex_id, _)| ex_id == &id) {
                    return None;
                }
                Some((id, ended))
            })
            .collect();
        exited.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        if let Some(latest) = exited.pop() {
            return latest;
        }
        assert!(
            Instant::now() < deadline,
            "new archived exited session never appeared"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn count_session_starts(events_path: &Path) -> usize {
    fs::read_to_string(events_path)
        .map(|text| {
            text.lines()
                .filter(|l| l.contains("\"kind\":\"session_start\""))
                .count()
        })
        .unwrap_or(0)
}

#[test]
fn native_resume_adopts_the_same_team_machine_session() {
    let tmp = sandbox("resume");
    let home = tmp.join("h");
    let repo = tmp.join("proj");
    let bin = tmp.join("bin");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&bin).unwrap();
    install_resume_pi_runner(&home);

    // a fake `pi` that ignores every flag (incl. the injected `--session …`)
    // and exits cleanly — stands in for the real harness on resume.
    write_exec(
        &bin.join("pi"),
        "#!/bin/sh\necho 'fake pi resumed'\nexit 0\n",
    );

    // 1) first session: a plain command tagged as the `pi` harness, run to
    //    exit so it archives. (bash ignores any extra args Team Machine appends.)
    let script = tmp.join("first.sh");
    write_exec(&script, "#!/bin/sh\necho first-run\nexit 0\n");
    let stderr = run_tm(
        &[
            "_session",
            "--harness",
            "pi",
            "bash",
            script.to_str().unwrap(),
        ],
        &repo,
        &home,
        None,
    );

    let workers = worker_records(&home);
    assert_eq!(
        workers.len(),
        1,
        "expected exactly one session after the first run, got {}: {stderr}",
        workers.len()
    );
    let (orig_id, record) = workers.into_iter().next().unwrap();
    let record_path = all_record_paths(&home)
        .into_iter()
        .find(|p| p.file_stem().and_then(|s| s.to_str()) == Some(orig_id.as_str()))
        .expect("archived record path");
    let events_path = PathBuf::from(record.get("events_path").and_then(|v| v.as_str()).unwrap());

    // pretend the harness reported a native session id (a `bash` worker can't,
    // so stamp it the way claude/codex/pi capture would) and persist it.
    let mut patched = record.clone();
    patched["harness_session_id"] = Value::String("pi-sess-A".to_string());
    fs::write(&record_path, serde_json::to_vec_pretty(&patched).unwrap()).unwrap();

    let starts_before = count_session_starts(&events_path);
    assert_eq!(starts_before, 1, "first run should write one session_start");

    // 2) resume it the way the harness does — `pi --session <native>` — with
    //    the fake `pi` on PATH. pty::run should adopt `orig_id`, not mint a new
    //    one.
    let stderr2 = run_tm(
        &[
            "_session",
            "--harness",
            "pi",
            "pi",
            "--session",
            "pi-sess-A",
        ],
        &repo,
        &home,
        Some(&bin),
    );

    // continuity: still exactly one session id, and it's the original.
    let after = worker_records(&home);
    let ids: Vec<&str> = after.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(
        after.len(),
        1,
        "resume must reuse the id, not fork a new session — got ids {ids:?}: {stderr2}"
    );
    let (resumed_id, resumed_record) = after.into_iter().next().unwrap();
    assert_eq!(resumed_id, orig_id, "resumed session kept the original id");

    // the re-archived record reflects the resume launch (proves the second run
    // is what now owns this id), and the native id carried forward.
    let command = resumed_record
        .get("command")
        .and_then(|c| c.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    assert!(
        command.contains("--session") && command.contains("pi-sess-A"),
        "adopted record should carry the resume command, got {command:?}"
    );

    // history appended in place rather than starting over.
    let starts_after = count_session_starts(&events_path);
    assert!(
        starts_after >= 2,
        "event log should have grown in place (≥2 session_start), got {starts_after}"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn resume_last_selects_latest_closed_and_ignores_newer_live_session() {
    let tmp = sandbox("resume-last");
    let home = tmp.join("h");
    let repo = tmp.join("proj");
    let bin = tmp.join("bin");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&bin).unwrap();
    install_resume_pi_runner(&home);
    write_exec(
        &bin.join("pi"),
        "#!/bin/sh\necho 'fake pi ready'\nsleep 3\n",
    );
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let _daemon = start_daemon(&home, &repo, &path);

    let first = tmp.join("first.sh");
    let second = tmp.join("second.sh");
    write_exec(&first, "#!/bin/sh\necho first\n");
    write_exec(&second, "#!/bin/sh\necho second\n");
    run_tm(
        &[
            "_session",
            "--harness",
            "shell",
            "sh",
            first.to_str().unwrap(),
        ],
        &repo,
        &home,
        None,
    );
    // wait for the first run to be fully archived before starting the second,
    // so the two closed sessions have distinct exited_at_ms and the latest
    // selection is deterministic. a fixed sleep assumes archiving keeps up;
    // on a loaded box it lags and the ordering (and everything downstream of
    // it) goes flaky.
    let first_exited = wait_for_new_archived_exited(&home, None, Duration::from_secs(10));
    run_tm(
        &[
            "_session",
            "--harness",
            "shell",
            "sh",
            second.to_str().unwrap(),
        ],
        &repo,
        &home,
        None,
    );
    wait_for_new_archived_exited(&home, Some(&first_exited), Duration::from_secs(10));

    let (latest_id, latest_path, mut latest) = all_record_paths(&home)
        .into_iter()
        .filter_map(|path| {
            let value: Value = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
            let id = value.get("id")?.as_str()?.to_string();
            let ended = value.get("exited_at_ms")?.as_u64()?;
            Some((ended, id, path, value))
        })
        .max_by_key(|(ended, id, _, _)| (*ended, id.clone()))
        .map(|(_, id, path, value)| (id, path, value))
        .expect("latest archived worker");
    latest["harness"] = Value::String("pi".to_string());
    latest["harness_session_id"] = Value::String("pi-native-last".to_string());
    latest["runner"] = Value::String("resume-pi".to_string());
    latest["runner_mode"] = Value::String("terminal".to_string());
    latest["runner_options"] = Value::Object(Default::default());
    latest["title"] = Value::String("latest closed target".to_string());
    fs::write(&latest_path, serde_json::to_vec_pretty(&latest).unwrap()).unwrap();
    let summary_path = PathBuf::from(
        latest
            .get("summary_path")
            .and_then(Value::as_str)
            .expect("summary path"),
    );
    fs::write(
        &summary_path,
        "# Disposable continuity\n\n- marker: RESUME_SUMMARY_7429\n",
    )
    .unwrap();

    // A newer ordinary live session must not shadow "last closed".
    let live_script = tmp.join("live.sh");
    write_exec(&live_script, "#!/bin/sh\nsleep 30\n");
    let mut live = Command::new(tm_exe())
        .args([
            "_session",
            "--cwd",
            repo.to_str().unwrap(),
            "--config-cwd",
            repo.to_str().unwrap(),
            "--harness",
            "shell",
            "--permissions",
            "global:resume",
            "sh",
            live_script.to_str().unwrap(),
        ])
        .current_dir(&repo)
        .env("TM_HOME", &home)
        .env_remove("TM_SESSION")
        .env_remove("TM_TOKEN")
        .env_remove("TM_AGENT")
        .env_remove("TM_LAUNCH_ACCOUNT_JSON")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn newer live worker");
    let deadline = Instant::now() + Duration::from_secs(5);
    while fs::read_dir(home.join("sessions"))
        .map(|entries| entries.flatten().next().is_none())
        .unwrap_or(true)
    {
        assert!(Instant::now() < deadline, "live record never appeared");
        std::thread::sleep(Duration::from_millis(20));
    }

    let json = Command::new(tm_exe())
        .args(["session", "resume", "--all", "--json", "last"])
        .current_dir(&repo)
        .env("TM_HOME", &home)
        .env_remove("TM_SESSION")
        .env_remove("TM_TOKEN")
        .env_remove("TM_AGENT")
        .env_remove("TM_LAUNCH_ACCOUNT_JSON")
        .output()
        .expect("resume last json");
    assert!(
        json.status.success(),
        "{}",
        String::from_utf8_lossy(&json.stderr)
    );
    let payload: Value = serde_json::from_slice(&json.stdout).expect("resume json");
    assert_eq!(payload["matches"][0]["id"], latest_id);
    assert_eq!(
        payload["matches"][0]["reason"],
        "most recently closed session"
    );

    let direct = Command::new(tm_exe())
        .args(["session", "resume", "--all"])
        .current_dir(&repo)
        .env("TM_HOME", &home)
        .env("PATH", &path)
        .env_remove("TM_SESSION")
        .env_remove("TM_TOKEN")
        .env_remove("TM_AGENT")
        .env_remove("TM_LAUNCH_ACCOUNT_JSON")
        .output()
        .expect("resume last");
    assert!(
        direct.status.success(),
        "{}",
        String::from_utf8_lossy(&direct.stderr)
    );
    let stdout = String::from_utf8_lossy(&direct.stdout);
    assert!(
        stdout.contains(&format!("resumed `{latest_id}`")),
        "{stdout}"
    );

    let resumed_deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let starts = count_session_starts(Path::new(
            latest
                .get("events_path")
                .and_then(Value::as_str)
                .expect("events path"),
        ));
        if starts >= 2 {
            break;
        }
        assert!(
            Instant::now() < resumed_deadline,
            "resumed session never appended to the original event history"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        fs::read_to_string(&summary_path)
            .unwrap()
            .contains("RESUME_SUMMARY_7429"),
        "resume must retain the original Team Machine summary"
    );

    // the live decoy has served its purpose (both selections ignored it).
    // reap it before measuring the resumed session's exit so its sleep-30
    // hold on the daemon does not stretch the archiving the exit poll reads.
    // the exit assertion itself is unchanged: same condition, same deadline.
    unsafe { libc::kill(live.id() as i32, libc::SIGTERM) };
    let _ = live.wait();

    let exit_deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let exited = worker_records(&home).into_iter().any(|(id, record)| {
            id == latest_id && record.get("state").and_then(Value::as_str) == Some("exited")
        });
        if exited {
            break;
        }
        assert!(
            Instant::now() < exit_deadline,
            "resumed fake Pi session did not exit"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn resume_never_prompted_session_relaunches_fresh_under_same_slug_and_parent() {
    let tmp = sandbox("resume-fresh");
    let home = tmp.join("h");
    let repo = tmp.join("proj");
    let bin = tmp.join("bin");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&bin).unwrap();
    install_resume_pi_runner(&home);

    write_exec(&bin.join("pi"), "#!/bin/sh\necho 'fake pi fresh'\nexit 0\n");

    // 1) First session: never prompted, exits immediately without turns or harness ID.
    let script = tmp.join("first.sh");
    write_exec(&script, "#!/bin/sh\nexit 0\n");
    let stderr = run_tm(
        &[
            "_session",
            "--harness",
            "pi",
            "--slug",
            "contrast-script-workshop",
            "--parent-id",
            "m14322",
            "bash",
            script.to_str().unwrap(),
        ],
        &repo,
        &home,
        None,
    );

    let workers = worker_records(&home);
    assert_eq!(
        workers.len(),
        1,
        "expected one session after first run: {stderr}"
    );
    let (orig_id, record) = workers.into_iter().next().unwrap();
    assert_eq!(
        record.get("harness_session_id"),
        None,
        "never-prompted session carries no harness_session_id"
    );
    assert_eq!(
        record.get("slug").and_then(Value::as_str),
        Some("contrast-script-workshop")
    );
    assert_eq!(
        record.get("parent_id").and_then(Value::as_str),
        Some("m14322")
    );

    let events_path = PathBuf::from(record.get("events_path").and_then(|v| v.as_str()).unwrap());
    let starts_before = count_session_starts(&events_path);
    assert_eq!(starts_before, 1);

    // 2) Relaunch fresh with `_session` adopting `orig_id`, preserving slug and parent
    let stderr2 = run_tm(
        &[
            "_session",
            "--harness",
            "pi",
            "--adopt-session-id",
            &orig_id,
            "--slug",
            "contrast-script-workshop",
            "--parent-id",
            "m14322",
            "pi",
        ],
        &repo,
        &home,
        Some(&bin),
    );

    let after = worker_records(&home);
    assert_eq!(
        after.len(),
        1,
        "fresh resume must adopt the same Team Machine session id: {stderr2}"
    );
    let (resumed_id, resumed_record) = after.into_iter().next().unwrap();
    assert_eq!(resumed_id, orig_id);
    assert_eq!(
        resumed_record.get("slug").and_then(Value::as_str),
        Some("contrast-script-workshop")
    );
    assert_eq!(
        resumed_record.get("parent_id").and_then(Value::as_str),
        Some("m14322")
    );

    let starts_after = count_session_starts(&events_path);
    assert!(
        starts_after >= 2,
        "event log should have grown in place, got {starts_after}"
    );

    let _ = fs::remove_dir_all(&tmp);
}

/// A person's send to a finished session resumes it and delivers the message
/// once. A retry of the same message id resumes and delivers nothing more.
#[test]
fn person_send_to_a_closed_session_resumes_it_and_delivers_once() {
    let tmp = sandbox("resume-send");
    let home = tmp.join("h");
    let repo = tmp.join("proj");
    let bin = tmp.join("bin");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&bin).unwrap();
    install_resume_pi_runner(&home);
    support::install_fixture_executables(&tm_exe(), &home);
    support::install_fixture_contract(&home.join("bin/tm"), &home);
    let received = tmp.join("received.log");
    // a harness that would record anything it received, were it relaunched.
    write_exec(
        &bin.join("pi"),
        &format!(
            "#!/bin/sh\necho 'fake pi ready'\nwhile IFS= read -r line; do printf 'RX:%s\\n' \"$line\" >> '{}'; done\n",
            received.display()
        ),
    );
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let _daemon = start_daemon_exe(&home, &repo, &path, &home.join("bin/tm"));

    let script = tmp.join("first.sh");
    write_exec(&script, "#!/bin/sh\necho first\n");
    run_tm(
        &[
            "_session",
            "--harness",
            "pi",
            "sh",
            script.to_str().unwrap(),
        ],
        &repo,
        &home,
        None,
    );
    // the tokenless loopback caller resolves to the launcher set; give it the
    // send and human-input grants a person's app holds (after `run_tm`, which
    // narrows the set to spawning).
    support::install_local_operator_authority(&home, "resume");
    let (id, _) = wait_for_new_archived_exited(&home, None, Duration::from_secs(10));
    let record_path = all_record_paths(&home)
        .into_iter()
        .find(|p| p.file_stem().and_then(|s| s.to_str()) == Some(id.as_str()))
        .expect("archived record path");
    let mut record: Value = serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    record["harness_session_id"] = Value::String("pi-native-send".to_string());
    record["runner"] = Value::String("resume-pi".to_string());
    record["runner_mode"] = Value::String("terminal".to_string());
    record["runner_options"] = Value::Object(Default::default());
    fs::write(&record_path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
    let events_path = PathBuf::from(record["events_path"].as_str().unwrap());

    let info = serde_json::from_slice::<Value>(
        &fs::read(tm_machine::paths::daemon_runtime_path_at(&home, "serve.info").unwrap()).unwrap(),
    )
    .unwrap();
    let addr = info["addr"].as_str().unwrap().to_string();
    let token = info["token"].as_str().map(str::to_string);
    let send = |text: &str, app: bool| -> Value {
        let mut request = reqwest::blocking::Client::new()
            .post(format!("http://{addr}/api/sessions/{id}/send"))
            .timeout(Duration::from_secs(120));
        if let Some(token) = &token {
            request = request.bearer_auth(token);
        }
        request
            .json(&serde_json::json!({
                "text": text,
                "client_message_id": format!("local:{id}:{text}"),
                "bypass_attached_human": app,
            }))
            .send()
            .expect("send request")
            .json()
            .expect("send delivery json")
    };

    let first = send("hello-finished-session", true);
    assert_eq!(first["status"], "delivered", "{first}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fs::read_to_string(&received)
        .unwrap_or_default()
        .contains("hello-finished-session")
    {
        assert!(
            Instant::now() < deadline,
            "resumed harness never got the send"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let retry = send("hello-finished-session", true);
    assert_eq!(retry["status"], "delivered", "{retry}");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        count_session_starts(&events_path),
        2,
        "the send did not resume the session exactly once"
    );
    assert_eq!(worker_records(&home).len(), 1);
    assert_eq!(
        fs::read_to_string(&received)
            .unwrap()
            .matches("hello-finished-session")
            .count(),
        1,
        "the message was delivered more than once"
    );
    let _ = fs::remove_dir_all(&tmp);
}
