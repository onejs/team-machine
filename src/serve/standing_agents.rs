use super::*;

pub(super) struct AgentLifecycleAttempt {
    pub(super) predecessor: Option<String>,
    pub(super) attempted_at: Instant,
}

#[derive(Clone)]
pub(super) struct DesiredAgentSession {
    pub(super) agent: String,
    pub(super) config_cwd: std::path::PathBuf,
    pub(super) catalog_revision: String,
    pub(super) idle_restart_ms: Option<u64>,
    /// resolved runner entries for the definition's current runner set, or
    /// None when that set is unknowable (nothing configured, unknown group,
    /// unresolvable spec): drift cannot be proven without it.
    pub(super) runners: Option<Vec<crate::launch_shorthand::ParsedRunnerSpec>>,
    pub(super) global_identity: bool,
    pub(super) network_identity: bool,
}

impl DesiredAgentSession {
    pub(super) fn key(&self) -> String {
        agent_session_key(&self.agent, &self.config_cwd)
    }
}

pub(super) fn agent_session_key(agent: &str, config_cwd: &std::path::Path) -> String {
    let config_cwd = std::fs::canonicalize(config_cwd).unwrap_or_else(|_| config_cwd.to_path_buf());
    format!("{agent}\n{}", config_cwd.to_string_lossy())
}

// only desired identities can suppress a launch; manual sessions remain unmanaged.
pub(super) fn satisfied_agent_session_key(
    record: &SessionRecord,
    desired: &std::collections::HashMap<String, DesiredAgentSession>,
    stopped: &std::collections::HashSet<String>,
) -> Option<String> {
    let agent = record.agent.as_deref()?;
    if stopped.contains(agent) || crate::agent_holder::is_helper(&record.id) {
        return None;
    }
    if !record.lifecycle_managed {
        // global machine/network identity is the binding, even if a retained
        // manual session was launched with a project's config context.
        return desired
            .iter()
            .find(|(_, entry)| entry.global_identity && entry.agent == agent)
            .map(|(key, _)| key.clone());
    }
    let key = agent_session_key(agent, crate::session::config_resolution_cwd(record));
    desired.contains_key(&key).then_some(key)
}

pub(super) fn agent_idle_restart_due(
    record: &SessionRecord,
    desired: &DesiredAgentSession,
    now_ms: u64,
) -> bool {
    let restart_ms = desired.idle_restart_ms.unwrap_or(0);
    record.lifecycle_managed
        && restart_ms > 0
        && matches!(record.state, crate::state::State::Idle)
        && !record.awaiting_answer
        && now_ms.saturating_sub(record.last_state_change_ms) >= restart_ms
}

/// A lifecycle-managed standing session at an idle point whose runner left
/// its definition's current runners restarts onto the new set through the
/// same turn-end transition as an idle restart. Never fires mid-turn.
pub(super) fn agent_runner_drift_due(
    record: &SessionRecord,
    desired: &DesiredAgentSession,
) -> bool {
    let Some(runners) = desired.runners.as_deref() else {
        return false;
    };
    record.lifecycle_managed
        && matches!(record.state, crate::state::State::Idle)
        && !record.awaiting_answer
        // a model chosen against this catalog has not drifted.
        && record
            .launch_receipt
            .as_ref()
            .is_none_or(|receipt| receipt.catalog_revision != desired.catalog_revision)
        && !runners.is_empty()
        && !runners
            .iter()
            .any(|spec| runner_spec_matches_record(spec, record))
}

/// A resolved runner entry matches the live record when both name the same
/// base runner with the same options. Shared by quota recovery and the
/// runner-drift scan, so a model change within one harness restarts in both.
fn runner_spec_matches_record(
    spec: &crate::launch_shorthand::ParsedRunnerSpec,
    record: &SessionRecord,
) -> bool {
    spec.runner == record.runner
        && spec
            .options
            .iter()
            .all(|(key, value)| record.runner_options.get(key) == Some(value))
}

