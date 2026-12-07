//! The loaded positive control for the guarded deploy's readiness gate.
//!
//! A daemon's durable rehydration runs before it binds a listener, and it
//! scales with how much history the machine holds. a machine with a large history needed ~75s while
//! rebuilding thousands of sessions and timelines; the deploy script's fixed
//! 45s post-promotion wait called that healthy daemon dead and rolled it back.
//! a small machine passed the same gate only because its bootstrap was much lighter, so
//! the defect was invisible on the machine anyone would have tested on.
//!
//! This test therefore refuses to run against a light bootstrap. It seeds a
//! disposable state directory with enough durable history that readiness lands
//! well past the old fixed deadline, then asserts two things about the real
//! daemon: that the boot really is slower than the gate that used to fail it,
//! and that it publishes progress the whole way through so a wait keyed on
//! observed work stays patient. A run whose boot came in under the old deadline
//! fails the test rather than passing it — an environment that cannot contain
//! the failure is not evidence about the fix.
//!
//! Ignored by default: it writes a few hundred MB and takes minutes.
//!
//! ```sh
//! cargo test --test daemon_readiness_integration -- --ignored --nocapture
//! ```

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// The fixed post-promotion deadline this fix replaced. The seeded boot must
/// beat it, or the run proves nothing.
const OLD_FIXED_GATE: Duration = Duration::from_secs(45);
/// The silence budget `scripts/deploy-daemon.sh` passes to
/// `tm daemon wait --idle-timeout`. No gap between published steps may
/// approach it, or a healthy boot would still be failed.
const IDLE_BUDGET: Duration = Duration::from_secs(45);

const SESSIONS: usize = 2000;
const TURNS_PER_SESSION: usize = 60;
const SCOPE: &str = "load";

fn tm_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tm"))
}

