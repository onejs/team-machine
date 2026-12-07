use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::fleet_state::FleetState;
use crate::placement::PlacementRequest;

#[derive(Debug, Default)]
pub(crate) struct RunnerAdmission {
    observation: std::cell::OnceCell<RunnerObservation>,
    verdicts: std::cell::RefCell<BTreeMap<(String, String), RunnerAccountDecisions>>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RunnerAccountDecisions {
    denials: BTreeMap<String, String>,
    unnamed: Option<String>,
    pub(crate) scores: BTreeMap<String, f64>,
}

impl RunnerAccountDecisions {
    pub(crate) fn reason(&self, account: Option<&str>) -> Option<&str> {
        match account {
            Some(name) => self.denials.get(name).map(String::as_str),
            None => self.unnamed.as_deref(),
        }
    }

    pub(crate) fn clear_denials(&mut self) {
        self.denials.clear();
        self.unnamed = None;
    }
}

#[derive(Debug, Serialize)]
struct RunnerObservation {
    observed_at_ms: u64,
    sessions_complete: bool,
    live_sessions: BTreeMap<String, BTreeMap<String, BTreeMap<String, u32>>>,
}

impl RunnerObservation {
    fn read() -> Self {
        #[derive(Deserialize)]
        struct Session {
            id: String,
            live: bool,
            model: Option<String>,
            launch_receipt: Option<Receipt>,
            launch_account: Option<Account>,
        }

        #[derive(Deserialize)]
        struct Receipt {
            model: Option<String>,
            provider_id: Option<String>,
            account_ref: Option<String>,
        }

        #[derive(Deserialize)]
        struct Account {
            provider: String,
            name: Option<String>,
        }

        let (sessions, sessions_complete) =
            crate::fleet_state::read_live_sessions::<Session>().unwrap_or_default();
        let mut observed = Self {
            observed_at_ms: crate::session::now_ms(),
            sessions_complete,
            live_sessions: BTreeMap::new(),
        };
        let mut seen = std::collections::BTreeSet::new();
        for session in sessions.into_iter().filter(|session| session.live) {
            if !seen.insert(session.id) {
                continue;
            }
            let model = session
                .model
                .filter(|model| crate::session::is_resolved_runtime_model(Some(model)))
                .or_else(|| {
                    session
                        .launch_receipt
                        .as_ref()
                        .and_then(|receipt| receipt.model.clone())
                })
                .unwrap_or_default();
            let (provider, account) = session
                .launch_account
                .map(|account| (account.provider, account.name.unwrap_or_default()))
                .or_else(|| {
                    let receipt = session.launch_receipt?;
                    Some((receipt.provider_id?, receipt.account_ref?))
                })
                .unwrap_or_default();
            *observed
                .live_sessions
                .entry(provider)
                .or_default()
                .entry(account)
                .or_default()
                .entry(model)
                .or_default() += 1;
        }
        observed
    }
}

impl RunnerAdmission {
    pub(crate) fn decisions(
        &self,
        snapshot: &crate::config_engine::EffectiveConfigSnapshot,
        provider: &crate::accounts::AccountProvider,
        model: &str,
    ) -> Result<RunnerAccountDecisions> {
        #[derive(Serialize)]
        struct Request<'a> {
            operation: &'static str,
            provider: &'a str,
            model: &'a str,
            usage_freshness_ms: Option<u64>,
            accounts: Vec<crate::fleet_state::AccountQuota>,
        }

        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Verdicts {
            accounts: BTreeMap<String, Verdict>,
            unnamed: Verdict,
        }

