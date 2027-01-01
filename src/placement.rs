//! Capacity placement for a new session. The coordinator supplies its cached
//! machine inventory; every candidate remains visible with an eligibility
//! reason, including offline machines that still have live sessions.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::agents::AgentCatalog;
use crate::authorization::{Actor, ActorKind};
use crate::config_engine::{
    LaunchAdmissionMode, LaunchAdmissionRule, MachinePlacement, MachinePolicy, MachinesSettings,
    OptionValue, PlacementSettings, PlacementStrategy,
};
use crate::machine::{MachineLoad, MemoryPressureLevel};

pub(crate) const MAX_LOAD_AGE_MS: u64 = 90_000;

#[derive(Clone, Copy, Default)]
pub(crate) enum LaunchRole<'a> {
    Human,
    Profile(&'a str),
    #[default]
    Default,
}

impl<'a> LaunchRole<'a> {
    pub(crate) fn for_actor(actor: &'a Actor, person: bool) -> Self {
        if person {
            Self::Human
        } else if actor.kind == ActorKind::AgentSession {
            actor
                .permission_profile
                .as_deref()
                .map_or(Self::Default, Self::Profile)
        } else {
            Self::Default
        }
    }

    pub(crate) fn rule(self, machine: &MachinePolicy) -> Option<&LaunchAdmissionRule> {
        let rules = &machine.admission_by_role;
        let matched = match self {
            Self::Human => rules.get("human").or_else(|| rules.get("owner")),
            Self::Profile(profile) => rules.get(profile).or_else(|| {
                profile
                    .strip_prefix("global:")
                    .filter(|id| !matches!(*id, "human" | "owner"))
                    .and_then(|id| rules.get(id))
            }),
            Self::Default => None,
        };
        matched.or_else(|| rules.get("default"))
    }
}

pub(crate) fn weighs_on_placement(
    record: &crate::session::SessionRecord,
    now_ms: u64,
    window_ms: u64,
) -> bool {
    use crate::state::State;
    if matches!(record.harness, crate::harness::Harness::Shell)
        || (record.headless
            && record
                .workflow_for_display()
                .is_some_and(|workflow| workflow.workflow_id == "internal:model-api"))
    {
        return false;
    }
    match record.state {
        State::Running | State::Thinking | State::ToolCall => true,
        State::Exited => false,
        State::Idle | State::LimitWedged | State::Errored => {
            window_ms > 0 && now_ms.saturating_sub(record.last_state_change_ms) <= window_ms
        }
    }
}

pub(crate) fn account_for_session_activity<'a>(
    load: &mut MachineLoad,
    records: impl IntoIterator<Item = &'a crate::session::SessionRecord>,
    now_ms: u64,
) {
    let mut live = 0u32;
    let mut active = 0u32;
    let mut new_live = 0u32;
    let mut new_active = 0u32;
    let mut remote = 0u32;
    let mut new_remote = 0u32;
    let mut exited_live = 0u32;
    let mut exited_workers = 0u32;
    let mut exited_remote = 0u32;
    let window_ms = crate::config_engine::runtime_global_engine()
        .map(|engine| engine.placement.active_window_ms)
        .unwrap_or_default();
    for record in records {
        if !crate::session::is_mirror_record_live(record) {
            // only retire slots the report could have counted. a worker that
            // both started and exited after the sample never occupied one.
            if load.sampled_at_ms.is_some_and(|sample| {
                record.started_at_ms <= sample
                    && record.exited_at_ms.unwrap_or(record.last_state_change_ms) > sample
            }) {
                exited_live = exited_live.saturating_add(1);
                let worker = matches!(record.kind, crate::session::SessionKind::Worker)
                    && record.harness != crate::harness::Harness::Shell;
                exited_workers = exited_workers.saturating_add(u32::from(worker));
                exited_remote = exited_remote
                    .saturating_add(u32::from(worker && record.execution_target.is_some()));
            }
            continue;
        }
        live = live.saturating_add(1);
        let weighs = weighs_on_placement(record, now_ms, window_ms);
        let weighs_remote = weighs && record.execution_target.is_some();
        active = active.saturating_add(u32::from(weighs));
        remote = remote.saturating_add(u32::from(weighs_remote));
        if load
            .sampled_at_ms
            .is_some_and(|sample| record.started_at_ms > sample)
        {
            new_live = new_live.saturating_add(1);
            new_active = new_active.saturating_add(u32::from(weighs));
            new_remote = new_remote.saturating_add(u32::from(weighs_remote));
        }
    }
    let sampled_live = load.live_sessions.unwrap_or(0);
    let sampled_active = load.active_sessions.unwrap_or(sampled_live);
    // the report includes older workers; add only starts it could not observe.
    // current activity also covers an older worker resuming since that report.
    load.live_sessions = Some(
        sampled_live
            .saturating_sub(exited_live)
            .saturating_add(new_live)
            .max(live),
    );
    load.active_sessions = Some(
        sampled_active
            .saturating_sub(exited_workers)
            .saturating_add(new_active)
            .max(active),
    );
    load.active_remote_sessions = Some(
        load.active_remote_sessions
            .unwrap_or(0)
            .saturating_sub(exited_remote)
            .saturating_add(new_remote)
            .max(remote),
    );
}

