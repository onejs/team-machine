use anyhow::{Context, Result, bail};

use crate::events::{Event, SessionActionKind};
use crate::session::{RebootShutdownSnapshot, SessionKind, SessionRecord};
use crate::state::State;

pub(crate) const REBOOT_ADOPTION_ENV: &str = "TM_REBOOT_RECOVERY_BOOT_MS";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RebootAction {
    Resume,
    ReplaceIdle,
}

pub(crate) fn system_sigterm(sender: &serde_json::Value) -> bool {
    sender.get("sender_pid").and_then(serde_json::Value::as_u64) == Some(1)
        && sender.get("sender_uid").and_then(serde_json::Value::as_u64) == Some(0)
}

pub(crate) fn snapshot() -> Result<RebootShutdownSnapshot> {
    let boot = crate::startup_recovery::os_boot_time_ms().context("OS boot time unavailable")?;
    let path = crate::paths::state_dir()?.join("reboot-shutdown.json");
    let snapshot: RebootShutdownSnapshot = serde_json::from_slice(
        &std::fs::read(&path).context("no shutdown inventory for the last reboot")?,
    )
    .context("read reboot shutdown inventory")?;
    if snapshot.os_boot_ms != boot || snapshot.shutdown.shutdown_ts_ms >= boot {
        bail!("shutdown inventory does not match the last reboot");
    }
    Ok(snapshot)
}

pub(crate) fn action(
    snapshot: &RebootShutdownSnapshot,
    record: &SessionRecord,
) -> Result<RebootAction> {
    action_inner(snapshot, record, true, true)
}

pub(crate) fn recheck(
    snapshot: &RebootShutdownSnapshot,
    record: &SessionRecord,
) -> Result<RebootAction> {
    action_inner(snapshot, record, false, true)
}

pub(crate) fn recheck_adoption(
    snapshot: &RebootShutdownSnapshot,
    record: &SessionRecord,
) -> Result<RebootAction> {
    action_inner(snapshot, record, false, false)
}

pub(crate) fn awaiting_answer(
    snapshot: &RebootShutdownSnapshot,
    record: &SessionRecord,
) -> Result<bool> {
    let observed = snapshot
        .shutdown
        .alive_sessions
        .iter()
        .find(|entry| entry.id == record.id)
        .context("session has no shutdown state")?;
    let events = crate::events::read_all_required(&record.events_path)?;
    Ok(shutdown_state(observed, snapshot.shutdown.shutdown_ts_ms, &events).2)
}

fn shutdown_state(
    observed: &crate::session::ShutdownSession,
    shutdown_ts_ms: u64,
    events: &[Event],
) -> (State, u64, bool) {
    let mut state = observed.state;
    let mut since = observed.last_state_change_ms;
    let mut awaiting = observed.awaiting_answer;
    for event in events {
        if let Event::State {
            ts_ms,
            state: next,
            awaiting_answer,
            ..
        } = event
            && *ts_ms > since
            && *ts_ms <= shutdown_ts_ms
        {
            state = *next;
            since = *ts_ms;
            awaiting = *awaiting_answer;
        }
    }
    (state, since, awaiting)
}

