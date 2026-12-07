//! Canonical filesystem agent definitions.
//!
//! Definitions are tree folders: `agents/<id>/agent.ts` with its prompt in
//! `instructions.md` beside it. The folder name is the stable identity.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentRequest {
    List {
        cwd: PathBuf,
        json: bool,
    },
    Show {
        cwd: PathBuf,
        name: String,
        json: bool,
    },
    Path {
        cwd: PathBuf,
        name: String,
        global: bool,
    },
    Edit {
        cwd: PathBuf,
        name: String,
        global: bool,
    },
    Start {
        cwd: PathBuf,
        name: String,
    },
    Stop {
        cwd: PathBuf,
        name: String,
    },
    Restart {
        cwd: PathBuf,
        name: String,
    },
    Status {
        cwd: PathBuf,
        name: String,
        json: bool,
    },
    Adopt {
        name: String,
        session: String,
        json: bool,
    },
    Finish {
        session: Option<String>,
        message: Option<String>,
        handoff: Option<String>,
        grace: Option<String>,
        force: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AgentCatalog {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_local_label: Option<String>,
    #[serde(default)]
    pub execution_targets: Vec<crate::execution_target::CatalogEntry>,
    #[serde(default = "default_agent_catalog_schema")]
    pub schema: u16,
    pub revision: String,
    pub runners: crate::config_engine::PublicRunnerCatalog,
    /// launch readiness for each configured model, evaluated on the owning machine.
    #[serde(default)]
    pub runner_model_availability:
        std::collections::BTreeMap<String, std::collections::BTreeMap<String, Option<String>>>,
    /// fixed account bindings that this machine cannot resolve or sign in.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub provider_account_refusals:
        std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    #[serde(default)]
    pub provider_capabilities: crate::config_engine::ProviderCapabilityCatalog,
    pub agents: Vec<AgentCatalogEntry>,
    /// Runner groups in configured order. A caller picks one of these to select
    /// a runner by capability instead of by name.
    pub groups: Vec<crate::config_engine::PublicRunnerGroup>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effort_levels: Vec<String>,
    /// The configured app dock (`presentation.dock` in fleet settings).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dock: Vec<crate::config_engine::DockItem>,
}

fn default_agent_catalog_schema() -> u16 {
    1
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AgentCatalogContext {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub catalog: AgentCatalog,
    pub workflow_catalog: crate::config_engine::WorkflowCatalog,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AgentCatalogEntry {
    pub id: String,
    pub name: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_profile_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub permissions: String,
    pub runners: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_runner: Option<String>,
    pub option_defaults: std::collections::BTreeMap<String, crate::config_engine::OptionValue>,
    pub lifecycle: AgentLifecycleCatalog,
    pub presentation: AgentPresentationCatalog,
    pub runtime: AgentRuntimeStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AgentLifecycleCatalog {
    pub activation: String,
    pub placement: String,
    pub restart: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_restart: Option<String>,
    pub auto_reap: bool,
    pub project_activity: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AgentPresentationCatalog {
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub create_session: bool,
    pub pinned: bool,
    #[serde(default)]
    pub parked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AgentRuntimeStatus {
    pub running: bool,
    pub session_ids: Vec<String>,
    /// an explicit stop recorded on this machine: the reconciler will not
    /// restart it until someone starts it again.
    #[serde(default)]
    pub stopped: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, utoipa::ToSchema)]
pub struct AgentAdoptionRequest {
    pub agent: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, utoipa::ToSchema)]
pub struct AgentAdoptionResult {
    pub session: String,
    pub agent: String,
    pub permissions: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, utoipa::ToSchema)]
pub struct AgentControlRequest {
    pub agent: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, utoipa::ToSchema)]
pub struct AgentStopResult {
    pub agent: String,
    pub stopped: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, utoipa::ToSchema)]
pub struct AgentStartResult {
    pub agent: String,
    /// the launched session, or none when the agent was already live.
    pub session: Option<String>,
}

/// A network-placement agent runs once fleet-wide, on the network host, and
/// only that host's reconciler reads its stop decision.
fn is_network_identity(qualified_id: &str, cwd: &Path) -> Result<bool> {
    let snapshot = crate::config_engine::runtime_snapshot(cwd)?;
    let agent = snapshot
        .resolve_agent(qualified_id)
        .with_context(|| format!("profile `{qualified_id}` is not configured"))?;
    let lifecycle = &agent.value.definition.lifecycle;
    Ok(
        lifecycle.placement == crate::config_engine::Placement::Network
            && lifecycle.activation != crate::config_engine::AgentActivation::ProjectActive,
    )
}

/// The one machine that can hold a network-placement agent named `name`: its
/// qualified id and the network host named by verified signed membership.
/// `None` for an unconfigured, non-network or project-active agent, and when
/// no signed membership names a host. Network agents launch only on that host
/// (`ensure_network_host_for`), so a peer without rows cannot hold one.
pub(crate) fn network_lane_host(name: &str) -> Result<Option<(String, String)>> {
    let global = crate::paths::state_dir()?;
    let snapshot = crate::config_engine::runtime_global_snapshot()?;
    let Some(agent) = snapshot.resolve_agent(name) else {
        return Ok(None);
    };
    if agent.scope != crate::config_engine::ConfigScope::Global
        || !is_network_identity(&agent.qualified_id, &global)?
    {
        return Ok(None);
    }
    Ok(crate::cloud_fleet::network_host_machine_id()?
        .map(|host| (agent.qualified_id.clone(), host)))
}

/// Stop on the machine whose reconciler owns the agent. A joined participant
/// addresses the network host named by its signed fleet membership through its
/// local daemon and the fleet command carrier. With no named host or no
/// acknowledgement it records nothing: the host would keep launching the agent.
fn stop_on_owner(qualified_id: &str, cwd: &Path) -> Result<Vec<String>> {
    if !is_network_identity(qualified_id, cwd)? || crate::federation::Network::load()?.is_none() {
        return stop_agent(qualified_id);
    }
    let host = crate::cloud_fleet::network_host_machine_id()?.with_context(|| {
        format!("`{qualified_id}` runs on the network host and no signed fleet membership names it; nothing was recorded")
    })?;
    let response: serde_json::Value = crate::commands::federated::DaemonClient::load()?
        .post_json(
            &format!("/api/machines/{host}/agent-stop"),
            &AgentControlRequest {
                agent: qualified_id.to_string(),
            },
        )
        .with_context(|| {
            format!("`{qualified_id}` runs on the network host and the stop was not acknowledged by it; nothing was recorded")
        })?;
    stop_result_from_response(response)
}

/// The machine route wraps the stop result once as `{machine_id, payload}`.
pub(crate) fn stop_result_from_response(mut response: serde_json::Value) -> Result<Vec<String>> {
    let payload = response
        .get_mut("payload")
        .map(serde_json::Value::take)
        .context("network host returned no stop result")?;
    let result: AgentStopResult =
        serde_json::from_value(payload).context("decode the network host's stop result")?;
    Ok(result.stopped)
}

/// The machine route's stop, also the owner side of [`stop_on_owner`]:
/// record and apply the stop for a global agent this machine runs.
pub(crate) fn stop_agent_here(name: &str, participant: bool) -> Result<AgentStopResult> {
    let agent = global_agent_here(name, participant)?;
    Ok(AgentStopResult {
        stopped: stop_agent(&agent)?,
        agent,
    })
}

/// The machine route's start: record running and launch a global agent this
/// machine runs.
pub(crate) fn start_agent_here(name: &str, participant: bool) -> Result<AgentStartResult> {
    let agent = global_agent_here(name, participant)?;
    Ok(AgentStartResult {
        session: start_agent(&agent, &crate::paths::state_dir()?)?,
        agent,
    })
}

/// A global agent's qualified id, refusing a network agent on a joined
/// participant: only the network host's reconciler reads its decision.
fn global_agent_here(name: &str, participant: bool) -> Result<String> {
    let global = crate::paths::state_dir()?;
    let snapshot = crate::config_engine::runtime_global_snapshot()?;
    let agent = snapshot
        .resolve_agent(name)
        .with_context(|| format!("global agent `{name}` is not configured"))?;
    if agent.scope != crate::config_engine::ConfigScope::Global {
        bail!("`{name}` is a project agent; control it from its project");
    }
    if participant && is_network_identity(&agent.qualified_id, &global)? {
        bail!("`{name}` is a network agent; control it on the network host");
    }
    Ok(agent.qualified_id.clone())
}

pub(crate) fn adoption_agent(name: &str) -> Result<String> {
    let snapshot = crate::config_engine::runtime_global_snapshot()?;
    let agent = snapshot
        .resolve_agent(name)
        .with_context(|| format!("global agent `{name}` is not configured"))?;
    let lifecycle = &agent.value.definition.lifecycle;
    if agent.scope != crate::config_engine::ConfigScope::Global
        || lifecycle.placement != crate::config_engine::Placement::Network
        || lifecycle.activation != crate::config_engine::AgentActivation::Manual
    {
        bail!("adopt a manual global network agent before enabling automatic activation");
    }
    let machine = crate::agent_desired_state::this_machine_id()?;
    if crate::agent_desired_state::get(&agent.qualified_id, &machine)?
        == crate::agent_desired_state::DesiredRuntimeState::Stopped
    {
        bail!("profile `{}` is stopped", agent.qualified_id);
    }
    Ok(agent.qualified_id.clone())
}

// the coordinator validates fleet uniqueness before this owner-local write.
pub(crate) fn adopt_local_session(
    id: &str,
    agent: &str,
    actor: &crate::authorization::Actor,
) -> Result<crate::session::SessionRecord> {
    use crate::authorization::{Action, Resource};
    for action in [Action::SessionControl, Action::SessionPermissionWrite] {
        crate::authorization::enforce(
            actor,
            action,
            &Resource::session(id),
            crate::session::now_ms(),
        )
        .map_err(|decision| anyhow::anyhow!(decision.reason))?;
    }
    let agent = adoption_agent(agent)?;
    if crate::agent_holder::live_holder_sessions(&agent)?
        .iter()
        .any(|record| record.id != id)
    {
        bail!("profile `{agent}` already has another local owner");
    }
    crate::session::with_record_lock(id, || {
        let mut record = crate::session::load_record_readonly(id)?;
        if record.kind != crate::session::SessionKind::Worker
            || record.finished_at_ms.is_some()
            || record.exited_at_ms.is_some()
            || !crate::session::is_record_live_fresh(&record)
            || record.machine_id != crate::machine::this_machine_id()
            || crate::session_move::cloud_publish_withheld(id)
        {
            bail!("session `{id}` is not a live worker owned by this machine");
        }
        if record.agent.as_deref().is_some_and(|bound| bound != agent) {
            bail!("session `{id}` is already bound to another agent");
        }
        let snapshot = crate::config_engine::session_authorization_snapshot(
            crate::session::config_resolution_cwd(&record),
        )?;
        let current = crate::authorization::resolve_record_permissions(&snapshot, &record)
            .context("session's current permission binding is unavailable")?;
        let profile = crate::authorization::resolve_session_binding(&snapshot, Some(&agent), None)?;
        use crate::config_engine::permission_grants_are_subset;
        let permission = if permission_grants_are_subset(
            &current.value.grants,
            &profile.permissions.value.grants,
        ) {
            current
        } else if permission_grants_are_subset(
            &profile.permissions.value.grants,
            &current.value.grants,
        ) {
            profile.permissions
        } else {
            bail!(
                "session `{id}` and profile `{agent}` have incomparable permission sets (`{}` and `{}`)",
                current.qualified_id,
                profile.permissions.qualified_id,
            );
        };
        let permission = permission.qualified_id.clone();
        record.agent = Some(agent);
        record.permissions = Some(permission.clone());
        record.permission_override = Some(permission);
        if let Some(receipt) = &mut record.launch_receipt {
            receipt.model_permission_floor = None;
        }
        crate::session::write_record(&record)?;
        Ok(record)
    })?
}

pub fn run_command(request: AgentRequest) -> Result<i32> {
    match request {
        AgentRequest::List { cwd, json } => {
            let catalog = catalog(&cwd)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&catalog)?);
            } else if catalog.agents.is_empty() {
                println!("no agents configured");
            } else {
                for agent in catalog.agents {
                    println!(
                        "{:<24} {:<8} {:<15} {}",
                        agent.name,
                        agent.source,
                        agent.lifecycle.activation,
                        agent.description.as_deref().unwrap_or("")
                    );
                }
            }
        }
        AgentRequest::Show { cwd, name, json } => {
            let snapshot = crate::config_engine::runtime_snapshot(&cwd)?;
            let agent = snapshot
                .resolve_agent(&name)
                .with_context(|| format!("profile `{name}` is not configured"))?;
            if json {
                let catalog = catalog(&cwd)?;
                let entry = catalog
                    .agents
                    .into_iter()
                    .find(|entry| entry.id == agent.qualified_id)
                    .context("resolved agent is absent from catalog")?;
                println!("{}", serde_json::to_string_pretty(&entry)?);
            } else {
                print!("{}", std::fs::read_to_string(&agent.path)?);
            }
        }
        AgentRequest::Path { cwd, name, global } => {
            println!("{}", editable_path(&cwd, &name, global)?.display());
        }
        AgentRequest::Edit { cwd, name, global } => {
            let path = editable_path(&cwd, &name, global)?;
            if !path.exists() {
                bail!(
                    "agent `{name}` does not exist at {}; create it with `export default defineAgent({{ ... }})` before editing",
                    path.display()
                );
            }
            crate::process_env::open_editor(&path)?;
        }
        AgentRequest::Start { cwd, name } => {
            let qualified = resolve_control_target(&cwd, &name)?;
            match start_agent(&qualified, &cwd)? {
                Some(id) => crate::tm_println!("started {id}"),
                None => {
                    let live = crate::agent_holder::live_holder_sessions(&qualified)?;
                    println!(
                        "{name} is already running ({})",
                        live.iter()
                            .map(|record| record.id.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                }
            }
        }
        AgentRequest::Stop { cwd, name } => {
            let qualified = resolve_control_target(&cwd, &name)?;
            let stopped = stop_on_owner(&qualified, &cwd)?;
            if stopped.is_empty() {
                println!("{name} is not running (stop recorded — it stays stopped)");
            } else {
                crate::tm_println!("stopped {} ({})", name, stopped.join(", "));
            }
        }
        AgentRequest::Restart { cwd, name } => {
            let qualified = resolve_control_target(&cwd, &name)?;
            // a participant refuses before the stop: start would refuse after it.
            ensure_network_host_for(&qualified, &cwd)?;
            let stopped = stop_agent(&qualified)?;
            if !stopped.is_empty() {
                wait_until_agent_gone(&qualified, Duration::from_secs(8));
            }
            match start_agent(&qualified, &cwd)? {
                Some(id) => crate::tm_println!("restarted {name} as {id}"),
                None => println!("{name} is already running after stop"),
            }
        }
        AgentRequest::Status { cwd, name, json } => {
            print_status(&cwd, &name, json)?;
        }
        AgentRequest::Adopt {
            name,
            session,
            json,
        } => {
            let client = crate::commands::federated::DaemonClient::load_coordinator()
                .context("agent adoption requires the fleet coordinator")?;
            let result: AgentAdoptionResult = client.post_json(
                &crate::commands::federated::session_path(&session, "agent"),
                &AgentAdoptionRequest { agent: name },
            )?;
            if json {
                println!("{}", serde_json::to_string(&result)?);
            } else {
                println!("adopted {} as {}", result.session, result.agent);
            }
        }
        AgentRequest::Finish {
            session,
            message,
            handoff,
            grace,
            force,
        } => {
            return crate::commands::finish::run_finish(crate::commands::finish::FinishRequest {
                session,
                message,
                handoff,
                grace,
                force,
                caller: None,
            });
        }
    }
    Ok(0)
}