#[derive(Debug, Default, Clone, Deserialize, Serialize)]
pub(crate) struct PlacementRequest {
    pub cwd: String,
    /// caller-derived cross-machine project identity (root commit + path inside the repo); the caller cwd
    /// lives on another machine's disk, so the coordinator cannot derive it. absent from older callers and
    /// direct HTTP posts, which keep literal-path matching.
    #[serde(default)]
    pub project: Option<crate::projects::ProjectIdentity>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub runner: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub who: Vec<crate::launch_shorthand::LaunchSelector>,
    #[serde(default)]
    pub options: std::collections::BTreeMap<String, OptionValue>,
    #[serde(
        default,
        skip_serializing_if = "crate::model_selection::SelectionHints::is_empty"
    )]
    pub selection: crate::model_selection::SelectionHints,
    #[serde(default)]
    pub worktree: Option<String>,
    #[serde(default)]
    pub in_place: bool,
    #[serde(default)]
    pub explicit_machine: Option<String>,
    pub source_machine_id: String,
    /// explicit account selector from the spawn. absent on older callers, which keep default-pool eligibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_strategy: Option<crate::accounts::AccountRoutingStrategy>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub account_pool: Vec<String>,
    #[serde(default)]
    pub allow_signed_out_login: bool,
    /// the launch's execution target; its shell runs on that host, so the
    /// machine's remote execution limits admit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unattached_worktree: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub staffing: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replacement: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub requires_local_shell: bool,
    /// the launch drives a live Aqua console (computer.use). a Mac whose
    /// console is at the login window cannot take it.
    #[serde(default)]
    pub requires_console_aqua: bool,
    /// the launch's project runs iOS simulators (`launch.requires_simulators`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub requires_simulators: bool,
}

/// what a launch needs from the machine itself, beyond capacity.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct LaunchNeeds {
    pub console_aqua: bool,
    pub simulators: bool,
}

impl PlacementRequest {
    pub(crate) fn needs(&self) -> LaunchNeeds {
        LaunchNeeds {
            console_aqua: self.requires_console_aqua,
            simulators: self.requires_simulators,
        }
    }

    fn named_account(&self) -> Option<&str> {
        self.account
            .as_deref()
            .map(str::trim)
            .filter(|name| !matches!(*name, "" | "active" | "project"))
    }

    /// whether a local shell for this launch would disturb a measurement that another machine could
    /// avoid. a named machine, the launcher's own checkout and a replacement stay where they belong.
    pub(crate) fn yields_to_quiet(&self, load: Option<&MachineLoad>, shell: Option<&str>) -> bool {
        self.implied_machine().is_none()
            && !self.replacement
            && shell.is_none_or(|shell| shell == "local")
            && load
                .and_then(|load| load.windows.as_ref())
                .is_some_and(|windows| windows.held_for_quiet())
    }

