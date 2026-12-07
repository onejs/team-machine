//! Fleet loop schedule and leases held by the federation coordinator.
//!
//! The cloud edge holds these rows while the fleet cloud is on. With the cloud
//! off (`machines.defaults.cloud_writer: false`) no machine reaches the edge,
//! so the coordinator daemon holds them in `state/fleet-loops/fleet-loop-leases.json`
//! and applies the same five transitions the edge mutators apply
//! (`gui/server/src/cloud/edge-mutators.ts`): register, claim, heartbeat,
//! started and finish. Participants reach it through their local daemon, which
//! forwards over the paired-machine credential, so the loop runner keeps one
//! implementation of eligibility, probes, retries and alerts.
//!
//! Every transition runs under one process-wide lock, which is what makes a
//! claim atomic: two machines asking for the same due run see one winner.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

static STORE_LOCK: Mutex<()> = Mutex::new(());

/// one loop row, field for field the cloud `fleet_loop` table, so the runner
/// reads it unchanged. `definition` and `last_error` stay sealed with the
/// network content key; the coordinator never opens them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct FleetLoopRow {
    pub loop_id: String,
    pub revision: String,
    pub title: String,
    pub definition: Json,
    pub enabled: bool,
    pub interval_ms: u64,
    pub retry_delay_ms: u64,
    pub timeout_ms: u64,
    pub lease_ms: u64,
    pub alert_after_failures: u64,
    pub state: String,
    pub next_run_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_owner_machine_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_expires_at_ms: Option<u64>,
    pub run_number: u64,
    pub consecutive_failures: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_started_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_finished_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_machine_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<Json>,
    pub updated_at_ms: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Registration {
    version: u8,
    loop_id: String,
    revision: String,
    title: String,
    definition: Json,
    interval_ms: u64,
    retry_delay_ms: u64,
    timeout_ms: u64,
    lease_ms: u64,
    alert_after_failures: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Claim {
    version: u8,
    loop_id: String,
    lease_token: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunUpdate {
    version: u8,
    loop_id: String,
    lease_token: String,
    run_number: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Started {
    version: u8,
    loop_id: String,
    lease_token: String,
    run_number: u64,
    task_id: String,
    session_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Succeeded,
    Failed,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Finished {
    version: u8,
    loop_id: String,
    lease_token: String,
    run_number: u64,
    outcome: Outcome,
    #[serde(default)]
    error: Option<Json>,
    #[serde(default)]
    task_id: Option<String>,
}

#[derive(Debug)]
pub(crate) enum Transition {
    Register(Registration),
    Claim(Claim),
    Heartbeat(RunUpdate),
    Started(Started),
    Finish(Finished),
}

impl Transition {
    pub(crate) fn parse(op: &str, body: &[u8]) -> Result<Self> {
        let transition = match op {
            "register" => Self::Register(serde_json::from_slice(body)?),
            "claim" => Self::Claim(serde_json::from_slice(body)?),
            "heartbeat" => Self::Heartbeat(serde_json::from_slice(body)?),
            "started" => Self::Started(serde_json::from_slice(body)?),
            "finish" => Self::Finish(serde_json::from_slice(body)?),
            other => bail!("unknown fleet loop transition `{other}`"),
        };
        let version = match &transition {
            Self::Register(value) => value.version,
            Self::Claim(value) => value.version,
            Self::Heartbeat(value) => value.version,
            Self::Started(value) => value.version,
            Self::Finish(value) => value.version,
        };
        if version != 1 {
            bail!("unsupported fleet loop transition version {version}");
        }
        Ok(transition)
    }
}

/// what the coordinator knows about the fleet when a claim arrives: whether a
/// machine is reachable, and whether a recovery session still runs there.
pub(crate) trait FleetLiveness {
    fn machine_online(&self, machine_id: &str) -> bool;
    fn session_live(&self, session_id: &str, machine_id: &str) -> bool;
}

#[derive(Default, Serialize, Deserialize)]
struct Store {
    loops: BTreeMap<String, FleetLoopRow>,
}

fn store_path() -> Result<PathBuf> {
    crate::home_layout::FLEET_LOOP_LEASES.path()
}

fn load(path: &PathBuf) -> Result<Store> {
    match std::fs::read(path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Store::default()),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

pub(crate) fn list() -> Result<Vec<FleetLoopRow>> {
    // writes replace the file by rename, so a read sees one whole store and
    // never waits behind a transition's write.
    Ok(load(&store_path()?)?.loops.into_values().collect())
}

/// apply one transition for `machine_id`. `Ok(())` matches an edge mutator
/// that returned, including a claim that found nothing to take; `Err` matches
/// one that threw (a stale lease, an offline claimant).
pub(crate) fn apply(
    machine_id: &str,
    transition: Transition,
    fleet: &dyn FleetLiveness,
) -> Result<()> {
    let _guard = STORE_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let path = store_path()?;
    let mut store = load(&path)?;
    if apply_to(
        &mut store.loops,
        machine_id,
        transition,
        fleet,
        crate::session::now_ms(),
    )? {
        let bytes = serde_json::to_vec(&store).context("serialize fleet loop leases")?;
        crate::paths::atomic_write_private(&path, &bytes)?;
    }
    Ok(())
}

/// returns whether a row changed.
fn apply_to(
    loops: &mut BTreeMap<String, FleetLoopRow>,
    machine_id: &str,
    transition: Transition,
    fleet: &dyn FleetLiveness,
    now: u64,
) -> Result<bool> {
    match transition {
        Transition::Register(registration) => {
            let existing = loops.get(&registration.loop_id);
            if existing.is_some_and(|row| row.revision == registration.revision) {
                return Ok(false);
            }
            let row = match existing {
                Some(existing) => FleetLoopRow {
                    revision: registration.revision,
                    title: registration.title,
                    definition: registration.definition,
                    interval_ms: registration.interval_ms,
                    retry_delay_ms: registration.retry_delay_ms,
                    timeout_ms: registration.timeout_ms,
                    lease_ms: registration.lease_ms,
                    alert_after_failures: registration.alert_after_failures,
                    updated_at_ms: now,
                    ..existing.clone()
                },
                None => FleetLoopRow {
                    loop_id: registration.loop_id.clone(),
                    revision: registration.revision,
                    title: registration.title,
                    definition: registration.definition,
                    enabled: true,
                    interval_ms: registration.interval_ms,
                    retry_delay_ms: registration.retry_delay_ms,
                    timeout_ms: registration.timeout_ms,
                    lease_ms: registration.lease_ms,
                    alert_after_failures: registration.alert_after_failures,
                    state: "idle".to_string(),
                    next_run_at_ms: now,
                    lease_owner_machine_id: None,
                    lease_token: None,
                    lease_expires_at_ms: None,
                    run_number: 0,
                    consecutive_failures: 0,
                    last_started_at_ms: None,
                    last_finished_at_ms: None,
                    last_machine_id: None,
                    last_session_id: None,
                    last_task_id: None,
                    last_error: None,
                    updated_at_ms: now,
                },
            };
            loops.insert(registration.loop_id, row);
            Ok(true)
        }
        Transition::Claim(claim) => {
            let Some(row) = loops.get_mut(&claim.loop_id) else {
                return Ok(false);
            };
            if !row.enabled
                || row.next_run_at_ms > now
                || row.lease_expires_at_ms.unwrap_or(0) > now
            {
                return Ok(false);
            }
            if !fleet.machine_online(machine_id) {
                bail!("fleet loop claimant does not have a live machine route");
            }
            if row.state == "running"
                && let (Some(session), Some(machine)) = (&row.last_session_id, &row.last_machine_id)
                && fleet.machine_online(machine)
                && fleet.session_live(session, machine)
            {
                return Ok(false);
            }
            row.state = "leased".to_string();
            row.lease_owner_machine_id = Some(machine_id.to_string());
            row.lease_token = Some(claim.lease_token);
            row.lease_expires_at_ms = Some(now + row.lease_ms);
            row.run_number += 1;
            row.last_started_at_ms = Some(now);
            row.last_machine_id = Some(machine_id.to_string());
            row.updated_at_ms = now;
            Ok(true)
        }
        Transition::Heartbeat(update) => {
            let row = owned_run(
                loops,
                &update.loop_id,
                &update.lease_token,
                update.run_number,
                machine_id,
            )?;
            row.lease_expires_at_ms = Some(now + row.lease_ms);
            row.updated_at_ms = now;
            Ok(true)
        }
        Transition::Started(started) => {
            let row = owned_run(
                loops,
                &started.loop_id,
                &started.lease_token,
                started.run_number,
                machine_id,
            )?;
            row.state = "running".to_string();
            row.lease_expires_at_ms = Some(now + row.lease_ms);
            row.last_task_id = Some(started.task_id);
            row.last_session_id = Some(started.session_id);
            row.updated_at_ms = now;
            Ok(true)
        }
        Transition::Finish(finished) => {
            let row = owned_run(
                loops,
                &finished.loop_id,
                &finished.lease_token,
                finished.run_number,
                machine_id,
            )?;
            let succeeded = matches!(finished.outcome, Outcome::Succeeded);
            row.state = if succeeded { "succeeded" } else { "failed" }.to_string();
            row.next_run_at_ms = now
                + if succeeded {
                    row.interval_ms
                } else {
                    row.retry_delay_ms
                };
            row.lease_owner_machine_id = None;
            row.lease_token = None;
            row.lease_expires_at_ms = None;
            row.consecutive_failures = if succeeded {
                0
            } else {
                row.consecutive_failures + 1
            };
            row.last_finished_at_ms = Some(now);
            row.last_error = finished.error;
            if let Some(task_id) = finished.task_id {
                row.last_task_id = Some(task_id);
            }
            row.updated_at_ms = now;
            Ok(true)
        }
    }
}

fn owned_run<'a>(
    loops: &'a mut BTreeMap<String, FleetLoopRow>,
    loop_id: &str,
    lease_token: &str,
    run_number: u64,
    machine_id: &str,
) -> Result<&'a mut FleetLoopRow> {
    match loops.get_mut(loop_id) {
        Some(row)
            if row.lease_owner_machine_id.as_deref() == Some(machine_id)
                && row.lease_token.as_deref() == Some(lease_token)
                && row.run_number == run_number =>
        {
            Ok(row)
        }
        _ => bail!("fleet loop lease is stale or owned by another machine"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fleet {
        online: &'static [&'static str],
        live_sessions: &'static [&'static str],
    }

    impl FleetLiveness for Fleet {
        fn machine_online(&self, machine_id: &str) -> bool {
            self.online.contains(&machine_id)
        }
        fn session_live(&self, session_id: &str, _machine_id: &str) -> bool {
            self.live_sessions.contains(&session_id)
        }
    }

    fn transition(op: &str, body: Json) -> Transition {
        Transition::parse(op, &serde_json::to_vec(&body).unwrap()).unwrap()
    }

    #[test]
    fn one_machine_owns_a_run_until_it_finishes_or_its_lease_expires() {
        let fleet = Fleet {
            online: &["a", "b"],
            live_sessions: &["recovery"],
        };
        let mut loops = BTreeMap::new();
        let register = serde_json::json!({
            "version": 1, "loop_id": "probe", "revision": "r1", "title": "Probe",
            "definition": {"sealed": true}, "interval_ms": 300_000, "retry_delay_ms": 900_000,
            "timeout_ms": 60_000, "lease_ms": 90_000, "alert_after_failures": 1,
        });
        apply_to(
            &mut loops,
            "a",
            transition("register", register.clone()),
            &fleet,
            1_000,
        )
        .unwrap();
        // a second machine registering the same revision changes nothing.
        assert!(
            !apply_to(
                &mut loops,
                "b",
                transition("register", register),
                &fleet,
                1_500
            )
            .unwrap()
        );

        let claim = |token: &str| {
            transition(
                "claim",
                serde_json::json!({"version": 1, "loop_id": "probe", "lease_token": token}),
            )
        };
        apply_to(&mut loops, "a", claim("ta"), &fleet, 2_000).unwrap();
        assert!(!apply_to(&mut loops, "b", claim("tb"), &fleet, 2_001).unwrap());
        assert_eq!(loops["probe"].lease_owner_machine_id.as_deref(), Some("a"));
        assert_eq!(loops["probe"].run_number, 1);

        let run = |token: &str, run: u64| serde_json::json!({"version": 1, "loop_id": "probe", "lease_token": token, "run_number": run});
        assert!(
            apply_to(
                &mut loops,
                "b",
                transition("heartbeat", run("tb", 1)),
                &fleet,
                2_002
            )
            .is_err()
        );

        let mut started = run("ta", 1);
        started["task_id"] = "t-1".into();
        started["session_id"] = "recovery".into();
        apply_to(
            &mut loops,
            "a",
            transition("started", started),
            &fleet,
            3_000,
        )
        .unwrap();
        // the lease lapses, but a live recovery session on an online machine keeps its run.
        assert!(!apply_to(&mut loops, "b", claim("tb"), &fleet, 200_000).unwrap());

        let mut failed = run("ta", 1);
        failed["outcome"] = "failed".into();
        apply_to(&mut loops, "a", transition("finish", failed), &fleet, 4_000).unwrap();
        let row = &loops["probe"];
        assert_eq!(
            (
                row.state.as_str(),
                row.consecutive_failures,
                row.next_run_at_ms
            ),
            ("failed", 1, 904_000)
        );
        assert_eq!(row.last_task_id.as_deref(), Some("t-1"));
        assert!(row.lease_owner_machine_id.is_none());

        // a claimant without a live route is refused once the run is due.
        let offline = Fleet {
            online: &["a"],
            live_sessions: &[],
        };
        assert!(apply_to(&mut loops, "b", claim("tb"), &offline, 904_000).is_err());
        apply_to(&mut loops, "a", claim("ta2"), &offline, 904_000).unwrap();
        assert_eq!(loops["probe"].run_number, 2);
    }
}