/// Resolve a control target (`operator`, `global:operator`, `project:reviewer`)
/// to its qualified agent id. Unknown names fail before any state is touched.
pub(crate) fn resolve_control_target(cwd: &Path, name: &str) -> Result<String> {
    let snapshot = crate::config_engine::runtime_snapshot(cwd)?;
    let agent = snapshot
        .resolve_agent(name)
        .with_context(|| format!("profile `{name}` is not configured"))?;
    Ok(agent.qualified_id.clone())
}

/// Every live session bound to one agent.
pub(crate) fn live_agent_sessions(
    qualified_id: &str,
) -> Result<Vec<crate::session::SessionRecord>> {
    let live = crate::session::list_records(crate::session::ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })?;
    Ok(live
        .into_iter()
        .filter(|record| record.agent.as_deref() == Some(qualified_id))
        .collect())
}

pub(crate) fn inbox_profile() -> Result<Option<String>> {
    let snapshot = crate::config_engine::runtime_global_snapshot()?;
    Ok(snapshot
        .legacy_inbox_profile()
        .map(|(profile, _)| profile.qualified_id.clone()))
}

/// Live sessions of a standing agent on every machine, from the same
/// fleet-wide `/api/sessions?all=true` read `tm list` renders. The local-only
/// lookup above reported a receiver as not running while its successor ran on
/// another machine.
pub(crate) fn fleet_agent_sessions(
    qualified_id: &str,
) -> Result<Vec<crate::session::SessionRecord>> {
    let client = crate::commands::federated::DaemonClient::load_fleet()?;
    let values: Vec<serde_json::Value> =
        client.get_json("/api/sessions?all=true&ended=false&kind=worker")?;
    let mut live = Vec::new();
    for value in values {
        let record: crate::session::SessionRecord = serde_json::from_value(value)?;
        if record.finished_at_ms.is_none() && record.agent.as_deref() == Some(qualified_id) {
            live.push(record);
        }
    }
    Ok(live)
}

