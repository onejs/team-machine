//! executable authorization inventory for the daemon's routed surface.
//!
//! the outer HTTP middleware consumes the credential class for every request
//! and rejects product routes that are absent from this registry. handlers keep
//! resolving concrete session, project, worktree, task, and spawn resources,
//! because those relationships are not trustworthy until the request payload
//! and durable records have been loaded.

use axum::http::Method;

use crate::authorization::Action;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteCredential {
    /// no transport credential and no configured principal.
    Public,
    /// the daemon bearer is required when configured, but no product action is.
    Transport,
    /// the route resolves a configured principal and checks the listed actions.
    Principal,
    /// the handler or protocol verifies its own narrower credential.
    SelfAuthenticated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteResource {
    ActionPublic,
    RouteCredential,
    Network,
    LocalMachine,
    BoundMachine,
    SelectedMachine,
    Session,
    Project,
    Worktree,
    Task,
    SpawnTarget,
    HandlerResolved,
}

#[derive(Debug, Clone, Copy)]
pub struct RouteAuthorizationRule {
    pub method: &'static str,
    pub path: &'static str,
    pub credential: RouteCredential,
    /// the complete set of actions this route may require. conditional checks
    /// are resolved by the handler against the request's concrete resource.
    pub actions: &'static [Action],
    pub resource: RouteResource,
}

macro_rules! rule {
    ($method:literal, $path:literal, $credential:ident, $resource:ident, [$($action:ident),* $(,)?]) => {
        RouteAuthorizationRule {
            method: $method,
            path: $path,
            credential: RouteCredential::$credential,
            actions: &[$(Action::$action),*],
            resource: RouteResource::$resource,
        }
    };
    ($method:literal, $path:literal, $credential:ident, $resource:ident, $actions:ident) => {
        RouteAuthorizationRule {
            method: $method,
            path: $path,
            credential: RouteCredential::$credential,
            actions: $actions,
            resource: RouteResource::$resource,
        }
    };
}

/// the leading actions gate every Zero subscription. the remaining actions
/// are enforced by the canonical daemon handlers when a mutation is applied.
pub const ZERO_SUBSCRIPTION_ACTION_COUNT: usize = 5;
pub const ZERO_ROUTE_ACTIONS: &[Action] = &[
    Action::FleetObserve,
    Action::InboxRead,
    Action::SessionContentRead,
    Action::TaskRead,
    Action::WorkspaceRead,
    Action::InboxWrite,
    Action::SessionSend,
    Action::SessionControl,
    Action::SessionStop,
    Action::TaskWrite,
];

/// operations accepted after a websocket upgrade. each frame resolves its
/// concrete session before enforcing the corresponding action.
pub const WS_OPERATION_ACTIONS: &[Action] = &[
    Action::SessionContentRead,
    Action::SessionSend,
    Action::SessionControl,
];

/// exact method and path inventory for every daemon route. a `GET` rule also
/// covers the protocol-defined `HEAD` form that axum installs automatically.
/// `*` is used only where a nested protocol or reverse proxy accepts arbitrary
/// HTTP verbs.
pub const ROUTE_AUTHORIZATION_INVENTORY: &[RouteAuthorizationRule] = &[
    rule!("GET", "/health", Public, ActionPublic, []),
    rule!("GET", "/doc", Transport, ActionPublic, []),
    rule!("GET", "/api/version", Transport, ActionPublic, []),
    rule!(
        "GET",
        "/api/connect-profile",
        SelfAuthenticated,
        RouteCredential,
        []
    ),
    rule!(
        "POST",
        "/api/cloud/connect-profile",
        SelfAuthenticated,
        RouteCredential,
        []
    ),
    rule!(
        "POST",
        "/api/cloud/trusted-devices",
        SelfAuthenticated,
        RouteCredential,
        []
    ),
    rule!(
        "GET",
        "/api/cloud/trusted-devices/requests/{request_id}",
        SelfAuthenticated,
        RouteCredential,
        []
    ),
    rule!("GET", "/federation", SelfAuthenticated, HandlerResolved, []),
    rule!(
        "GET",
        "/federation/terminal",
        SelfAuthenticated,
        HandlerResolved,
        WS_OPERATION_ACTIONS
    ),
    rule!(
        "POST",
        "/pair/{token}",
        SelfAuthenticated,
        RouteCredential,
        []
    ),
    rule!(
        "GET",
        "/api/endpoints",
        Principal,
        LocalMachine,
        [FleetObserve]
    ),
    rule!(
        "GET",
        "/api/fleet/endpoints",
        Principal,
        LocalMachine,
        [FleetObserve]
    ),
    rule!(
        "POST",
        "/api/context/deploy",
        Principal,
        SelectedMachine,
        [PolicyWrite]
    ),
    rule!(
        "POST",
        "/api/context/propose",
        Principal,
        SelectedMachine,
        [PolicyWrite]
    ),
    rule!(
        "GET",
        "/api/config",
        Principal,
        SelectedMachine,
        [FleetObserve]
    ),
    rule!(
        "GET",
        "/api/fleet/policies",
        Principal,
        LocalMachine,
        [FleetObserve]
    ),
    rule!(
        "POST",
        "/api/fleet/policies",
        Principal,
        LocalMachine,
        [PolicyWrite]
    ),
    rule!(
        "PUT",
        "/api/config/speech",
        Principal,
        LocalMachine,
        [PolicyWrite]
    ),
    rule!(
        "PUT",
        "/api/config/{folder}/{name}",
        Principal,
        LocalMachine,
        [AutomationWrite, PolicyWrite]
    ),
    rule!(
        "POST",
        "/api/local-health/refresh",
        Principal,
        LocalMachine,
        [FleetObserve]
    ),
    rule!(
        "POST",
        "/api/messenger/telegram/setups",
        Principal,
        LocalMachine,
        [PolicyWrite]
    ),
    rule!(
        "GET",
        "/api/messenger/telegram/setups/{id}",
        Principal,
        LocalMachine,
        [PolicyWrite]
    ),
    rule!(
        "DELETE",
        "/api/messenger/telegram/setups/{id}",
        Principal,
        LocalMachine,
        [PolicyWrite]
    ),
    rule!(
        "DELETE",
        "/api/messenger/accounts/{id}",
        Principal,
        LocalMachine,
        [PolicyWrite]
    ),
    rule!(
        "GET",
        "/api/messenger/accounts/{id}/binding",
        Principal,
        HandlerResolved,
        [SessionContentRead]
    ),
    rule!(
        "POST",
        "/api/messenger/accounts/{id}/inbound",
        Principal,
        HandlerResolved,
        [SessionSend]
    ),
    rule!(
        "GET",
        "/api/messenger/accounts/{id}/inbox",
        Principal,
        HandlerResolved,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/messenger/accounts/{id}/inbox-file/{item}",
        Principal,
        HandlerResolved,
        [SessionContentRead]
    ),
    rule!(
        "POST",
        "/api/messenger/accounts/{id}/post",
        Principal,
        HandlerResolved,
        [SessionSend]
    ),
    rule!(
        "POST",
        "/api/messenger/accounts/{id}/react",
        Principal,
        HandlerResolved,
        [SessionSend]
    ),
    rule!(
        "GET",
        "/api/runners",
        Principal,
        SelectedMachine,
        [FleetObserve]
    ),
    rule!(
        "GET",
        "/api/agents",
        Principal,
        SelectedMachine,
        [FleetObserve]
    ),
    rule!(
        "GET",
        "/api/fleet-loops",
        Principal,
        BoundMachine,
        [CloudRead]
    ),
    rule!(
        "POST",
        "/api/fleet-loops/{op}",
        Principal,
        BoundMachine,
        [CloudAdmin]
    ),
    rule!(
        "GET",
        "/api/cloud/rows",
        Principal,
        BoundMachine,
        [CloudRead]
    ),
    rule!(
        "POST",
        "/api/cloud/ack",
        Principal,
        BoundMachine,
        [CloudAdmin]
    ),
    rule!(
        "POST",
        "/api/cloud/ack/rewind",
        Principal,
        BoundMachine,
        [CloudAdmin]
    ),
    rule!(
        "POST",
        "/api/cloud/refused",
        Principal,
        BoundMachine,
        [CloudAdmin]
    ),
    rule!(
        "GET",
        "/api/cloud/route-candidates",
        Principal,
        BoundMachine,
        [CloudRead]
    ),
    rule!(
        "GET",
        "/api/cloud/identity",
        Principal,
        LocalMachine,
        [CloudRead]
    ),
    rule!(
        "GET",
        "/api/cloud/commands/{command_id}",
        Principal,
        LocalMachine,
        [CloudRead]
    ),
    rule!(
        "POST",
        "/api/cloud/fleet-interface/register",
        Principal,
        BoundMachine,
        [CloudAdmin]
    ),
    rule!(
        "POST",
        "/api/cloud/sites/{site_id}/proxy",
        Principal,
        Session,
        [WorkspaceRead]
    ),
    rule!(
        "GET",
        "/api/cloud/trusted-devices",
        Principal,
        BoundMachine,
        [CloudRead]
    ),
    rule!(
        "GET",
        "/api/cloud/encryption-recipients",
        Principal,
        BoundMachine,
        [CloudRead]
    ),
    rule!(
        "GET",
        "/api/cloud/fleet-membership",
        Principal,
        BoundMachine,
        [CloudRead]
    ),
    rule!(
        "POST",
        "/api/cloud/fleet-membership",
        Principal,
        BoundMachine,
        [CloudAdmin]
    ),
    rule!(
        "GET",
        "/api/accounts",
        Principal,
        LocalMachine,
        [AccountRead, AccountWrite]
    ),
    rule!(
        "POST",
        "/api/alerts",
        Principal,
        HandlerResolved,
        [NotificationSend]
    ),
    rule!(
        "GET",
        "/api/permissions",
        Principal,
        LocalMachine,
        [MachineAdmin]
    ),
    rule!(
        "POST",
        "/api/permissions/grant",
        Principal,
        LocalMachine,
        [MachineAdmin]
    ),
    rule!(
        "GET",
        "/api/alerts/route",
        Principal,
        LocalMachine,
        [FleetObserve]
    ),
    rule!("GET", "/api/inbox", Principal, LocalMachine, [InboxRead]),
    rule!(
        "GET",
        "/api/inbox/{id}",
        Principal,
        LocalMachine,
        [InboxRead]
    ),
    rule!(
        "POST",
        "/api/inbox/notify",
        Principal,
        HandlerResolved,
        [NotificationSend]
    ),
    rule!(
        "POST",
        "/api/inbox/federate",
        Principal,
        LocalMachine,
        [InboxWrite]
    ),
    rule!(
        "POST",
        "/api/inbox/answer",
        Principal,
        LocalMachine,
        [InboxWrite]
    ),
    rule!(
        "GET",
        "/api/scopes",
        Principal,
        LocalMachine,
        [FleetObserve]
    ),
    rule!(
        "GET",
        "/api/fleet/launch-lookup",
        Principal,
        LocalMachine,
        [FleetObserve]
    ),
    rule!(
        "POST",
        "/api/fleet/launch-settle",
        Principal,
        LocalMachine,
        [SessionSpawn]
    ),
    rule!(
        "GET",
        "/api/fleet/coordinator-reconnect",
        Principal,
        Network,
        [FleetObserve]
    ),
    rule!(
        "GET",
        "/api/fleet/drift",
        Principal,
        Network,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/fleet/usage",
        Principal,
        Network,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/usage",
        Principal,
        Network,
        [SessionContentRead]
    ),
    rule!(
        "POST",
        "/api/fleet/search",
        Principal,
        Network,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/fleet/snapshot",
        Principal,
        Network,
        [FleetObserve]
    ),
    rule!(
        "POST",
        "/api/fleet/spawn-preview",
        Principal,
        Network,
        [SessionContentRead]
    ),
    rule!("GET", "/api/sessions", Principal, Network, [FleetObserve]),
    rule!(
        "POST",
        "/api/search",
        Principal,
        Network,
        [SessionContentRead]
    ),
    rule!(
        "POST",
        "/api/spawn-preview",
        Principal,
        Network,
        [SessionContentRead]
    ),
    rule!(
        "POST",
        "/api/drift",
        Principal,
        Network,
        [SessionContentRead]
    ),
    rule!(
        "POST",
        "/api/summaries",
        Principal,
        Network,
        [SessionSummaryRead]
    ),
    rule!(
        "GET",
        "/api/sessions/{id}",
        Principal,
        Session,
        [FleetObserve]
    ),
    rule!(
        "GET",
        "/api/sessions/{id}/context",
        Principal,
        Session,
        [SessionContentRead, SessionSummaryRead]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/workflow-runs",
        Principal,
        Session,
        [SessionContentRead, SessionControl]
    ),
    rule!(
        "GET",
        "/api/sessions/{id}/workflow-runs/{run_id}",
        Principal,
        Session,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/sessions/{id}/terminal/diag",
        Principal,
        Session,
        [FleetObserve]
    ),
    rule!(
        "GET",
        "/api/sessions/{id}/terminal",
        Principal,
        Session,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/sessions/{id}/capability/terminal",
        Principal,
        Session,
        [SessionControl]
    ),
    rule!(
        "GET",
        "/api/sessions/{id}/transcript",
        Principal,
        Session,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/sessions/{id}/output",
        Principal,
        Session,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/sessions/{id}/transcript-detail",
        Principal,
        Session,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/sessions/{id}/export",
        Principal,
        Session,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/sessions/{id}/turns",
        Principal,
        Session,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/sessions/{id}/timeline",
        Principal,
        Session,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/sessions/{id}/changes",
        Principal,
        Session,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/sessions/{id}/diff",
        Principal,
        Session,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/sessions/{id}/git",
        Principal,
        Session,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/sessions/{id}/commits",
        Principal,
        Session,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/sessions/{id}/chunks",
        Principal,
        Session,
        [SessionSummaryRead]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/chunks",
        Principal,
        Session,
        [SessionControl]
    ),
    rule!(
        "GET",
        "/api/sessions/{id}/source",
        Principal,
        Session,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/sessions/{id}/servers",
        Principal,
        Session,
        [SessionContentRead]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/mail/send",
        Principal,
        Session,
        [SessionSend]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/mail/withdraw",
        Principal,
        Session,
        [SessionSend]
    ),
    rule!(
        "GET",
        "/api/commits/{sha}",
        Principal,
        HandlerResolved,
        [WorkspaceRead]
    ),
    rule!(
        "GET",
        "/api/commits/{sha}/diff",
        Principal,
        HandlerResolved,
        [WorkspaceRead]
    ),
    rule!("GET", "/api/projects", Principal, Network, [WorkspaceRead]),
    rule!(
        "GET",
        "/api/projects/{id}",
        Principal,
        Project,
        [WorkspaceRead]
    ),
    rule!(
        "GET",
        "/api/projects/{id}/sessions",
        Principal,
        Project,
        [FleetObserve]
    ),
    rule!(
        "GET",
        "/api/projects/{id}/worktrees",
        Principal,
        Project,
        [WorkspaceRead]
    ),
    rule!(
        "POST",
        "/api/projects/{id}/worktrees",
        Principal,
        Project,
        [WorkspaceWrite]
    ),
    rule!(
        "GET",
        "/api/projects/{id}/servers",
        Principal,
        Project,
        [WorkspaceRead]
    ),
    rule!(
        "GET",
        "/api/worktrees/{id}",
        Principal,
        Worktree,
        [WorkspaceRead]
    ),
    rule!(
        "GET",
        "/api/worktrees/{id}/sessions",
        Principal,
        Worktree,
        [FleetObserve]
    ),
    rule!("POST", "/api/spawn", Principal, SpawnTarget, [SessionSpawn]),
    rule!(
        "GET",
        "/api/spawn/inventory",
        Principal,
        LocalMachine,
        [FleetObserve]
    ),
    rule!(
        "POST",
        "/api/worktrees/adopt",
        Principal,
        HandlerResolved,
        [WorkspaceWrite]
    ),
    rule!(
        "POST",
        "/api/worktrees/attachment-relay",
        Principal,
        HandlerResolved,
        [WorkspaceWrite]
    ),
    rule!(
        "POST",
        "/api/worktrees/adopt-remote",
        Principal,
        HandlerResolved,
        [WorkspaceWrite]
    ),
    rule!(
        "POST",
        "/api/worktrees/release",
        Principal,
        HandlerResolved,
        [WorkspaceWrite]
    ),
    rule!(
        "POST",
        "/api/worktrees/release-remote",
        Principal,
        HandlerResolved,
        [WorkspaceWrite]
    ),
    rule!(
        "POST",
        "/api/worktrees/remove",
        Principal,
        HandlerResolved,
        [WorkspaceWrite]
    ),
    rule!(
        "POST",
        "/api/worktrees/remove-remote",
        Principal,
        HandlerResolved,
        [WorkspaceWrite]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/worktree-authority",
        Principal,
        HandlerResolved,
        [WorkspaceWrite]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/respawn",
        Principal,
        HandlerResolved,
        [SessionStop, SessionSpawn, SessionPermissionWrite]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/respawn-relay",
        Principal,
        HandlerResolved,
        [SessionStop, SessionSpawn, SessionPermissionWrite]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/resume",
        Principal,
        HandlerResolved,
        [SessionStop, SessionSpawn, SessionPermissionWrite]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/resume-relay",
        Principal,
        HandlerResolved,
        [SessionStop, SessionSpawn, SessionPermissionWrite]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/respawn-abandon",
        Principal,
        HandlerResolved,
        [SessionStop]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/respawn-settle",
        Principal,
        HandlerResolved,
        [SessionStop]
    ),
    rule!(
        "GET",
        "/api/worktrees/{id}/git",
        Principal,
        Worktree,
        [WorkspaceRead]
    ),
    rule!(
        "GET",
        "/api/worktrees/{id}/git/review",
        Principal,
        Worktree,
        [WorkspaceRead]
    ),
    rule!(
        "POST",
        "/api/worktrees/{id}/git/review",
        Principal,
        Worktree,
        [WorkspaceWrite]
    ),
    rule!(
        "GET",
        "/api/worktrees/{id}/diff",
        Principal,
        Worktree,
        [WorkspaceRead]
    ),
    rule!(
        "POST",
        "/api/worktrees/{id}/spawn",
        Principal,
        SpawnTarget,
        [SessionSpawn]
    ),
    rule!(
        "GET",
        "/api/local-servers",
        Principal,
        LocalMachine,
        [WorkspaceRead]
    ),
    rule!(
        "POST",
        "/api/local-servers/scan",
        Principal,
        LocalMachine,
        [WorkspaceRead]
    ),
    rule!("GET", "/api/tasks", Principal, LocalMachine, [TaskRead]),
    rule!(
        "GET",
        "/api/tasks/{id}",
        Principal,
        LocalMachine,
        [TaskRead]
    ),
    rule!(
        "POST",
        "/api/tasks",
        Principal,
        HandlerResolved,
        [TaskWrite]
    ),
    rule!(
        "POST",
        "/api/task-updates",
        Principal,
        HandlerResolved,
        [TaskWrite]
    ),
    rule!(
        "POST",
        "/api/task-notes",
        Principal,
        HandlerResolved,
        [TaskWrite]
    ),
    rule!("POST", "/api/tasks/{id}", Principal, Task, [TaskWrite]),
    rule!("POST", "/api/tasks/{id}/link", Principal, Task, [TaskWrite]),
    rule!(
        "GET",
        "/api/tasks/{id}/slot-preview",
        Principal,
        HandlerResolved,
        [TaskRead]
    ),
    rule!(
        "GET",
        "/api/tasks/{id}/wait",
        Principal,
        HandlerResolved,
        [TaskRead]
    ),
    rule!(
        "POST",
        "/api/tasks/{id}/publish",
        Principal,
        Task,
        [TaskWrite]
    ),
    rule!(
        "POST",
        "/api/task-lane-sync",
        Principal,
        LocalMachine,
        [TaskWrite]
    ),
    rule!(
        "POST",
        "/api/task-store/get",
        Principal,
        LocalMachine,
        [TaskWrite]
    ),
    rule!(
        "POST",
        "/api/task-store/list",
        Principal,
        LocalMachine,
        [TaskWrite]
    ),
    rule!(
        "POST",
        "/api/task-store/custody-paths",
        Principal,
        LocalMachine,
        [TaskWrite]
    ),
    rule!(
        "POST",
        "/api/task-store/put",
        Principal,
        LocalMachine,
        [TaskWrite]
    ),
    rule!(
        "POST",
        "/api/task-store/relay/{op}",
        Principal,
        BoundMachine,
        [TaskWrite]
    ),
    rule!(
        "GET",
        "/api/sites",
        Principal,
        LocalMachine,
        [WorkspaceRead]
    ),
    rule!(
        "*",
        "/api/sites/{site_id}/proxy",
        Principal,
        Session,
        [WorkspaceRead]
    ),
    rule!(
        "*",
        "/api/sites/{site_id}/proxy/",
        Principal,
        Session,
        [WorkspaceRead]
    ),
    rule!(
        "*",
        "/api/sites/{site_id}/proxy/{*path}",
        Principal,
        Session,
        [WorkspaceRead]
    ),
    rule!("GET", "/api/share", Principal, Network, [WorkspaceRead]),
    rule!(
        "POST",
        "/api/share",
        Principal,
        HandlerResolved,
        [InboxWrite, SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/share/workspace/{project_id}",
        Principal,
        Project,
        [WorkspaceRead]
    ),
    rule!(
        "GET",
        "/api/share/item/{share_id}/browse",
        Principal,
        Session,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/share/item/{share_id}/preview",
        Principal,
        Session,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/share/item/{share_id}/view",
        Principal,
        Session,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/share/item/{share_id}/view/{*path}",
        Principal,
        Session,
        [SessionContentRead]
    ),
    rule!(
        "GET",
        "/api/share/view/{*path}",
        Principal,
        HandlerResolved,
        [WorkspaceRead]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/send",
        Principal,
        Session,
        [SessionSend, SessionSendUrgent, SessionHumanInputBypass]
    ),
    rule!(
        "POST",
        "/api/services/send",
        Principal,
        HandlerResolved,
        [SessionSend, SessionSendUrgent, SessionHumanInputBypass]
    ),
    rule!(
        "POST",
        "/api/standing-mail/replay",
        Principal,
        HandlerResolved,
        [SessionSend, SessionSendUrgent, SessionHumanInputBypass]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/slug",
        Principal,
        Session,
        [SessionControl]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/agent",
        Principal,
        HandlerResolved,
        [SessionControl, SessionPermissionWrite, FleetObserve]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/pause",
        Principal,
        Session,
        [SessionControl]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/compact-at",
        Principal,
        Session,
        [SessionControl]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/throttle",
        Principal,
        Session,
        [SessionControl]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/command",
        Principal,
        Session,
        [SessionControl]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/settings",
        Principal,
        Session,
        [SessionControl]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/answer",
        Principal,
        Session,
        [SessionControl]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/input",
        Principal,
        Session,
        [SessionControl]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/interrupt",
        Principal,
        Session,
        [SessionInterrupt]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/continue",
        Principal,
        Session,
        [SessionInterrupt]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/handoff",
        Principal,
        Session,
        [SessionContentRead]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/stop",
        Principal,
        Session,
        [SessionStop]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/finish",
        Principal,
        Session,
        [SessionControl]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/organize",
        Principal,
        Session,
        [SessionControl]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/move-to-machine",
        Principal,
        HandlerResolved,
        [SessionControl, SessionSpawn]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/placement-relay",
        Principal,
        HandlerResolved,
        [SessionControl, SessionSpawn]
    ),
    rule!(
        "POST",
        "/api/sessions/{id}/detach",
        Principal,
        Session,
        [SessionControl]
    ),
    rule!(
        "*",
        "/zero/{*path}",
        Principal,
        HandlerResolved,
        ZERO_ROUTE_ACTIONS
    ),
    rule!(
        "GET",
        "/api/zero/health",
        Principal,
        LocalMachine,
        [FleetObserve]
    ),
    rule!(
        "POST",
        "/api/attachments",
        Principal,
        Session,
        [SessionSend]
    ),
    rule!(
        "POST",
        "/api/attachments/image",
        Principal,
        Session,
        [SessionSend]
    ),
    rule!(
        "GET",
        "/api/attachments/{id}",
        Principal,
        Session,
        [SessionContentRead]
    ),
    rule!(
        "POST",
        "/api/voice/transcribe",
        Principal,
        LocalMachine,
        [SpeechTranscribe]
    ),
    rule!(
        "POST",
        "/api/app-feedback",
        Principal,
        LocalMachine,
        [ServiceRegister]
    ),
    rule!(
        "POST",
        "/api/device-logs",
        Principal,
        LocalMachine,
        [ServiceRegister]
    ),
    rule!(
        "POST",
        "/api/service-credentials",
        Principal,
        LocalMachine,
        [ServiceRegister]
    ),
    rule!(
        "POST",
        "/api/service-credentials/{id}/revoke",
        Principal,
        LocalMachine,
        [ServiceRegister]
    ),
    rule!("GET", "/api/machines", Principal, Network, [FleetObserve]),
    rule!("GET", "/api/load", Principal, Network, [FleetObserve]),
    rule!(
        "GET",
        "/api/placement/ranking",
        Principal,
        Network,
        [FleetObserve]
    ),
    // Fake-load hook: debug builds only, matching the gated route in serve.rs.
    #[cfg(debug_assertions)]
    rule!("POST", "/api/test/mock-load", Public, ActionPublic, []),
    rule!(
        "POST",
        "/api/placement",
        Principal,
        SpawnTarget,
        [SessionSpawn]
    ),
    rule!(
        "GET",
        "/api/fleet/waits-open",
        Principal,
        Network,
        [FleetObserve]
    ),
    rule!(
        "GET",
        "/api/machines/{id}/sessions",
        Principal,
        SelectedMachine,
        [FleetObserve]
    ),
    rule!(
        "GET",
        "/api/machines/{id}/sessions-complete",
        Principal,
        SelectedMachine,
        [FleetObserve]
    ),
    rule!(
        "GET",
        "/api/machines/{id}/history-page",
        Principal,
        SelectedMachine,
        [FleetObserve]
    ),
    rule!(
        "GET",
        "/server-tunnel",
        Principal,
        HandlerResolved,
        [WorkspaceRead]
    ),
    rule!(
        "GET",
        "/ws/attach",
        Principal,
        HandlerResolved,
        WS_OPERATION_ACTIONS
    ),
    rule!(
        "GET",
        "/ws",
        Principal,
        HandlerResolved,
        WS_OPERATION_ACTIONS
    ),
    rule!(
        "POST",
        "/api/network/invite",
        Principal,
        Network,
        [NetworkAdmin]
    ),
    rule!(
        "POST",
        "/api/network/kick",
        Principal,
        Network,
        [NetworkAdmin]
    ),
    rule!(
        "POST",
        "/api/network/rename",
        Principal,
        Network,
        [NetworkAdmin]
    ),
    rule!(
        "POST",
        "/api/machines/{id}/spawn",
        Principal,
        SpawnTarget,
        [SessionSpawn]
    ),
    rule!(
        "POST",
        "/api/machines/{id}/launch-lookup",
        Principal,
        SelectedMachine,
        [FleetObserve, SessionSpawn]
    ),
    rule!(
        "POST",
        "/api/machines/{id}/version",
        Principal,
        SelectedMachine,
        [FleetObserve]
    ),
    rule!(
        "GET",
        "/api/machines/{id}/context-state",
        Principal,
        SelectedMachine,
        [FleetObserve]
    ),
    rule!(
        "POST",
        "/api/machines/{id}/context-proposal",
        Principal,
        SelectedMachine,
        [PolicyWrite]
    ),
    rule!(
        "POST",
        "/api/machines/{id}/restart-daemon",
        Principal,
        SelectedMachine,
        [MachineAdmin]
    ),
    rule!(
        "POST",
        "/api/machines/{id}/session-move",
        Principal,
        SelectedMachine,
        [SessionSpawn]
    ),
    rule!(
        "POST",
        "/api/machines/{id}/session-move-relay",
        Principal,
        HandlerResolved,
        [SessionSpawn]
    ),
    rule!(
        "POST",
        "/api/machines/{id}/account-status",
        Principal,
        SelectedMachine,
        [MachineAdmin]
    ),
    rule!(
        "POST",
        "/api/machines/{id}/account-credential",
        Principal,
        SelectedMachine,
        [AccountWrite]
    ),
    rule!(
        "POST",
        "/api/machines/{id}/landing-check",
        Principal,
        HandlerResolved,
        [LandingCheck]
    ),
    rule!(
        "POST",
        "/api/machines/{id}/agent-stop",
        Principal,
        SelectedMachine,
        [SessionStop]
    ),
    rule!(
        "POST",
        "/api/machines/{id}/agent-start",
        Principal,
        SelectedMachine,
        [SessionSpawn]
    ),
    rule!(
        "POST",
        "/api/machines/{id}/quota-refusal",
        Principal,
        SelectedMachine,
        [MachineAdmin]
    ),
    rule!(
        "POST",
        "/api/machines/{id}/runner-balance",
        Principal,
        SelectedMachine,
        [MachineAdmin]
    ),
    rule!(
        "POST",
        "/api/machines/{id}/account-measurement",
        Principal,
        SelectedMachine,
        [MachineAdmin]
    ),
    rule!(
        "POST",
        "/api/machines/{id}/codex-refresh",
        Principal,
        SelectedMachine,
        [MachineAdmin]
    ),
    rule!(
        "POST",
        "/codex-auth/{account}/oauth/token",
        SelfAuthenticated,
        RouteCredential,
        []
    ),
    rule!(
        "POST",
        "/codex-auth/{account}/oauth/revoke",
        SelfAuthenticated,
        RouteCredential,
        []
    ),
    rule!(
        "POST",
        "/api/machines/{id}/update-binary",
        Principal,
        SelectedMachine,
        [MachineAdmin]
    ),
    rule!(
        "GET",
        "/api/machines/{id}/update-artifact/{transfer_id}/{artifact}",
        Principal,
        SelectedMachine,
        [MachineAdmin]
    ),
];

/// resolve the one policy that covers this routed method and path.
pub fn resolve(method: &Method, path: &str) -> Option<&'static RouteAuthorizationRule> {
    ROUTE_AUTHORIZATION_INVENTORY.iter().find(|rule| {
        (rule.method == "*"
            || rule.method == method.as_str()
            || (method == Method::HEAD && rule.method == "GET"))
            && covers(rule.path, path)
    })
}

/// product protocol prefixes fail closed when a route is missing from the
/// inventory. Other paths are GUI assets and need only the daemon bearer.
pub fn is_product_surface(path: &str) -> bool {
    path == "/server-tunnel"
        || path == "/ws"
        || path.starts_with("/ws/")
        || path == "/zero"
        || path.starts_with("/zero/")
        || path == "/federation"
        || path.starts_with("/federation/")
        || path == "/pair"
        || path.starts_with("/pair/")
        || path == "/api"
        || path.starts_with("/api/")
}

/// Does this route pattern cover this path?
///
/// Exposed so the daemon's route table can be checked against this inventory in
/// both directions; `resolve` is the request-time caller.
pub fn covers(pattern: &str, path: &str) -> bool {
    pattern == path || route_pattern_matches(pattern, path)
}

fn route_pattern_matches(pattern: &str, path: &str) -> bool {
    let mut pattern_segments = pattern.trim_start_matches('/').split('/');
    let mut path_segments = path.trim_start_matches('/').split('/');
    loop {
        match (pattern_segments.next(), path_segments.next()) {
            (Some(pattern), _) if pattern.starts_with("{*") && pattern.ends_with('}') => {
                return true;
            }
            (Some(pattern), Some(value)) if pattern.starts_with('{') && pattern.ends_with('}') => {
                if value.is_empty() {
                    return false;
                }
            }
            (Some(pattern), Some(value)) if pattern == value => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn concrete_path(pattern: &str) -> String {
        pattern
            .split('/')
            .map(|segment| {
                if segment.starts_with("{*") {
                    "remainder/path"
                } else if segment.starts_with('{') {
                    "value"
                } else {
                    segment
                }
            })
            .collect::<Vec<_>>()
            .join("/")
    }

    #[test]
    fn route_inventory_resolves_only_known_action_scopes() {
        {
            let mut seen = HashSet::new();
            for rule in ROUTE_AUTHORIZATION_INVENTORY {
                assert!(
                    seen.insert((rule.method, rule.path)),
                    "duplicate route policy"
                );
                let method = if rule.method == "*" {
                    Method::PATCH
                } else {
                    Method::from_bytes(rule.method.as_bytes()).expect("inventory method")
                };
                let resolved = resolve(&method, &concrete_path(rule.path)).expect("route policy");
                assert_eq!(resolved.method, rule.method);
                assert_eq!(resolved.path, rule.path);
                if rule.credential == RouteCredential::Principal {
                    assert!(!rule.actions.is_empty(), "principal route has no action");
                    assert!(!matches!(
                        rule.resource,
                        RouteResource::ActionPublic | RouteResource::RouteCredential
                    ));
                }
            }
        }

        {
            assert!(resolve(&Method::GET, "/api/not-in-the-registry").is_none());
            assert!(is_product_surface("/api/not-in-the-registry"));
            assert!(!is_product_surface("/settings"));
        }

        {
            let command =
                resolve(&Method::POST, "/api/sessions/session-a/command").expect("command route");
            assert_eq!(command.actions, &[Action::SessionControl]);
            for path in ["/ws", "/ws/attach", "/federation/terminal"] {
                let websocket = resolve(&Method::GET, path).expect("websocket route");
                assert_eq!(websocket.actions, WS_OPERATION_ACTIONS);
                assert_eq!(websocket.resource, RouteResource::HandlerResolved);
            }
        }
    }
}
