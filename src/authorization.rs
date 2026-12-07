use std::ffi::OsString;
use std::path::Path;
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::config_engine::{
    ConfigScope, EffectiveConfigSnapshot, PermissionGrant, PermissionScope, PrincipalKind,
    RelationshipScope,
};

pub const ACTOR_CLAIM_VERSION: u16 = 2;
pub const ACTOR_ID_HEADER: &str = "x-team-machine-actor-id";
pub const ACTOR_TOKEN_HEADER: &str = "x-team-machine-actor-token";
pub const LAUNCH_ACTOR_KIND_ENV: &str = "TM_LAUNCH_ACTOR_KIND";
pub(crate) const CLI_ORIGIN_HEADER: &str = "x-team-machine-cli-origin";
pub(crate) static CLI_ORIGIN: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
pub(crate) const SCHEDULED_RUN_ORIGIN: &str = "scheduled-run";

pub(crate) fn cli_origin_proof(key: &crate::machine::Keypair, verb: &str) -> Result<String> {
    let payload = format!("team-machine-cli-v1:{verb}:{}", crate::session::now_ms());
    Ok(format!("{payload}:{}", key.sign(payload.as_bytes())?))
}

pub(crate) fn verify_cli_origin<'a>(proof: &'a str, public_key: &str, now: u64) -> Result<&'a str> {
    let (payload, signature) = proof.rsplit_once(':').context("invalid CLI origin")?;
    let (prefix, timestamp) = payload.rsplit_once(':').context("invalid CLI origin")?;
    let verb = prefix
        .strip_prefix("team-machine-cli-v1:")
        .context("invalid CLI origin")?;
    anyhow::ensure!(
        matches!(
            verb,
            "run" | "resume" | "respawn" | "organize" | "move-to-machine" | SCHEDULED_RUN_ORIGIN
        ),
        "invalid CLI origin"
    );
    let timestamp: u64 = timestamp.parse().context("invalid CLI origin timestamp")?;
    anyhow::ensure!(now.abs_diff(timestamp) <= 60_000, "expired CLI origin");
    crate::machine::verify_signature(public_key, payload.as_bytes(), signature)?;
    Ok(verb)
}

pub(crate) fn refuse_finished_relaunch(
    record: &crate::session::SessionRecord,
    human: bool,
) -> Result<()> {
    anyhow::ensure!(
        record.finished_at_ms.is_none() || human,
        "session `{}` is finished; automatic relaunch is refused; a person can resume it with `tm session resume {}`",
        record.id,
        record.id
    );
    Ok(())
}

pub(crate) fn launch_is_human(kind: Option<&str>) -> Result<bool> {
    let kind = kind
        .map(serde_json::from_str::<ActorKind>)
        .transpose()
        .context("decode authenticated launch actor kind")?;
    Ok(kind.is_some_and(ActorKind::is_human))
}

/// The verified kind of the actor behind a wrapper launch. A verified agent
/// session in the wrapper's own credentials wins, since an agent shell can
/// set any environment; otherwise the kind the resolving caller attested in
/// [`LAUNCH_ACTOR_KIND_ENV`], else the wrapper's own principal.
pub(crate) fn wrapper_launch_actor_kind(
    launch_actor: &Actor,
    attested: Option<&str>,
) -> Result<ActorKind> {
    if launch_actor.kind == ActorKind::AgentSession {
        return Ok(ActorKind::AgentSession);
    }
    Ok(attested
        .map(serde_json::from_str::<ActorKind>)
        .transpose()
        .context("decode authenticated launch actor kind")?
        .unwrap_or(launch_actor.kind))
}
/// How long a minted agent-session claim lives when the engine file says
/// nothing. Configuration owns this policy; see `AuthorizationSettings`.
pub const DEFAULT_SESSION_ACTOR_TTL_MS: u64 = 24 * 60 * 60 * 1_000;
/// The longest lifetime any claim may assert, whatever configuration says.
///
/// This is a bound on a claim we did not mint, so it stays compiled: a claim
/// arriving with a lifetime beyond this is rejected without consulting
/// configuration, which means a bad or hostile engine file cannot widen it.
/// Configuration chooses the issued TTL anywhere at or below it.
pub const MAX_SESSION_ACTOR_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
const TRANSIENT_ACTOR_TTL_MS: u64 = 5 * 60 * 1_000;
const ACTOR_CLOCK_SKEW_MS: u64 = 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    LocalCli,
    HumanDevice,
    AgentSession,
    Service,
}

impl ActorKind {
    pub fn is_human(self) -> bool {
        matches!(self, Self::LocalCli | Self::HumanDevice)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocalCli => "local_cli",
            Self::HumanDevice => "human_device",
            Self::AgentSession => "agent_session",
            Self::Service => "service",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ActorGrant {
    pub action: String,
    pub scope: PermissionScope,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Actor {
    pub claim_version: u16,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) large_model: bool,
    pub kind: ActorKind,
    pub id: String,
    pub grants: Vec<ActorGrant>,
    pub issued_at_ms: u64,
    pub expires_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) permission_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// durable reply source derived from the verified local exec-shell record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_source_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_run_id: Option<String>,
}

impl Actor {
    pub(crate) fn launch_kind(&self) -> ActorKind {
        // the signed cli origin travels with the actor. keep its configured
        // local cli grants while applying service launch policy.
        if self.kind == ActorKind::LocalCli
            && self
                .id
                .strip_prefix("cli:")
                .and_then(|id| id.split_once('@'))
                .is_some_and(|(origin, _)| origin == SCHEDULED_RUN_ORIGIN)
        {
            ActorKind::Service
        } else {
            self.kind
        }
    }

    fn resolved(
        kind: ActorKind,
        id: String,
        grants: &[PermissionGrant],
        now_ms: u64,
        ttl_ms: u64,
    ) -> Self {
        Self {
            reply_source_session: None,
            claim_version: ACTOR_CLAIM_VERSION,
            large_model: false,
            kind,
            id,
            grants: grants
                .iter()
                .map(|grant| ActorGrant {
                    action: grant.action.clone(),
                    scope: grant.scope.clone(),
                })
                .collect(),
            issued_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(ttl_ms),
            machine_id: crate::machine::this_machine_id(),
            project_id: None,
            permission_profile: None,
            parent_id: None,
            team_run_id: None,
        }
    }

    pub fn unprivileged(kind: ActorKind, id: impl Into<String>, now_ms: u64) -> Self {
        Self::resolved(kind, id.into(), &[], now_ms, TRANSIENT_ACTOR_TTL_MS)
    }

    /// tier choice belongs to verified people and the authenticated local
    /// operator channel used by the direct app. this does not prove human
    /// presence or grant any permission or blocked-model exemption.
    pub(crate) fn has_operator_tier_authority(&self) -> bool {
        self.launch_kind().is_human()
            || (self.kind == ActorKind::Service
                && self.machine_id.as_deref().is_some_and(|machine| {
                    !machine.is_empty() && self.id.strip_prefix("daemon-client@") == Some(machine)
                }))
    }

    pub(crate) fn is_current(&self, now_ms: u64) -> bool {
        self.claim_version == ACTOR_CLAIM_VERSION
            && !self.id.trim().is_empty()
            && self.issued_at_ms <= now_ms.saturating_add(ACTOR_CLOCK_SKEW_MS)
            && self.expires_at_ms > now_ms
            && self.expires_at_ms.saturating_sub(self.issued_at_ms) <= MAX_SESSION_ACTOR_TTL_MS
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionAuthorization {
    token: String,
    token_hash: String,
    pub agent: Option<String>,
    pub permissions: String,
    pub permission_override: Option<String>,
}

pub(crate) struct ResolvedSessionBinding<'a> {
    pub agent: Option<&'a crate::config_engine::Sourced<crate::config_engine::AgentRecord>>,
    pub permissions:
        &'a crate::config_engine::Sourced<crate::config_engine::PermissionSetDefinition>,
    pub explicit_permission: bool,
}

pub(crate) fn resolve_model_permission_floor<'a>(
    snapshot: &'a EffectiveConfigSnapshot,
    group: &str,
    base: &crate::config_engine::PermissionSetDefinition,
    agent_scope: Option<ConfigScope>,
) -> Option<&'a crate::config_engine::Sourced<crate::config_engine::PermissionSetDefinition>> {
    let engine = &snapshot.engine.as_ref()?.value;
    if !engine.model_permission_floor_groups.contains(group) {
        return None;
    }
    let floor = snapshot
        .resolve_permission_set(engine.group_permissions.get(group)?, ConfigScope::Global)?;
    if agent_scope == Some(ConfigScope::Project) && !floor.value.delegable_to_repository {
        return None;
    }
    (crate::config_engine::permission_grants_are_subset(&base.grants, &floor.value.grants)
        && !crate::config_engine::permission_grants_are_subset(&floor.value.grants, &base.grants))
    .then_some(floor)
}