/// Record `stopped` BEFORE terminating, so a crash between the two still
/// converges to stopped. Returns the terminated session ids. Idempotent: a
/// second stop records again and terminates nothing.
pub(crate) fn stop_agent(qualified_id: &str) -> Result<Vec<String>> {
    let machine = crate::agent_desired_state::this_machine_id()?;
    crate::agent_desired_state::set(
        qualified_id,
        &machine,
        crate::agent_desired_state::DesiredRuntimeState::Stopped,
    )?;
    let live = live_agent_sessions(qualified_id)?;
    for record in &live {
        crate::commands::control_verbs::stop(&record.id)?;
    }
    Ok(live.into_iter().map(|record| record.id).collect())
}

/// The config cwd the daemon reconciler keys this agent on (`serve.rs`
/// `reconcile_agent_activation`): machine/network-global agents resolve to the
/// state dir, everything per-project resolves to the project root. `tm agent
/// start` and managed respawns must launch here, or the reconciler converges
/// the fresh session as an inactive managed agent.
pub(crate) fn canonical_config_cwd(qualified_id: &str, hint_cwd: &Path) -> Result<PathBuf> {
    let snapshot = crate::config_engine::runtime_snapshot(hint_cwd)?;
    let agent = snapshot
        .resolve_agent(qualified_id)
        .with_context(|| format!("profile `{qualified_id}` is not configured"))?;
    let lifecycle = &agent.value.definition.lifecycle;
    // project-active fans out per project regardless of placement.
    if lifecycle.activation != crate::config_engine::AgentActivation::ProjectActive
        && agent.scope == crate::config_engine::ConfigScope::Global
        && matches!(
            lifecycle.placement,
            crate::config_engine::Placement::Machine | crate::config_engine::Placement::Network
        )
    {
        return crate::paths::state_dir();
    }
    Ok(crate::git::toplevel(hint_cwd).unwrap_or_else(|| {
        std::fs::canonicalize(hint_cwd).unwrap_or_else(|_| hint_cwd.to_path_buf())
    }))
}