/// Resolve one agent runner entry to its base runner and options. Records
/// store the base runner and resolved options, while definitions may name
/// shorthand recipes, so both the quota-recovery match and the runner-drift
/// scan resolve through here.
pub(super) fn resolve_agent_runner_candidate(
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
    definition: &crate::config_engine::AgentDefinition,
    candidate: &str,
) -> Result<crate::launch_shorthand::ParsedRunnerSpec> {
    let mut recipe = crate::launch_shorthand::resolve_runner_spec(candidate, snapshot)?;
    recipe.options.extend(definition.runner_options());
    Ok(recipe)
}

/// The runner entries an agent definition currently resolves to, or None
/// when that set is unknowable: without a current set runner drift cannot
/// be proven, and one broken entry must not restart the live session.
pub(super) fn current_runner_specs(
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
    definition: &crate::config_engine::AgentDefinition,
) -> Option<Vec<crate::launch_shorthand::ParsedRunnerSpec>> {
    let candidates = snapshot.runner_ids_for_agent(definition).ok()?;
    let mut specs = Vec::new();
    for candidate in &candidates {
        let recipe = resolve_agent_runner_candidate(snapshot, definition, candidate).ok()?;
        // a group entry names a pool, not a base runner: it can neither
        // prove nor disprove drift, so only runner entries count.
        if recipe.runner.is_some() {
            specs.push(recipe);
        }
    }
    (!specs.is_empty()).then_some(specs)
}

fn agent_limit_restart_reason(
    record: &SessionRecord,
    desired: &DesiredAgentSession,
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
) -> Result<Option<&'static str>> {
    let agent = snapshot
        .resolve_agent(&desired.agent)
        .with_context(|| format!("managed agent `{}` is unavailable", desired.agent))?;
    let definition = &agent.value.definition;
    let candidates = snapshot
        .runner_ids_for_agent(definition)
        .map_err(anyhow::Error::msg)?;
    // keep every matching group member, independent of preference order
    // and round-robin position.
    let mut current = Vec::new();
    for candidate in candidates {
        let recipe = resolve_agent_runner_candidate(snapshot, definition, &candidate)?;
        if runner_spec_matches_record(&recipe, record) {
            current.push(candidate);
        }
    }
    if current.is_empty() {
        return Ok(Some("quota-wedged managed agent runner changed"));
    }
    // check the account this wrapper actually uses; a healthy alternate can
    // serve its replacement but cannot clear the existing provider refusal.
    let account_request = match record
        .launch_account
        .as_ref()
        .and_then(|account| account.name.as_ref())
    {
        Some(account) => crate::accounts::LaunchAccountRequest {
            selector: Some(account.clone()),
            strategy: Some(crate::accounts::AccountRoutingStrategy::Fixed),
            ..Default::default()
        },
        None => crate::accounts::LaunchAccountRequest {
            model: None,
            agent: None,
            selector: definition.account.clone(),
            strategy: definition.account_strategy,
            pool: definition.account_pool.clone(),

            pinned_home: None,
            excluded_account: None,
        },
    };
    let selection = crate::launch_plan::select_available_runner(
        snapshot,
        crate::launch_plan::RunnerTiers::one_tier(&current),
        Some(agent),
        crate::launch_plan::LaunchOverrides {
            explicit_machine: true,
            ..Default::default()
        },
        Some(&desired.config_cwd),
        &account_request,
    )?;
    if selection.runner.is_some() {
        return Ok(None);
    }
    // a refusal on the current login must not hold the agent while its own
    // runner set or fallback group can launch on another account.
    let (tiers, keep) = snapshot
        .tiers_for_agent(definition)
        .map_err(anyhow::Error::msg)?;
    let alternate = crate::launch_plan::select_runner_with_fallback(
        snapshot,
        crate::launch_plan::RunnerTiers {
            name: None,
            tiers: &tiers,
            keep,
        },
        definition.group.as_deref(),
        Some(agent),
        crate::launch_plan::LaunchOverrides {
            explicit_machine: true,
            ..Default::default()
        },
        Some(&desired.config_cwd),
        &crate::accounts::LaunchAccountRequest {
            selector: definition.account.clone(),
            strategy: definition.account_strategy,
            pool: definition.account_pool.clone(),
            ..Default::default()
        },
    )?;
    if alternate.runner.is_some() {
        return Ok(Some(
            "quota-wedged managed agent reselecting configured fallback",
        ));
    }
    Ok(Some(AGENT_RUNNER_UNAVAILABLE_REASON))
}