/// Write a durable session archive: the exact shape `list_records_durable` +
/// `mirror_session_timeline` walk on a cold boot.
fn seed_loaded_home(home: &Path) {
    let sessions = home.join("scopes").join(SCOPE).join("sessions");
    let logs = home.join("scopes").join(SCOPE).join("logs");
    let summaries = home.join("scopes").join(SCOPE).join("summaries");
    for dir in [&sessions, &logs, &summaries] {
        fs::create_dir_all(dir).expect("create scope dir");
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let prose = "rehydration load line. ".repeat(12);

    for index in 0..SESSIONS {
        let id = format!("s-load{index:06}");
        let events_path = logs.join(format!("{id}.events.jsonl"));
        let started = now - ((SESSIONS - index) as u64) * 1000;
        let record = json!({
            "id": id,
            "pid": 1,
            "command": ["claude"],
            "cwd": home.to_string_lossy(),
            "scope": SCOPE,
            "harness": "claude",
            "started_at_ms": started,
            "last_state_change_ms": started,
            "socket_path": home.join("sessions").join(format!("{id}.sock")),
            "pty_log_path": logs.join(format!("{id}.pty.log")),
            "events_path": events_path,
            "summary_path": summaries.join(format!("{id}.md")),
            "exited_at_ms": started + 500,
            "exit_code": 0,
            "state": "exited",
            "headless": true,
        });
        fs::write(
            sessions.join(format!("{id}.json")),
            serde_json::to_vec(&record).unwrap(),
        )
        .expect("write session record");

        let mut log = String::new();
        log.push_str(
            &json!({
                "kind": "session_start", "ts_ms": started, "id": id, "pid": 1,
                "command": ["claude"], "cwd": home.to_string_lossy(),
                "scope": SCOPE, "harness": "claude",
            })
            .to_string(),
        );
        log.push('\n');
        for turn in 0..TURNS_PER_SESSION {
            let ts = started + (turn as u64) * 10;
            let turn_id = format!("t-{turn}");
            for event in [
                json!({"kind": "turn_start", "ts_ms": ts, "turn_id": turn_id, "trigger": "user"}),
                json!({
                    "kind": "activity", "ts_ms": ts + 1, "turn_id": turn_id,
                    "type": "user_message", "text": format!("prompt {turn} {prose}"),
                    "session_id": Value::Null, "message_id": Value::Null,
                }),
                json!({
                    "kind": "activity", "ts_ms": ts + 2, "turn_id": turn_id,
                    "type": "assistant_message", "text": format!("reply {turn} {prose}"),
                }),
                json!({
                    "kind": "turn_end", "ts_ms": ts + 3,
                    "turn_id": turn_id, "status": "completed",
                }),
            ] {
                log.push_str(&event.to_string());
                log.push('\n');
            }
        }
        fs::write(&events_path, log).expect("write event log");
    }
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "seeds a few hundred MB of durable history and boots for minutes"]
fn a_loaded_daemon_boot_stays_observably_alive_past_the_old_fixed_gate() {
    // Unix socket paths cap at 104 bytes, so stay off macOS's long temp path.
    let home = PathBuf::from(format!("/tmp/ab-readiness-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home).expect("create home");

    let seeding = Instant::now();
    seed_loaded_home(&home);
    println!(
        "seeded {SESSIONS} sessions x {TURNS_PER_SESSION} turns in {:?}",
        seeding.elapsed()
    );

    let daemon = Daemon(
        Command::new(tm_exe())
            .args([
                "daemon",
                "serve",
                "--isolated",
                "--bind",
                "127.0.0.1",
                "--port",
                "0",
            ])
            .env("TM_HOME", &home)
            .env("HOME", &home)
            .env_remove("TM_SESSION")
            .env_remove("TM_TOKEN")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn tm serve"),
    );

    let started = Instant::now();
    let mut last_step: Option<u64> = None;
    let mut last_advance = Instant::now();
    let mut worst_gap = Duration::ZERO;
    let mut phases: Vec<String> = Vec::new();
    let mut serving_at = None;

    while started.elapsed() < Duration::from_secs(600) {
        if let Ok(bytes) =
            fs::read(tm_machine::paths::daemon_runtime_path_at(&home, "startup.progress").unwrap())
            && let Ok(progress) = serde_json::from_slice::<Value>(&bytes)
        {
            let step = progress.get("step").and_then(Value::as_u64);
            if step != last_step {
                worst_gap = worst_gap.max(last_advance.elapsed());
                last_advance = Instant::now();
                last_step = step;
            }
            let phase = progress
                .get("phase")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if phases.last() != Some(&phase) {
                println!("{:>6.1}s  {phase}", started.elapsed().as_secs_f64());
                phases.push(phase.clone());
            }
            if phase == "serving" {
                serving_at = Some(started.elapsed());
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    let serving_at = serving_at.expect("daemon never reached the serving phase");
    // health is the readiness the deploy gate actually asks about.
    let addr = serde_json::from_slice::<Value>(
        &fs::read(tm_machine::paths::daemon_runtime_path_at(&home, "serve.info").unwrap())
            .expect("info"),
    )
    .expect("parse serve.info")
    .get("addr")
    .and_then(Value::as_str)
    .expect("addr")
    .to_string();
    let mut healthy_at = None;
    while started.elapsed() < Duration::from_secs(600) {
        if Command::new("curl")
            .args(["-fsS", "-m", "2", &format!("http://{addr}/health")])
            .output()
            .is_ok_and(|out| out.status.success() && out.stdout.starts_with(b"ok"))
        {
            healthy_at = Some(started.elapsed());
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let healthy_at = healthy_at.expect("daemon never answered /health");
    println!(
        "serving at {serving_at:?}, healthy at {healthy_at:?}, worst progress gap {worst_gap:?}, steps {}",
        last_step.unwrap_or(0)
    );
    drop(daemon);
    let _ = fs::remove_dir_all(&home);

    assert!(
        healthy_at > OLD_FIXED_GATE,
        "this run did not contain the failure: readiness landed at {healthy_at:?}, inside the old \
         fixed {OLD_FIXED_GATE:?} gate, so it cannot show the fix does anything. Raise SESSIONS or \
         TURNS_PER_SESSION until the boot is genuinely heavier than the deadline it has to beat."
    );
    assert!(
        worst_gap * 2 < IDLE_BUDGET,
        "a healthy boot went {worst_gap:?} without publishing progress, uncomfortably close to the \
         {IDLE_BUDGET:?} silence budget the deploy gate uses; a phase of the boot is running \
         unobserved and would still get a good daemon rolled back"
    );
}