pub(crate) fn resolve_session_binding<'a>(
    snapshot: &'a EffectiveConfigSnapshot,
    agent_reference: Option<&str>,
    permission_reference: Option<&str>,
) -> Result<ResolvedSessionBinding<'a>> {
    if agent_reference.is_none() && permission_reference.is_none() {
        bail!("a session must select an agent or permission set");
    }
    let explicit_permission = permission_reference.is_some();
    if let Some(reference) = agent_reference {
        let agent = snapshot.resolve_agent(reference).with_context(|| {
            crate::launch_shorthand::describe_unknown_agent(snapshot, reference)
        })?;
        let agent_permissions = snapshot
            .resolve_permission_set(&agent.value.definition.permissions, agent.scope)
            .with_context(|| {
                format!(
                    "profile `{}` references missing permission set `{}`",
                    agent.qualified_id, agent.value.definition.permissions
                )
            })?;
        let permissions = if let Some(reference) = permission_reference {
            let permissions = snapshot
                .resolve_permission_set(reference, agent.scope)
                .with_context(|| format!("unknown permission set `{reference}`"))?;
            if !crate::config_engine::permission_grants_are_subset(
                &permissions.value.grants,
                &agent_permissions.value.grants,
            ) {
                bail!(
                    "permission set `{}` exceeds agent `{}` authority",
                    permissions.qualified_id,
                    agent.qualified_id
                );
            }
            permissions
        } else {
            agent_permissions
        };
        return Ok(ResolvedSessionBinding {
            agent: Some(agent),
            permissions,
            explicit_permission,
        });
    }

    let reference = permission_reference.expect("checked permission selection");
    let scope = if snapshot.project_root.is_some() {
        ConfigScope::Project
    } else {
        ConfigScope::Global
    };
    let permissions = snapshot
        .resolve_permission_set(reference, scope)
        .with_context(|| format!("unknown permission set `{reference}`"))?;
    Ok(ResolvedSessionBinding {
        agent: None,
        permissions,
        explicit_permission,
    })
}

impl SessionAuthorization {
    #[allow(clippy::too_many_arguments)]
    pub fn mint_for_spawn_from_snapshot(
        session_id: &str,
        snapshot: &EffectiveConfigSnapshot,
        cwd: &Path,
        agent: Option<&str>,
        permissions: Option<&str>,
        model_permission_floor: Option<&str>,
        parent_id: Option<&str>,
        actor: &Actor,
    ) -> Result<Self> {
        let authorization = Self::mint_from_snapshot(
            session_id,
            snapshot,
            agent,
            permissions,
            model_permission_floor,
        )?;
        let permission = snapshot
            .permission_set(&authorization.permissions)
            .with_context(|| {
                format!(
                    "resolved permission set `{}` disappeared",
                    authorization.permissions
                )
            })?;
        authorize_spawn(
            actor,
            &crate::commands::spawn::planned_spawn_target(
                actor,
                cwd,
                crate::machine::this_machine_id().as_deref(),
                parent_id,
            ),
            &permission.value.grants,
            crate::session::now_ms(),
        )?;
        Ok(authorization)
    }

    fn mint_from_snapshot(
        session_id: &str,
        snapshot: &EffectiveConfigSnapshot,
        agent: Option<&str>,
        permissions: Option<&str>,
        model_permission_floor: Option<&str>,
    ) -> Result<Self> {
        let binding = resolve_session_binding(snapshot, agent, permissions)?;
        let agent = binding.agent.map(|agent| agent.qualified_id.clone());
        let base = binding.permissions;
        let effective = model_permission_floor
            .map(|group| {
                resolve_model_permission_floor(
                    snapshot,
                    group,
                    &base.value,
                    binding.agent.map(|agent| agent.scope),
                )
                .context("model permission floor could not be confirmed")
            })
            .transpose()?
            .unwrap_or(base);
        let token = crate::federation::random_hex(32);
        let token_hash = crate::federation::sha256_hex(token.as_bytes());
        let _ = session_id;
        Ok(Self {
            token,
            token_hash,
            agent,
            permission_override: binding
                .explicit_permission
                .then(|| base.qualified_id.clone()),
            permissions: effective.qualified_id.clone(),
        })
    }

    pub fn token_hash(&self) -> &str {
        &self.token_hash
    }

    pub fn env(&self, session_id: &str) -> Vec<(String, OsString)> {
        let mut environment = vec![
            ("TM_SESSION".to_string(), OsString::from(session_id)),
            (
                "TM_PERMISSIONS".to_string(),
                OsString::from(&self.permissions),
            ),
            ("TM_TOKEN".to_string(), OsString::from(&self.token)),
        ];
        if let Some(agent) = &self.agent {
            environment.push(("TM_AGENT".to_string(), OsString::from(agent)));
        }
        environment
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    FleetObserve,
    AccountRead,
    AccountWrite,
    CloudRead,
    CloudAdmin,
    MachineAdmin,
    ComputerUse,
    ComputerForeground,
    NetworkAdmin,
    InboxRead,
    InboxWrite,
    NotificationSend,
    ServiceRegister,
    SpeechTranscribe,
    TaskRead,
    TaskWrite,
    WorkspaceRead,
    WorkspaceWrite,
    SessionContentRead,
    SessionSummaryRead,
    SessionSend,
    SessionSendUrgent,
    SessionHumanInputBypass,
    SessionControl,
    SessionInterrupt,
    SessionSpawn,
    LandingCheck,
    SessionStop,
    SessionPermissionWrite,
    PolicyWrite,
    AutomationWrite,
}

impl Action {
    pub const ALL: [Self; 31] = [
        Self::FleetObserve,
        Self::AccountRead,
        Self::AccountWrite,
        Self::CloudRead,
        Self::CloudAdmin,
        Self::MachineAdmin,
        Self::ComputerUse,
        Self::ComputerForeground,
        Self::NetworkAdmin,
        Self::InboxRead,
        Self::InboxWrite,
        Self::NotificationSend,
        Self::ServiceRegister,
        Self::SpeechTranscribe,
        Self::TaskRead,
        Self::TaskWrite,
        Self::WorkspaceRead,
        Self::WorkspaceWrite,
        Self::SessionContentRead,
        Self::SessionSummaryRead,
        Self::SessionSend,
        Self::SessionSendUrgent,
        Self::SessionHumanInputBypass,
        Self::SessionControl,
        Self::SessionInterrupt,
        Self::SessionSpawn,
        Self::LandingCheck,
        Self::SessionStop,
        Self::SessionPermissionWrite,
        Self::PolicyWrite,
        Self::AutomationWrite,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::FleetObserve => "fleet.observe",
            Self::AccountRead => "account.read",
            Self::AccountWrite => "account.write",
            Self::CloudRead => "cloud.read",
            Self::CloudAdmin => "cloud.admin",
            Self::MachineAdmin => "machine.admin",
            Self::ComputerUse => "computer.use",
            Self::ComputerForeground => "computer.foreground",
            Self::NetworkAdmin => "network.admin",
            Self::InboxRead => "inbox.read",
            Self::InboxWrite => "inbox.write",
            Self::NotificationSend => "notification.send",
            Self::ServiceRegister => "service.register",
            Self::SpeechTranscribe => "speech.transcribe",
            Self::TaskRead => "task.read",
            Self::TaskWrite => "task.write",
            Self::WorkspaceRead => "workspace.read",
            Self::WorkspaceWrite => "workspace.write",
            Self::SessionContentRead => "session.content.read",
            Self::SessionSummaryRead => "session.summary.read",
            Self::SessionSend => "session.send",
            Self::SessionSendUrgent => "session.send.urgent",
            Self::SessionHumanInputBypass => "session.human_input.bypass",
            Self::SessionControl => "session.control",
            Self::SessionInterrupt => "session.interrupt",
            Self::SessionSpawn => "session.spawn",
            Self::LandingCheck => "landing.check",
            Self::SessionStop => "session.stop",
            Self::SessionPermissionWrite => "session.permission.write",
            Self::PolicyWrite => "policy.write",
            Self::AutomationWrite => "automation.write",
        }
    }
}

