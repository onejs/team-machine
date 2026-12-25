use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use crate::machine::MachineLoad;

#[derive(Serialize)]
pub(crate) struct Observation<'a> {
    pub machine_id: &'a str,
    pub label: &'a str,
    pub load: Load,
}

pub(crate) fn observations(
    machines: &[crate::commands::network::MachineInfo],
) -> Vec<Observation<'_>> {
    machines
        .iter()
        .map(|machine| Observation {
            machine_id: &machine.machine_id,
            label: &machine.label,
            load: machine.load.as_ref().map(Into::into).unwrap_or_default(),
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuietRunRecord {
    pub started_ms: u64,
    pub ended_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct QuietQueueFacts {
    pub held: bool,
    pub pending: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_pending_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_ended_ms: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recent_runs: Vec<QuietRunRecord>,
    pub heavy_held: u32,
    pub local_active_sessions: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admission_timeout_ms: Option<u64>,
}

#[derive(Default, Serialize)]
pub(crate) struct Load {
    pub cores: u64,
    pub load_1m: Option<f64>,
    pub io_stalled_processes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quiet_loan_until_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quiet_queue: Option<QuietQueueFacts>,
}

impl From<&MachineLoad> for Load {
    fn from(load: &MachineLoad) -> Self {
        Self {
            cores: load.cores,
            load_1m: Some(load.load_1m),
            io_stalled_processes: load.io_stalled_processes,
            quiet_loan_until_ms: load.windows.and_then(|windows| windows.quiet_loan_until_ms),
            quiet_queue: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Allow,
    Wait,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum QuietVerdict {
    Allow,
    Wait,
    Refuse,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct QuietDecision {
    decision: QuietVerdict,
    reason: String,
    #[serde(default)]
    max_lease_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LoadPressure {
    pub value: f64,
    pub threshold: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Decision {
    decision: Verdict,
    reason: String,
    pub heavy_idle_percent: f64,
    pub(crate) narrow_idle_percent: Option<f64>,
    pub load_per_core_pressure: Option<LoadPressure>,
    quiet: Option<QuietDecision>,
    pub governor_recovery_idle_percent: Option<f64>,
    pub max_sessions: Option<u32>,
    pub maximum_io_stalled_processes: Option<u32>,
    pub maximum_load_per_core: Option<f64>,
    /// cores a heavy window reserves when neither `--cores` nor its profile names them.
    heavy_cores: Option<std::num::NonZeroU32>,
    /// a request given at least this priority starts through `decision: wait`; every other limit still holds it.
    pass_priority: Option<i32>,
    /// so does a request for at most this many cores.
    pass_cores: Option<u32>,
}

impl Default for Decision {
    fn default() -> Self {
        Self {
            decision: Verdict::Allow,
            reason: "no window policy configured".into(),
            heavy_idle_percent: 0.0,
            narrow_idle_percent: None,
            load_per_core_pressure: None,
            quiet: None,
            governor_recovery_idle_percent: None,
            max_sessions: None,
            maximum_io_stalled_processes: None,
            maximum_load_per_core: None,
            heavy_cores: None,
            pass_priority: None,
            pass_cores: None,
        }
    }
}

impl Decision {
    pub(crate) fn quiet_refusal(&self) -> Option<&str> {
        let quiet = self.quiet.as_ref()?;
        match quiet.decision {
            QuietVerdict::Refuse => Some(&quiet.reason),
            QuietVerdict::Allow | QuietVerdict::Wait => None,
        }
    }

    pub(crate) fn quiet_wait(&self) -> Option<&str> {
        let quiet = self.quiet.as_ref()?;
        match quiet.decision {
            QuietVerdict::Wait => Some(&quiet.reason),
            QuietVerdict::Allow | QuietVerdict::Refuse => None,
        }
    }

    pub(crate) fn quiet_max_lease_ms(&self) -> Option<u64> {
        self.quiet
            .as_ref()
            .and_then(|quiet| quiet.max_lease_ms)
            .filter(|&ms| ms > 0)
    }

    // a quiet request admitted once keeps that admission while it queues, so a
    // host loan that ends mid-wait does not refuse it; a scripted wait stays live.
    pub(crate) fn keep_quiet_admission(&mut self) {
        if self
            .quiet
            .as_ref()
            .is_some_and(|quiet| quiet.decision == QuietVerdict::Refuse)
        {
            self.quiet = None;
        }
    }

    pub(crate) fn idle_floor(&self, narrow: bool) -> f64 {
        if narrow {
            self.narrow_idle_percent.unwrap_or(self.heavy_idle_percent)
        } else {
            self.heavy_idle_percent
        }
    }

    /// a narrow or resource-sized probe is one bounded command and reserves one core.
    pub(crate) fn default_cores(&self, light: bool) -> u32 {
        if light {
            1
        } else {
            self.heavy_cores.map_or(1, std::num::NonZeroU32::get)
        }
    }

    pub(crate) fn wait(&self) -> Option<&str> {
        match self.decision {
            Verdict::Allow => None,
            Verdict::Wait => Some(&self.reason),
        }
    }

    pub(crate) fn wait_at(&self, priority: i32, cores: u32) -> Option<&str> {
        self.wait().filter(|_| {
            self.pass_priority.is_none_or(|pass| priority < pass)
                && self.pass_cores.is_none_or(|pass| cores > pass)
        })
    }
}

#[derive(Serialize)]
struct State<'a> {
    observed_at_ms: u64,
    machines: &'a [Observation<'a>],
}

#[derive(Clone, Copy, Default, Serialize)]
pub(crate) struct Terms<'a> {
    pub profile: Option<&'a str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub include_quiet: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub include_governor_recovery: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub include_session_limit: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub include_window_limits: bool,
}

impl Terms<'_> {
    pub(crate) fn policy_projection() -> Self {
        Self {
            include_quiet: true,
            include_session_limit: true,
            include_window_limits: true,
            ..Default::default()
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum Request<'a> {
    Window {
        #[serde(flatten)]
        terms: Terms<'a>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    machines: BTreeMap<String, Decision>,
}

pub(crate) fn evaluate(
    observed_at_ms: u64,
    machines: &[Observation<'_>],
    terms: Terms<'_>,
) -> Result<BTreeMap<String, Decision>> {
    if machines.is_empty() {
        return Ok(machines
            .iter()
            .map(|host| (host.machine_id.into(), Decision::default()))
            .collect());
    }
    let response: Response = crate::policy_command::decide(
        "window",
        &State {
            observed_at_ms,
            machines,
        },
        &Request::Window { terms },
    )?;
    ensure!(
        response.machines.len() == machines.len(),
        "window policy must answer for every observed machine"
    );
    for machine in machines {
        let Some(decision) = response.machines.get(machine.machine_id) else {
            anyhow::bail!("window policy omitted machine {}", machine.label);
        };
        ensure!(
            !decision.reason.trim().is_empty()
                && (!terms.include_quiet
                    || decision.quiet.as_ref().is_some_and(|quiet| {
                        !quiet.reason.trim().is_empty()
                            && quiet.max_lease_ms.is_none_or(|ms| ms > 0)
                    }))
                && (!terms.include_governor_recovery
                    || decision
                        .governor_recovery_idle_percent
                        .is_some_and(|idle| (0.0..=100.0).contains(&idle)))
                && (0.0..=100.0).contains(&decision.heavy_idle_percent)
                && decision
                    .narrow_idle_percent
                    .is_none_or(|idle| (0.0..=decision.heavy_idle_percent).contains(&idle))
                && decision.heavy_cores.is_none_or(|heavy| {
                    machine.load.cores == 0
                        || u64::from(heavy.get())
                            <= crate::admission::max_request_cores(
                                machine.load.cores,
                                decision.heavy_idle_percent,
                            )
                })
                && decision.load_per_core_pressure.is_none_or(|pressure| {
                    pressure.value.is_finite()
                        && pressure.threshold >= 0.0
                        && pressure.value > pressure.threshold
                }),
            "window policy returned an invalid verdict for {}",
            machine.label
        );
    }
    Ok(response.machines)
}

pub(crate) fn evaluate_local(
    machine: &crate::machine::Machine,
    observed_at_ms: u64,
    load: Load,
    terms: Terms<'_>,
) -> Result<Decision> {
    let mut decisions = evaluate(
        observed_at_ms,
        &[Observation {
            machine_id: machine.id(),
            label: machine.label(),
            load,
        }],
        terms,
    )?;
    Ok(decisions.remove(machine.id()).expect("observed machine"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_wait_survives_keep_quiet_admission() {
        let mut wait_decision: Decision = serde_json::from_value(serde_json::json!({
            "decision": "allow",
            "reason": "healthy",
            "heavy_idle_percent": 0.0,
            "quiet": {
                "decision": "wait",
                "reason": "debouncing quiet window",
                "max_lease_ms": 300000
            }
        }))
        .unwrap();
        assert!(wait_decision.quiet_refusal().is_none());
        assert_eq!(wait_decision.quiet_wait(), Some("debouncing quiet window"));
        assert_eq!(wait_decision.quiet_max_lease_ms(), Some(300_000));
        wait_decision.keep_quiet_admission();
        assert_eq!(wait_decision.quiet_wait(), Some("debouncing quiet window"));

        let mut refuse_decision: Decision = serde_json::from_value(serde_json::json!({
            "decision": "allow",
            "reason": "healthy",
            "heavy_idle_percent": 0.0,
            "quiet": {
                "decision": "refuse",
                "reason": "disabled"
            }
        }))
        .unwrap();
        assert_eq!(refuse_decision.quiet_refusal(), Some("disabled"));
        refuse_decision.keep_quiet_admission();
        assert!(refuse_decision.quiet_refusal().is_none());
    }
}
