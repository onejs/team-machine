use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Clocks {
    pub sustained_start_ms: Option<u64>,
    pub recovery_start_ms: Option<u64>,
    pub last_cleared_ms: Option<u64>,
    pub last_action_ms: Option<u64>,
    pub was_under_floor: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Peer {
    pub machine_id: String,
    pub label: String,
    pub online: bool,
    pub last_seen_ms: u64,
    pub cpu_idle_percent: Option<f64>,
}

#[derive(Debug, Serialize)]
pub(super) struct Candidate {
    pub root_pid: u32,
    pub root_age_secs: u64,
    pub cpu_percent: f64,
    pub deadline_bound: bool,
    pub holds_shared_lock: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct Paused {
    pub root_pid: u32,
    pub paused_at_ms: u64,
    pub cpu_percent: Option<f64>,
    pub deadline_bound: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct Jobs {
    pub paused: Vec<Paused>,
    pub candidates: Vec<Candidate>,
}

#[derive(Debug, Serialize)]
pub(super) struct Observation {
    pub observed_at_ms: u64,
    pub machine_id: String,
    pub local_idle_percent: f64,
    pub cores: u64,
    pub quiet_held: bool,
    pub builder_only: bool,
    pub paused_count: usize,
    pub clocks: Clocks,
    pub machines: Vec<Peer>,
    pub jobs: Option<Jobs>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Decision {
    Hold,
    ObserveJobs,
    Apply,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Action {
    pub root_pid: u32,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Thresholds {
    pub idle_floor_percent: f64,
    pub peer_idle_floor_percent: f64,
    pub sustained_window_seconds: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    pub thresholds: Thresholds,
    pub idle_thresholds: IdleThresholds,
    pub stop_on_resume_error: bool,
    pub decision: Decision,
    pub reason: String,
    pub clocks: Clocks,
    pub inspect_candidates: bool,
    pub resume: Vec<Action>,
    pub pause: Option<Action>,
    pub peer: Option<Peer>,
}

#[derive(Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum Request {
    Governor { include_idle_alert_settings: bool },
    FleetIdle,
}

pub(super) async fn evaluate(state: Observation) -> Result<(Observation, Plan)> {
    tokio::task::spawn_blocking(move || -> Result<_> {
        let plan: Plan = crate::policy_command::decide(
            "governor",
            &state,
            &Request::Governor {
                include_idle_alert_settings: true,
            },
        )?;
        ensure!(
            !plan.reason.trim().is_empty(),
            "governor policy omitted its reason"
        );
        match plan.decision {
            Decision::Hold | Decision::ObserveJobs => ensure!(
                plan.resume.is_empty() && plan.pause.is_none() && plan.peer.is_none(),
                "a governor hold or observation cannot include actions"
            ),
            Decision::Apply => ensure!(
                !plan.resume.is_empty() || plan.pause.is_some(),
                "governor policy has no actions to apply"
            ),
        }
        ensure!(
            plan.decision != Decision::ObserveJobs || state.jobs.is_none(),
            "governor policy requested a duplicate job observation"
        );
        if let Some(jobs) = &state.jobs {
            let mut resumed = std::collections::HashSet::new();
            ensure!(
                plan.resume.iter().all(|job| !job.reason.trim().is_empty()
                    && resumed.insert(job.root_pid)
                    && jobs
                        .paused
                        .iter()
                        .any(|paused| paused.root_pid == job.root_pid)),
                "governor policy did not identify an observed paused job"
            );
            ensure!(
                plan.pause
                    .as_ref()
                    .is_none_or(|job| !job.reason.trim().is_empty()
                        && !resumed.contains(&job.root_pid)
                        && jobs
                            .candidates
                            .iter()
                            .any(|candidate| candidate.root_pid == job.root_pid)),
                "governor policy did not identify an observed eligible job"
            );
        } else {
            ensure!(
                plan.decision != Decision::Apply,
                "governor policy needs a job observation to act"
            );
        }
        if let Some(peer) = &plan.peer {
            ensure!(
                plan.pause.is_some()
                    && state
                        .machines
                        .iter()
                        .any(|known| known.machine_id == peer.machine_id
                            && known.label == peer.label
                            && known.online
                            && known.cpu_idle_percent == peer.cpu_idle_percent),
                "governor policy did not identify an observed idle peer"
            );
        }
        Ok((state, plan))
    })
    .await
    .context("join governor policy evaluation")?
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IdleHistory {
    pub samples: Vec<(u64, f64)>,
    pub last_alert_ms: Option<u64>,
    pub mean_idle_percent: f64,
}

#[derive(Serialize)]
pub(super) struct IdleMachine {
    pub machine_id: String,
    pub label: String,
    pub online: bool,
    pub last_seen_ms: u64,
    pub sampled_at_ms: Option<u64>,
    pub cpu_idle_percent: Option<f64>,
    pub live_sessions: Option<u32>,
    pub memory_pressure_reported: bool,
    pub quiet_held: bool,
    pub excluded: bool,
}

#[derive(Serialize)]
pub(super) struct IdleObservation {
    pub observed_at_ms: u64,
    pub quota_healthy: bool,
    pub machines: Vec<IdleMachine>,
    pub history: std::collections::BTreeMap<String, IdleHistory>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IdleThresholds {
    pub idle_alert_threshold_percent: f64,
    pub idle_alert_window_seconds: u64,
    pub idle_alert_cooldown_seconds: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IdleAlert {
    pub machine_id: String,
    pub title: String,
    pub reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IdlePlan {
    pub history: std::collections::BTreeMap<String, IdleHistory>,
    pub alerts: Vec<IdleAlert>,
    pub thresholds: IdleThresholds,
}

pub(super) async fn evaluate_idle(state: IdleObservation) -> Result<IdlePlan> {
    tokio::task::spawn_blocking(move || -> Result<_> {
        let plan: IdlePlan =
            crate::policy_command::decide("fleet-idle", &state, &Request::FleetIdle)?;
        let mut hosts = std::collections::HashSet::new();
        for alert in &plan.alerts {
            ensure!(
                !alert.reason.trim().is_empty()
                    && !alert.title.trim().is_empty()
                    && hosts.insert(alert.machine_id.as_str())
                    && state.machines.iter().any(|machine| {
                        machine.machine_id == alert.machine_id && machine.online
                    }),
                "idle policy did not identify one observed machine per alert"
            );
        }
        Ok(plan)
    })
    .await
    .context("join fleet idle policy evaluation")?
}