impl FromStr for Action {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|action| action.as_str() == value)
            .ok_or_else(|| format!("unknown authorization action `{value}`"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resource {
    Network,
    Machine {
        id: String,
    },
    Project {
        id: String,
        machine_id: Option<String>,
    },
    Worktree {
        id: String,
        project_id: Option<String>,
        machine_id: Option<String>,
    },
    Task {
        id: String,
        project_id: Option<String>,
        machine_id: Option<String>,
    },
    Session {
        id: String,
        machine_id: Option<String>,
        project_id: Option<String>,
        parent_id: Option<String>,
        team_run_id: Option<String>,
        /// a human started this session outside the managed agent lifecycle.
        human_launched: bool,
    },
    SpawnTarget {
        machine_id: Option<String>,
        project_id: Option<String>,
        parent_id: Option<String>,
        team_run_id: Option<String>,
    },
}

impl Resource {
    pub fn machine(id: impl Into<String>) -> Self {
        Self::Machine { id: id.into() }
    }

    pub fn project(id: impl Into<String>, machine_id: Option<String>) -> Self {
        Self::Project {
            id: id.into(),
            machine_id,
        }
    }

    pub fn worktree(
        id: impl Into<String>,
        project_id: Option<String>,
        machine_id: Option<String>,
    ) -> Self {
        Self::Worktree {
            id: id.into(),
            project_id,
            machine_id,
        }
    }

    pub fn task(
        id: impl Into<String>,
        project_id: Option<String>,
        machine_id: Option<String>,
    ) -> Self {
        Self::Task {
            id: id.into(),
            project_id,
            machine_id,
        }
    }

    pub fn session(id: impl Into<String>) -> Self {
        let id = id.into();
        match crate::session::load_record(&id) {
            Ok(record) => Self::local_session_record(&record, crate::machine::this_machine_id()),
            Err(_) => Self::Session {
                id,
                machine_id: None,
                project_id: None,
                parent_id: None,
                team_run_id: None,
                human_launched: false,
            },
        }
    }

    pub fn local_session_record(
        record: &crate::session::SessionRecord,
        machine_id: Option<String>,
    ) -> Self {
        let (machine_id, project_id) = local_record_relationships(record, machine_id);
        Self::session_context(
            record.id.clone(),
            machine_id,
            project_id,
            record.parent_id.clone(),
            record.team_run_id.clone(),
            human_launched(record),
        )
    }

    pub fn session_record(record: &crate::session::SessionRecord) -> Self {
        Self::session_context(
            record.id.clone(),
            record.machine_id.clone(),
            record.project_id.clone(),
            record.parent_id.clone(),
            record.team_run_id.clone(),
            human_launched(record),
        )
    }

    pub fn session_context(
        id: impl Into<String>,
        machine_id: Option<String>,
        project_id: Option<String>,
        parent_id: Option<String>,
        team_run_id: Option<String>,
        human_launched: bool,
    ) -> Self {
        Self::Session {
            id: id.into(),
            machine_id,
            project_id,
            parent_id,
            team_run_id,
            human_launched,
        }
    }

    pub fn spawn_target(
        machine_id: Option<String>,
        project_id: Option<String>,
        parent_id: Option<String>,
        team_run_id: Option<String>,
    ) -> Self {
        Self::SpawnTarget {
            machine_id,
            project_id,
            parent_id,
            team_run_id,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::Machine { .. } => "machine",
            Self::Project { .. } => "project",
            Self::Worktree { .. } => "worktree",
            Self::Task { .. } => "task",
            Self::Session { .. } => "session",
            Self::SpawnTarget { .. } => "spawn_target",
        }
    }

    fn id(&self) -> &str {
        match self {
            Self::Network => "network",
            Self::Machine { id }
            | Self::Project { id, .. }
            | Self::Worktree { id, .. }
            | Self::Task { id, .. } => id,
            Self::Session { id, .. } => id,
            Self::SpawnTarget {
                project_id: Some(project_id),
                ..
            } => project_id,
            Self::SpawnTarget {
                machine_id: Some(machine_id),
                ..
            } => machine_id,
            Self::SpawnTarget { .. } => "spawn",
        }
    }

    fn machine_id(&self) -> Option<String> {
        match self {
            Self::Machine { id } => Some(id.clone()),
            Self::Project { machine_id, .. }
            | Self::Worktree { machine_id, .. }
            | Self::Task { machine_id, .. }
            | Self::SpawnTarget { machine_id, .. } => machine_id.clone(),
            Self::Session { machine_id, .. } => machine_id.clone(),
            Self::Network => None,
        }
    }

    fn project_id(&self) -> Option<String> {
        match self {
            Self::Project { id, .. } => Some(id.clone()),
            Self::Worktree { project_id, .. }
            | Self::Task { project_id, .. }
            | Self::SpawnTarget { project_id, .. } => project_id.clone(),
            Self::Session { project_id, .. } => project_id.clone(),
            Self::Network | Self::Machine { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizationDecision {
    pub allowed: bool,
    pub reason: &'static str,
    actor_kind: ActorKind,
    actor_id: String,
    action: Action,
    resource_kind: &'static str,
    resource_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditDecision {
    pub version: u8,
    pub ts_ms: u64,
    pub actor_kind: ActorKind,
    pub actor_id: String,
    pub action: Action,
    pub resource_kind: String,
    pub resource_id: String,
    pub allowed: bool,
    pub reason: String,
}

impl AuthorizationDecision {
    pub fn audit_record(&self, ts_ms: u64) -> AuditDecision {
        AuditDecision {
            version: 1,
            ts_ms,
            actor_kind: self.actor_kind,
            actor_id: self.actor_id.clone(),
            action: self.action,
            resource_kind: self.resource_kind.to_string(),
            resource_id: self.resource_id.clone(),
            allowed: self.allowed,
            reason: self.reason.to_string(),
        }
    }
}

pub fn authorize(
    actor: &Actor,
    action: Action,
    resource: &Resource,
    now_ms: u64,
) -> AuthorizationDecision {
    authorize_action(actor, action, resource, now_ms, false)
}

fn authorize_action(
    actor: &Actor,
    action: Action,
    resource: &Resource,
    now_ms: u64,
    replacing: bool,
) -> AuthorizationDecision {
    let granted = |explicit_only: bool| {
        actor.grants.iter().any(|grant| {
            grant.action == action.as_str()
                && (!explicit_only || matches!(grant.scope, PermissionScope::Resource { .. }))
                && scope_allows(&grant.scope, actor, resource)
        })
    };
    let (allowed, reason) = if !actor.is_current(now_ms) {
        (false, "invalid_or_expired_actor")
    } else if !granted(false) {
        (false, "action_or_scope_missing")
    } else if protects_human_launch(actor, action, resource)
        && !(replacing && actor.large_model)
        && !granted(true)
    {
        (false, "human_launched_target")
    } else {
        (true, "granted")
    };
    AuthorizationDecision {
        allowed,
        reason,
        actor_kind: actor.kind,
        actor_id: actor.id.clone(),
        action,
        resource_kind: resource.kind(),
        resource_id: resource.id().to_string(),
    }
}

pub fn enforce(
    actor: &Actor,
    action: Action,
    resource: &Resource,
    now_ms: u64,
) -> std::result::Result<(), AuthorizationDecision> {
    audit(authorize(actor, action, resource, now_ms), now_ms)
}

pub(crate) fn enforce_replacement(
    actor: &Actor,
    resource: &Resource,
    now_ms: u64,
) -> std::result::Result<(), AuthorizationDecision> {
    audit(
        authorize_action(actor, Action::SessionStop, resource, now_ms, true),
        now_ms,
    )
}

fn audit(
    decision: AuthorizationDecision,
    now_ms: u64,
) -> std::result::Result<(), AuthorizationDecision> {
    let audit = decision.audit_record(now_ms);
    // grants are every fleet read, about 97% of daemon.out.log, and rotated
    // it every few minutes; denials stay visible at the default level.
    macro_rules! record {
        ($level:ident) => {
            tracing::$level!(
                audit_version = audit.version,
                actor_kind = audit.actor_kind.as_str(),
                actor_id = audit.actor_id,
                action = audit.action.as_str(),
                resource_kind = audit.resource_kind,
                resource_id = audit.resource_id,
                allowed = audit.allowed,
                reason = audit.reason,
                "authorization decision"
            )
        };
    }
    if decision.allowed {
        record!(debug);
        Ok(())
    } else {
        record!(info);
        Err(decision)
    }
}

/// An unmanaged session a human principal started or resumed is theirs: an agent's
/// relationship grant (network, machine, project, team, children) does not
/// reach it. Only the session itself or a grant naming that exact session
/// does, so a human who wants an agent to stop it says so in policy.
fn protects_human_launch(actor: &Actor, action: Action, resource: &Resource) -> bool {
    action == Action::SessionStop
        && actor.kind == ActorKind::AgentSession
        && matches!(
            resource,
            Resource::Session { id, human_launched: true, .. } if id != &actor.id
        )
}

pub(crate) fn large_session(record: &crate::session::SessionRecord) -> bool {
    record.model.is_some()
        && crate::policy::load_global_privilege_policy().is_ok_and(|policy| {
            crate::policy::model_effort_allowed(
                &policy.allowed_models,
                record.model.as_deref(),
                crate::tier_admission::caller_effort(record),
            )
        })
}

pub fn human_launched(record: &crate::session::SessionRecord) -> bool {
    // starting a standing agent by hand does not take its lifecycle away from
    // its configured managers. a binding alone is insufficient: ordinary
    // human sessions can also select an agent without opting into management.
    record.launch_actor_kind.is_some_and(ActorKind::is_human)
        && !(record.lifecycle_managed && record.agent.is_some())
}

fn scope_allows(scope: &PermissionScope, actor: &Actor, resource: &Resource) -> bool {
    match (scope, resource) {
        (
            PermissionScope::Resource {
                kind,
                resource: granted,
            },
            _,
        ) => kind.as_str() == resource.kind() && granted == resource.id(),
        (PermissionScope::Relationship(RelationshipScope::Network), _) => true,
        (PermissionScope::Relationship(RelationshipScope::Machine), _) => resource
            .machine_id()
            .is_some_and(|machine_id| Some(machine_id.as_str()) == actor.machine_id.as_deref()),
        (PermissionScope::Relationship(RelationshipScope::Project), _) => resource
            .project_id()
            .is_some_and(|project_id| Some(project_id.as_str()) == actor.project_id.as_deref()),
        (
            PermissionScope::Relationship(RelationshipScope::Team),
            Resource::SpawnTarget { team_run_id, .. },
        ) => team_run_id.is_some() && team_run_id.as_deref() == actor.team_run_id.as_deref(),
        (
            PermissionScope::Relationship(RelationshipScope::Children),
            Resource::SpawnTarget { parent_id, .. },
        ) => parent_id.as_deref() == Some(actor.id.as_str()),
        (
            PermissionScope::Relationship(RelationshipScope::Team),
            Resource::Session { team_run_id, .. },
        ) => team_run_id.is_some() && team_run_id.as_deref() == actor.team_run_id.as_deref(),
        (PermissionScope::Relationship(RelationshipScope::Self_), Resource::Session { id, .. }) => {
            actor.kind == ActorKind::AgentSession && id == &actor.id
        }
        (
            PermissionScope::Relationship(RelationshipScope::Parent),
            Resource::Session { id, .. },
        ) => actor.parent_id.as_deref() == Some(id.as_str()),
        (
            PermissionScope::Relationship(RelationshipScope::Children),
            Resource::Session { id, parent_id, .. },
        ) => parent_id.as_deref() == Some(actor.id.as_str()) || is_descendant_of(id, &actor.id),
        _ => false,
    }
}

pub fn authorize_spawn(
    actor: &Actor,
    target: &Resource,
    delegated: &[PermissionGrant],
    now_ms: u64,
) -> Result<()> {
    if !matches!(target, Resource::SpawnTarget { .. }) {
        bail!("spawn authorization requires a spawn target");
    }
    enforce(actor, Action::SessionSpawn, target, now_ms).map_err(|decision| {
        anyhow::anyhow!(
            "actor `{}` cannot spawn on {} `{}`: {}",
            actor.id,
            target.kind(),
            target.id(),
            decision.reason
        )
    })?;
    if !can_delegate(actor, delegated) {
        bail!(
            "actor `{}` cannot delegate the requested permission set",
            actor.id
        );
    }
    Ok(())
}

pub(crate) fn is_descendant_of(session_id: &str, ancestor_id: &str) -> bool {
    let mut current = session_id.to_string();
    let mut visited = std::collections::HashSet::new();
    while visited.insert(current.clone()) {
        let Ok(record) = crate::session::load_record(&current) else {
            return false;
        };
        let Some(parent) = record.parent_id else {
            return false;
        };
        if parent == ancestor_id {
            return true;
        }
        current = parent;
    }
    false
}

fn local_record_relationships(
    record: &crate::session::SessionRecord,
    fallback_machine_id: Option<String>,
) -> (Option<String>, Option<String>) {
    let machine_id = record.machine_id.clone().or(fallback_machine_id);
    let project_id = record.project_id.clone().or_else(|| {
        Some(
            crate::projects::ProjectRecord::derive(
                crate::session::config_resolution_cwd(record),
                machine_id.as_deref(),
            )
            .project_id,
        )
    });
    (machine_id, project_id)
}

pub fn current_session() -> Option<String> {
    std::env::var("TM_SESSION")
        .ok()
        .filter(|session| !session.is_empty())
}

/// an agent cannot shed its reply identity by stripping its tool environment.
/// this only refuses attribution changes; ancestry never grants authority.
pub(crate) fn verify_send_process_identity(unverified: bool) -> Result<()> {
    if current_session().is_some() && !unverified {
        return Ok(());
    }
    let mut pid = std::process::id();
    for _ in 0..256 {
        if let Some(session_id) = crate::process_env::process_claimed_session(pid)
            && crate::process_env::process_is_owned_by_session(pid, &session_id)
            && let Ok(record) = crate::session::load_record(&session_id)
            && (record.agent.is_some() || record.harness != crate::harness::Harness::Shell)
            && record.state != crate::state::State::Exited
            && record.exited_at_ms.is_none()
            && crate::session::is_record_live_fresh(&record)
        {
            bail!(
                "tm send refuses a sessionless or unverified sender with agent process ancestry; keep TM_SESSION and TM_TOKEN and send with the agent's verified identity"
            );
        }
        let Some(parent) =
            crate::session::pid_parent(pid).filter(|parent| *parent > 1 && *parent != pid)
        else {
            break;
        };
        pid = parent;
    }
    Ok(())
}

/// the session's bearer may be fine while its authority cannot be resolved
/// because the configuration is mid-edit or mid-apply. that is a transient
/// server condition, not a credential verdict: callers answer it as
/// retryable and never tell a holder of a good bearer that it is invalid.
#[derive(Debug)]
pub struct AuthorityUnavailable(pub String);

impl std::fmt::Display for AuthorityUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AuthorityUnavailable {}

/// the reply a daemon gives while it cannot resolve session authority. waiters
/// match this prefix to resume the same read instead of failing the command.
pub const AUTHORITY_UNAVAILABLE_REPLY: &str =
    "session authority temporarily unavailable (configuration could not be loaded); retry";

fn session_authority_snapshot(
    record: &crate::session::SessionRecord,
) -> Result<std::sync::Arc<EffectiveConfigSnapshot>> {
    crate::config_engine::session_authorization_snapshot_debounced(
        crate::session::config_resolution_cwd(record),
    )
    .map_err(|error| anyhow::Error::new(AuthorityUnavailable(format!("{error:#}"))))
}

pub fn verified_session_actor(session_id: &str, token: &str, now_ms: u64) -> Result<Actor> {
    verified_session_actor_inner(session_id, token, now_ms, false)
}

pub fn verified_session_actor_for_terminal_connection(
    session_id: &str,
    token: &str,
    now_ms: u64,
) -> Result<Actor> {
    verified_session_actor_inner(session_id, token, now_ms, true)
}

pub fn refresh_verified_session_actor(actor: &Actor, now_ms: u64) -> Result<Actor> {
    if actor.kind != ActorKind::AgentSession || !actor.is_current(now_ms) {
        bail!("actor session claim is invalid or expired");
    }
    let record = crate::session::load_record(&actor.id).context("unknown actor session")?;
    if record.authorization_token_hash.is_none() {
        bail!("actor grant is revoked");
    }
    if !crate::session::is_record_live(&record) {
        if crate::commands::respawn::successor_handover_in_flight(&actor.id) {
            return Err(anyhow::Error::new(AuthorityUnavailable(format!(
                "respawn handover in flight for `{}`; retry",
                actor.id
            ))));
        }
        bail!("actor grant is revoked");
    }
    let snapshot = session_authority_snapshot(&record)?;
    let permissions = resolve_record_permissions(&snapshot, &record);
    let grants: &[crate::config_engine::PermissionGrant] = permissions
        .map(|permission| permission.value.grants.as_slice())
        .unwrap_or(&[]);
    let mut refreshed = actor.clone();
    refreshed.permission_profile = permissions.map(|permission| permission.qualified_id.clone());
    refreshed.grants = grants
        .iter()
        .map(|grant| ActorGrant {
            action: grant.action.clone(),
            scope: grant.scope.clone(),
        })
        .collect();
    (refreshed.machine_id, refreshed.project_id) =
        local_record_relationships(&record, crate::machine::this_machine_id());
    refreshed.reply_source_session = crate::session::exec_reply_target(&record).map(str::to_string);
    refreshed.large_model = large_session(&record);
    refreshed.parent_id = record.parent_id;
    refreshed.team_run_id = record.team_run_id;
    Ok(refreshed)
}

// the caller supplies this identity only after verifying a local bearer or
// an addressed cloud envelope. ownership and revocation are read here at use
// time; no bearer or cached grant crosses to the source worktree machine.
pub(crate) fn current_owned_session_actor(
    session_id: &str,
    owner_machine_id: &str,
    now_ms: u64,
) -> Result<Actor> {
    if !crate::session_id::is_canonical(session_id)
        || crate::machine::this_machine_id().as_deref() != Some(owner_machine_id)
    {
        bail!("session authority must be read from its current owner machine");
    }
    let record = crate::session::load_record(session_id)?;
    if record.machine_id.as_deref() != Some(owner_machine_id)
        || record.state == crate::state::State::Exited
        || record.exited_at_ms.is_some()
        || crate::session_move::cloud_publish_withheld(session_id)
        || !crate::session::is_record_live_fresh(&record)
    {
        bail!("session ownership or live authority is unconfirmed");
    }
    let mut actor = Actor::unprivileged(ActorKind::AgentSession, session_id, now_ms);
    actor.machine_id = Some(owner_machine_id.into());
    refresh_verified_session_actor(&actor, now_ms)
}

fn verified_session_actor_inner(
    session_id: &str,
    token: &str,
    now_ms: u64,
    require_fresh_liveness: bool,
) -> Result<Actor> {
    let mut parts = token.splitn(3, '~');
    let bearer = parts.next().unwrap_or_default();
    let direct = verified_own_session_actor(session_id, bearer, now_ms, require_fresh_liveness);
    let (Err(error), Some(job_id), Some(secret)) = (&direct, parts.next(), parts.next()) else {
        return direct;
    };
    // only a wait job's own secret, with a transfer receipt, acts as the
    // job's new owner; the revoked bearer alone never does.
    let Some(owner) = crate::commands::wait::transferred_job_owner(job_id, secret, session_id)
    else {
        // the receipt lands when the replacement is ready. while a respawn
        // replaces the armer, a stale session credential pending transfer is mid-handover,
        // not a credential failure, so the waiter retries instead of dying.
        if crate::commands::wait::transfer_receipt_pending(job_id, secret, session_id)
            && crate::commands::respawn::successor_handover_in_flight(session_id)
        {
            return Err(anyhow::Error::new(AuthorityUnavailable(format!(
                "wait transfer pending across respawn of `{session_id}`; retry"
            ))));
        }
        return direct;
    };
    match crate::machine::this_machine_id() {
        Some(machine) => current_owned_session_actor(&owner, &machine, now_ms),
        None => Err(anyhow::anyhow!("{error:#}")),
    }
}

fn verified_own_session_actor(
    session_id: &str,
    token: &str,
    now_ms: u64,
    require_fresh_liveness: bool,
) -> Result<Actor> {
    if session_id.trim().is_empty() || token.trim().is_empty() {
        bail!("missing actor credentials");
    }
    let token_hash = crate::federation::sha256_hex(token.as_bytes());
    let record = crate::session::load_record(session_id).context("unknown actor session")?;
    let stored = record
        .authorization_token_hash
        .as_deref()
        .context("session has no actor bearer")?;
    if !crate::crypto::constant_time_eq(stored.as_bytes(), token_hash.as_bytes()) {
        bail!("invalid actor bearer");
    }
    let live = if require_fresh_liveness {
        crate::session::is_record_live_fresh(&record)
    } else {
        crate::session::is_record_live(&record)
    };
    if !live {
        // the session credential still verifies and only the socket is down while a respawn executor
        // replaces this session: the grant is mid-handover, not revoked, so
        // waiters retry instead of failing the command.
        if crate::commands::respawn::successor_handover_in_flight(session_id) {
            return Err(anyhow::Error::new(AuthorityUnavailable(format!(
                "respawn handover in flight for `{session_id}`; retry"
            ))));
        }
        bail!("actor grant is revoked");
    }
    // actor construction is the use-time revocation boundary. Refresh here so
    // an agent or permission edit applies to this request, then downstream
    // resolution reuses the published snapshot through the registry debounce.
    let snapshot = session_authority_snapshot(&record)?;
    let permissions = resolve_record_permissions(&snapshot, &record);
    let mut actor = Actor::resolved(
        ActorKind::AgentSession,
        record.id.clone(),
        permissions.map_or(&[], |permission| permission.value.grants.as_slice()),
        now_ms,
        snapshot
            .engine
            .as_ref()
            .map_or(DEFAULT_SESSION_ACTOR_TTL_MS, |engine| {
                engine.value.authorization.session_actor_ttl_ms()
            }),
    );
    actor.permission_profile = permissions.map(|permission| permission.qualified_id.clone());
    (actor.machine_id, actor.project_id) =
        local_record_relationships(&record, crate::machine::this_machine_id());
    actor.reply_source_session = crate::session::exec_reply_target(&record).map(str::to_string);
    actor.large_model = large_session(&record);
    actor.parent_id = record.parent_id.clone();
    actor.team_run_id = record.team_run_id.clone();
    Ok(actor)
}

pub(crate) fn resolve_record_permissions<'a>(
    snapshot: &'a EffectiveConfigSnapshot,
    record: &crate::session::SessionRecord,
) -> Option<&'a crate::config_engine::Sourced<crate::config_engine::PermissionSetDefinition>> {
    let mut agent_scope = None;
    let base = if let Some(agent_id) = record.agent.as_deref() {
        let agent = snapshot.resolve_agent(agent_id)?;
        agent_scope = Some(agent.scope);
        let agent_permissions =
            snapshot.resolve_permission_set(&agent.value.definition.permissions, agent.scope)?;
        if let Some(permission_override) = record.permission_override.as_deref() {
            let permission_override = snapshot.permission_set(permission_override)?;
            crate::config_engine::permission_grants_are_subset(
                &permission_override.value.grants,
                &agent_permissions.value.grants,
            )
            .then_some(permission_override)?
        } else {
            agent_permissions
        }
    } else {
        snapshot.permission_set(
            record
                .permission_override
                .as_deref()
                .or(record.permissions.as_deref())?,
        )?
    };
    let floor = record
        .launch_receipt
        .as_ref()
        .and_then(|receipt| receipt.model_permission_floor.as_deref())
        .and_then(|group| resolve_model_permission_floor(snapshot, group, &base.value, agent_scope))
        .filter(|floor| Some(floor.qualified_id.as_str()) == record.permissions.as_deref());
    Some(floor.unwrap_or(base))
}

pub fn principal_actor(
    kind: PrincipalKind,
    subject: Option<&str>,
    cwd: &Path,
    now_ms: u64,
) -> Result<Actor> {
    // principal bindings are authorization state, so each authenticated
    // request explicitly publishes the current candidate before resolving it.
    // other consumers in the same request reuse this registry entry.
    let snapshot = crate::config_engine::refresh_runtime_snapshot(cwd)?;
    actor_from_snapshot(&snapshot, kind, subject, cwd, now_ms)
}

/// `principal_actor` for the global configuration root. The root names no
/// project, so the snapshot comes from the global context and each request skips
/// the cwd canonicalize and `.git` ancestor walk that project discovery costs.
pub fn global_principal_actor(
    kind: PrincipalKind,
    subject: Option<&str>,
    now_ms: u64,
) -> Result<Actor> {
    let snapshot = crate::config_engine::principal_global_snapshot()?;
    actor_from_snapshot(
        &snapshot,
        kind,
        subject,
        &crate::paths::state_dir()?,
        now_ms,
    )
}

fn actor_from_snapshot(
    snapshot: &EffectiveConfigSnapshot,
    kind: PrincipalKind,
    subject: Option<&str>,
    cwd: &Path,
    now_ms: u64,
) -> Result<Actor> {
    let actor_kind = match kind {
        PrincipalKind::LocalCli => ActorKind::LocalCli,
        PrincipalKind::HumanDevice => ActorKind::HumanDevice,
        PrincipalKind::Service => ActorKind::Service,
    };
    let id = subject.unwrap_or("local-cli").to_string();
    let Some(principal) = snapshot.principal_by_identity(kind, subject) else {
        return Ok(Actor::unprivileged(actor_kind, id, now_ms));
    };
    let permission = snapshot
        .resolve_permission_set(&principal.value.permissions, ConfigScope::Global)
        .with_context(|| {
            format!(
                "principal `{}` references missing permission set `{}`",
                principal.id, principal.value.permissions
            )
        })?;
    let mut actor = Actor::resolved(
        actor_kind,
        id,
        &permission.value.grants,
        now_ms,
        TRANSIENT_ACTOR_TTL_MS,
    );
    let project = crate::projects::ProjectRecord::derive(cwd, actor.machine_id.as_deref());
    actor.project_id = Some(project.project_id);
    Ok(actor)
}

/// the bearer a client presents: `TM_TOKEN`, plus the wait job's own secret
/// (`~job~secret`) inside a watcher, which lets the job outlive the arming
/// session once a transfer hands it to a new owner.
pub fn actor_token_from_env() -> Option<String> {
    let token = std::env::var("TM_TOKEN").ok().filter(|t| !t.is_empty())?;
    match std::env::var("TM_WAIT_JOB_TOKEN") {
        Ok(job) if !job.is_empty() => Some(format!("{token}~{job}")),
        _ => Some(token),
    }
}

pub fn local_actor(now_ms: u64) -> Result<Actor> {
    local_actor_for_cwd(
        now_ms,
        &std::env::current_dir().context("read current directory")?,
    )
}

pub fn local_actor_for_cwd(now_ms: u64, cwd: &Path) -> Result<Actor> {
    match (current_session(), actor_token_from_env()) {
        (Some(session_id), Some(token)) => verified_session_actor(&session_id, &token, now_ms),
        (Some(_), None) | (None, Some(_)) => {
            bail!("agent session has incomplete actor credentials")
        }
        (None, None) => {
            let mut actor = principal_actor(PrincipalKind::LocalCli, None, cwd, now_ms)?;
            if CLI_ORIGIN.get() == Some(&SCHEDULED_RUN_ORIGIN) {
                actor.id = format!(
                    "cli:{SCHEDULED_RUN_ORIGIN}@{}",
                    actor.machine_id.as_deref().unwrap_or_default()
                );
            }
            Ok(actor)
        }
    }
}

pub fn enforce_local(action: Action, session_id: &str) -> Result<()> {
    let now_ms = crate::session::now_ms();
    let actor = local_actor(now_ms)?;
    enforce(&actor, action, &Resource::session(session_id), now_ms).map_err(|decision| {
        anyhow::anyhow!(
            "actor `{}` cannot perform {} on session `{session_id}`: {}",
            actor.id,
            action.as_str(),
            decision.reason
        )
    })
}

pub fn can_delegate(actor: &Actor, permissions: &[PermissionGrant]) -> bool {
    permissions.iter().all(|requested| {
        actor.grants.iter().any(|held| {
            held.action == requested.action
                && crate::config_engine::permission_scope_is_subset(&requested.scope, &held.scope)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::Harness;
    use crate::session::{SessionKind, SessionRecord};
    use crate::state::State;
    use crate::test_env::with_temp_team_machine_home;
    use std::collections::BTreeMap;

    fn actor(kind: ActorKind, id: &str, grants: Vec<ActorGrant>) -> Actor {
        Actor {
            reply_source_session: None,
            claim_version: ACTOR_CLAIM_VERSION,
            permission_profile: None,
            large_model: false,
            kind,
            id: id.to_string(),
            grants,
            issued_at_ms: 1_000,
            expires_at_ms: 2_000,
            machine_id: Some("machine-a".to_string()),
            project_id: Some("project-a".to_string()),
            parent_id: Some("parent-a".to_string()),
            team_run_id: Some("team-a".to_string()),
        }
    }

    fn grant(action: Action, scope: PermissionScope) -> ActorGrant {
        ActorGrant {
            action: action.as_str().to_string(),
            scope,
        }
    }

    fn record(id: &str, socket_path: &Path) -> SessionRecord {
        SessionRecord {
            execution_target: None,
            successor_id: None,
            successor_request_id: None,
            successor_committed_at_ms: None,
            provider_threads: Default::default(),
            tier_authority: None,
            compact_at_override: None,
            compact_at: None,
            id: id.to_string(),
            machine_id: Some("machine-a".to_string()),
            project_id: Some("project-a".to_string()),
            worktree_id: None,
            wrapper_pid: None,
            pid: std::process::id(),
            command: vec!["codex".to_string()],
            cwd: "/tmp/project-a".to_string(),
            scope: "project-a".to_string(),
            harness: Harness::Codex,
            kind: SessionKind::Worker,
            headless: true,
            wrapper_protocol_version: None,
            build_sha_short: None,
            build_dirty: false,
            agent: None,
            permissions: None,
            permission_override: None,
            authorization_token_hash: None,
            runner: None,
            runner_mode: None,
            runner_options: std::collections::BTreeMap::new(),
            runner_schema: None,
            agent_commands: Vec::new(),
            config_revision: None,
            launch_receipt: None,
            config_context: None,
            lifecycle_managed: false,
            roster_hidden: Some(false),
            team_run_id: Some("team-a".to_string()),
            parent_id: Some("parent-a".to_string()),
            spawner_id: None,
            has_launched_worker: false,
            workflow: None,
            sidecars_off: false,
            throttle_interval_ms: None,
            chat_controls: Default::default(),
            state: State::Running,
            input_ready_at_ms: Some(1),
            awaiting_answer: false,
            pending_question: None,
            provider_limit_wedge: None,
            awaiting_since_ms: None,
            latest_summary: None,
            activity_status: None,
            last_action: None,
            last_action_ts_ms: None,
            last_agent_message_ts_ms: None,
            title: None,
            slug: None,
            slug_pinned: false,
            harness_session_id: None,
            claude_session_uuids: Vec::new(),
            model: None,
            effort: None,
            privilege_origin: None,
            launch_actor_kind: None,
            started_at_ms: 1,
            last_state_change_ms: 1,
            socket_path: socket_path.to_path_buf(),
            pty_log_path: socket_path.with_extension("pty.log"),
            pty_attempt_start_offset: 0,
            pty_retained_start_offset: 0,
            pty_history_truncated: false,
            pty_history_reaped: None,
            pause: None,
            pty_raw_output: false,
            command_streams: false,
            command_exit_observed_at_ms: None,
            events_path: socket_path.with_extension("events.jsonl"),
            summary_path: socket_path.with_extension("summary.md"),
            exited_at_ms: None,
            terminal_detached_at_ms: None,
            exit_code: None,
            exit_reason: None,
            startup_failed: false,
            claude_config_dir: None,
            provider_env: BTreeMap::new(),
            launch_account: None,
            finished_at_ms: None,
            finish_grace_ms: None,
            finish_backstop: false,
            finish_notified_at_ms: None,
            finish_notice_muted: false,
            finish_result: None,
            finish_refusal: None,
            launch_token: None,
        }
    }

    fn write(root: &Path, relative: &str, body: &str) {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().expect("fixture parent"))
            .expect("create fixture parent");
        std::fs::write(path, body).expect("write fixture");
    }

    #[test]
    fn delegated_grants_require_current_claims_and_scope_membership() {
        {
            let network = actor(
                ActorKind::LocalCli,
                "local-cli",
                vec![grant(
                    Action::SessionSend,
                    PermissionScope::Relationship(RelationshipScope::Network),
                )],
            );
            assert!(
                authorize(
                    &network,
                    Action::SessionSend,
                    &Resource::session("target"),
                    1_500
                )
                .allowed
            );
            assert!(
                !authorize(
                    &network,
                    Action::SessionStop,
                    &Resource::session("target"),
                    1_500
                )
                .allowed
            );
            assert_eq!(
                authorize(
                    &network,
                    Action::SessionSend,
                    &Resource::session("target"),
                    2_000
                )
                .reason,
                "invalid_or_expired_actor"
            );

            let worker = actor(
                ActorKind::AgentSession,
                "worker-1",
                vec![
                    grant(
                        Action::SessionSummaryRead,
                        PermissionScope::Relationship(RelationshipScope::Network),
                    ),
                    grant(
                        Action::SessionContentRead,
                        PermissionScope::Relationship(RelationshipScope::Self_),
                    ),
                ],
            );
            assert!(
                authorize(
                    &worker,
                    Action::SessionSummaryRead,
                    &Resource::session("peer-session-1"),
                    1_500
                )
                .allowed
            );
            assert!(
                !authorize(
                    &worker,
                    Action::SessionContentRead,
                    &Resource::session("peer-session-1"),
                    1_500
                )
                .allowed
            );
            assert!(
                authorize(
                    &worker,
                    Action::SessionContentRead,
                    &Resource::session("worker-1"),
                    1_500
                )
                .allowed
            );

            let explicit = actor(
                ActorKind::Service,
                "service",
                vec![grant(
                    Action::SessionControl,
                    PermissionScope::Resource {
                        kind: crate::config_engine::ExplicitResourceKind::Session,
                        resource: "allowed".to_string(),
                    },
                )],
            );
            assert!(
                authorize(
                    &explicit,
                    Action::SessionControl,
                    &Resource::session("allowed"),
                    1_500
                )
                .allowed
            );
            assert!(
                !authorize(
                    &explicit,
                    Action::SessionControl,
                    &Resource::session("other"),
                    1_500
                )
                .allowed
            );
            assert!(
                !authorize(
                    &explicit,
                    Action::SessionControl,
                    &Resource::task("allowed", None, None),
                    1_500
                )
                .allowed,
                "an explicit session grant must not authorize a task with the same id"
            );
        }

        {
            let machine = actor(
                ActorKind::Service,
                "machine-service",
                vec![grant(
                    Action::FleetObserve,
                    PermissionScope::Relationship(RelationshipScope::Machine),
                )],
            );
            assert!(
                authorize(
                    &machine,
                    Action::FleetObserve,
                    &Resource::machine("machine-a"),
                    1_500,
                )
                .allowed
            );
            assert!(
                authorize(
                    &machine,
                    Action::FleetObserve,
                    &Resource::project("project-b", Some("machine-a".to_string())),
                    1_500,
                )
                .allowed
            );
            assert!(
                !authorize(
                    &machine,
                    Action::FleetObserve,
                    &Resource::machine("machine-b"),
                    1_500,
                )
                .allowed
            );
            assert!(!authorize(&machine, Action::FleetObserve, &Resource::Network, 1_500).allowed);

            let network = actor(
                ActorKind::HumanDevice,
                "owner-device",
                vec![grant(
                    Action::FleetObserve,
                    PermissionScope::Relationship(RelationshipScope::Network),
                )],
            );
            assert!(authorize(&network, Action::FleetObserve, &Resource::Network, 1_500).allowed);
            assert!(
                authorize(
                    &network,
                    Action::FleetObserve,
                    &Resource::machine("machine-b"),
                    1_500,
                )
                .allowed
            );

            let project = actor(
                ActorKind::AgentSession,
                "project-agent",
                vec![grant(
                    Action::FleetObserve,
                    PermissionScope::Relationship(RelationshipScope::Project),
                )],
            );
            assert!(
                authorize(
                    &project,
                    Action::FleetObserve,
                    &Resource::project("project-a", Some("machine-b".to_string())),
                    1_500,
                )
                .allowed
            );
            assert!(
                !authorize(
                    &project,
                    Action::FleetObserve,
                    &Resource::machine("machine-a"),
                    1_500,
                )
                .allowed
            );
            assert!(
                !authorize(
                    &project,
                    Action::FleetObserve,
                    &Resource::project("project-b", Some("machine-a".to_string())),
                    1_500,
                )
                .allowed
            );
        }

        {
            let mut current = actor(
                ActorKind::AgentSession,
                "actor",
                vec![grant(
                    Action::FleetObserve,
                    PermissionScope::Relationship(RelationshipScope::Network),
                )],
            );
            current.claim_version -= 1;
            assert!(!authorize(&current, Action::FleetObserve, &Resource::Network, 1_500).allowed);
            current.claim_version = ACTOR_CLAIM_VERSION;
            current.id.clear();
            assert!(!authorize(&current, Action::FleetObserve, &Resource::Network, 1_500).allowed);
            current.id = "actor".to_string();
            current.issued_at_ms = 100_000;
            current.expires_at_ms = 101_000;
            assert!(!authorize(&current, Action::FleetObserve, &Resource::Network, 1_500).allowed);
            current.issued_at_ms = 1_000;
            current.expires_at_ms = 1_000 + MAX_SESSION_ACTOR_TTL_MS + 1;
            assert!(!authorize(&current, Action::FleetObserve, &Resource::Network, 1_500).allowed);
        }

        {
            let current = actor(
                ActorKind::AgentSession,
                "actor",
                vec![grant(
                    Action::SessionSend,
                    PermissionScope::Relationship(RelationshipScope::Network),
                )],
            );
            assert!(can_delegate(
                &current,
                &[PermissionGrant {
                    action: Action::SessionSend.as_str().to_string(),
                    scope: PermissionScope::Relationship(RelationshipScope::Self_),
                }]
            ));
            assert!(can_delegate(
                &current,
                &[PermissionGrant {
                    action: Action::SessionSend.as_str().to_string(),
                    scope: PermissionScope::Relationship(RelationshipScope::Network),
                }]
            ));
            assert!(can_delegate(
                &current,
                &[PermissionGrant {
                    action: Action::SessionSend.as_str().to_string(),
                    scope: PermissionScope::Resource {
                        kind: crate::config_engine::ExplicitResourceKind::Session,
                        resource: "one-session".to_string(),
                    },
                }]
            ));
            let project_only = actor(
                ActorKind::AgentSession,
                "actor",
                vec![grant(
                    Action::SessionSend,
                    PermissionScope::Relationship(RelationshipScope::Project),
                )],
            );
            assert!(!can_delegate(
                &project_only,
                &[PermissionGrant {
                    action: Action::SessionSend.as_str().to_string(),
                    scope: PermissionScope::Resource {
                        kind: crate::config_engine::ExplicitResourceKind::Session,
                        resource: "unverified".to_string(),
                    },
                }]
            ));
            assert!(!can_delegate(
                &current,
                &[PermissionGrant {
                    action: Action::SessionStop.as_str().to_string(),
                    scope: PermissionScope::Relationship(RelationshipScope::Self_),
                }]
            ));
        }

        {
            let current = actor(
                ActorKind::AgentSession,
                "actor",
                vec![
                    grant(
                        Action::SessionSpawn,
                        PermissionScope::Relationship(RelationshipScope::Project),
                    ),
                    grant(
                        Action::SessionSend,
                        PermissionScope::Relationship(RelationshipScope::Network),
                    ),
                ],
            );
            let same_project = Resource::spawn_target(
                Some("machine-b".to_string()),
                Some("project-a".to_string()),
                Some("actor".to_string()),
                Some("team-a".to_string()),
            );
            let delegated = [PermissionGrant {
                action: Action::SessionSend.as_str().to_string(),
                scope: PermissionScope::Relationship(RelationshipScope::Project),
            }];
            authorize_spawn(&current, &same_project, &delegated, 1_500)
                .expect("same-project spawn with narrowed delegation");

            let other_project = Resource::spawn_target(
                Some("machine-a".to_string()),
                Some("project-b".to_string()),
                Some("actor".to_string()),
                Some("team-a".to_string()),
            );
            assert!(authorize_spawn(&current, &other_project, &delegated, 1_500).is_err());

            let undelegable = [PermissionGrant {
                action: Action::SessionStop.as_str().to_string(),
                scope: PermissionScope::Relationship(RelationshipScope::Self_),
            }];
            assert!(authorize_spawn(&current, &same_project, &undelegable, 1_500).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn session_bearer_checks_hash_liveness_and_current_permission_binding() {
        with_temp_team_machine_home(|home| {
            write(
                home,
                "config/permissions/session.yaml",
                "schema: 1\ngrants:\n  - action: session.send\n    scope: network\n",
            );
            std::fs::create_dir_all(home.join("sessions")).expect("sessions dir");
            let socket = home.join("sessions/actor.sock");
            let _listener = std::os::unix::net::UnixListener::bind(&socket).expect("live socket");
            let mut current = record("actor", &socket);
            current.permissions = Some("global:session".to_string());
            current.config_context = Some(home.to_string_lossy().into_owned());
            current.authorization_token_hash = Some(crate::federation::sha256_hex(b"secret"));
            crate::session::write_record(&current).expect("actor record");

            assert!(verified_session_actor("actor", "wrong", 1_000).is_err());
            let first = verified_session_actor("actor", "secret", 1_000).expect("valid bearer");
            assert!(
                authorize(
                    &first,
                    Action::SessionSend,
                    &Resource::session("target"),
                    1_001
                )
                .allowed
            );

            write(
                home,
                "config/fleet/permissions/session.yaml",
                "schema: 1\ngrants:\n  - action: session.stop\n    scope: network\n",
            );
            std::thread::sleep(std::time::Duration::from_millis(300));
            let rebound = verified_session_actor("actor", "secret", 1_100).expect("rebound bearer");
            assert!(
                !authorize(
                    &rebound,
                    Action::SessionSend,
                    &Resource::session("target"),
                    1_101
                )
                .allowed
            );
            assert!(
                authorize(
                    &rebound,
                    Action::SessionStop,
                    &Resource::session("target"),
                    1_101
                )
                .allowed
            );

            // after migration the grant lives in the tree's copy
            std::fs::write(
                home.join("config/fleet/permissions/session.yaml"),
                "grants: []\n",
            )
            .expect("remove permission");
            std::thread::sleep(std::time::Duration::from_millis(300));
            let revoked = verified_session_actor("actor", "secret", 1_200)
                .expect("valid bearer without grant");
            assert!(revoked.grants.is_empty());
        });
    }

    /// a resume stops the old run before the successor binds its socket. a
    /// A matching session credential in that gap is mid-handover, not revoked: only a real
    /// credential failure may stay a 401, the gap answers retryable.
    #[cfg(unix)]
    #[test]
    fn respawn_handover_bridges_bearer_liveness_gap() {
        with_temp_team_machine_home(|home| {
            std::fs::create_dir_all(home.join("sessions")).expect("sessions dir");
            // old wrapper exited, successor not bound yet: no listener answers.
            let socket = home.join("sessions/handover.sock");
            let mut handover = record("handover", &socket);
            handover.authorization_token_hash = Some(crate::federation::sha256_hex(b"secret"));
            crate::session::write_record(&handover).expect("handover record");
            let refresh_actor = actor(ActorKind::AgentSession, "handover", Vec::new());

            // a wrong session credential stays a credential failure even mid-handover.
            let err = verified_session_actor("handover", "wrong", 1_000).expect_err("wrong bearer");
            assert_eq!(format!("{err:#}"), "invalid actor bearer");

            // no respawn in flight: a dead socket stays revoked.
            let err = verified_session_actor("handover", "secret", 1_100).expect_err("dead socket");
            assert_eq!(format!("{err:#}"), "actor grant is revoked");
            let err = refresh_verified_session_actor(&refresh_actor, 1_500)
                .expect_err("dead socket refresh");
            assert_eq!(format!("{err:#}"), "actor grant is revoked");

            // unsettled operation receipt for this predecessor.
            let ops = crate::paths::state_dir()
                .expect("state dir")
                .join("respawn-operations");
            std::fs::create_dir_all(&ops).expect("respawn operations dir");
            let receipt = ops.join("handover-op.json");
            let creator =
                serde_json::to_value(crate::events::ActionActor::system("test")).expect("creator");
            let write_receipt = |error: Option<&str>| {
                std::fs::write(
                    &receipt,
                    serde_json::json!({
                        "predecessor": "handover",
                        "request_id": "req",
                        "fingerprint": "fp",
                        "creator": creator,
                        "result": None::<String>,
                        "error": error,
                    })
                    .to_string(),
                )
                .expect("respawn receipt");
            };
            write_receipt(None);
            let identity = crate::federation::sha256_hex("handover".as_bytes());
            let lock_path = ops.join(format!("predecessor-{identity}.lock"));

            // receipt without a live executor (lock free): still revoked.
            let err =
                verified_session_actor("handover", "secret", 1_200).expect_err("executor gone");
            assert_eq!(format!("{err:#}"), "actor grant is revoked");

            // live executor holding the predecessor lock: retryable, never invalid.
            let _executor = crate::session_id::FileLock::acquire(&lock_path).expect("lock");
            let err =
                verified_session_actor("handover", "secret", 1_300).expect_err("handover gap");
            assert!(
                err.downcast_ref::<AuthorityUnavailable>().is_some(),
                "handover must be retryable, got {err:#}"
            );
            let err = refresh_verified_session_actor(&refresh_actor, 1_500)
                .expect_err("handover refresh gap");
            assert!(
                err.downcast_ref::<AuthorityUnavailable>().is_some(),
                "handover refresh must be retryable, got {err:#}"
            );

            // errored operation: no successor is coming, back to revoked.
            write_receipt(Some("launch failed"));
            let err =
                verified_session_actor("handover", "secret", 1_400).expect_err("errored respawn");
            assert_eq!(format!("{err:#}"), "actor grant is revoked");

            // a same-id resume minted a new session credential while the watcher's
            // transfer receipt is still pending: its polls carry the stale
            // credential plus the job's own secret. retryable mid-handover,
            // invalid after.
            let rotated_socket = home.join("sessions/rotated.sock");
            let mut rotated = record("rotated", &rotated_socket);
            rotated.authorization_token_hash =
                Some(crate::federation::sha256_hex(b"rotated-bearer"));
            crate::session::write_record(&rotated).expect("rotated record");
            // live pids keep the load-time orphan reconcile from failing the job.
            let live = std::process::id();
            let live_start = crate::windows::process_started_ms(live);
            let running = crate::commands::wait::WaitJob {
                id: "w-pend".to_string(),
                command: "sleep 90".to_string(),
                cwd: "/".to_string(),
                label: None,
                message: None,
                session: Some("rotated".to_string()),
                started_at_ms: 1_000,
                timeout_ms: 90_000,
                wall_timeout_ms: None,
                state: crate::commands::wait::WaitState::Running,
                pid: Some(live),
                pid_started_ms: live_start,
                supervisor_pid: Some(live),
                supervisor_started_ms: live_start,
                supervisor_armed_at_ms: None,
                exit_code: None,
                signal: None,
                signal_name: None,
                finished_at_ms: None,
                wake: None,
                read_bytes: None,
                wake_pending: false,
                recovery: None,
                progress_at_ms: None,
                observed_at_ms: None,
                observed_summary: None,
                remote_commands: Vec::new(),
            };
            crate::commands::wait::store_job(&running).expect("arm job");
            std::fs::write(
                crate::commands::wait::delegation_path("w-pend").expect("delegate path"),
                "job-secret\nrotated\n",
            )
            .expect("delegate file");
            std::fs::write(
                ops.join("rotated-op.json"),
                serde_json::json!({
                    "predecessor": "rotated",
                    "request_id": "req",
                    "fingerprint": "fp",
                    "creator": creator,
                    "result": None::<String>,
                    "error": None::<String>,
                })
                .to_string(),
            )
            .expect("respawn receipt");
            let rotated_identity = crate::federation::sha256_hex("rotated".as_bytes());
            let rotated_lock = ops.join(format!("predecessor-{rotated_identity}.lock"));
            let _rotated_executor =
                crate::session_id::FileLock::acquire(&rotated_lock).expect("lock");
            let err = verified_session_actor("rotated", "secret~w-pend~job-secret", 1_500)
                .expect_err("pending transfer gap");
            assert!(
                err.downcast_ref::<AuthorityUnavailable>().is_some(),
                "pending transfer must be retryable, got {err:#}"
            );
            drop(_rotated_executor);
            let err = verified_session_actor("rotated", "secret~w-pend~job-secret", 1_600)
                .expect_err("no handover");
            assert_eq!(format!("{err:#}"), "invalid actor bearer");
        });
    }

    #[cfg(unix)]
    #[test]
    fn verified_agent_stop_of_a_stored_human_launch_is_refused() {
        with_temp_team_machine_home(|home| {
            write(
                home,
                "config/permissions/session.yaml",
                "schema: 1\ngrants:\n  - action: session.stop\n    scope: network\n",
            );
            std::fs::create_dir_all(home.join("sessions")).expect("sessions dir");
            let socket = home.join("sessions/stopper.sock");
            let _listener = std::os::unix::net::UnixListener::bind(&socket).expect("live socket");
            write(
                home,
                "config/hooks.yaml",
                "privilege:\n  allowed_models:\n    - model_regex: ^fixture-large$\n",
            );
            let mut stopper = record("stopper", &socket);
            stopper.model = Some("fixture-large".into());
            stopper.permissions = Some("global:session".to_string());
            stopper.config_context = Some(home.to_string_lossy().into_owned());
            stopper.authorization_token_hash = Some(crate::federation::sha256_hex(b"secret"));
            crate::session::write_record(&stopper).expect("stopper record");
            for (id, kind, managed, agent) in [
                ("human-lane", Some(ActorKind::LocalCli), false, None),
                ("agent-lane", Some(ActorKind::AgentSession), false, None),
                (
                    "managed-lane",
                    Some(ActorKind::LocalCli),
                    true,
                    Some("global:standing"),
                ),
                (
                    "bound-human",
                    Some(ActorKind::HumanDevice),
                    false,
                    Some("global:standing"),
                ),
                ("unbound-managed", Some(ActorKind::LocalCli), true, None),
            ] {
                let mut lane = record(id, &home.join(format!("sessions/{id}.sock")));
                lane.parent_id = None;
                lane.launch_actor_kind = kind;
                lane.lifecycle_managed = managed;
                lane.agent = agent.map(str::to_string);
                crate::session::write_record(&lane).expect("lane record");
            }

            let verified = verified_session_actor("stopper", "secret", 1_000).expect("bearer");
            let human = authorize(
                &verified,
                Action::SessionStop,
                &Resource::session("human-lane"),
                1_001,
            );
            assert_eq!(
                (human.allowed, human.reason),
                (false, "human_launched_target")
            );
            let human_target = Resource::session("human-lane");
            assert!(enforce_replacement(&verified, &human_target, 1_001).is_ok());
            let mut small = verified.clone();
            small.large_model = false;
            assert!(enforce_replacement(&small, &human_target, 1_001).is_err());
            assert!(
                authorize(
                    &verified,
                    Action::SessionStop,
                    &Resource::session("agent-lane"),
                    1_001
                )
                .allowed
            );
            assert!(
                authorize(
                    &verified,
                    Action::SessionStop,
                    &Resource::session("managed-lane"),
                    1_001
                )
                .allowed
            );
            for id in ["bound-human", "unbound-managed"] {
                assert_eq!(
                    authorize(
                        &verified,
                        Action::SessionStop,
                        &Resource::session(id),
                        1_001
                    )
                    .reason,
                    "human_launched_target"
                );
            }
            // after migration the grant lives in the tree's copy
            std::fs::write(
                home.join("config/fleet/permissions/session.yaml"),
                "grants: []\n",
            )
            .expect("revoke stop grant");
            std::thread::sleep(std::time::Duration::from_millis(300));
            let revoked = verified_session_actor("stopper", "secret", 1_100).expect("live actor");
            assert_eq!(
                authorize(
                    &revoked,
                    Action::SessionStop,
                    &Resource::session("managed-lane"),
                    1_101
                )
                .reason,
                "action_or_scope_missing"
            );
            drop(_listener);
            assert!(
                verified_session_actor_for_terminal_connection("stopper", "secret", 1_200).is_err()
            );
            assert!(verified_session_actor("unknown-owner", "secret", 1_200).is_err());
        });
    }
}