const AGENT_RUNNER_UNAVAILABLE_REASON: &str = "quota-wedged managed agent runner unavailable";

/// The comparable form of an agent's resolved runner set, recorded with a
/// quota hold so a changed definition lifts it.
fn runner_set_fingerprint(desired: &DesiredAgentSession) -> String {
    format!("{:?}", desired.runners)
}

/// Defer a cold launch until the recorded reset if the wedged holder exits.
/// A served probe elsewhere can clear the refusal before real work succeeds.
fn hold_agent_for_quota(key: &str, record: &SessionRecord, desired: &DesiredAgentSession) {
    let Some(until_ms) = record
        .provider_limit_wedge
        .as_ref()
        .and_then(|wedge| wedge.reset_at_ms)
        .filter(|reset| *reset > crate::session::now_ms())
    else {
        return;
    };
    let hold = crate::agent_quota_hold::QuotaHold {
        agent: desired.agent.clone(),
        until_ms,
        reason: AGENT_RUNNER_UNAVAILABLE_REASON.to_string(),
        runners: runner_set_fingerprint(desired),
    };
    match crate::agent_quota_hold::set(key, hold) {
        Ok(()) => tracing::warn!(
            agent = desired.agent,
            until = %crate::timeutil::format_timestamp_utc(until_ms),
            "holding standing agent until its runner quota resets"
        ),
        Err(error) => tracing::warn!(agent = desired.agent, "record agent quota hold: {error:#}"),
    }
}

const NO_USABLE_ACCOUNT_REASON: &str = "no usable account for any configured runner";
/// how long a no-usable-account hold defers the next cold-launch check. the
/// account state that lifts it (an unpause, a sign-in, a quota reset) is
/// external, so the hold is a recheck timer, not a prediction.
const NO_USABLE_ACCOUNT_RECHECK_MS: u64 = 5 * 60_000;

/// whether any runner in the agent's set can launch now on an account that
/// is not paused, signed out or quota-refused. automatic standing launches
/// gate on this before starting a session: launching onto a paused account
/// only makes a harness that exits at its auth gate within seconds, and
/// the reconciler then relaunched it forever. a person's explicit start
/// never gates on it — that launch keeps the person-launch rule in spawn.
fn standing_agent_has_usable_runner(
    agent_id: &str,
    config_cwd: &std::path::Path,
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
) -> Result<bool> {
    let agent = snapshot
        .resolve_agent(agent_id)
        .with_context(|| format!("standing agent `{agent_id}` is unavailable"))?;
    let definition = &agent.value.definition;
    let (tiers, keep) = snapshot
        .tiers_for_agent(definition)
        .map_err(anyhow::Error::msg)?;
    let selection = crate::launch_plan::select_runner_with_fallback(
        snapshot,
        crate::launch_plan::RunnerTiers {
            name: None,
            tiers: &tiers,
            keep,
        },
        definition.group.as_deref(),
        Some(agent),
        crate::launch_plan::LaunchOverrides {
            explicit_machine: true,
            ..Default::default()
        },
        Some(config_cwd),
        &crate::accounts::LaunchAccountRequest {
            selector: definition.account.clone(),
            strategy: definition.account_strategy,
            pool: definition.account_pool.clone(),
            ..Default::default()
        },
    )?;
    Ok(selection.runner.is_some())
}

/// record (or refresh) the hold a cold launch defers behind while no
/// account can serve the agent. `tm profile status` reports it.
fn hold_agent_without_usable_account(key: &str, agent: &str, runners_fingerprint: String) {
    let hold = crate::agent_quota_hold::QuotaHold {
        agent: agent.to_string(),
        until_ms: crate::session::now_ms() + NO_USABLE_ACCOUNT_RECHECK_MS,
        reason: NO_USABLE_ACCOUNT_REASON.to_string(),
        runners: runners_fingerprint,
    };
    match crate::agent_quota_hold::set(key, hold) {
        Ok(()) => tracing::warn!(agent, "holding standing agent: {NO_USABLE_ACCOUNT_REASON}"),
        Err(error) => tracing::warn!(agent, "record agent account hold: {error:#}"),
    }
}