/// Record `running` and reconcile immediately: launch through the same
/// resolved detached-spawn path the daemon reconciler uses, so the session
/// carries the managed-agent record shape (lifecycle-managed, no parent).
/// Returns the new session id, or `None` when the agent is already live.
pub(crate) fn start_agent(qualified_id: &str, cwd: &Path) -> Result<Option<String>> {
    ensure_network_host_for(qualified_id, cwd)?;
    let machine = crate::agent_desired_state::this_machine_id()?;
    if crate::agent_desired_state::get(qualified_id, &machine)?
        == crate::agent_desired_state::DesiredRuntimeState::Paused
    {
        bail!("{qualified_id} is paused; run `tm session pause {qualified_id} --off` first");
    }
    crate::agent_desired_state::set(
        qualified_id,
        &machine,
        crate::agent_desired_state::DesiredRuntimeState::Running,
    )?;
    if !crate::agent_holder::live_holder_sessions(qualified_id)?.is_empty() {
        return Ok(None);
    }
    // a destroyed login bootstrap cannot fork a working child here (`pty::run`
    // refuses), so a global agent starts through the local daemon, which runs
    // in a current login context and launches the same managed session shape.
    if crate::bootstrap_namespace::is_dead() {
        return start_agent_via_local_daemon(qualified_id, cwd);
    }
    let request = managed_spawn_request(qualified_id, canonical_config_cwd(qualified_id, cwd)?);
    let resolved = crate::commands::spawn::resolved_spawn_request(&request)?;
    match crate::commands::spawn::spawn_detached(&resolved) {
        Ok(id) => Ok(Some(id)),
        // another launch took the identity between the check above and the spawn
        Err(error)
            if error
                .downcast_ref::<crate::agent_holder::HolderExists>()
                .is_some() =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Start a global agent through the local daemon's agent-start route, for a
/// caller whose own login bootstrap is destroyed and cannot spawn directly.
/// The daemon authorizes the caller's actor and launches the same managed
/// session `start_agent` would have. Project agents have no daemon route:
/// their config resolves from the caller's own tree, so the caller must
/// respawn into a current login context first.
fn start_agent_via_local_daemon(qualified_id: &str, cwd: &Path) -> Result<Option<String>> {
    let snapshot = crate::config_engine::runtime_snapshot(cwd)?;
    let agent = snapshot
        .resolve_agent(qualified_id)
        .with_context(|| format!("profile `{qualified_id}` is not configured"))?;
    if agent.scope != crate::config_engine::ConfigScope::Global {
        let respawn = crate::authorization::current_session()
            .map(|id| format!("`tm session respawn {id} --resume`"))
            .unwrap_or_else(|| "`tm session respawn <this-session> --resume`".to_string());
        anyhow::bail!(
            "cannot start project agent `{qualified_id}` from a destroyed macOS login bootstrap namespace; the local daemon starts global agents only, so respawn first ({respawn}) and retry"
        );
    }
    let machine = crate::agent_desired_state::this_machine_id()?;
    let response: serde_json::Value = crate::commands::federated::DaemonClient::load()
        .with_context(|| {
            format!(
                "start `{qualified_id}` through the local daemon: this session's macOS login bootstrap namespace is destroyed, so only the daemon can launch it; running is recorded, retry once the daemon is back"
            )
        })?
        .post_json(
            &format!("/api/machines/{machine}/agent-start"),
            &AgentControlRequest {
                agent: qualified_id.to_string(),
            },
        )
        .with_context(|| format!("start `{qualified_id}` through the local daemon"))?;
    start_result_from_response(response)
}

/// The machine route wraps the start result once as `{machine_id, payload}`.
pub(crate) fn start_result_from_response(response: serde_json::Value) -> Result<Option<String>> {
    let payload = response
        .get("payload")
        .cloned()
        .context("local daemon returned no start result")?;
    let result: AgentStartResult =
        serde_json::from_value(payload).context("decode the local daemon's start result")?;
    Ok(result.session)
}

/// A network-placement agent runs once fleet-wide, on the network host. A
/// joined participant refuses to start one, so the owner-snapshot proof that
/// trusts a stale empty peer view can rely on only the host launching it. The
/// daemon reconciler applies the same rule (`reconcile_agent_activation`).
fn ensure_network_host_for(qualified_id: &str, cwd: &Path) -> Result<()> {
    if is_network_identity(qualified_id, cwd)? && crate::federation::Network::load()?.is_some() {
        bail!(
            "`{qualified_id}` has network placement and starts only on the network host, not on a joined participant"
        );
    }
    Ok(())
}

/// The one spawn request for a lifecycle-managed agent session, shared by
/// `tm profile start` and the daemon reconciler.
pub(crate) fn managed_spawn_request(
    qualified_id: &str,
    config_cwd: PathBuf,
) -> crate::commands::spawn::SpawnRequest {
    crate::commands::spawn::SpawnRequest {
        launch: crate::commands::spawn::LaunchSpec {
            agent: Some(qualified_id.to_string()),
            options: std::collections::BTreeMap::new(),
            artifact_overrides: crate::config::ArtifactConfigOverrides::default(),
            // standing agents answer to their definition id, so `tm list` names
            // each one once instead of a title minted from its prompt.
            slug: Some(
                qualified_id
                    .split_once(':')
                    .map_or(qualified_id, |(_, id)| id)
                    .to_string(),
            ),
            ..Default::default()
        },
        finish_notice_muted: false,
        spawner_id: None,
        cwd: Some(config_cwd),
        target_cwd: None,
        cwd_implicit: false,
        exec_explicit_cwd: false,
        machine: None,
        here: false,
        parent_id: None,
        adopt_session_id: None,
        kept_brief: None,
        command: Vec::new(),
        inline_mode: None,
        inline_capture_provider_raw: None,
        sidecars_off: false,
        throttle_interval_ms: None,
        lifecycle_managed: true,
        dry_run: false,
        json: false,
        quiet: true,
        env: std::collections::BTreeMap::new(),
        stdin_b64: None,
        pty_raw_output: false,
        // standing agents stay present but quiet until someone sends to them.
        idle: true,
        tier_via_named_agent: false,
        wait: false,
        wait_timeout: None,
        launch_account: None,
        privilege_origin: None,
        launch_token: None,
    }
}

/// Block until no session is live for one agent (or `timeout` elapses).
fn wait_until_agent_gone(qualified_id: &str, timeout: Duration) {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if matches!(live_agent_sessions(qualified_id), Ok(live) if live.is_empty()) {
            return;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

#[derive(Debug, Clone, Serialize)]
struct AgentStatusSession {
    id: String,
    machine: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct AgentStatusView {
    id: String,
    name: String,
    desired: crate::agent_desired_state::DesiredRuntimeState,
    desired_machine_id: String,
    activation: String,
    placement: String,
    start: String,
    running: bool,
    session_ids: Vec<String>,
    sessions: Vec<AgentStatusSession>,
    /// proactive sessions needing their first turn or idle without continuing
    /// work. fresh proactive launches deliver their startup instruction;
    /// this list also exposes idle sessions needing attention afterward.
    awaiting_kick: Vec<String>,
    /// set while the reconciler holds the agent down for its runner's quota.
    #[serde(skip_serializing_if = "Option::is_none")]
    held_until: Option<String>,
}

fn session_awaits_kick(
    record: &crate::session::SessionRecord,
    start: crate::config_engine::AgentStart,
    now_ms: u64,
) -> bool {
    start == crate::config_engine::AgentStart::Proactive
        && record.finished_at_ms.is_none()
        && !record.awaiting_answer
        && (!crate::events::any_turn_seen(&record.events_path)
            || (record.state == crate::state::State::Idle
                && !crate::commands::wait::waiting_on_purpose(&record.id, now_ms)))
}

fn print_status(cwd: &Path, name: &str, json: bool) -> Result<()> {
    let snapshot = crate::config_engine::runtime_snapshot(cwd)?;
    let agent = snapshot
        .resolve_agent(name)
        .with_context(|| format!("profile `{name}` is not configured"))?;
    let qualified = agent.qualified_id.clone();
    let machine = crate::agent_desired_state::this_machine_id()?;
    let desired = crate::agent_desired_state::get(&qualified, &machine)?;
    let start = agent.value.definition.lifecycle.start;
    let mut live = fleet_agent_sessions(&qualified)?;
    live.sort_by(|a, b| a.id.cmp(&b.id));
    let now_ms = crate::session::now_ms();
    let awaiting_kick: Vec<String> = live
        .iter()
        // the kick state reads this machine's event files, so remote sessions are not judged here
        .filter(|record| record.machine_id.as_deref().is_none_or(|m| m == machine))
        .filter(|record| session_awaits_kick(record, start, now_ms))
        .map(|record| record.id.clone())
        .collect();
    let sessions: Vec<AgentStatusSession> = live
        .into_iter()
        .map(|record| AgentStatusSession {
            id: record.id,
            machine: record.machine_id,
        })
        .collect();
    let session_ids: Vec<String> = sessions.iter().map(|s| s.id.clone()).collect();
    let quota_hold = crate::agent_quota_hold::active(now_ms)?
        .into_values()
        .find(|hold| hold.agent == qualified);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&AgentStatusView {
                id: qualified,
                name: agent.id.clone(),
                desired,
                desired_machine_id: machine,
                activation: agent
                    .value
                    .definition
                    .lifecycle
                    .activation
                    .as_str()
                    .to_string(),
                placement: agent
                    .value
                    .definition
                    .lifecycle
                    .placement
                    .as_str()
                    .to_string(),
                start: start.as_str().to_string(),
                running: !session_ids.is_empty(),
                session_ids,
                sessions,
                awaiting_kick,
                held_until: quota_hold
                    .as_ref()
                    .map(|hold| { crate::timeutil::format_timestamp_utc(hold.until_ms) }),
            })?
        );
        return Ok(());
    }
    println!(
        "{} ({qualified}): desired={desired} (local to {machine}) activation={}/{} start={}",
        agent.id,
        agent.value.definition.lifecycle.activation.as_str(),
        agent.value.definition.lifecycle.placement.as_str(),
        start.as_str(),
    );
    if session_ids.is_empty() {
        println!("  not running on the fleet");
    } else {
        let live: Vec<String> = sessions
            .iter()
            .map(|s| match &s.machine {
                Some(machine) => format!("{} on {machine}", s.id),
                None => s.id.clone(),
            })
            .collect();
        println!("  fleet sessions {}", live.join(", "));
    }
    if let Some(hold) = &quota_hold {
        println!(
            "  held until {}: {}",
            crate::timeutil::format_timestamp_utc(hold.until_ms),
            hold.reason
        );
    }
    if !awaiting_kick.is_empty() {
        println!("  awaiting kick: {}", awaiting_kick.join(", "));
    }
    Ok(())
}

pub fn catalog(cwd: &Path) -> Result<AgentCatalog> {
    let live = crate::session::list_records(crate::session::ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })?;
    catalog_with_live(cwd, &live)
}

fn catalog_with_live(cwd: &Path, live: &[crate::session::SessionRecord]) -> Result<AgentCatalog> {
    let snapshot = crate::config_engine::runtime_snapshot(cwd)?;
    let identities = resolve_live_identities(live);
    catalog_from_snapshot(cwd, &identities, &snapshot)
}

/// One live record's catalog identity: everything the runtime filter reads,
/// resolved once per call instead of once per (agent, record) pair.
#[derive(Debug, Clone)]
struct LiveCatalogIdentity {
    id: String,
    agent: Option<String>,
    bundle: Option<PathBuf>,
}

fn resolve_live_identities(live: &[crate::session::SessionRecord]) -> Vec<LiveCatalogIdentity> {
    live.iter()
        .map(|record| {
            let bundle = crate::config_engine::project_config_bundle(
                crate::session::config_resolution_cwd(record),
            )
            .ok()
            .flatten()
            .map(|actual| std::fs::canonicalize(&actual).unwrap_or(actual));
            LiveCatalogIdentity {
                id: record.id.clone(),
                agent: record.agent.clone(),
                bundle,
            }
        })
        .collect()
}

/// The runtime half of a catalog entry, from current live sessions: the ids
/// of live records running this agent, in this bundle unless global.
fn agent_session_ids(
    qualified_id: &str,
    is_global: bool,
    project_context: Option<&PathBuf>,
    live: &[LiveCatalogIdentity],
) -> Vec<String> {
    let mut session_ids: Vec<String> = live
        .iter()
        .filter(|record| {
            if record.agent.as_deref() != Some(qualified_id) {
                return false;
            }
            is_global
                || project_context.is_some_and(|expected| record.bundle.as_ref() == Some(expected))
        })
        .map(|record| record.id.clone())
        .collect();
    session_ids.sort();
    session_ids
}

fn catalog_from_snapshot(
    cwd: &Path,
    live: &[LiveCatalogIdentity],
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
) -> Result<AgentCatalog> {
    let (mut catalog, project_context) = catalog_static_from_snapshot(cwd, snapshot)?;
    let stopped = crate::agent_desired_state::agents_in_state(
        &crate::agent_desired_state::this_machine_id()?,
        crate::agent_desired_state::DesiredRuntimeState::Stopped,
    )?;
    overlay_catalog_runtime(&mut catalog, project_context.as_ref(), live, &stopped);
    Ok(catalog)
}

/// The expensive half of [`catalog_from_snapshot`]: everything but the live
/// `runtime` rows. Runner selection, account resolution, and capability
/// catalogs read configuration plus machine/account state only, so one build
/// serves every caller until the TTL expires; the caller overlays current
/// sessions with [`overlay_catalog_runtime`]. Returned runtimes are empty.
fn catalog_static_from_snapshot(
    cwd: &Path,
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
) -> Result<(AgentCatalog, Option<PathBuf>)> {
    // every agent's default runner asks for the same checkout's origin.
    crate::git::with_origin_memo(|| catalog_static_build(cwd, snapshot))
}

fn catalog_static_build(
    cwd: &Path,
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
) -> Result<(AgentCatalog, Option<PathBuf>)> {
    let project_context = catalog_project_context(snapshot);
    let no_live: &[LiveCatalogIdentity] = &[];
    let mut agents = snapshot
        .effective_agent_records()
        .filter_map(|agent| {
            let build = || -> Result<AgentCatalogEntry> {
                let definition = &agent.value.definition;
                let permissions = snapshot
                    .resolve_permission_set(&definition.permissions, agent.scope)
                    .with_context(|| {
                        format!(
                            "profile `{}` references missing permission set `{}`",
                            agent.qualified_id, definition.permissions
                        )
                    })?;
                let runners = snapshot
                    .runner_ids_for_agent(definition)
                    .map_err(anyhow::Error::msg)?;
                let (tiers, keep) = snapshot
                    .tiers_for_agent(definition)
                    .map_err(anyhow::Error::msg)?;
                let default_runner = crate::launch_plan::select_runner_with_fallback(
                    snapshot,
                    crate::launch_plan::RunnerTiers {
                        name: crate::launch_plan::agent_group_name(definition),
                        tiers: &tiers,
                        keep,
                    },
                    (definition.runner.is_some() || !definition.runners.is_empty())
                        .then_some(definition.group.as_deref())
                        .flatten()
                        .filter(|group| !snapshot.group_has_selectors(group)),
                    Some(agent),
                    crate::launch_plan::LaunchOverrides {
                        // the catalog answers what runs here when this machine is
                        // the target; placement enforces an explicit-only policy
                        // itself, so it must not mark every runner unavailable.
                        explicit_machine: true,
                        likeliest: true,
                        ..Default::default()
                    },
                    Some(cwd),
                    &crate::accounts::LaunchAccountRequest {
                        model: None,
                        agent: Some(agent.id.clone()),
                        selector: definition.account.clone(),
                        strategy: definition.account_strategy,
                        pool: definition.account_pool.clone(),

                        pinned_home: None,
                        excluded_account: None,
                    },
                )?
                .runner;
                let mut option_defaults = default_runner
                    .as_ref()
                    .and_then(|runner| {
                        snapshot
                            .runners
                            .get(runner)
                            .map(|r| r.value.defaults.clone())
                            .or_else(|| {
                                crate::launch_shorthand::resolve_runner_spec(runner, snapshot)
                                    .ok()
                                    .and_then(|p| {
                                        p.runner
                                            .as_deref()
                                            .and_then(|b| snapshot.runners.get(b))
                                            .map(|r| {
                                                let mut defs = r.value.defaults.clone();
                                                defs.extend(p.options);
                                                defs
                                            })
                                    })
                            })
                    })
                    .unwrap_or_default();
                option_defaults.extend(definition.runner_options());
                // runtimes stay empty here; the caller fills them from current
                // sessions with overlay_catalog_runtime so session churn never
                // forces this expensive build again.
                let session_ids = agent_session_ids(
                    agent.qualified_id.as_str(),
                    agent.scope == crate::config_engine::ConfigScope::Global,
                    project_context.as_ref(),
                    no_live,
                );
                let pinned = definition.lifecycle.activation
                    == crate::config_engine::AgentActivation::Always
                    || definition.presentation.pinned.unwrap_or_else(|| {
                        snapshot
                            .legacy_inbox_profile()
                            .is_some_and(|(profile, _)| profile.qualified_id == agent.qualified_id)
                    });
                Ok(AgentCatalogEntry {
                    id: agent.qualified_id.clone(),
                    name: agent.id.clone(),
                    source: agent.scope.qualifier().to_string(),
                    parent_profile_id: snapshot.parent_profile_id(agent),
                    description: definition.description.clone(),
                    permissions: permissions.qualified_id.clone(),
                    runners,
                    default_runner,
                    option_defaults,
                    lifecycle: AgentLifecycleCatalog {
                        activation: definition.lifecycle.activation.as_str().to_string(),
                        placement: definition.lifecycle.placement.as_str().to_string(),
                        restart: definition.lifecycle.restart.as_str().to_string(),
                        idle_restart: definition.lifecycle.idle_restart.clone(),
                        auto_reap: definition.lifecycle.auto_reap,
                        project_activity: definition.lifecycle.project_activity,
                    },
                    presentation: AgentPresentationCatalog {
                        label: definition.presentation.label.clone(),
                        icon: definition.presentation.icon.clone(),
                        create_session: definition.presentation.create_session,
                        pinned,
                        parked: pinned || definition.presentation.parked,
                    },
                    runtime: AgentRuntimeStatus {
                        running: !session_ids.is_empty(),
                        session_ids,
                        stopped: false,
                    },
                })
            };
            // one stale agent file (for example an older checkout referencing a
            // retired runner group) must not blind the whole project catalog.
            match build() {
                Ok(entry) => Some(entry),
                Err(error) => {
                    tracing::warn!(
                        "agent catalog skipped invalid agent {} in {}: {error:#}",
                        agent.qualified_id,
                        cwd.display()
                    );
                    None
                }
            }
        })
        .collect::<Vec<_>>();
    // name order is only the base ordering for anything configuration does not
    // rank. it must never be what decides which agent a surface offers first:
    // this sort alone is why `coordinator` became the default agent, ahead of
    // `gatherer` and `research`, purely because `c` sorts before `g` and `r`.
    agents.sort_by(|left, right| left.name.cmp(&right.name));
    crate::config_engine::PresentationSettings::order_by(
        &snapshot.presentation().agents,
        &mut agents,
        |agent| agent.id.as_str(),
    );
    let machine_id = crate::machine::this_machine_id()
        .context("machine identity is required to project configured launch routes")?;
    // Publish launch readiness from the same resolver used by group launches.
    // A configured runner whose executable, login, or account is unavailable
    // must not appear selectable on another machine's picker or scheduler.
    let mut runners = snapshot.public_runner_catalog();
    let global_compact_at = crate::global_context::global_compact_at()?;
    for runner in &mut runners.runners {
        if crate::harness::Harness::parse(&runner.adapter)
            .is_some_and(crate::harness::Harness::supports_native_compaction)
            && runner.compact_at.is_none()
            && runner.compaction.is_none()
        {
            runner.compact_at = global_compact_at;
        }
    }
    let mut runner_model_availability = std::collections::BTreeMap::new();
    for runner in &mut runners.runners {
        if !runner.available {
            continue;
        }
        let mut models = std::collections::BTreeMap::new();
        if let Some(schema) = runner.options.get("model") {
            for choice in &schema.values {
                if let crate::config_engine::OptionValue::String(model) = &choice.value {
                    let options = std::collections::BTreeMap::from([(
                        "model".to_string(),
                        choice.value.clone(),
                    )]);
                    models.insert(
                        model.clone(),
                        catalog_runner_refusal(snapshot, cwd, &runner.id, &options, false),
                    );
                }
            }
        }
        runner_model_availability.insert(runner.id.clone(), models);
        let agent_refusal = match runner.defaults.get("model") {
            Some(crate::config_engine::OptionValue::String(model)) => runner_model_availability
                .get(&runner.id)
                .and_then(|models| models.get(model))
                .cloned()
                .unwrap_or_else(|| {
                    catalog_runner_refusal(snapshot, cwd, &runner.id, &Default::default(), false)
                }),
            _ => catalog_runner_refusal(snapshot, cwd, &runner.id, &Default::default(), false),
        };
        // a person launch goes through account pauses and quota limits (the
        // provider reports them in the session), so the pickers only grey out
        // what a person cannot launch.
        runner.unavailable_reason = agent_refusal.as_ref().and_then(|_| {
            let options = runner
                .defaults
                .get_key_value("model")
                .map(|(id, model)| (id.clone(), model.clone()))
                .into_iter()
                .collect();
            catalog_runner_refusal(snapshot, cwd, &runner.id, &options, true)
        });
        runner.agent_refusal = agent_refusal.filter(|_| runner.unavailable_reason.is_none());
        runner.available = runner.unavailable_reason.is_none();
    }
    let mut provider_account_refusals = std::collections::BTreeMap::new();
    for runner in &runners.runners {
        let Some(provider_name) = runner.account_provider.as_ref() else {
            continue;
        };
        if let std::collections::btree_map::Entry::Vacant(entry) =
            provider_account_refusals.entry(provider_name.clone())
        {
            let provider = crate::accounts::AccountProvider::parse(provider_name)?;
            let refusals = runner
                .account_ids
                .iter()
                .filter_map(|name| {
                    let request = crate::accounts::LaunchAccountRequest {
                        selector: Some(name.clone()),
                        ..Default::default()
                    };
                    crate::accounts::resolve_launch_account_with_prepare(
                        snapshot,
                        &provider,
                        Some(cwd),
                        &Default::default(),
                        &request,
                        false,
                        true,
                        false,
                        &Default::default(),
                    )
                    .and_then(|account| {
                        if let Some(account) = account {
                            crate::accounts::ensure_explicit_account_usable(
                                &account.metadata,
                                false,
                                true,
                            )?;
                            crate::launch_plan::ensure_account_sign_in(
                                snapshot,
                                &account.metadata,
                            )?;
                        }
                        Ok(())
                    })
                    .err()
                    .map(|error| (name.clone(), format!("{error:#}")))
                })
                .collect::<std::collections::BTreeMap<_, _>>();
            entry.insert(refusals);
        }
    }
    Ok((
        AgentCatalog {
            execution_local_label: snapshot
                .engine
                .as_ref()
                .and_then(|engine| engine.value.execution.local_label.clone()),
            execution_targets: snapshot
                .engine
                .as_ref()
                .map(|engine| {
                    engine
                        .value
                        .execution_targets
                        .iter()
                        .map(|(id, target)| crate::execution_target::CatalogEntry {
                            id: id.clone(),
                            label: target.label.clone(),
                            description: target.description.clone(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            schema: 2,
            revision: snapshot.revision.clone(),
            runners,
            runner_model_availability,
            provider_account_refusals,
            provider_capabilities: snapshot.provider_capability_catalog(&machine_id)?,
            agents,
            groups: snapshot.public_runner_groups(),
            effort_levels: snapshot
                .engine
                .as_ref()
                .map(|engine| engine.value.configured_effort_levels())
                .unwrap_or_default(),
            dock: snapshot.presentation().dock,
        },
        project_context,
    ))
}

/// The canonical bundle a project catalog's agents match sessions against.
fn catalog_project_context(
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
) -> Option<PathBuf> {
    snapshot
        .project_root
        .as_ref()
        .map(|path| std::fs::canonicalize(path).unwrap_or_else(|_| path.clone()))
}

/// The cheap half of [`catalog_from_snapshot`]: fill every entry's live
/// `runtime` from current sessions. Pure in-memory filtering over resolved
/// identities, so it runs on every call while the static build stays cached.
fn overlay_catalog_runtime(
    catalog: &mut AgentCatalog,
    project_context: Option<&PathBuf>,
    live: &[LiveCatalogIdentity],
    stopped: &std::collections::HashSet<String>,
) {
    let global = crate::config_engine::ConfigScope::Global.qualifier();
    for entry in &mut catalog.agents {
        let session_ids = agent_session_ids(
            entry.id.as_str(),
            entry.source.as_str() == global,
            project_context,
            live,
        );
        entry.runtime = AgentRuntimeStatus {
            running: !session_ids.is_empty(),
            session_ids,
            stopped: stopped.contains(&entry.id),
        };
    }
}

/// The same launchability verdict `tm run` placement reads from the agent
/// catalog, for one runner id: whether its harness binary is installed.
/// The caller names the display spec (a group names `grok-medium`, whose
/// binary is `grok`). Shared by the agent catalog and the login audit so both
/// read one verdict.
pub(crate) fn runner_binary_refusal(
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
    runner_id: &str,
    display: &str,
    options: &std::collections::BTreeMap<String, crate::config_engine::OptionValue>,
) -> Option<String> {
    let definition = snapshot.runners.get(runner_id)?;
    let mut effective_options = definition.value.defaults.clone();
    effective_options.extend(options.clone());
    let harness = definition.value.resolve_harness(&effective_options).ok()?;
    if matches!(
        definition.value.execution,
        crate::config_engine::RunnerExecution::Process
    ) && let Some(program) = harness.command.first()
        && !launch_program_installed(program)
    {
        return Some(format!(
            "runner `{display}` executable `{program}` is not installed"
        ));
    }
    None
}

fn catalog_runner_refusal(
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
    cwd: &Path,
    runner: &str,
    options: &std::collections::BTreeMap<String, crate::config_engine::OptionValue>,
    person: bool,
) -> Option<String> {
    let candidates = vec![runner.to_string()];
    let selection = crate::launch_plan::select_available_runner(
        snapshot,
        crate::launch_plan::RunnerTiers::one_tier(&candidates),
        None,
        crate::launch_plan::LaunchOverrides {
            // placement applies explicit-only machine policy separately.
            explicit_machine: true,
            options: Some(options),
            allow_paused: person,
            ..Default::default()
        },
        Some(cwd),
        &crate::accounts::LaunchAccountRequest::default(),
    );
    match selection {
        Ok(selection) if selection.runner.is_some() => {
            runner_binary_refusal(snapshot, runner, runner, options)
        }
        Ok(selection) => Some(
            selection
                .skipped
                .into_iter()
                .next()
                .map(|skip| skip.reason)
                .unwrap_or_else(|| format!("runner `{runner}` is unavailable")),
        ),
        Err(error) => Some(format!("{error:#}")),
    }
}

fn launch_program_installed(program: &str) -> bool {
    let expanded;
    let program = if program == "~" || program.starts_with("~/") || program.contains("$HOME") {
        expanded = crate::paths::expand_home(program);
        expanded.as_str()
    } else {
        program
    };
    let path = std::path::Path::new(program);
    if path.components().count() > 1 {
        return path.is_file();
    }
    std::env::var_os("PATH").is_some_and(|path_var| {
        std::env::split_paths(&path_var).any(|directory| directory.join(program).is_file())
    })
}

/// How long a built catalog serves while its configuration is unchanged.
///
/// One build compiles per-agent launch plans and account resolutions, about
/// two seconds per project on a busy machine, and it is asked for on every 30s
/// reference tick and every peer inventory pull. A configuration change
/// rebuilds at once because each entry is keyed on its snapshot revision; the
/// TTL only bounds how long account, credential and installed-binary state the
/// configuration does not carry can lag. Launches resolve that state again
/// themselves, so the catalog's view of it is advisory. Session churn never
/// invalidates: live runtimes overlay per call.
const CATALOG_CACHE_TTL: Duration = Duration::from_secs(180);

/// A catalog build without live sessions: the expensive static half plus
/// the bundle its agents match sessions against at overlay time.
#[derive(Debug, Clone)]
struct StaticAgentCatalog {
    context: AgentCatalogContext,
    project_context: Option<PathBuf>,
}

#[derive(Debug, Clone)]
struct CachedCatalog {
    built_at: Instant,
    revision: String,
    value: StaticAgentCatalog,
}

/// one entry per project id, `None` for the global catalog, so callers asking
/// for different project lists share each project's build.
type CatalogCache = HashMap<Option<String>, CachedCatalog>;

static CATALOG_CACHE: OnceLock<Mutex<CatalogCache>> = OnceLock::new();

fn catalog_cache() -> &'static Mutex<CatalogCache> {
    CATALOG_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn catalogs_for_projects(
    projects: &[crate::projects::ProjectRecord],
) -> Result<Vec<AgentCatalogContext>> {
    let live = crate::session::list_records(crate::session::ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })?;
    let identities = resolve_live_identities(&live);
    let stopped = crate::agent_desired_state::agents_in_state(
        &crate::agent_desired_state::this_machine_id()?,
        crate::agent_desired_state::DesiredRuntimeState::Stopped,
    )?;
    let now = Instant::now();
    let global_root = crate::paths::state_dir()?;
    let mut statics = vec![static_catalog(None, &global_root, now)?];
    for project in projects {
        let cwd = project.git_root.as_deref().unwrap_or(&project.cwd);
        // one checkout that cannot be read (a stalled external volume) must
        // not blind the machine's whole catalog: placement for that project
        // falls back to the global catalog and the target still validates at
        // launch. the next call retries it.
        match static_catalog(Some(&project.project_id), Path::new(cwd), now) {
            Ok(catalog) => statics.push(catalog),
            Err(error) => tracing::warn!(
                "agent catalog skipped unreadable project {}: {error:#}",
                project.project_id
            ),
        }
    }
    Ok(statics
        .into_iter()
        .map(|static_catalog| {
            let mut context = static_catalog.context;
            overlay_catalog_runtime(
                &mut context.catalog,
                static_catalog.project_context.as_ref(),
                &identities,
                &stopped,
            );
            context
        })
        .collect())
}

fn static_catalog(
    project_id: Option<&str>,
    cwd: &Path,
    now: Instant,
) -> Result<StaticAgentCatalog> {
    let snapshot = crate::config_engine::runtime_snapshot(cwd)?;
    let key = project_id.map(str::to_string);
    let fresh = |cached: &CachedCatalog| {
        cached.revision == snapshot.revision
            && now.saturating_duration_since(cached.built_at) < CATALOG_CACHE_TTL
    };
    // bind the lookup before building: the guard from the scrutinee would
    // otherwise live across the build, and the insert below would
    // self-deadlock on this non-reentrant mutex.
    let cached = catalog_cache()
        .lock()
        .expect("agent catalog cache poisoned")
        .get(&key)
        .filter(|cached| fresh(cached))
        .map(|cached| cached.value.clone());
    if let Some(value) = cached {
        return Ok(value);
    }
    let (catalog, project_context) = catalog_static_from_snapshot(cwd, &snapshot)?;
    let value = StaticAgentCatalog {
        context: AgentCatalogContext {
            project_id: key.clone(),
            catalog,
            workflow_catalog: snapshot.workflow_catalog(),
        },
        project_context,
    };
    let mut cache = catalog_cache()
        .lock()
        .expect("agent catalog cache poisoned");
    cache.retain(|_, cached| now.saturating_duration_since(cached.built_at) < CATALOG_CACHE_TTL);
    cache.insert(
        key,
        CachedCatalog {
            built_at: now,
            revision: snapshot.revision.clone(),
            value: value.clone(),
        },
    );
    Ok(value)
}

pub fn global_dir() -> Result<PathBuf> {
    Ok(crate::paths::config_dir()?.join("agents"))
}

pub fn project_dir(cwd: &Path) -> Result<Option<PathBuf>> {
    Ok(crate::config_engine::project_config_bundle(cwd)?.map(|bundle| bundle.join("agents")))
}

fn editable_path(cwd: &Path, name: &str, global: bool) -> Result<PathBuf> {
    validate_name(name)?;
    let dir = if global {
        global_dir()?
    } else if let Some(dir) = project_dir(cwd)? {
        dir
    } else {
        let project = crate::projects::ProjectRecord::derive(cwd, None);
        let root = project.git_root.as_deref().map(Path::new).unwrap_or(cwd);
        root.join(".team-machine").join("agents")
    };
    Ok(dir.join(name).join("agent.ts"))
}

pub fn materialize_instructions(name: &str, source_path: &Path, prompt: &str) -> Result<PathBuf> {
    let key = format!(
        "{}-{:016x}",
        name,
        crate::terminal_engine::fnv1a(source_path.to_string_lossy().as_bytes())
    );
    let dir = crate::paths::state_dir()?
        .join("agent-instructions")
        .join(key);
    std::fs::create_dir_all(&dir).with_context(|| {
        format!(
            "create durable agent instruction directory {}",
            dir.display()
        )
    })?;
    let claude = dir.join("CLAUDE.md");
    let body = format!("{}\n", prompt.trim());
    if std::fs::read_to_string(&claude).ok().as_deref() != Some(body.as_str()) {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let temporary = dir.join(format!(".CLAUDE.md.{}.{stamp}.tmp", std::process::id()));
        std::fs::write(&temporary, body)
            .with_context(|| format!("write durable agent instructions {}", temporary.display()))?;
        std::fs::rename(&temporary, &claude)
            .with_context(|| format!("install durable agent instructions {}", claude.display()))?;
    }
    let agents = dir.join("AGENTS.md");
    match std::fs::symlink_metadata(&agents) {
        Ok(metadata) if metadata.file_type().is_symlink() => {}
        Ok(_) => bail!("refusing to replace non-symlink {}", agents.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(unix)]
            std::os::unix::fs::symlink("CLAUDE.md", &agents)
                .with_context(|| format!("link durable agent instructions {}", agents.display()))?;
            #[cfg(not(unix))]
            std::fs::copy(&claude, &agents)
                .with_context(|| format!("copy durable agent instructions {}", agents.display()))?;
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!("inspect durable agent instructions {}", agents.display())
            });
        }
    }
    Ok(claude)
}

fn validate_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 80
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        || matches!(name, "." | "..")
    {
        bail!("agent id `{name}` must contain 1 through 80 ASCII letters, digits, -, _, or .");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_temp_home<T>(run: impl FnOnce(&Path) -> T) -> T {
        crate::test_env::with_temp_team_machine_home(run)
    }

    #[test]
    fn agent_bootstrap_preserves_the_scope_and_owner() {
        {
            assert!(validate_name("agent").is_ok());
            assert!(validate_name("Agent_1.2-alpha").is_ok());
            assert!(validate_name(&"a".repeat(80)).is_ok());

            for invalid in [
                "".to_string(),
                ".".to_string(),
                "..".to_string(),
                "with/slash".to_string(),
                "with\\backslash".to_string(),
                "qualified:agent".to_string(),
                "has space".to_string(),
                "café".to_string(),
                "a".repeat(81),
            ] {
                assert!(
                    validate_name(&invalid).is_err(),
                    "unsafe agent id {invalid:?} was accepted"
                );
            }
        }

        {
            with_temp_home(|home| {
                let config = home.join("config");
                std::fs::create_dir_all(config.join("runners")).expect("runner directory");
                std::fs::write(
                config.join("runners/codex.yaml"),
                "schema: 1\nadapter: codex\ncommand: [codex]\nmode: control\ncapture_provider_raw: true\noptions:\n  approval:\n    type: enum\n    label: Approval\n    values:\n      - value: ask\n        label: Ask\ndefaults:\n  approval: ask\nenvironment:\n  SECRET_VALUE: prompt-catalog-secret\npresentation:\n  label: Codex\n",
            )
            .expect("runner definition");
                std::fs::create_dir_all(config.join("permissions")).expect("permission directory");
                std::fs::write(
                    config.join("permissions/owner.yaml"),
                    "schema: 1\ndelegable_to_repository: true\ngrants: []\n",
                )
                .expect("permission definition");
                let project = tempfile::tempdir().expect("project");
                std::fs::create_dir_all(config.join("profiles/operator"))
                    .expect("global agent directory");
                std::fs::write(
                config.join("profiles/operator/profile.md"),
                "---\nschema: 1\ndescription: Global operator\npermissions: global:owner\nrunner: codex\nspawn_parenting: owned\nlifecycle:\n  activation: manual\n  placement: project\n  restart: never\n  auto_reap: false\n  project_activity: true\nworkspace:\n  kind: project\npresentation:\n  label: Global operator\n---\n\nCoordinate globally.\n",
            )
            .expect("global agent definition");

                let project_agent = project.path().join(".team-machine/agents/operator");
                crate::config_engine::trust_repository_for_tests(project.path());
                std::fs::create_dir_all(&project_agent).expect("project agent directory");
                std::fs::write(
                    project_agent.join("agent.ts"),
                    "import { defineAgent } from 'team-machine'\nexport default defineAgent({ description: 'Project operator', model: 'codex', permissions: 'owner', workspace: 'project', label: 'Project operator' })\n",
                )
                .expect("project agent definition");
                std::fs::write(
                    project_agent.join("instructions.md"),
                    "Coordinate this project.\n",
                )
                .expect("project agent instructions");

                let mut record: crate::session::SessionRecord =
                    serde_json::from_value(serde_json::json!({
                        "id": "ab-agent-catalog",
                        "pid": std::process::id(),
                        "command": ["codex"],
                        "cwd": project.path().display().to_string(),
                        "scope": "agent-catalog",
                        "harness": "codex",
                        "started_at_ms": crate::session::now_ms(),
                        "socket_path": home.join("agent-catalog.sock").display().to_string(),
                        "pty_log_path": home.join("agent-catalog.pty").display().to_string(),
                        "events_path": home.join("agent-catalog.events").display().to_string(),
                        "summary_path": home.join("agent-catalog.summary").display().to_string()
                    }))
                    .expect("session fixture");
                record.agent = Some("project:operator".to_string());
                crate::session::write_record(&record).expect("write live session fixture");
                let other_project = tempfile::tempdir().expect("other project");
                std::fs::create_dir_all(other_project.path().join(".team-machine"))
                    .expect("other project bundle");
                let mut same_named_other_project = record.clone();
                same_named_other_project.id = "ab-other-agent-catalog".to_string();
                same_named_other_project.cwd = other_project.path().to_string_lossy().into_owned();
                same_named_other_project.config_context =
                    Some(other_project.path().to_string_lossy().into_owned());
                same_named_other_project.socket_path = home.join("other-agent-catalog.sock");
                same_named_other_project.pty_log_path = home.join("other-agent-catalog.pty");
                same_named_other_project.events_path = home.join("other-agent-catalog.events");
                same_named_other_project.summary_path = home.join("other-agent-catalog.summary");
                crate::session::write_record(&same_named_other_project)
                    .expect("write other-project session fixture");

                let catalog = catalog(project.path()).expect("agent catalog");
                assert_eq!(catalog.agents.len(), 1);
                let agent = &catalog.agents[0];
                assert_eq!(agent.id, "project:operator");
                assert_eq!(agent.name, "operator");
                assert_eq!(agent.source, "project");
                assert_eq!(agent.description.as_deref(), Some("Project operator"));
                assert_eq!(agent.permissions, "global:owner");
                assert_eq!(agent.runners, vec!["codex".to_string()]);
                assert_eq!(agent.default_runner.as_deref(), Some("codex"));
                assert_eq!(
                    agent.option_defaults.get("approval"),
                    Some(&crate::config_engine::OptionValue::String(
                        "ask".to_string()
                    ))
                );
                assert_eq!(agent.presentation.label, "Project operator");
                assert!(agent.runtime.running);
                assert_eq!(
                    agent.runtime.session_ids,
                    vec!["ab-agent-catalog".to_string()]
                );
                let public = serde_json::to_value(&catalog).expect("serialize public catalog");
                let public_agent = &public["agents"][0];
                assert!(public_agent.get("prompt").is_none());
                assert!(public_agent.get("path").is_none());
                let public_runner = &public["runners"]["runners"][0];
                assert!(public_runner.get("command").is_none());
                assert!(public_runner.get("environment").is_none());
                assert!(public_runner.get("request_body").is_none());
            });
        }

        {
            use std::io::Write;
            use std::net::TcpListener;

            with_temp_home(|home| {
                write_global_operator_fixture(home);
                let project = tempfile::tempdir().expect("project");
                let snapshot = crate::config_engine::runtime_snapshot(project.path())
                    .expect("resolve test snapshot");
                let qualified = snapshot
                    .resolve_agent("operator")
                    .expect("resolve operator")
                    .qualified_id
                    .clone();

                let machine = crate::agent_desired_state::this_machine_id().expect("machine id");
                let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fixture");
                std::fs::write(
                    crate::paths::serve_info_path().expect("serve.info path"),
                    serde_json::to_vec(&crate::serve::ServeInfo {
                        pid: std::process::id(),
                        addr: listener.local_addr().expect("fixture addr").to_string(),
                        token: None,
                        isolated: false,
                    })
                    .expect("serve.info json"),
                )
                .expect("write serve.info");
                // the start addresses this machine's daemon route, not the cloud
                // carrier or another machine.
                let expected_line = format!("POST /api/machines/{machine}/agent-start ");
                let reply_agent = qualified.clone();
                let daemon = std::thread::spawn(move || {
                    let (mut stream, _) =
                        crate::test_loopback::accept_http_request(&listener, &expected_line);
                    let body = serde_json::json!({
                        "machine_id": machine,
                        "payload": {"agent": reply_agent, "session": "p123"},
                    })
                    .to_string();
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                    .expect("fixture reply");
                });
                let started = start_agent_via_local_daemon(&qualified, project.path())
                    .expect("daemon-routed start");
                daemon.join().expect("fixture served");
                assert_eq!(started.as_deref(), Some("p123"));
            });
        }

        {
            with_temp_home(|home| {
                write_global_operator_fixture(home);
                let project = tempfile::tempdir().expect("project");
                crate::config_engine::trust_repository_for_tests(project.path());
                let project_agent = project.path().join(".team-machine/agents/local-fixer");
                std::fs::create_dir_all(&project_agent).expect("project agent directory");
                std::fs::write(
                    project_agent.join("agent.ts"),
                    "import { defineAgent } from 'team-machine'\nexport default defineAgent({ description: 'Project fixer', model: 'codex', permissions: 'owner', workspace: 'project', projectActivity: false, label: 'Project fixer' })\n",
                )
                .expect("project agent definition");
                let snapshot = crate::config_engine::runtime_snapshot(project.path())
                    .expect("resolve test snapshot");
                let qualified = snapshot
                    .resolve_agent("local-fixer")
                    .expect("resolve local-fixer")
                    .qualified_id
                    .clone();
                // no daemon is running here: the refusal must come from the scope
                // check, before any HTTP round trip.
                let error = start_agent_via_local_daemon(&qualified, project.path())
                    .expect_err("project agent has no daemon route");
                let text = format!("{error:#}");
                assert!(
                    text.contains("starts global agents only") && text.contains("respawn"),
                    "unexpected refusal: {text}"
                );
            });
        }
    }

    #[cfg(unix)]
    #[test]
    fn materialized_instructions_are_durable_idempotent_and_non_destructive() {
        with_temp_home(|home| {
            let source = tempfile::tempdir().expect("agent source");
            let source_path = source.path().join("profiles/reviewer/profile.md");
            let claude = materialize_instructions("reviewer", &source_path, "  Review this.  ")
                .expect("materialize instructions");
            let directory = claude.parent().expect("instruction directory");
            let agents = directory.join("AGENTS.md");

            assert!(claude.starts_with(home.join("agent-instructions")));
            assert_eq!(std::fs::read_to_string(&claude).unwrap(), "Review this.\n");
            assert_eq!(std::fs::read_link(&agents).unwrap(), Path::new("CLAUDE.md"));
            assert_eq!(std::fs::read_to_string(&agents).unwrap(), "Review this.\n");

            assert_eq!(
                materialize_instructions("reviewer", &source_path, "Review this.")
                    .expect("repeat materialization"),
                claude
            );
            let mut entries = std::fs::read_dir(directory)
                .unwrap()
                .map(|entry| {
                    entry
                        .unwrap()
                        .file_name()
                        .into_string()
                        .expect("UTF-8 instruction filename")
                })
                .collect::<Vec<_>>();
            entries.sort();
            assert_eq!(
                entries,
                vec!["AGENTS.md".to_string(), "CLAUDE.md".to_string()]
            );

            std::fs::remove_file(&agents).expect("remove test symlink");
            std::fs::write(&agents, "owned by the user\n").expect("write regular AGENTS.md");
            let error = materialize_instructions("reviewer", &source_path, "Review this.")
                .expect_err("regular AGENTS.md must be preserved");
            assert!(format!("{error:#}").contains("refusing to replace non-symlink"));
            assert_eq!(
                std::fs::read_to_string(&agents).unwrap(),
                "owned by the user\n"
            );
        });
    }

    fn write_global_operator_fixture(home: &Path) {
        let config = home.join("config");
        std::fs::create_dir_all(config.join("runners")).expect("runner directory");
        std::fs::write(
            config.join("runners/codex.yaml"),
            "schema: 1\nadapter: codex\ncommand: [codex]\nmode: control\ncapture_provider_raw: true\npresentation:\n  label: Codex\n",
        )
        .expect("runner definition");
        std::fs::create_dir_all(config.join("permissions")).expect("permission directory");
        std::fs::write(
            config.join("permissions/owner.yaml"),
            "schema: 1\ndelegable_to_repository: true\ngrants: []\n",
        )
        .expect("permission definition");
        std::fs::create_dir_all(config.join("profiles/operator")).expect("global agent directory");
        std::fs::write(
            config.join("profiles/operator/profile.md"),
            "---\nschema: 1\ndescription: Global operator\npermissions: global:owner\nrunner: codex\nspawn_parenting: owned\nlifecycle:\n  activation: manual\n  placement: machine\n  restart: never\n  auto_reap: false\n  project_activity: false\nworkspace:\n  kind: project\npresentation:\n  label: Global operator\n---\n\nCoordinate globally.\n",
        )
        .expect("global agent definition");
    }
}