fn action_inner(
    snapshot: &RebootShutdownSnapshot,
    record: &SessionRecord,
    check_succession: bool,
    check_liveness: bool,
) -> Result<RebootAction> {
    let shutdown = &snapshot.shutdown;
    let observed = shutdown
        .alive_sessions
        .iter()
        .find(|entry| entry.id == record.id)
        .context("session has no shutdown state")?;
    if !shutdown.alive_ids.contains(&record.id)
        || record.started_at_ms >= shutdown.shutdown_ts_ms
        || record.finished_at_ms.is_some()
        || !matches!(record.kind, SessionKind::Worker)
        || record.lifecycle_managed
    {
        bail!("session is not eligible for reboot restoration");
    }
    // a shell runs a command, and running it again would repeat its side effects
    // (`tm exec` scripts, password prompts); its caller decides whether to rerun it
    if record.harness == crate::harness::Harness::Shell {
        bail!("shell command sessions are not rerun after a reboot");
    }
    if record.agent.is_none() && record.runner.is_none() {
        bail!("session has no agent or runner to relaunch");
    }
    if check_liveness
        && (crate::session::is_record_live_fresh(record)
            || crate::session::record_session_leader_is_live(record)
            || crate::process_env::session_has_live_process(&record.id))
    {
        bail!("session is already running");
    }
    let machine = crate::machine::this_machine_id().context("machine identity unavailable")?;
    if record.machine_id.as_deref() != Some(machine.as_str()) {
        bail!("session owner is not this machine");
    }
    let desired = crate::agent_desired_state::get(&crate::pause::subject(record), &machine)?;
    if desired != crate::agent_desired_state::DesiredRuntimeState::Running {
        bail!("session is stopped or paused");
    }
    if check_succession {
        crate::succession::refuse_resume_of_superseded(record)?;
    }
    let events = crate::events::read_all_required(&record.events_path)
        .context("session history unavailable; cannot establish stop intent")?;
    let (state, state_since, _) = shutdown_state(observed, shutdown.shutdown_ts_ms, &events);
    let latest_start = events.iter().fold(record.started_at_ms, |latest, event| {
        if let Event::SessionStart { ts_ms, .. } = event {
            latest.max(*ts_ms)
        } else {
            latest
        }
    });
    if record.exit_code.is_some_and(|code| code != 143)
        && !(shutdown.shutdown_began
            && crate::session::restart_death_window_ms().is_some_and(|window_ms| {
                events.iter().any(|event| {
                    matches!(
                        event,
                        Event::Action {
                            ts_ms,
                            action: SessionActionKind::UnattributedEnd,
                            cause: crate::events::ActionCause::ExternalSignal { signal },
                            detail: Some(detail),
                            ..
                        } if signal == "SIGTERM"
                            && *ts_ms >= latest_start
                            && *ts_ms < snapshot.os_boot_ms
                            && ts_ms.abs_diff(shutdown.shutdown_ts_ms) <= window_ms
                            && detail.get("wrapper_sigterm").is_some_and(system_sigterm)
                    )
                })
            }))
    {
        bail!("session has a different exit cause");
    }
    for event in &events {
        match event {
            Event::SessionStart { ts_ms, .. } if *ts_ms >= snapshot.os_boot_ms => {
                bail!("session was started after reboot");
            }
            Event::Action {
                ts_ms,
                action,
                cause,
                ..
            } if *ts_ms >= latest_start
                && matches!(action, SessionActionKind::Stop | SessionActionKind::Finish)
                && !(*action == SessionActionKind::Stop
                    && matches!(cause, crate::events::ActionCause::Direct { reason }
                            if reason.as_deref() == Some(crate::events::ActionCause::ORIGIN_INTERNAL_STOP))) =>
            {
                bail!("session was explicitly stopped or finished");
            }
            _ => {}
        }
    }
    if matches!(state, State::Idle) {
        if state_since == 0 || state_since > shutdown.shutdown_ts_ms {
            bail!("idle time at shutdown is unavailable");
        }
        if shutdown.shutdown_ts_ms - state_since > 3_600_000 {
            return Ok(RebootAction::ReplaceIdle);
        }
    }
    Ok(RebootAction::Resume)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_inventory_respects_idle_time_and_stop_intent() {
        crate::test_env::with_temp_team_machine_home(|home| {
            let boot = 10_000_000;
            let machine = crate::machine::this_machine_id().unwrap();
            let events_path = home.join("reboot-fixture.events.jsonl");
            let log = crate::events::EventLog::create(events_path.clone()).unwrap();
            let record: SessionRecord = serde_json::from_value(serde_json::json!({
                "id": "ab-reboot-fixture", "pid": 0, "command": ["claude"],
                "cwd": "/tmp", "scope": "fixture", "harness": "claude",
                "runner": "claude", "kind": "worker", "state": "exited",
                "headless": true, "started_at_ms": boot - 7_500_000,
                "last_state_change_ms": boot - 7_000_000, "machine_id": machine,
                "socket_path": home.join("absent.sock"), "pty_log_path": home.join("absent.pty"),
                "events_path": events_path, "summary_path": home.join("absent.md"),
                "exited_at_ms": boot - 100, "exit_code": 143
            }))
            .unwrap();
            let mut snapshot = RebootShutdownSnapshot {
                os_boot_ms: boot,
                shutdown: crate::session::ShutdownSnapshot {
                    shutdown_began: false,
                    shutdown_ts_ms: boot - 1,
                    alive_ids: vec![record.id.clone()],
                    alive_sessions: vec![crate::session::ShutdownSession {
                        id: record.id.clone(),
                        state: State::Running,
                        last_state_change_ms: boot - 4_000_000,
                        awaiting_answer: false,
                    }],
                },
            };
            assert_eq!(action(&snapshot, &record).unwrap(), RebootAction::Resume);
            snapshot.shutdown.alive_sessions[0].state = State::Idle;
            assert_eq!(
                action(&snapshot, &record).unwrap(),
                RebootAction::ReplaceIdle
            );
            log.write(&Event::State {
                ts_ms: boot - 1_000,
                state: State::Idle,
                awaiting_answer: false,
                question: None,
                pending_question: None,
            })
            .unwrap();
            assert_eq!(action(&snapshot, &record).unwrap(), RebootAction::Resume);
            crate::agent_desired_state::set(
                &crate::pause::subject(&record),
                &machine,
                crate::agent_desired_state::DesiredRuntimeState::Paused,
            )
            .unwrap();
            assert!(action(&snapshot, &record).is_err());
            crate::agent_desired_state::set(
                &crate::pause::subject(&record),
                &machine,
                crate::agent_desired_state::DesiredRuntimeState::Running,
            )
            .unwrap();
            log.write(&Event::Action {
                ts_ms: boot - 500,
                action: SessionActionKind::Stop,
                actor: crate::events::ActionActor::external("test", None),
                cause: crate::events::ActionCause::Direct { reason: None },
                detail: None,
            })
            .unwrap();
            assert!(action(&snapshot, &record).is_err());
            std::fs::remove_file(&events_path).unwrap();
            assert!(action(&snapshot, &record).is_err());
            std::fs::write(&events_path, b"{\"kind\":\"action\"}\n").unwrap();
            assert!(action(&snapshot, &record).is_err());
        });
    }
}