/// The agents a peer holds, from the fleet projection and the live mirrors
/// together. `None` defers every network launch: with the cloud writer on, an
/// unreadable projection cannot prove a partitioned owner ended. With it off
/// there is no projection to read, so the mirrors are the whole proof.
fn network_owner_proof<E>(
    snapshot: Result<std::collections::HashSet<String>, E>,
    cloud_configured: bool,
    mirrors: std::collections::HashSet<String>,
) -> Option<std::collections::HashSet<String>> {
    match snapshot {
        Ok(owners) => Some(owners.into_iter().chain(mirrors).collect()),
        Err(_) if cloud_configured => None,
        Err(_) => Some(mirrors),
    }
}

/// Preserve the Phase 3 activation contract until Phase 4 replaces it with
/// the generic durable desired-state controller.
pub(super) async fn reconcile_agent_activation(state: &AppState, live: &[SessionRecord]) {
    const RECONCILE_INTERVAL: Duration = Duration::from_secs(10);
    {
        let mut next = state.agent_lifecycle_next_reconcile.lock().await;
        let now = Instant::now();
        if *next > now {
            return;
        }
        *next = now + RECONCILE_INTERVAL;
    }

    let (standing_waits, standing_result) = deliver_standing_sends(state).await;
    if let Err(error) = standing_result {
        tracing::warn!("standing send delivery: {error:#}");
    }
    alert_stale_standing_mail(state, &standing_waits).await;

    let self_machine = state.machine.id().to_string();
    let local_projects = combined_projects(state)
        .await
        .into_iter()
        .filter(|project| {
            project
                .machine_id
                .as_deref()
                .is_none_or(|machine| machine == self_machine)
        })
        .collect::<Vec<_>>();
    let active_projects = live
        .iter()
        .filter(|record| {
            matches!(record.kind, crate::session::SessionKind::Worker)
                && !record.lifecycle_managed
                && crate::session::agent_contributes_project_activity(record)
        })
        .map(|record| {
            crate::projects::ProjectRecord::derive(
                crate::session::config_resolution_cwd(record),
                record.machine_id.as_deref(),
            )
            .project_id
        })
        .collect::<std::collections::HashSet<_>>();
    // network placement runs one instance fleet-wide, on the network host; a
    // joined participant never launches one.
    let network_host = !state.participant;
    // mail waiting for a role with no live session is a request to start it,
    // the same as a messenger message; a stopped role stays stopped and the
    // stale-mail alert reports it.
    let mut demand = state.agent_demand.lock().await.clone();
    demand.extend(standing_waits.into_iter().map(|wait| wait.agent));

    let desired = tokio::task::spawn_blocking(
        move || -> Result<(
            Vec<DesiredAgentSession>,
            std::collections::HashSet<String>,
            std::collections::HashSet<String>,
        )> {
            use crate::config_engine::{AgentActivation, ConfigScope, Placement};

            let global_cwd = crate::paths::state_dir()?;
            let stopped = crate::agent_desired_state::agents_in_state(
                &self_machine,
                crate::agent_desired_state::DesiredRuntimeState::Stopped,
            )
                .context("read standing agent stop decisions")?;
            let global = crate::config_engine::runtime_global_snapshot()?;
            let mut desired = Vec::new();
            // manual agents start here only when a messenger message requests
            // them; existing manual sessions are kept until the agent is stopped.
            let mut manual = std::collections::HashSet::new();
            for agent in global.effective_agent_records().filter(|agent| {
                agent.scope == ConfigScope::Global
                    && !stopped.contains(agent.qualified_id.as_str())
            }) {
                let lifecycle = &agent.value.definition.lifecycle;
                let idle_restart_ms = lifecycle
                    .idle_restart
                    .as_deref()
                    .map(crate::timeutil::parse_duration_ms)
                    .transpose()
                    .with_context(|| {
                        format!("parse idle restart for agent `{}`", agent.qualified_id)
                    })?;
                let runners = current_runner_specs(&global, &agent.value.definition);
                let mut add = |config_cwd: std::path::PathBuf| {
                    desired.push(DesiredAgentSession {
                        agent: agent.qualified_id.clone(),
                        config_cwd,
                        catalog_revision: global.revision.clone(),
                        idle_restart_ms,
                        runners: runners.clone(),
                        global_identity: lifecycle.activation != AgentActivation::ProjectActive
                            && lifecycle.placement != Placement::Project,
                        network_identity: lifecycle.placement == Placement::Network
                            && lifecycle.activation != AgentActivation::ProjectActive,
                    });
                };
                match (lifecycle.activation, lifecycle.placement) {
                    (AgentActivation::Manual, placement) => {
                        manual.insert(agent.qualified_id.clone());
                        // a network agent starts only on the network host, so
                        // a participant's demand never launches a second one.
                        if placement != Placement::Project
                            && (placement != Placement::Network || network_host)
                            && demand.contains(agent.qualified_id.as_str())
                        {
                            add(global_cwd.clone());
                        }
                    }
                    (AgentActivation::Always, Placement::Network) if network_host => {
                        add(global_cwd.clone())
                    }
                    (AgentActivation::Always, Placement::Machine) => add(global_cwd.clone()),
                    (AgentActivation::Always, Placement::Project) => {
                        for project in &local_projects {
                            add(std::path::PathBuf::from(
                                project.git_root.as_deref().unwrap_or(&project.cwd),
                            ));
                        }
                    }
                    (AgentActivation::ProjectActive, _) => {
                        for project in &local_projects {
                            if active_projects.contains(&project.project_id) {
                                add(std::path::PathBuf::from(
                                    project.git_root.as_deref().unwrap_or(&project.cwd),
                                ));
                            }
                        }
                    }
                    (AgentActivation::Always, Placement::Network) => {}
                }
            }

            for project in &local_projects {
                let config_cwd =
                    std::path::PathBuf::from(project.git_root.as_deref().unwrap_or(&project.cwd));
                let snapshot = crate::config_engine::runtime_snapshot(&config_cwd)?;
                for agent in snapshot
                    .effective_agent_records()
                    .filter(|agent| agent.scope == ConfigScope::Project)
                {
                    let lifecycle = &agent.value.definition.lifecycle;
                    if stopped.contains(agent.qualified_id.as_str()) {
                        continue;
                    }
                    if lifecycle.activation == AgentActivation::Manual {
                        manual.insert(agent.qualified_id.clone());
                        continue;
                    }
                    if lifecycle.activation == AgentActivation::ProjectActive
                        && !active_projects.contains(&project.project_id)
                    {
                        continue;
                    }
                    let idle_restart_ms = lifecycle
                        .idle_restart
                        .as_deref()
                        .map(crate::timeutil::parse_duration_ms)
                        .transpose()
                        .with_context(|| {
                            format!("parse idle restart for agent `{}`", agent.qualified_id)
                        })?;
                    desired.push(DesiredAgentSession {
                        agent: agent.qualified_id.clone(),
                        config_cwd: config_cwd.clone(),
                        catalog_revision: snapshot.revision.clone(),
                        idle_restart_ms,
                        runners: current_runner_specs(&snapshot, &agent.value.definition),
                        global_identity: false,
                        network_identity: false,
                    });
                }
            }
            let mut seen = std::collections::HashSet::new();
            desired.retain(|entry| seen.insert(entry.key()));
            Ok((desired, stopped, manual))
        },
    )
    .await;
    let (desired, stopped, manual) = match desired {
        Ok(Ok(desired)) => desired,
        Ok(Err(error)) => {
            tracing::error!("canonical agent lifecycle scan failed: {error:#}");
            return;
        }
        Err(error) => {
            tracing::error!("canonical agent lifecycle task failed: {error}");
            return;
        }
    };

    let desired_by_key = desired
        .into_iter()
        .map(|entry| (entry.key(), entry))
        .collect::<std::collections::HashMap<_, _>>();
    let mut live_by_key: std::collections::HashMap<String, &SessionRecord> =
        std::collections::HashMap::new();
    for record in live {
        if crate::agent_holder::is_helper(&record.id) {
            continue;
        }
        let Some(agent) = record.agent.as_deref() else {
            continue;
        };
        let satisfied = satisfied_agent_session_key(record, &desired_by_key, &stopped);
        if !record.lifecycle_managed && satisfied.is_none() {
            continue;
        }
        let key = satisfied.unwrap_or_else(|| {
            agent_session_key(agent, crate::session::config_resolution_cwd(record))
        });
        if !desired_by_key.contains_key(&key) && !manual.contains(agent) {
            let id = record.id.clone();
            let reason = if stopped.contains(agent) {
                "agent desired state is stopped"
            } else {
                "inactive managed agent"
            };
            drop(tokio::task::spawn_blocking(move || {
                let actor = crate::events::ActionActor::system("agent_reconciler");
                if let Err(error) =
                    crate::commands::control_verbs::stop_with_actor(&id, &actor, Some(reason))
                {
                    tracing::warn!(session_id = id, "stop inactive managed agent: {error:#}");
                }
            }));
            continue;
        }
        // one managed session per key: a second live holder makes the slug
        // ambiguous for `tm show`/`tm send`, and the map would otherwise drop
        // it silently, so it ran forever. the newer launch keeps the key.
        // a subordinate helper (`tm run --profile <singleton> --parent-id …`)
        // shares the singleton's key but is not its owner, so managed and
        // unmanaged holders never contest each other: the managed session
        // always keeps the key, and the helper yields it without being
        // stopped. genuine duplicate managed launches still resolve
        // newer-wins below.
        let held = live_by_key.get(&key).copied();
        let surplus = match held {
            Some(held) if held.lifecycle_managed != record.lifecycle_managed => {
                if record.lifecycle_managed {
                    Some(held)
                } else {
                    Some(record)
                }
            }
            Some(held) if held.started_at_ms > record.started_at_ms => Some(record),
            Some(held) => Some(held),
            None => None,
        };
        // a fresh successor shares its predecessor's agent key until the
        // respawn executor commits the link. stopping the older run as a
        // "duplicate" here would retire the current agent before custody
        // moves its children and cascade into work the successor has not
        // adopted yet. the pair belongs to the executor until it settles.
        let succession_in_flight = surplus
            .filter(|surplus| surplus.lifecycle_managed)
            .is_some_and(|surplus| {
                let other = if surplus.id == record.id {
                    held
                } else {
                    Some(record)
                };
                other.is_some_and(|other| {
                    let (predecessor, successor) = if surplus.started_at_ms <= other.started_at_ms {
                        (surplus.id.as_str(), other.id.as_str())
                    } else {
                        (other.id.as_str(), surplus.id.as_str())
                    };
                    crate::commands::respawn::succession_in_flight(predecessor, Some(successor))
                })
            });
        if succession_in_flight {
            // keep the predecessor (the older run still holding custody) as
            // the key holder while the executor finishes the transition.
            if let Some(predecessor) = surplus {
                live_by_key.insert(key, predecessor);
            }
            continue;
        }
        if let Some(surplus) = surplus.filter(|surplus| surplus.lifecycle_managed) {
            let id = surplus.id.clone();
            drop(tokio::task::spawn_blocking(move || {
                let actor = crate::events::ActionActor::system("agent_reconciler");
                // the receipt guard above ran before this task was scheduled,
                // so a respawn of this session may have begun, or begun and
                // returned with custody unsettled, since. holding its
                // predecessor lock across a fresh receipt check and the stop
                // keeps one from starting mid-stop; one running or unsettled
                // owns the session and the next tick decides again.
                let stopped = crate::commands::respawn::unless_succession_pending(&id, || {
                    crate::commands::control_verbs::stop_with_actor(
                        &id,
                        &actor,
                        Some("duplicate managed agent session"),
                    )
                });
                match stopped {
                    Ok(Some(Err(error))) | Err(error) => {
                        tracing::warn!(session_id = id, "stop duplicate managed agent: {error:#}");
                    }
                    Ok(Some(Ok(()))) | Ok(None) => {}
                }
            }));
        }
        if surplus.is_none_or(|surplus| surplus.id != record.id) {
            live_by_key.insert(key, record);
        }
    }
    // a demanded agent is satisfied once it is live; a stopped one (absent
    // from `manual`) is dropped so its demand cannot outlive the pause.
    state.agent_demand.lock().await.retain(|agent| {
        manual.contains(agent)
            && !live_by_key
                .keys()
                .any(|key| key.split_once('\n').is_some_and(|(live, _)| live == agent))
    });

    // read peer owners only when a network identity is missing locally. a
    // disconnected peer's mirror is dropped with its link, so the fleet
    // projection and the live mirrors are both consulted: either naming an owner
    // keeps the host from launching a second one.
    let peer_agents = if desired_by_key
        .iter()
        .any(|(key, desired)| desired.network_identity && !live_by_key.contains_key(key))
    {
        let peers = state
            .peers
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut mirrors = std::collections::HashSet::new();
        for peer in peers {
            for record in peer.sessions.read().await.values() {
                if let Some(agent) = record.agent.as_deref()
                    && session::is_mirror_record_live(record)
                {
                    mirrors.insert(agent.to_owned());
                }
            }
        }
        let snapshot = crate::fleet::Client::new(state.fleet_registry.clone())
            .snapshot(&crate::fleet::SnapshotRequest {
                version: crate::fleet::VERSION,
                deadline_ms: session::now_ms().saturating_add(4_000),
                machines: None,
                sessions: crate::fleet::SessionBounds {
                    limit_per_machine: crate::fleet::MAX_SESSIONS_PER_MACHINE,
                    cursor: None,
                    session_id: None,
                },
                include_self: false,
                allow_truncated: false,
                metadata: crate::fleet::MetadataBounds {
                    accounts: false,
                    messages_per_session: 0,
                },
            })
            .await
            .map_err(fleet_error_to_api)
            .and_then(|snapshot| {
                agent_owners_in_snapshot(&snapshot).map(|live| {
                    live.into_iter()
                        .map(|entry| entry.agent.to_owned())
                        .collect::<std::collections::HashSet<_>>()
                })
            });
        let proof = network_owner_proof(snapshot, crate::cloud_outbox::is_configured(), mirrors);
        if proof.is_none() {
            tracing::warn!("network agent activation deferred: fleet projection unreadable");
        }
        proof
    } else {
        Some(Default::default())
    };

    let now_ms = crate::session::now_ms();
    let quota_holds = crate::agent_quota_hold::active(now_ms).unwrap_or_else(|error| {
        tracing::warn!("read agent quota holds: {error:#}");
        Default::default()
    });
    for (key, desired) in desired_by_key {
        let restart = if let Some(&record) = live_by_key.get(&key) {
            if record.chat_controls.restart_policy == Some(session::RestartPolicy::Off) {
                continue;
            }
            let mut restart_reason = agent_idle_restart_due(record, &desired, now_ms)
                .then_some("restart idle managed agent");
            if restart_reason.is_none() && agent_runner_drift_due(record, &desired) {
                restart_reason = Some("managed agent runner changed");
            }
            if record.lifecycle_managed
                && record.state == crate::state::State::LimitWedged
                && record.chat_controls.restart_policy.is_none()
            {
                let recovery_record = record.clone();
                let recovery_desired = desired.clone();
                match tokio::task::spawn_blocking(move || {
                    let snapshot =
                        crate::config_engine::runtime_snapshot(&recovery_desired.config_cwd)?;
                    agent_limit_restart_reason(&recovery_record, &recovery_desired, &snapshot)
                })
                .await
                {
                    Ok(Ok(reason)) => restart_reason = reason,
                    Ok(Err(error)) => tracing::warn!(
                        session_id = %record.id,
                        "managed agent quota recovery check failed: {error:#}"
                    ),
                    Err(error) => tracing::warn!(
                        session_id = %record.id,
                        "managed agent quota recovery task failed: {error}"
                    ),
                }
            }
            let Some(reason) = restart_reason else {
                continue;
            };
            if reason == AGENT_RUNNER_UNAVAILABLE_REASON {
                if !quota_holds
                    .get(&key)
                    .is_some_and(|hold| hold.runners == runner_set_fingerprint(&desired))
                {
                    hold_agent_for_quota(&key, record, &desired);
                }
                continue;
            }
            Some((record, reason))
        } else {
            if desired.network_identity
                && peer_agents
                    .as_ref()
                    .is_none_or(|agents| agents.contains(&desired.agent))
            {
                continue;
            }
            None
        };

        if let Some(hold) = quota_holds.get(&key) {
            if restart.is_none() && hold.runners == runner_set_fingerprint(&desired) {
                continue;
            }
            if let Err(error) = crate::agent_quota_hold::clear(&key) {
                tracing::warn!(agent = desired.agent, "clear agent quota hold: {error:#}");
            }
        }

        {
            let mut attempts = state.agent_lifecycle_last_attempts.lock().await;
            let predecessor = restart.map(|(record, _)| record.id.as_str());
            if attempts.get(&key).is_some_and(|attempt| {
                attempt.predecessor.as_deref() == predecessor
                    && attempt.attempted_at.elapsed() < AGENT_RESPAWN_COOLDOWN
            }) {
                continue;
            }
            attempts.insert(
                key,
                AgentLifecycleAttempt {
                    predecessor: predecessor.map(str::to_owned),
                    attempted_at: Instant::now(),
                },
            );
        }
        if let Some((record, reason)) = restart {
            let record = record.clone();
            drop(tokio::task::spawn_blocking(move || {
                let request_id = format!("managed-agent-restart-{now_ms}");
                if let Err(error) =
                    crate::commands::respawn::restart_managed_agent(&record, reason, request_id)
                {
                    tracing::warn!(
                        session_id = record.id,
                        reason,
                        "restart managed agent: {error:#}"
                    );
                }
            }));
            continue;
        }
        // a cold launch onto a paused, signed-out or quota-refused account
        // only churns a session that exits within seconds; hold instead
        // and let the quota-hold recheck timer pace the next look.
        {
            let check_desired = desired.clone();
            let usable = tokio::task::spawn_blocking(move || {
                let snapshot = crate::config_engine::runtime_snapshot(&check_desired.config_cwd)?;
                standing_agent_has_usable_runner(
                    &check_desired.agent,
                    &check_desired.config_cwd,
                    &snapshot,
                )
            })
            .await;
            match usable {
                Ok(Ok(true)) => {}
                Ok(Ok(false)) => {
                    hold_agent_without_usable_account(
                        &desired.key(),
                        &desired.agent,
                        runner_set_fingerprint(&desired),
                    );
                    continue;
                }
                Ok(Err(error)) => {
                    tracing::warn!(
                        agent = desired.agent,
                        "standing agent account check failed: {error:#}"
                    );
                    continue;
                }
                Err(error) => {
                    tracing::warn!(
                        agent = desired.agent,
                        "standing agent account check task failed: {error}"
                    );
                    continue;
                }
            }
        }
        let agent = desired.agent.clone();
        let config_cwd = desired.config_cwd.clone();
        let request = crate::agents::managed_spawn_request(&agent, config_cwd.clone());
        let launch_state = state.clone();
        tokio::spawn(async move {
            let gate = match hold_launch_gate(&launch_state) {
                Ok(gate) => gate,
                Err(error) => {
                    tracing::warn!(agent, "managed agent launch skipped: {error:#}");
                    return;
                }
            };
            match launch_executor::execute::<String>(
                launch_executor::Request::Managed {
                    request: Box::new(request),
                    global_identity: desired.global_identity,
                },
                None,
                gate,
                None,
                launch_executor::LaunchWait::Complete,
            )
            .await
            {
                Ok(session_id) => tracing::info!(
                    agent,
                    config_cwd = %config_cwd.display(),
                    session_id,
                    "launched managed agent"
                ),
                Err(error) => tracing::error!(
                    agent,
                    config_cwd = %config_cwd.display(),
                    "managed agent launch failed: {error:#}"
                ),
            }
        });
    }
}