        let Some(launch) = snapshot.engine.as_ref().map(|engine| &engine.value.launch) else {
            return Ok(RunnerAccountDecisions::default());
        };
        if !launch
            .runner_decide_providers
            .iter()
            .any(|name| name == provider.as_str())
        {
            return Ok(RunnerAccountDecisions::default());
        }
        let key = (provider.as_str().to_owned(), model.to_owned());
        if let Some(decisions) = self.verdicts.borrow().get(&key) {
            return Ok(decisions.clone());
        }
        let accounts = crate::accounts::cached_statuses_for_provider(snapshot, provider)
            .into_iter()
            .map(Into::into)
            .collect();
        let request = Request {
            operation: "runner",
            provider: provider.as_str(),
            model,
            usage_freshness_ms: crate::accounts::AccountConfiguration::usage_freshness_ms(snapshot),
            accounts,
        };
        let observation = self.observation.get_or_init(RunnerObservation::read);
        let result: Verdicts = crate::policy_command::decide("account", observation, &request)
            .with_context(|| format!("runner admission for {model}"))?;
        ensure!(
            result.accounts.len() == request.accounts.len()
                && request
                    .accounts
                    .iter()
                    .all(|account| result.accounts.contains_key(&account.account)),
            "runner admission must answer for each {} account",
            provider.as_str()
        );
        ensure!(
            !result.unnamed.reason.trim().is_empty()
                && result
                    .accounts
                    .values()
                    .all(|verdict| !verdict.reason.trim().is_empty()),
            "runner admission returned an empty reason for {model}"
        );
        let mut decisions = RunnerAccountDecisions {
            unnamed: (result.unnamed.decision == Decision::Deny).then_some(result.unnamed.reason),
            ..RunnerAccountDecisions::default()
        };
        for (account, verdict) in result.accounts {
            match verdict.decision {
                Decision::Deny => {
                    decisions.denials.insert(account, verdict.reason);
                }
                Decision::Prefer => {
                    ensure!(
                        verdict.score.is_finite() && verdict.score >= 0.0,
                        "runner admission returned an invalid score for {model} / {account}"
                    );
                    decisions.scores.insert(account, verdict.score);
                }
                Decision::Allow => {}
            }
        }
        self.verdicts.borrow_mut().insert(key, decisions.clone());
        Ok(decisions)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Decision {
    Allow,
    Prefer,
    Deny,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Verdict {
    pub(crate) decision: Decision,
    pub(crate) reason: String,
    #[serde(default)]
    pub(crate) score: f64,
    pub(crate) remaining_seats: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LaunchDecisions {
    machines: BTreeMap<String, BTreeMap<String, Verdict>>,
}

impl LaunchDecisions {
    pub(crate) fn evaluate(state: &FleetState, request: &PlacementRequest) -> Result<Self> {
        let result: Self = crate::policy_command::decide("placement", state, request)?;
        ensure!(
            result.machines.len() == state.machines.len(),
            "launch policy must answer once for each machine"
        );
        for machine in &state.machines {
            let shells = result
                .machines
                .get(&machine.machine_id)
                .with_context(|| format!("launch policy omitted machine {}", machine.label))?;
            ensure!(
                shells.contains_key("local")
                    && shells.len() == state.execution_targets.len() + 1
                    && state
                        .execution_targets
                        .keys()
                        .all(|target| shells.contains_key(target)),
                "launch policy must answer for local and each configured execution target on {}",
                machine.label
            );
            for (shell, verdict) in shells {
                ensure!(
                    !verdict.reason.trim().is_empty() && verdict.score.is_finite(),
                    "launch policy returned an empty reason or invalid score for {} / {shell}",
                    machine.label
                );
            }
        }
        Ok(result)
    }

    pub(crate) fn choose_shell<T>(
        &self,
        machine: &str,
        request: &PlacementRequest,
        check: impl Fn(&str) -> Result<T, String>,
    ) -> Result<(&str, &Verdict, T), String> {
        let shells = self
            .machines
            .get(machine)
            .ok_or("machine has no launch observation")?;
        let mut choices = shells
            .iter()
            .filter(|(shell, _)| {
                request.execution_target.as_ref().map_or_else(
                    // a named --machine keeps the shell on that machine
                    // unless --execution-target asks for another.
                    || {
                        shell.as_str() == "local"
                            || (request.explicit_machine.is_none()
                                && (request.unattached_worktree
                                    || (request.worktree.is_some() && !request.in_place)))
                    },
                    |selected| selected == *shell,
                )
            })
            .collect::<Vec<_>>();
        choices.sort_by(|(left_shell, left), (right_shell, right)| {
            let order = |decision| match decision {
                Decision::Prefer => 0,
                Decision::Allow => 1,
                Decision::Deny => 2,
            };
            order(left.decision)
                .cmp(&order(right.decision))
                .then_with(|| right.score.total_cmp(&left.score))
                .then_with(|| {
                    (right_shell.as_str() == "local").cmp(&(left_shell.as_str() == "local"))
                })
        });
        let mut refusal = None;
        for (shell, verdict) in choices {
            if verdict.decision == Decision::Deny {
                refusal.get_or_insert_with(|| verdict.reason.clone());
                continue;
            }
            if shell != "local" && request.requires_local_shell {
                refusal.get_or_insert_with(|| "The requested runner needs a local shell".into());
                continue;
            }
            match check(shell) {
                Ok(checked) => return Ok((shell, verdict, checked)),
                Err(reason) => {
                    refusal.get_or_insert(reason);
                }
            }
        }
        Err(refusal.unwrap_or_else(|| "requested shell is not configured".into()))
    }
}

#[derive(Debug)]
pub(crate) struct MachineLaunchRefused(String);

pub(crate) const MACHINE_ADMISSION_REFUSED: &str = "machine launch admission refused: ";

impl std::fmt::Display for MachineLaunchRefused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{MACHINE_ADMISSION_REFUSED}{}", self.0)
    }
}

impl std::error::Error for MachineLaunchRefused {}

pub(crate) fn select_local_shell(
    engine: &crate::config_engine::EngineFile,
    request: &mut crate::commands::spawn::SpawnRequest,
    role: crate::placement::LaunchRole<'_>,
) -> Result<()> {
    let machine = crate::machine::Machine::load_or_init()?;
    let policy = engine.machine_policy(machine.id(), &machine.current_label());
    let person = matches!(role, crate::placement::LaunchRole::Human);
    if policy.admission_by_role.is_empty() && person && request.is_replacement() {
        return Ok(());
    }
    let choice = crate::commands::spawn::placement_request(
        request,
        machine.id().into(),
        request.project_identity(),
    )?;
    let client = crate::commands::federated::DaemonClient::load_without_waiting()?;
    let mut state: FleetState = client.get_json("/api/machines?state=true")?;
    let local_index = state
        .machines
        .iter()
        .position(|row| row.machine_id == machine.id())
        .context("local machine is missing from the fleet observation")?;
    if choice.staffing
        && let Some(load) = state.machines[local_index].load.as_mut()
    {
        let records = crate::session::list_stored_live_records(crate::session::ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        })?;
        crate::placement::account_for_session_activity(
            load,
            records
                .iter()
                .filter(|record| crate::session::is_record_live(record)),
            state.observed_at_ms,
        );
    }
    let local = &state.machines[local_index];
    let verify = |local_execution| {
        crate::placement::verify_launch_safety_for(
            local.online,
            local.load.as_ref(),
            local.last_seen_ms,
            &policy,
            choice.requires_console_aqua,
            state.observed_at_ms,
            local_execution,
            role,
        )
    };
    let warning = if person {
        verify(
            !person
                && choice
                    .execution_target
                    .as_deref()
                    .is_none_or(|target| target == "local"),
        )
    } else {
        let verdicts = LaunchDecisions::evaluate(&state, &choice)?;
        verdicts
            .choose_shell(machine.id(), &choice, |shell| verify(shell == "local"))
            .map(|(shell, _, warning)| {
                request.execution_target = Some(shell.to_owned());
                warning
            })
    }
    .map_err(MachineLaunchRefused)
    .with_context(|| format!("launch on {}", machine.label()))?;
    if let Some(warning) = warning {
        eprintln!("warning: launch on {}: {warning}", machine.label());
    }
    Ok(())
}