    /// the machine this launch names, explicitly or by implication:
    /// `--in-place` shares the launching machine's own checkout, so with no
    /// `--machine` it implies the launching machine and no peer is tried.
    fn implied_machine(&self) -> Option<&str> {
        self.explicit_machine
            .as_deref()
            .or_else(|| self.in_place.then_some(self.source_machine_id.as_str()))
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CandidateInput {
    pub machine_id: String,
    pub label: String,
    pub online: bool,
    pub last_seen_ms: u64,
    pub load: Option<MachineLoad>,
    /// a checkout refusal requires a successful, current inventory read.
    pub inventory_error: Option<String>,
    pub project_paths: Vec<String>,
    pub worktree_paths: Vec<String>,
    pub git_paths: Vec<String>,
    /// Only this daemon can verify a child of a checkout root exists.
    pub cwd_confirmed: bool,
    /// this candidate's own absolute cwd for the request's project identity, from that machine's project
    /// inventory. `None` means the machine hosts no checkout of the project.
    pub mapped_cwd: Option<String>,
    pub mapped_has_git: bool,
    pub catalog: Option<AgentCatalog>,
    pub catalog_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RankedCandidate {
    pub machine_id: String,
    pub label: String,
    pub eligible: bool,
    pub score: Option<f64>,
    pub reason: String,
    /// the candidate's own absolute cwd for this spawn when eligible by project identity; the launcher
    /// sends this to the peer, never the caller's cwd.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_target: Option<String>,
    /// the preferred runner cannot launch here and its fallback group can; a
    /// host that runs the preferred one outranks a less loaded one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fallback_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_per_core: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operating_system: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PlacementDecision {
    pub chosen_machine_id: Option<String>,
    pub candidates: Vec<RankedCandidate>,
}

impl RankedCandidate {
    pub fn matches(&self, reference: &str) -> bool {
        self.machine_id == reference || self.label.eq_ignore_ascii_case(reference)
    }
}

impl PlacementDecision {
    pub fn next_after(&self, machine_id: &str) -> Option<&RankedCandidate> {
        self.candidates
            .iter()
            .find(|candidate| candidate.eligible && candidate.machine_id != machine_id)
    }
}

/// the machine a spawn launches on. an explicit child-spawn machine is honored only while ranking
/// still finds it eligible, so a lead's choice cannot escape the idle floor and session cap that
/// automatic placement enforces; otherwise the decision's best-ranked peer wins. `Err` lists every
/// candidate's refusal reason.
pub(crate) fn pick_machine(
    explicit: Option<&str>,
    decision: &PlacementDecision,
) -> Result<String, String> {
    // a label names the machine as well as its id does; return the id, since
    // everything after placement compares machine ids.
    if let Some(requested) = explicit {
        // an explicit machine is a requirement (a device, a checkout, a
        // capture host): refuse with the reason rather than launch elsewhere.
        let Some(named) = decision
            .candidates
            .iter()
            .find(|candidate| candidate.matches(requested))
        else {
            return Err(format!("no machine named `{requested}`"));
        };
        if named.eligible {
            return Ok(named.machine_id.clone());
        }
        let best = decision.chosen_machine_id.as_deref().and_then(|chosen| {
            decision
                .candidates
                .iter()
                .find(|candidate| candidate.machine_id == chosen)
        });
        return Err(match best {
            Some(best) => format!(
                "{}: {}; the best eligible machine is {}",
                named.label, named.reason, best.label
            ),
            None => format!("{}: {}; no machine is eligible", named.label, named.reason),
        });
    }
    decision.chosen_machine_id.clone().ok_or_else(|| {
        decision
            .candidates
            .iter()
            .map(|candidate| format!("{}: {}", candidate.label, candidate.reason))
            .collect::<Vec<_>>()
            .join("; ")
    })
}

pub(crate) fn rank_for_person(
    request: &PlacementRequest,
    engine: &crate::config_engine::EngineFile,
    candidates: Vec<CandidateInput>,
    now_ms: u64,
) -> PlacementDecision {
    rank_candidates(
        request,
        &engine.placement,
        &engine.machine_pools,
        &engine.machines,
        candidates,
        |candidate| {
            let machine = engine.machine_policy(&candidate.machine_id, &candidate.label);
            if let Some(reason) = placement_refusal(&machine, candidate, request.implied_machine())
            {
                return (request.execution_target.clone(), Err(reason));
            }
            let result = verify_launch_safety_for(
                candidate.online,
                candidate.load.as_ref(),
                candidate.last_seen_ms,
                &machine,
                request.needs(),
                now_ms,
                false,
                LaunchRole::Human,
            )
            .and_then(|warning| {
                check_checkout_and_runner(candidate, request)?;
                let free = candidate.load.as_ref().and_then(|load| {
                    valid_cpu_idle(load).map(|idle| crate::admission::free_cores(load, idle))
                });
                Ok((
                    free.unwrap_or(0.0),
                    warning.unwrap_or_else(|| "human launch".into()),
                ))
            });
            (request.execution_target.clone(), result)
        },
    )
}

fn rank_candidates(
    request: &PlacementRequest,
    policy: &PlacementSettings,
    pools: &MachinesSettings,
    machines: &MachinesSettings,
    candidates: Vec<CandidateInput>,
    evaluate: impl Fn(&CandidateInput) -> (Option<String>, Result<(f64, String), String>),
) -> PlacementDecision {
    // an in-place launch with no --machine implies the launching machine:
    // peers are not candidates at all, so their catalogs, load and policies
    // cannot fail a launch that never meant to leave.
    let mut candidates = candidates;
    if request.in_place && request.explicit_machine.is_none() {
        candidates.retain(|candidate| candidate.machine_id == request.source_machine_id);
    }
    let source_routes = candidates
        .iter()
        .find(|candidate| candidate.machine_id == request.source_machine_id)
        .and_then(|source| source.load.as_ref()?.routes.clone());
    let mut ranked: Vec<_> = candidates
        .into_iter()
        .map(|candidate| {
            let (execution_target, evaluated) =
                match route_refusal(request, source_routes.as_ref(), &candidate) {
                    Some(reason) => (None, Err(reason)),
                    None => evaluate(&candidate),
                };
            let (score, reason) = match evaluated {
                Ok((score, reason)) => (Some(score), reason),
                Err(reason) => (None, reason),
            };
            let eligible = score.is_some();
            // an eligible candidate reached by project identity reports the peer's own absolute cwd, so the
            // launcher never sends the caller's path across homes.
            let target_cwd = eligible.then_some(candidate.mapped_cwd).flatten();
            let last_resort = is_last_resort_with_pools(
                policy,
                pools,
                machines,
                &candidate.machine_id,
                &candidate.label,
            );
            let reason = if eligible && last_resort {
                format!("{reason} (last resort)")
            } else {
                reason
            };
            // a preference, never a refusal: with no other machine left the launch still runs here.
            let yields = eligible
                && request.yields_to_quiet(candidate.load.as_ref(), execution_target.as_deref());
            let reason = if yields {
                format!("{reason} (after others: a quiet measurement is running or next)")
            } else {
                reason
            };
            let fallback_only =
                eligible && only_fallback_launchable(candidate.catalog.as_ref(), request);
            let load_per_core = candidate
                .load
                .as_ref()
                .filter(|load| load.cores > 0)
                .map(|load| load.load_1m / load.cores as f64);
            (
                (yields, last_resort),
                RankedCandidate {
                    machine_id: candidate.machine_id,
                    label: candidate.label,
                    eligible,
                    score,
                    reason,
                    target_cwd,
                    execution_target,
                    fallback_only,
                    load_per_core,
                    operating_system: candidate.load.and_then(|load| load.operating_system),
                },
            )
        })
        .collect();
    ranked.sort_by(|(left_last, left), (right_last, right)| {
        right
            .eligible
            .cmp(&left.eligible)
            .then_with(|| left_last.cmp(right_last))
            .then_with(|| left.fallback_only.cmp(&right.fallback_only))
            .then_with(|| {
                right
                    .score
                    .unwrap_or(f64::NEG_INFINITY)
                    .total_cmp(&left.score.unwrap_or(f64::NEG_INFINITY))
            })
            .then_with(|| left.machine_id.cmp(&right.machine_id))
    });
    let candidates: Vec<_> = ranked.into_iter().map(|(_, candidate)| candidate).collect();
    let chosen_machine_id = candidates
        .iter()
        .find(|candidate| candidate.eligible)
        .map(|candidate| candidate.machine_id.clone());
    PlacementDecision {
        chosen_machine_id,
        candidates,
    }
}

pub(crate) fn rank_decided(
    request: &PlacementRequest,
    engine: &crate::config_engine::EngineFile,
    state: &crate::fleet_state::FleetState,
    candidates: Vec<CandidateInput>,
    role: LaunchRole<'_>,
) -> anyhow::Result<PlacementDecision> {
    use crate::launch_policy::LaunchDecisions;
    let verdicts = LaunchDecisions::evaluate(state, request)?;
    let policy = &engine.placement;
    let pools = &engine.machine_pools;
    let machines = &engine.machines;
    Ok(rank_candidates(
        request,
        policy,
        pools,
        machines,
        candidates,
        |candidate| {
            if policy.strategy == PlacementStrategy::Local
                && candidate.machine_id != request.source_machine_id
            {
                return (None, Err("placement strategy is local".into()));
            }
            let machine = engine.machine_policy(&candidate.machine_id, &candidate.label);
            if let Some(reason) = placement_refusal(&machine, candidate, request.implied_machine())
            {
                return (None, Err(reason));
            }
            let chosen = verdicts.choose_shell(&candidate.machine_id, request, |shell| {
                let warning = verify_launch_safety_for(
                    candidate.online,
                    candidate.load.as_ref(),
                    candidate.last_seen_ms,
                    &machine,
                    request.needs(),
                    state.observed_at_ms,
                    shell == "local",
                    role,
                )?;
                let mut requested = request.clone();
                requested.execution_target = (shell != "local").then(|| shell.to_string());
                check_checkout_and_runner(candidate, &requested)?;
                Ok(warning)
            });
            match chosen {
                Ok((shell, verdict, warning)) => (
                    Some(shell.to_string()),
                    Ok((
                        verdict.score,
                        warning.unwrap_or_else(|| verdict.reason.clone()),
                    )),
                ),
                Err(reason) => (None, Err(reason)),
            }
        },
    ))
}

/// the refusal when the requesting machine provably cannot reach `candidate`: a machine online to the
/// coordinator can be unreachable from its caller (a stopped tailnet leaves only the LAN socket), which
/// would strand the caller's follow-up reads, builds and attaches. unknown routes and an explicit
/// `--machine` are never refused here.
fn route_refusal(
    request: &PlacementRequest,
    source: Option<&crate::machine::RouteReport>,
    candidate: &CandidateInput,
) -> Option<String> {
    if request.explicit_machine.is_some() || candidate.machine_id == request.source_machine_id {
        return None;
    }
    let target = candidate.load.as_ref()?.routes.as_ref()?;
    crate::machine::RouteReport::route_loss(source?, target)
}

fn check_checkout_and_runner(
    candidate: &CandidateInput,
    request: &PlacementRequest,
) -> Result<(), String> {
    let only_here = request
        .project
        .as_ref()
        .is_some_and(|identity| identity.from_worktree)
        && (request.worktree.is_none() || request.in_place);
    let here = candidate.machine_id == request.source_machine_id;
    if let Some(error) = &candidate.inventory_error {
        return Err(error.clone());
    }
    if let Some(load) = &candidate.load {
        let cwd = candidate.mapped_cwd.as_deref().unwrap_or(&request.cwd);
        if let Some(reason) =
            crate::storage_admission::cwd_refusal(&load.stalled_volumes, Path::new(cwd))
        {
            return Err(reason);
        }
    }
    // with a project identity the coordinator already mapped the caller cwd
    // onto each candidate's own checkout. older callers use literal paths.
    if let Some(identity) = request.project.as_ref() {
        let mapped = candidate.mapped_cwd.as_deref().ok_or_else(|| {
            format!(
                "no checkout of the project (root {}) on {} (if history changed, update projects.trusted in fleet/30-runtime.yaml)",
                short_root(&identity.root_commit),
                candidate.label
            )
        })?;
        if only_here && !here {
            return Err(format!(
                "cwd is a worktree on the launching machine; {} has only the primary checkout",
                candidate.label
            ));
        }
        if request.worktree.is_some() && !request.in_place && !candidate.mapped_has_git {
            return Err(format!(
                "cannot create worktree for the project at {mapped}"
            ));
        }
    } else {
        let cwd = Path::new(&request.cwd);
        let matches_checkout = |path: &String| {
            cwd == Path::new(path) || (candidate.cwd_confirmed && cwd.starts_with(path))
        };
        let on_project = candidate.project_paths.iter().any(matches_checkout);
        let on_worktree = candidate.worktree_paths.iter().any(matches_checkout);
        // a named machine checks the directory itself at launch; only a new worktree needs a checkout.
        let target_decides =
            request.explicit_machine.is_some() && (request.worktree.is_none() || request.in_place);
        if !on_project && !on_worktree && !target_decides {
            return Err(format!("no checkout at {}", request.cwd));
        }
        if request.worktree.is_some()
            && !request.in_place
            && !candidate.git_paths.iter().any(matches_checkout)
        {
            return Err(format!("cannot create worktree from {}", request.cwd));
        }
    }

    eligible_runner(
        candidate.catalog.as_ref(),
        candidate.catalog_error.as_deref(),
        request,
    )
}

pub(crate) fn machine_floors(
    machine: &crate::config_engine::MachinePolicy,
    kind: &'static str,
) -> crate::admission::Floors {
    crate::admission::Floors {
        kind,
        idle_percent: 0.0,
        free_disk_gib: machine.minimum_free_disk_gib,
        home_free_disk_gib: machine.minimum_home_free_disk_gib,
        max_external_disk_used_percent: machine.maximum_external_disk_used_percent,
        available_memory_mib: machine.minimum_available_memory_mib,
        whole_host_idle_percent: machine.whole_host_idle_percent,
    }
}

fn placement_refusal(
    machine: &crate::config_engine::MachinePolicy,
    candidate: &CandidateInput,
    explicit_machine: Option<&str>,
) -> Option<String> {
    match machine.placement {
        MachinePlacement::Excluded => Some("excluded by machine policy".into()),
        MachinePlacement::Explicit
            if !explicit_machine.is_some_and(|name| {
                name == candidate.machine_id || name.eq_ignore_ascii_case(&candidate.label)
            }) =>
        {
            Some("machine policy requires --machine".into())
        }
        _ => None,
    }
}

fn quiet_refusal(load: &MachineLoad, now_ms: u64) -> Option<String> {
    // no report is unknown. legacy holds without grant timestamps keep the
    // generic reason; only a proven overlong hold reports a defect.
    let windows = load.windows.as_ref().filter(|windows| windows.quiet)?;
    if let Some(defect) = windows.quiet_defect_at(now_ms) {
        return Some(defect);
    }
    Some("a quiet measurement window is running".into())
}

pub(crate) fn verify_launch_safety(
    online: bool,
    load: Option<&MachineLoad>,
    last_seen_ms: u64,
    policy: &crate::config_engine::MachinePolicy,
    needs: LaunchNeeds,
    now_ms: u64,
) -> Result<(), String> {
    verify_launch_safety_for(
        online,
        load,
        last_seen_ms,
        policy,
        needs,
        now_ms,
        true,
        LaunchRole::Default,
    )
    .map(|_| ())
}

pub(crate) fn valid_cpu_idle(load: &MachineLoad) -> Option<f64> {
    load.cpu_idle_percent
        .filter(|idle| (0.0..=100.0).contains(idle) && load.cores > 0)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn verify_launch_safety_for(
    online: bool,
    load: Option<&MachineLoad>,
    last_seen_ms: u64,
    policy: &crate::config_engine::MachinePolicy,
    needs: LaunchNeeds,
    now_ms: u64,
    local_execution: bool,
    role: LaunchRole<'_>,
) -> Result<Option<String>, String> {
    use LaunchAdmissionMode::{Allow, Deny, Warn};

    if !online {
        return Err("offline".into());
    }
    let rule = role.rule(policy);
    let mode = rule.map_or(Deny, |rule| rule.mode);
    let unavailable = |reason: String| match mode {
        Deny => Err(reason),
        Warn => Ok(Some(reason)),
        Allow => Ok(None),
    };
    let Some(load) = load else {
        return unavailable("load sample is missing".into());
    };
    if now_ms.saturating_sub(load.sampled_at_ms.unwrap_or(last_seen_ms)) > MAX_LOAD_AGE_MS {
        return unavailable(format!(
            "load sample is stale (older than {}s)",
            MAX_LOAD_AGE_MS / 1000
        ));
    }
    if policy.storage_fallback_root.is_none() && !load.stalled_volumes.is_empty() {
        return Err("external storage is stalled (docs/removable-volume-access.md)".into());
    }
    if let Some(reason) = local_execution
        .then(|| quiet_refusal(load, now_ms))
        .flatten()
        .or_else(|| console_aqua_refusal(needs.console_aqua, load.console_aqua))
        .or_else(|| {
            (needs.simulators && policy.simulators == Some(0))
                .then(|| "the project needs iOS simulators and this machine runs none".into())
        })
    {
        return Err(reason);
    }
    let base = machine_floors(policy, "placement");
    let idle = valid_cpu_idle(load);
    let reading = crate::admission::Reading {
        cpu_idle_percent: idle,
        ..crate::admission::Reading::of(load)
    };
    let hard = crate::admission::Floors {
        idle_percent: rule
            .and_then(|rule| rule.minimum_cpu_idle_percent)
            .unwrap_or(base.idle_percent),
        free_disk_gib: rule.and_then(|rule| rule.minimum_free_disk_gib).unwrap_or(
            if mode == Deny {
                base.free_disk_gib
            } else {
                0.0
            },
        ),
        home_free_disk_gib: rule
            .and_then(|rule| rule.minimum_home_free_disk_gib)
            .filter(|_| mode == Deny || reading.home_free_disk_gib.is_some())
            .unwrap_or(if mode == Deny {
                base.home_free_disk_gib
            } else {
                0.0
            }),
        max_external_disk_used_percent: if mode == Deny {
            base.max_external_disk_used_percent
        } else {
            0.0
        },
        available_memory_mib: if mode == Deny {
            base.available_memory_mib
        } else {
            0
        },
        ..base
    };
    let max_pressure = rule
        .and_then(|rule| rule.max_memory_pressure)
        .unwrap_or(if mode == Deny {
            MemoryPressureLevel::Warning
        } else {
            MemoryPressureLevel::Critical
        });
    if let Some(reason) = crate::admission::blocker_with_pressure(reading, hard, max_pressure) {
        return Err(reason);
    }
    if idle.is_none() {
        return unavailable(if load.cpu_idle_percent.is_none() {
            "CPU idle sample is missing".into()
        } else {
            "CPU idle sample is invalid".into()
        });
    }
    Ok((mode == Warn)
        .then(|| crate::admission::blocker(reading, base))
        .flatten())
}

pub(crate) fn console_aqua_refusal(requires: bool, aqua: Option<bool>) -> Option<String> {
    (requires && aqua == Some(false))
        .then(|| "console has no live Aqua session; restoring it needs a console login".into())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn capacity_score_with_pools(
    candidate: &CandidateInput,
    policy: &PlacementSettings,
    pools: &MachinesSettings,
    machines: &MachinesSettings,
    now_ms: u64,
    source_machine_id: &str,
    explicit_machine: Option<&str>,
    needs: LaunchNeeds,
) -> Result<(f64, String), String> {
    capacity_score_with_pools_for(
        candidate,
        policy,
        pools,
        machines,
        now_ms,
        source_machine_id,
        explicit_machine,
        needs,
        true,
        LaunchRole::Default,
    )
}

#[allow(clippy::too_many_arguments)]
fn capacity_score_with_pools_for(
    candidate: &CandidateInput,
    policy: &PlacementSettings,
    pools: &MachinesSettings,
    machines: &MachinesSettings,
    now_ms: u64,
    source_machine_id: &str,
    explicit_machine: Option<&str>,
    needs: LaunchNeeds,
    local_execution: bool,
    role: LaunchRole<'_>,
) -> Result<(f64, String), String> {
    if !candidate.online {
        return Err("offline".into());
    }
    let machine = crate::config_engine::machine_policy_with_pools(
        policy,
        pools,
        machines,
        &candidate.machine_id,
        &candidate.label,
    );
    if let Some(reason) = placement_refusal(&machine, candidate, explicit_machine) {
        return Err(reason);
    }
    if policy.strategy == PlacementStrategy::Local && candidate.machine_id != source_machine_id {
        return Err("placement strategy is local".into());
    }
    let warning = verify_launch_safety_for(
        candidate.online,
        candidate.load.as_ref(),
        candidate.last_seen_ms,
        &machine,
        needs,
        now_ms,
        local_execution,
        role,
    )?;
    let Some((load, idle)) = candidate
        .load
        .as_ref()
        .and_then(|load| valid_cpu_idle(load).map(|idle| (load, idle)))
    else {
        return Ok((
            0.0,
            warning.unwrap_or_else(|| "eligible: load unavailable".into()),
        ));
    };
    let reading = crate::admission::Reading::of(load);
    let free_disk_gib = reading.free_disk_gib;
    let sessions = load.live_sessions.unwrap_or(0);
    let active = load.active_sessions.unwrap_or(sessions);
    let memory_warning = matches!(load.memory_pressure, Some(MemoryPressureLevel::Warning));
    let excess_load = if load.load_1m.is_finite() {
        (load.load_1m - load.cores as f64).max(0.0)
    } else {
        0.0
    };
    let score = crate::admission::free_cores(load, idle);
    let disk = free_disk_gib
        .map(|free| format!(", {free:.0} GiB free"))
        .unwrap_or_default();
    let home_disk = reading
        .home_free_disk_gib
        .map(|free| format!(", {free:.0} GiB HOME free"))
        .unwrap_or_default();
    let memory = if memory_warning {
        ", memory pressure warning"
    } else {
        ""
    };
    let queued = if excess_load > 0.0 {
        format!(", load {:.0} on {} cores", load.load_1m, load.cores)
    } else {
        String::new()
    };
    Ok((
        score,
        warning.unwrap_or_else(|| format!(
            "eligible: {idle:.1}% CPU idle, {} cores, {sessions} live sessions ({active} active){disk}{home_disk}{memory}{queued}",
            load.cores,
        )),
    ))
}

pub(crate) fn is_last_resort_with_pools(
    policy: &PlacementSettings,
    pools: &MachinesSettings,
    machines: &MachinesSettings,
    machine_id: &str,
    label: &str,
) -> bool {
    crate::config_engine::machine_policy_with_pools(policy, pools, machines, machine_id, label)
        .placement
        == MachinePlacement::LastResort
}

fn short_root(root_commit: &str) -> &str {
    root_commit.get(..12).unwrap_or(root_commit)
}

fn eligible_runner(
    catalog: Option<&AgentCatalog>,
    catalog_error: Option<&str>,
    request: &PlacementRequest,
) -> Result<(), String> {
    if request.who.is_empty()
        && request.agent.is_none()
        && request.runner.is_none()
        && request.group.is_none()
    {
        return Ok(());
    }
    let catalog = match (catalog, catalog_error) {
        (Some(cat), _) => cat,
        (None, Some(err)) => return Err(err.to_string()),
        (None, None) => return Err("agent/runner catalog is missing".to_string()),
    };
    if !request.who.is_empty() {
        let mut refusals = Vec::new();
        for selector in &request.who {
            match eligible_selector(catalog, selector, request, &mut Vec::new()) {
                Ok(()) => return Ok(()),
                Err(refusal) => refusals.push(refusal),
            }
        }
        return Err(format!(
            "no available launch choice: {}",
            refusals.join("; ")
        ));
    }
    if let Some(agent_id) = request.agent.as_deref() {
        let agent = catalog
            .agents
            .iter()
            .find(|agent| agent.id == agent_id || agent.name == agent_id)
            .ok_or_else(|| format!("profile `{agent_id}` is missing"))?;
        let runner = request
            .runner
            .as_deref()
            .or(agent.default_runner.as_deref())
            .ok_or_else(|| format!("profile `{agent_id}` has no available runner"))?;
        return eligible_catalog_runner(catalog, runner, request);
    }
    if let Some(runner) = request.runner.as_deref() {
        let preferred = eligible_catalog_runner(catalog, runner, request);
        if preferred.is_ok() || request.group.is_none() {
            return preferred;
        }
    }
    let group_id = request.group.as_deref().expect("checked above");
    eligible_group(catalog, group_id, request, &mut Vec::new())
}

fn eligible_selector(
    catalog: &AgentCatalog,
    selector: &crate::launch_shorthand::LaunchSelector,
    request: &PlacementRequest,
    path: &mut Vec<String>,
) -> Result<(), String> {
    use crate::launch_shorthand::LaunchChoice;
    let choice = selector
        .resolve_with(
            |spec| resolve_catalog_runner_spec(catalog, spec),
            |reference| {
                catalog
                    .agents
                    .iter()
                    .any(|agent| agent.id == reference || agent.name == reference)
            },
        )
        .map_err(|error| error.to_string())?;
    match choice {
        LaunchChoice::Runner(runner) => eligible_catalog_runner(catalog, runner, request),
        LaunchChoice::Group(group) => eligible_group(catalog, group, request, path),
        LaunchChoice::Agent(reference) => {
            let agent = catalog
                .agents
                .iter()
                .find(|agent| agent.id == reference || agent.name == reference)
                .ok_or_else(|| format!("profile `{reference}` is missing"))?;
            let mut refusals = Vec::new();
            for runner in &agent.runners {
                match eligible_catalog_runner(catalog, runner, request) {
                    Ok(()) => return Ok(()),
                    Err(reason) => refusals.push(reason),
                }
            }
            Err(format!(
                "profile `{reference}` has no available runner: {}",
                refusals.join("; ")
            ))
        }
    }
}

fn eligible_group(
    catalog: &AgentCatalog,
    group_id: &str,
    request: &PlacementRequest,
    path: &mut Vec<String>,
) -> Result<(), String> {
    if path.iter().any(|group| group == group_id) {
        return Err(format!(
            "cyclic runner groups: {} -> {group_id}",
            path.join(" -> ")
        ));
    }
    let group = catalog.groups.iter().find(|group| group.id == group_id)
        .ok_or_else(|| format!("runner group `{group_id}` is missing from the engine configuration (engine.yaml and engine.d/*.yaml)"))?;
    path.push(group_id.to_string());
    let mut refusals = Vec::new();
    for member in &group.runners {
        let result = member
            .parse::<crate::launch_shorthand::LaunchSelector>()
            .map_err(|error| error.to_string())
            .and_then(|selector| eligible_selector(catalog, &selector, request, path));
        match result {
            Ok(()) => {
                path.pop();
                return Ok(());
            }
            Err(reason) => refusals.push(reason),
        }
    }
    path.pop();
    Err(format!(
        "runner group `{group_id}` has no available runner: {}",
        refusals.join("; ")
    ))
}

/// a preferred runner with a fallback group, where only the group can launch.
fn only_fallback_launchable(catalog: Option<&AgentCatalog>, request: &PlacementRequest) -> bool {
    request.agent.is_none()
        && request.group.is_some()
        && catalog
            .zip(request.runner.as_deref())
            .is_some_and(|(catalog, runner)| {
                eligible_catalog_runner(catalog, runner, request).is_err()
            })
}

fn eligible_catalog_runner(
    catalog: &AgentCatalog,
    requested: &str,
    request: &PlacementRequest,
) -> Result<(), String> {
    let (runner, mut options) = catalog_runner(catalog, requested)?;
    if let Some(refusal) = machine_account_mismatch(runner, request) {
        return Err(refusal);
    }
    if !request.allow_signed_out_login
        && !request.account_strategy.unwrap_or_default().is_automatic()
        && let Some(account) = request.named_account()
        && request
            .account_pool
            .iter()
            .all(|name| name.trim() == account)
        && let Some(reason) = runner
            .account_provider
            .as_ref()
            .and_then(|provider| catalog.provider_account_refusals.get(provider))
            .and_then(|accounts| accounts.get(account))
    {
        return Err(reason.clone());
    }
    options.extend(request.options.clone());
    for (id, value) in &mut options {
        let schema = runner
            .options
            .get(id)
            .ok_or_else(|| format!("runner `{requested}` does not expose option `{id}`"))?;
        let resolved = match value {
            OptionValue::String(raw) => crate::config_engine::resolve_enum_value(schema, raw)
                .unwrap_or_else(|| value.clone()),
            _ => value.clone(),
        };
        if !crate::config_engine::option_accepts(schema, &resolved) {
            return Err(format!(
                "runner `{requested}` does not accept option `{id}` value `{value}`"
            ));
        }
        *value = resolved;
    }
    let model = options
        .get("model")
        .or_else(|| runner.defaults.get("model"));
    if (request.group.is_some() || !request.who.is_empty())
        && let Some(reason) = request
            .selection
            .model_refusal(runner.options.get("model").and_then(|schema| {
                schema
                    .values
                    .iter()
                    .find(|choice| Some(&choice.value) == model)
            }))
    {
        return Err(format!("runner `{requested}` is {reason}"));
    }
    let model_availability = match model {
        Some(OptionValue::String(model)) => catalog
            .runner_model_availability
            .get(&runner.id)
            .and_then(|models| models.get(model)),
        _ => None,
    };
    let refusal = if request.allow_signed_out_login {
        runner.unavailable_reason.as_ref()
    } else {
        let runner_refusal = runner
            .unavailable_reason
            .as_ref()
            .or(runner.agent_refusal.as_ref());
        model_availability.map_or(runner_refusal, Option::as_ref)
    };
    if let Some(reason) = refusal {
        if !(request_overrides_default_account_routing(request)
            && crate::accounts::is_automatic_routing_refusal(reason))
        {
            return Err(reason.clone());
        }
    } else if model_availability.is_none() && !runner.available {
        return Err(format!("runner `{requested}` is unavailable"));
    }
    Ok(())
}

/// one group runner's launchability on this machine for the login audit: placement's per-runner
/// verdict plus the harness binary check on the resolved base runner. a group names shorthand specs
/// (`grok-medium`), so the spec resolves to its base runner first.
pub(crate) fn audit_runner_refusal(
    catalog: &crate::agents::AgentCatalog,
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
    cwd: &str,
    spec: &str,
) -> Option<String> {
    let request = PlacementRequest {
        cwd: cwd.to_string(),
        ..Default::default()
    };
    if let Err(reason) = eligible_catalog_runner(catalog, spec, &request) {
        return Some(reason);
    }
    let (base, options) = catalog_runner(catalog, spec).ok()?;
    crate::agents::runner_binary_refusal(snapshot, base.id.as_str(), spec, &options)
}

/// a named account or pool this machine's account policy does not offer. the catalog's `account_ids`
/// already drop refused accounts, so a pick outside them would only be refused on arrival, after
/// placement committed to the machine.
fn machine_account_mismatch(
    runner: &crate::config_engine::PublicRunner,
    request: &PlacementRequest,
) -> Option<String> {
    let provider = runner.account_provider.as_deref()?;
    let offered = |name: &str| runner.account_ids.iter().any(|id| id == name);
    if let Some(name) = request.named_account()
        && !offered(name)
    {
        return Some(format!("does not offer {provider} account `{name}`"));
    }
    if !request.account_pool.is_empty() && !request.account_pool.iter().any(|name| offered(name)) {
        return Some(format!(
            "offers none of {provider} accounts {}",
            request.account_pool.join(", ")
        ));
    }
    None
}

/// `active` and `project` name the default pointer. a real account name, a pinning strategy, or a
/// non-empty pool is the caller's own routing; a rotating strategy over the default pool skips the
/// same paused accounts the catalog already refused, so alone it changes nothing.
fn request_overrides_default_account_routing(request: &PlacementRequest) -> bool {
    use crate::accounts::AccountRoutingStrategy;
    let pinning = matches!(
        request.account_strategy,
        Some(AccountRoutingStrategy::Fixed | AccountRoutingStrategy::Manual)
    );
    request.named_account().is_some() || pinning || !request.account_pool.is_empty()
}

fn catalog_runner<'a>(
    catalog: &'a AgentCatalog,
    spec: &str,
) -> Result<
    (
        &'a crate::config_engine::PublicRunner,
        std::collections::BTreeMap<String, OptionValue>,
    ),
    String,
> {
    let parsed = resolve_catalog_runner_spec(catalog, spec)
        .map_err(|_| format!("runner `{spec}` is missing"))?;
    let runner = parsed
        .runner
        .as_deref()
        .and_then(|id| {
            catalog
                .runners
                .runners
                .iter()
                .find(|runner| runner.id == id)
        })
        .ok_or_else(|| format!("runner `{spec}` is missing"))?;
    Ok((runner, parsed.options))
}

fn resolve_catalog_runner_spec(
    catalog: &AgentCatalog,
    spec: &str,
) -> anyhow::Result<crate::launch_shorthand::ParsedRunnerSpec> {
    crate::launch_shorthand::resolve_runner_spec_lookup(
        spec,
        |id| catalog.runners.runners.iter().any(|runner| runner.id == id),
        |id| catalog.groups.iter().any(|group| group.id == id),
        &crate::launch_shorthand::ModelCatalog::from_runner_options(
            catalog
                .runners
                .runners
                .iter()
                .map(|runner| (runner.id.as_str(), &runner.options)),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_movable_launch_leaves_a_machine_with_a_waiting_quiet_window() {
        let candidate = |id: &str, windows: serde_json::Value| CandidateInput {
            machine_id: id.into(),
            label: id.into(),
            online: true,
            last_seen_ms: 0,
            load: Some(
                serde_json::from_value(serde_json::json!({
                    "load_1m": 0.0, "load_5m": 0.0, "load_15m": 0.0, "cores": 16, "windows": windows
                }))
                .unwrap(),
            ),
            inventory_error: None,
            project_paths: Vec::new(),
            worktree_paths: Vec::new(),
            git_paths: Vec::new(),
            cwd_confirmed: false,
            mapped_cwd: None,
            mapped_has_git: false,
            catalog: None,
            catalog_error: None,
        };
        let engine = crate::config_engine::EngineFile::default();
        let chosen = |request: &PlacementRequest, windows: serde_json::Value, other: bool| {
            rank_candidates(
                request,
                &engine.placement,
                &engine.machine_pools,
                &engine.machines,
                vec![
                    candidate("measuring", windows),
                    candidate("other", serde_json::Value::Null),
                ],
                |candidate| {
                    let score = match candidate.machine_id.as_str() {
                        "measuring" => Ok((12.0, "idle".into())),
                        _ if other => Ok((2.0, "busy".into())),
                        _ => Err("no checkout".into()),
                    };
                    (None, score)
                },
            )
            .chosen_machine_id
            .unwrap()
        };
        let window = |quiet: bool, blocks: bool| {
            serde_json::json!({
                "heavy_held": 0, "heavy_waiting": 0, "quiet": quiet,
                "quiet_waiting": !quiet, "quiet_blocks_heavy": blocks
            })
        };
        let movable = PlacementRequest {
            source_machine_id: "measuring".into(),
            ..Default::default()
        };
        assert_eq!(chosen(&movable, window(false, true), true), "other");
        assert_eq!(chosen(&movable, window(true, false), true), "other");
        // a request taking its turn behind other work, or the only machine left, still takes the launch.
        assert_eq!(chosen(&movable, window(false, false), true), "measuring");
        assert_eq!(chosen(&movable, window(false, true), false), "measuring");
        let named = PlacementRequest {
            explicit_machine: Some("measuring".into()),
            ..movable.clone()
        };
        assert_eq!(chosen(&named, window(false, true), true), "measuring");
        let replacement = PlacementRequest {
            replacement: true,
            ..movable
        };
        assert_eq!(chosen(&replacement, window(false, true), true), "measuring");
    }
}
