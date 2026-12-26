use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

const SCHEMA_VERSION: u16 = 1;
const MAX_TERMINAL_HISTORY_PAGE_KB: u64 = 128;
const MAX_TERMINAL_SCROLLBACK_MB: u64 = 8;
const MAX_TERMINAL_PTY_LOG_MB: u64 = 64;
const MAX_SEARCH_RETENTION_DAYS: u64 = 90;
const DEFAULT_SEARCH_JOB_RETENTION_DAYS: u64 = 7;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ConfigScope {
    Global,
    Project,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum OriginScope {
    Engine,
    Global,
    Project,
    Agent,
    Team,
    Request,
}

impl OriginScope {
    fn label(self) -> &'static str {
        match self {
            Self::Engine => "engine",
            Self::Global => "global",
            Self::Project => "project",
            Self::Agent => "agent",
            Self::Team => "team",
            Self::Request => "request",
        }
    }

    fn definition_scope(self) -> Option<ConfigScope> {
        match self {
            Self::Global => Some(ConfigScope::Global),
            Self::Project => Some(ConfigScope::Project),
            Self::Engine | Self::Agent | Self::Team | Self::Request => None,
        }
    }
}

impl From<ConfigScope> for OriginScope {
    fn from(value: ConfigScope) -> Self {
        match value {
            ConfigScope::Global => Self::Global,
            ConfigScope::Project => Self::Project,
        }
    }
}

impl ConfigScope {
    pub fn qualifier(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OriginOperation {
    Define,
    Replace,
    Narrow,
    Select,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ConfigOrigin {
    pub scope: OriginScope,
    #[schema(value_type = String)]
    pub path: PathBuf,
    pub pointer: String,
    pub operation: OriginOperation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ConfigError {
    #[schema(value_type = String)]
    pub path: PathBuf,
    pub pointer: String,
    pub message: String,
}

impl ConfigError {
    fn new(
        path: impl Into<PathBuf>,
        pointer: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            path: path.into(),
            pointer: pointer.into(),
            message: message.into(),
        }
    }
}

trait PushIf {
    fn push_if(
        &mut self,
        failed: bool,
        path: impl Into<PathBuf>,
        pointer: impl Into<String>,
        message: impl Into<String>,
    );
}

impl PushIf for Vec<ConfigError> {
    fn push_if(
        &mut self,
        failed: bool,
        path: impl Into<PathBuf>,
        pointer: impl Into<String>,
        message: impl Into<String>,
    ) {
        if failed {
            self.push(ConfigError::new(path, pointer, message));
        }
    }
}

#[derive(Debug, Clone)]
pub struct Sourced<T> {
    pub id: String,
    pub qualified_id: String,
    pub scope: ConfigScope,
    pub path: PathBuf,
    pub value: T,
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct EngineFile {
    pub schema: u16,
    #[serde(default)]
    pub projects: ProjectsSettings,
    #[serde(default, deserialize_with = "deserialize_runner_groups")]
    #[schemars(with = "BTreeMap<String, RunnerGroupValue>")]
    pub runner_groups: BTreeMap<String, RunnerGroup>,
    /// Default profile instructions for a launch with an inferred lane and no explicit profile.
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "lane_agent")]
    pub lane_profile: Option<String>,
    /// repositories whose origin clears contributor models; every other
    /// repository is private. See specs/model-selection.md.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contributor_repos: Vec<ContributorRepo>,
    #[serde(default)]
    pub group_permissions: BTreeMap<String, String>,
    #[serde(default)]
    pub model_permission_groups: BTreeMap<String, String>,
    /// Groups whose model permission can raise a launch's selected permission set.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub model_permission_floor_groups: BTreeSet<String>,
    /// General effort levels mapped per model (`model -> level -> raw effort`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub effort_levels: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    pub accounts: AccountsSettings,
    #[serde(default)]
    pub network: NetworkSettings,
    #[serde(default)]
    pub terminal: TerminalSettings,
    #[serde(default, skip_serializing_if = "SessionSettings::is_default")]
    pub session: SessionSettings,
    #[serde(default)]
    pub search: SearchSettings,
    #[serde(default)]
    pub authorization: AuthorizationSettings,
    #[serde(default)]
    pub presentation: PresentationSettings,
    #[serde(default, skip_serializing_if = "DiagnosticsSettings::is_default")]
    pub diagnostics: DiagnosticsSettings,
    #[serde(default, skip_serializing_if = "LoadGovernorSettings::is_default")]
    pub load_governor: LoadGovernorSettings,
    #[serde(default, skip_serializing_if = "PlacementSettings::is_default")]
    pub placement: PlacementSettings,
    #[serde(default, skip_serializing_if = "LaunchSettings::is_default")]
    pub launch: LaunchSettings,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub machine_pools: MachinesSettings,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub machines: MachinesSettings,
    #[serde(default, skip_serializing_if = "WindowsSettings::is_default")]
    pub windows: WindowsSettings,
    #[serde(default, skip_serializing_if = "DiskSettings::is_default")]
    pub disk: DiskSettings,
    #[serde(default, skip_serializing_if = "WorktreeSettings::is_default")]
    pub worktree: WorktreeSettings,
    /// Retain the configured inbox destination for deployments with the old
    /// coordinator setting. The profile owns its own workspace and lifecycle.
    #[serde(
        default,
        rename = "coordinator",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) legacy_inbox_profile: Option<LegacyInboxProfile>,
    #[serde(default, skip_serializing_if = "ExecutionSettings::is_default")]
    pub execution: ExecutionSettings,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub execution_targets: BTreeMap<String, ExecutionTarget>,
    #[serde(default, skip_serializing_if = "TasksSettings::is_default")]
    pub tasks: TasksSettings,
}

/// Task storage authority. New lanes use machine-local files by default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct TasksSettings {
    /// the one Git authority holding fleet global tasks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global: Option<GlobalTaskSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slots_workflow: Option<String>,
    /// `tm finish` from a slot worker ends it even when its lane has ready
    /// work, instead of handing it that work.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub slot_workers_finish: bool,
    /// task authority for repository lanes. Empty keeps existing boards and starts new ones locally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<TaskStoreKind>,
    /// repository lane keys whose authority is the cloud store while the rest stay on Git.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cloud_lanes: Vec<String>,
    /// lane keys with writes paused while their authority moves.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_only_lanes: Vec<String>,
    /// largest task body in bytes. Empty sets no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_max_bytes: Option<usize>,
    /// Idle age for surfacing a worker in the task board's idle digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_worker_ms: Option<u64>,
    /// Age after which a still-unpublished task ref warns even after one sync failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpublished_warning_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskStoreKind {
    Git,
    /// the fleet's cloud task rows, written by compare-and-set through the sidecar.
    Cloud,
    /// fleet task records are held by the coordinator; zero mirrors follow cloud policy.
    Zero,
}

impl TasksSettings {
    fn is_default(&self) -> bool {
        self.global.is_none()
            && self.slots_workflow.is_none()
            && !self.slot_workers_finish
            && self.store.is_none()
            && self.cloud_lanes.is_empty()
            && self.read_only_lanes.is_empty()
            && self.body_max_bytes.is_none()
            && self.idle_worker_ms.is_none()
            && self.unpublished_warning_ms.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct GlobalTaskSettings {
    /// checkout whose Git common directory carries the global refs; `~`
    /// expands against each host's own home.
    pub repository: String,
    /// explicitly named remote of that checkout. Never inferred.
    pub remote: String,
}

/// Automatic `tm run` job routing. Empty is neutral: no dispatcher is invoked
/// and automatic execution stays on this machine under local admission.
/// A staged file names one executable; every routing and job decision
/// behind it lives in that executable and its own configuration, never in
/// this engine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ExecutionSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_label: Option<String>,
    #[serde(default, skip_serializing_if = "execution_receipts_default")]
    pub receipts: crate::execution_receipt::Settings,
    /// executable automatic `tm run` hands the request to (relative
    /// resolves against HOME). absent means no dispatcher.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatcher: Option<PathBuf>,
    /// environment defaults for direct peer commands, resolved on the destination at launch.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub peer_environment: BTreeMap<String, String>,
    /// executable registered as an extra shell `PreToolUse` hook in every
    /// Claude and Codex launch (relative resolves against HOME). it may
    /// answer with a rewritten command. absent means no hook.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_hook: Option<PathBuf>,
    /// Memory-capped systemd user slice for headless shells launched by the daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linux_shell_slice: Option<String>,
    /// receiver-owned landing recipes, keyed by the exact authority project id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub landing_checks: BTreeMap<String, crate::landing_check::Binding>,
    /// argv a builder runs exec workspace pruning under (read by the exec
    /// backend's builder-prune script); empty prunes directly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prune_admission_command: Vec<String>,
}

fn execution_receipts_default(settings: &crate::execution_receipt::Settings) -> bool {
    *settings == crate::execution_receipt::Settings::default()
}

impl ExecutionSettings {
    fn is_default(&self) -> bool {
        self.local_label.is_none()
            && self.dispatcher.is_none()
            && self.peer_environment.is_empty()
            && self.shell_hook.is_none()
            && self.linux_shell_slice.is_none()
            && self.landing_checks.is_empty()
            && self.prune_admission_command.is_empty()
            && execution_receipts_default(&self.receipts)
    }

    pub fn dispatcher_path(&self) -> Option<PathBuf> {
        self.dispatcher
            .as_deref()
            .map(WindowsSettings::resolve_dispatcher)
    }

    pub fn shell_hook_path(&self) -> Option<PathBuf> {
        self.shell_hook
            .as_deref()
            .map(WindowsSettings::resolve_dispatcher)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ExecutionTarget {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub adapter: PathBuf,
    #[serde(default)]
    pub config: serde_json::Value,
    /// repositories eligible for the shell pressure offer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<ExecutionTargetAuto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ExecutionTargetAuto {
    pub repos: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub(crate) struct LegacyInboxProfile {
    #[serde(rename = "profile", alias = "agent")]
    pub profile: String,
    pub workspace: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct WorktreeSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetch_timeout_secs: Option<std::num::NonZeroU32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_timeout_secs: Option<std::num::NonZeroU32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_timeout_secs: Option<std::num::NonZeroU32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_timeout_secs: Option<std::num::NonZeroU32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_budget_secs: Option<std::num::NonZeroU32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator_exit_grace_secs: Option<u32>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_idle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_expire_hours: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_expire_hours: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_per_lane: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_roots: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_root_parents: Option<Vec<String>>,
    /// executable that deletes trashed worktrees and install caches; absent
    /// uses the built-in delete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete_command: Option<String>,
}

impl WorktreeSettings {
    fn is_default(&self) -> bool {
        self.fetch_timeout_secs.is_none()
            && self.git_timeout_secs.is_none()
            && self.setup_timeout_secs.is_none()
            && self.lock_timeout_secs.is_none()
            && self.share_budget_secs.is_none()
            && self.creator_exit_grace_secs.is_none()
            && self.exit_idle.is_none()
            && self.archive_expire_hours.is_none()
            && self.trash_expire_hours.is_none()
            && self.max_per_lane.is_none()
            && self.lane_roots.is_none()
            && self.lane_root_parents.is_none()
            && self.delete_command.is_none()
    }
}

pub const LEGACY_RAW_EFFORT_ORDER: &[&str] = &["low", "medium", "high", "xhigh", "max"];

pub fn is_legacy_raw_effort(level: &str) -> bool {
    let target = level.trim().to_ascii_lowercase();
    LEGACY_RAW_EFFORT_ORDER.contains(&target.as_str())
}

impl EngineFile {
    pub(crate) fn machine_in_group(&self, machine_id: &str, label: &str, group: &str) -> bool {
        [machine_id, label].into_iter().any(|key| {
            self.machines
                .get(key)
                .is_some_and(|policy| policy.groups.iter().any(|name| name == group))
        })
    }

    pub fn machine_policy(&self, machine_id: &str, label: &str) -> MachinePolicy {
        let mut policy = machine_policy_with_pools(
            &self.placement,
            &self.machine_pools,
            &self.machines,
            machine_id,
            label,
        );
        policy.maintenance_free_disk_gib = policy.maintenance_free_disk_gib.or_else(|| {
            self.disk
                .maintenance
                .as_ref()
                .map(|schedule| schedule.trigger_free_gib)
        });
        policy
    }

    pub fn configured_effort_levels(&self) -> Vec<String> {
        let mut levels: BTreeSet<String> = BTreeSet::new();
        for map in self.effort_levels.values() {
            for level in map.keys() {
                levels.insert(level.to_ascii_lowercase());
            }
        }
        levels.into_iter().collect()
    }

    pub fn validate_effort_level(&self, level: &str) -> std::result::Result<String, String> {
        let known = self.configured_effort_levels();
        if known.is_empty() {
            return Err("no `effort_levels` table configured in engine config".to_string());
        }
        let target = level.trim().to_ascii_lowercase();
        if known.iter().any(|k| k == &target) {
            Ok(target)
        } else {
            Err(format!(
                "unknown general effort level `{level}` (expected one of: {})",
                known.join(", ")
            ))
        }
    }

    pub fn resolve_effort_level(
        &self,
        runner_id: &str,
        configured_id: &str,
        model_id: Option<&str>,
        level: &str,
    ) -> std::result::Result<Option<String>, String> {
        if self.effort_levels.is_empty() {
            return Ok(None);
        }
        let target = self.validate_effort_level(level)?;
        let Some(model_map) = self.effort_level_row(runner_id, configured_id, model_id) else {
            return Ok(None);
        };
        Ok(model_map
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&target))
            .map(|(_, v)| v.clone()))
    }

    fn effort_level_row(
        &self,
        runner_id: &str,
        configured_id: &str,
        model_id: Option<&str>,
    ) -> Option<&BTreeMap<String, String>> {
        let lookup = |candidate: &str| {
            self.effort_levels
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(candidate))
                .map(|(_, map)| map)
        };
        if let Some(model) = model_id {
            if let Some(map) = lookup(model) {
                return Some(map);
            }
            // Check segments right-to-left so `muse-spark-1.3-contributor` hits `spark`.
            let segments: Vec<&str> = model
                .split(['-', '.', '/', '_'])
                .filter(|s| s.len() >= 2 && s.chars().all(|c| c.is_ascii_alphabetic()))
                .collect();
            for segment in segments.iter().rev() {
                if let Some(map) = lookup(segment) {
                    return Some(map);
                }
            }
        }
        lookup(runner_id).or_else(|| lookup(configured_id))
    }
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PlacementStrategy {
    #[default]
    Capacity,
    Local,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaunchSettings {
    /// upper bound on launch preparation before a session record exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepare_timeout_secs: Option<std::num::NonZeroU32>,
    /// account providers whose launches ask the `runner-select` rule.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runner_decide_providers: Vec<String>,
    /// repositories (checkout directory names) whose sessions run iOS simulators: placement skips a
    /// machine whose policy allows none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub simulator_repos: Vec<String>,
}

impl LaunchSettings {
    fn is_default(&self) -> bool {
        self.prepare_timeout_secs.is_none()
            && self.runner_decide_providers.is_empty()
            && self.simulator_repos.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct PlacementSettings {
    #[serde(default)]
    pub strategy: PlacementStrategy,
    /// elapsed time an idle agent continues to weigh on placement; zero disables it.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub active_window_ms: u64,
    /// refuse a machine with less free disk than this (GiB). 0 turns it off.
    /// a machine that reports no disk sample (an older binary) is not refused.
    #[serde(default)]
    pub minimum_free_disk_gib: f64,
    /// runner adapters a machine never runs. the machine itself enforces it:
    /// its catalog reports the runner unavailable, so placement looks
    /// elsewhere, and its launches skip or refuse the runner.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub machine_runner_exclusions: Vec<MachineRunnerExclusion>,
    /// how long one observed startup failure excludes a peer from automatic
    /// placement (ms). zero disables the block. staged fleet value 600000.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub startup_failure_block_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct MachineRunnerExclusion {
    /// machine ids or labels
    pub machines: Vec<String>,
    /// runner adapters, e.g. `agy`
    pub adapters: Vec<String>,
    pub reason: String,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

impl Default for PlacementSettings {
    fn default() -> Self {
        Self {
            strategy: PlacementStrategy::Capacity,
            active_window_ms: 0,
            minimum_free_disk_gib: 0.0,
            machine_runner_exclusions: Vec::new(),
            startup_failure_block_ms: 0,
        }
    }
}

impl PlacementSettings {
    fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

/// Per-machine policy (docs/placement.md), keyed by machine label or id.
/// The reserved key `defaults` fills every field a machine leaves unset.
pub type MachinesSettings = BTreeMap<String, MachinePolicyOverride>;

pub const MACHINE_POLICY_DEFAULTS_KEY: &str = "defaults";

#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Deserialize,
    Serialize,
    utoipa::ToSchema,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MachinePlacement {
    /// takes placed work by measured capacity.
    #[default]
    Pool,
    /// placed only when no pool machine is eligible.
    LastResort,
    /// takes runner work only when its machine is explicitly named.
    Explicit,
    /// never takes placed work.
    Excluded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct QuietLending {
    pub idle_ms: std::num::NonZeroU64,
    pub max_ms: std::num::NonZeroU64,
}

/// a host-wide queue of browser launch tickets named `<pid>-<start>-<random>`,
/// one file per live launcher; the first `limit` live tickets hold lanes.
#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct BrowserAdmission {
    pub dir: PathBuf,
    /// absent is the launcher's own `max(2, cpus / 3)`, so one policy fits
    /// hosts of every size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// commands that launch a browser and so need a lane.
    command_regex: String,
    #[serde(skip)]
    #[schemars(skip)]
    matcher: Arc<OnceLock<Option<regex::Regex>>>,
}

impl PartialEq for BrowserAdmission {
    fn eq(&self, other: &Self) -> bool {
        self.dir == other.dir
            && self.limit == other.limit
            && self.command_regex == other.command_regex
    }
}

impl BrowserAdmission {
    pub(crate) fn matches_command(&self, command: &str) -> bool {
        self.matcher
            .get_or_init(|| regex::Regex::new(&self.command_regex).ok())
            .as_ref()
            .is_some_and(|matcher| matcher.is_match(command))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct MachinePolicyOverride {
    /// Named machine pool whose policy this machine inherits before its own overrides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    /// Named groups that can receive placed task-slot workers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    /// allowed account providers and names; absent means unrestricted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_accounts: Option<BTreeMap<String, Vec<String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<MachinePlacement>,
    /// below this free disk (GiB) the machine takes no placed work or new
    /// worktree. 0 turns it off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_free_disk_gib: Option<f64>,
    /// independent HOME volume floor for state that stays on the internal disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_home_free_disk_gib: Option<f64>,
    /// at or above this used percent of an external job or worktree volume
    /// (a filesystem other than HOME's), measured against its total when
    /// checked, the machine takes no placed work, heavy window or new
    /// worktree there. 0 turns it off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum_external_disk_used_percent: Option<f64>,
    /// share of the job disk reserve retained for local windows of live agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_agent_disk_reserve_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub admission_by_role: BTreeMap<String, LaunchAdmissionRule>,
    /// available memory (MiB) to retain before admitting more work; absent disables it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_available_memory_mib: Option<u64>,
    /// pressure and automatic-pass threshold, independent of admission floors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance_free_disk_gib: Option<f64>,
    /// zero disables heavy windows; positive values enable core-sized admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy_windows: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy_limits: Option<HeavyLimits>,
    /// default quiet admission wait in seconds, including time draining heavy
    /// work. zero leaves the wait unbounded when the caller supplies no timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_exclusive_drain_secs: Option<u64>,
    /// quiet lease for jobs whose profile gives no max; zero leaves them unbounded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_max_ms: Option<u64>,
    /// lend the host to bounded heavy commands after its quiet queue empties.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_lending: Option<QuietLending>,
    /// window used for commands explicitly executed on this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_window: Option<crate::windows::WindowKind>,
    /// `windows.profiles` entry the exec window is taken under, so a host
    /// shared with CI can cap ad hoc commands with a profile's niceness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_profile: Option<String>,
    /// cores of the narrow window taken in place of a heavy `exec_window` by a
    /// command that names no window, cores, memory, profile or prepare step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_narrow_cores: Option<std::num::NonZeroU32>,
    /// regular expressions on inline command arguments joined by spaces, mapped to refusal messages.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub exec_refusals: BTreeMap<String, String>,
    /// concurrent simulators; 0 means this machine runs none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub simulators: Option<u32>,
    /// a claimed android emulator whose console and adb ports carried no
    /// traffic this long is stopped, even while its owner is live; absent
    /// never stops one (`crate::emulators`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emulator_idle_minutes: Option<u32>,
    /// heavy windows claimed running emulators occupy, one each up to this
    /// many and never the last slot; absent occupies none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emulator_heavy_slots: Option<u32>,
    /// memory (MiB) heavy grants may reserve together; absent never gates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy_memory_mib: Option<u64>,
    /// memory (MiB) per requested core an unsized heavy grant reserves against
    /// `heavy_memory_mib`; absent reserves the whole budget, so unsized heavy jobs run alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy_unsized_memory_mib_per_core: Option<u64>,
    /// a heavy request whose command matches waits while this many browser
    /// tickets are live, so it is not granted a slot it cannot use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_admission: Option<BrowserAdmission>,
    /// seconds a waiting heavy request waits per priority step; zero or
    /// absent keeps arrival order within a priority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority_aging_secs: Option<u64>,
    /// seconds a larger heavy request that does not fit can be passed by
    /// smaller ones that do; absent is 600, zero keeps strict arrival order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy_backfill_secs: Option<u64>,
    /// CPU idle percent a heavy request for every schedulable core needs to
    /// start once no other grant holds cores; absent allows 10% busy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whole_host_idle_percent: Option<f64>,
    /// seconds the disk inventory rests between passes while this Linux host's I/O is
    /// quiet (PSI io full avg60 under 5%); otherwise the fleet `disk.refresh_rest_secs` applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inventory_quiet_rest_secs: Option<u64>,
    /// GiB each named cache may hold in total on this host, for the tools that prune it
    /// (e.g. `swift` for Peach's Swift cache roots). the core only reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_budget_gib: Option<BTreeMap<String, f64>>,
    /// directory entries per second an automatic disk inventory reads from a root on a volume
    /// other than home's; on the heavy data volume it drops to a quarter while a heavy window is
    /// held. absent leaves them unpaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inventory_external_steps_per_second: Option<std::num::NonZeroU32>,
    /// Seconds a quiet drain may hold a later heavy request before declining.
    /// Absent or zero keeps the ordinary quiet admission deadline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_patience_secs: Option<u64>,
    /// maximum queue age in seconds for a quiet request blocked only by
    /// outside noise or timing thresholds. once reached, a still-noisy
    /// request is refused and removed. absent or zero disables this limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_noise_hold_secs: Option<u64>,
    /// lets a narrow or policy-sized probe run while a quiet window is held,
    /// for a machine whose owner accepts light background work during its
    /// measurements. absent keeps every heavy request out of a held quiet window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_admits_narrow: Option<bool>,
    /// use reversible background priority for owned jobs during a quiet grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_background_jobs: Option<bool>,
    /// refuses a new simulator claim while a quiet window is held by another
    /// session, for a measurement host where a booted simulator's load would
    /// distort or starve the window. absent admits claims beside quiet windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_blocks_simulators: Option<bool>,
    /// placement tier for movable heavy work: after the caller's own machine,
    /// lower tiers fill first, so a nearby machine takes work before a
    /// dedicated builder. absent is tier zero, which ranks every machine alike.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy_tier: Option<u32>,
    /// priority gained per aging period; absent is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority_aging_step: Option<u32>,
    /// aging lifts a request no higher than this; absent is unbounded. a
    /// request whose own or boosted priority is already above is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority_aging_ceiling: Option<i32>,
    /// where heavy windows keep their data (an external disk).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy_data_dir: Option<PathBuf>,
    /// mount roots required only for destinations beneath them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_mounts: Option<Vec<PathBuf>>,
    /// where managed worktrees live on this machine, when not `~/.worktrees`
    /// (a machine whose root disk is small keeps them on an external one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_root: Option<PathBuf>,
    /// internal directory that takes new worktrees (`<root>/worktrees`) and heavy
    /// job data (`<root>`) while the configured external paths fail their stall
    /// probe. absent keeps a stalled host out of placement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_fallback_root: Option<PathBuf>,
    /// whether this machine runs the cloud writer sidecar; absent runs it.
    /// a build host set to false publishes nothing to the cloud and is
    /// watched through federation alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_writer: Option<bool>,
    /// with the writer off, still publish this machine's route lease and
    /// serve cloud commands and capability fetches, so peers can reach it
    /// without any outbox replication; absent publishes nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_route: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaunchAdmissionRule {
    pub mode: LaunchAdmissionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_free_disk_gib: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_home_free_disk_gib: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_cpu_idle_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_memory_pressure: Option<crate::machine::MemoryPressureLevel>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LaunchAdmissionMode {
    /// enforce only the floors specified by the role.
    Allow,
    /// enforce the role's floors and warn when a machine floor is crossed.
    Warn,
    /// enforce the machine floors with any overrides from the role.
    Deny,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct HeavyLimits {
    pub max_jobs: u32,
    pub max_live_agents: u32,
}

/// One machine's resolved policy: code defaults, then the deprecated
/// `placement` lists, then `machines.defaults`, then any named `machine_pools`
/// entry, then the machine's own entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MachinePolicy {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    pub allowed_accounts: Option<BTreeMap<String, Vec<String>>>,
    pub placement: MachinePlacement,
    pub minimum_free_disk_gib: f64,
    pub minimum_home_free_disk_gib: f64,
    #[serde(default)]
    pub maximum_external_disk_used_percent: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_agent_disk_reserve_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub admission_by_role: BTreeMap<String, LaunchAdmissionRule>,
    pub minimum_available_memory_mib: u64,
    pub maintenance_free_disk_gib: Option<f64>,
    pub heavy_windows: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heavy_limits: Option<HeavyLimits>,
    /// seconds a holderless quiet waiter blocks new heavy admission; 0
    /// blocks nothing. a held heavy window blocks regardless.
    pub quiet_exclusive_drain_secs: u64,
    pub quiet_max_ms: Option<u64>,
    pub quiet_lending: Option<QuietLending>,
    pub exec_window: Option<crate::windows::WindowKind>,
    pub exec_profile: Option<String>,
    #[serde(default)]
    pub exec_narrow_cores: Option<std::num::NonZeroU32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub exec_refusals: BTreeMap<String, String>,
    pub simulators: Option<u32>,
    pub emulator_idle_minutes: Option<u32>,
    pub emulator_heavy_slots: u32,
    pub heavy_memory_mib: Option<u64>,
    pub heavy_unsized_memory_mib_per_core: Option<u64>,
    pub browser_admission: Option<BrowserAdmission>,
    pub priority_aging_secs: u64,
    pub heavy_backfill_secs: u64,
    pub whole_host_idle_percent: Option<f64>,
    pub inventory_quiet_rest_secs: Option<u64>,
    pub cache_budget_gib: BTreeMap<String, f64>,
    pub inventory_external_steps_per_second: Option<std::num::NonZeroU32>,
    pub quiet_patience_secs: u64,
    pub quiet_noise_hold_secs: u64,
    pub quiet_admits_narrow: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub quiet_background_jobs: bool,
    pub quiet_blocks_simulators: bool,
    pub heavy_tier: u32,
    pub priority_aging_step: u32,
    pub priority_aging_ceiling: Option<i32>,
    pub heavy_data_dir: Option<PathBuf>,
    pub storage_mounts: Vec<PathBuf>,
    pub worktree_root: Option<PathBuf>,
    pub storage_fallback_root: Option<PathBuf>,
    pub cloud_writer: bool,
    pub cloud_route: bool,
}

impl MachinePolicy {
    /// a host that takes no builds and measures beside background work.
    pub(crate) fn measures_only(&self) -> bool {
        self.heavy_windows == 0 && self.quiet_background_jobs
    }

    pub(crate) fn check_exec(&self, command: &[String]) -> anyhow::Result<()> {
        if !self.exec_refusals.is_empty() {
            let text = command.join(" ");
            for (pattern, reason) in &self.exec_refusals {
                if regex::Regex::new(pattern)?.is_match(&text) {
                    anyhow::bail!("{reason}");
                }
            }
        }
        Ok(())
    }

    pub(crate) fn allows_account(&self, provider: Option<&str>, account: Option<&str>) -> bool {
        self.allowed_accounts.as_ref().is_none_or(|allowed| {
            provider
                .and_then(|provider| allowed.get(provider))
                .is_some_and(|accounts| {
                    account.map_or(!accounts.is_empty(), |name| {
                        accounts.iter().any(|a| a == name)
                    })
                })
        })
    }
}

#[cfg(test)]
pub fn machine_policy(
    placement: &PlacementSettings,
    machines: &MachinesSettings,
    machine_id: &str,
    label: &str,
) -> MachinePolicy {
    machine_policy_with_pools(placement, &BTreeMap::new(), machines, machine_id, label)
}

pub fn machine_policy_with_pools(
    placement: &PlacementSettings,
    pools: &MachinesSettings,
    machines: &MachinesSettings,
    machine_id: &str,
    label: &str,
) -> MachinePolicy {
    let mut policy = MachinePolicy {
        pool: None,
        allowed_accounts: None,
        placement: MachinePlacement::Pool,
        minimum_free_disk_gib: placement.minimum_free_disk_gib,
        minimum_home_free_disk_gib: 0.0,
        maximum_external_disk_used_percent: 0.0,
        existing_agent_disk_reserve_percent: None,
        admission_by_role: BTreeMap::new(),
        maintenance_free_disk_gib: None,
        heavy_windows: 1,
        heavy_limits: None,
        quiet_exclusive_drain_secs: 0,
        quiet_max_ms: None,
        quiet_lending: None,
        exec_window: None,
        exec_profile: None,
        exec_narrow_cores: None,
        exec_refusals: BTreeMap::new(),
        simulators: None,
        emulator_idle_minutes: None,
        emulator_heavy_slots: 0,
        heavy_memory_mib: None,
        heavy_unsized_memory_mib_per_core: None,
        minimum_available_memory_mib: 0,
        browser_admission: None,
        priority_aging_secs: 0,
        heavy_backfill_secs: 600,
        whole_host_idle_percent: None,
        inventory_quiet_rest_secs: None,
        cache_budget_gib: BTreeMap::new(),
        inventory_external_steps_per_second: None,
        quiet_patience_secs: 0,
        quiet_noise_hold_secs: 0,
        quiet_admits_narrow: false,
        quiet_background_jobs: false,
        quiet_blocks_simulators: false,
        heavy_tier: 0,
        priority_aging_step: 1,
        priority_aging_ceiling: None,
        heavy_data_dir: None,
        storage_mounts: Vec::new(),
        worktree_root: None,
        storage_fallback_root: None,
        cloud_writer: true,
        cloud_route: false,
    };
    let defaults = machines.get(MACHINE_POLICY_DEFAULTS_KEY);
    let own = machines.iter().find(|(key, _)| {
        key.as_str() != MACHINE_POLICY_DEFAULTS_KEY
            && (key.eq_ignore_ascii_case(label) || key.eq_ignore_ascii_case(machine_id))
    });
    let pool_name = own
        .and_then(|(_, entry)| entry.pool.as_deref())
        .or_else(|| defaults.and_then(|entry| entry.pool.as_deref()));
    let pool_entry = pool_name.and_then(|name| {
        pools
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(key, entry)| (key.as_str(), entry))
    });
    policy.pool = pool_entry
        .map(|(key, _)| key.to_string())
        .or_else(|| pool_name.map(str::to_string));
    for entry in [
        defaults,
        pool_entry.map(|(_, entry)| entry),
        own.map(|(_, entry)| entry),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(value) = &entry.allowed_accounts {
            policy.allowed_accounts = Some(value.clone());
        }
        if let Some(value) = entry.placement {
            policy.placement = value;
        }
        if let Some(value) = entry.minimum_free_disk_gib {
            policy.minimum_free_disk_gib = value;
        }
        if let Some(value) = entry.minimum_home_free_disk_gib {
            policy.minimum_home_free_disk_gib = value;
        }
        if entry.existing_agent_disk_reserve_percent.is_some() {
            policy.existing_agent_disk_reserve_percent = entry.existing_agent_disk_reserve_percent;
        }
        if let Some(value) = entry.maximum_external_disk_used_percent {
            policy.maximum_external_disk_used_percent = value;
        }
        policy
            .admission_by_role
            .extend(entry.admission_by_role.clone());
        if let Some(value) = entry.heavy_windows {
            policy.heavy_windows = value;
            policy.heavy_limits = None;
        }
        if let Some(value) = entry.heavy_limits {
            policy.heavy_windows = value.max_jobs;
            policy.heavy_limits = Some(value);
        }
        if let Some(value) = entry.quiet_exclusive_drain_secs {
            policy.quiet_exclusive_drain_secs = value;
        }
        if entry.quiet_max_ms.is_some() {
            policy.quiet_max_ms = entry.quiet_max_ms;
        }
        if entry.quiet_lending.is_some() {
            policy.quiet_lending = entry.quiet_lending;
        }
        if let Some(value) = entry.exec_window {
            policy.exec_window = Some(value);
        }
        if let Some(value) = &entry.exec_profile {
            policy.exec_profile = Some(value.clone());
        }
        if entry.exec_narrow_cores.is_some() {
            policy.exec_narrow_cores = entry.exec_narrow_cores;
        }
        policy.exec_refusals.extend(entry.exec_refusals.clone());
        if let Some(value) = entry.simulators {
            policy.simulators = Some(value);
        }
        if let Some(value) = entry.emulator_idle_minutes {
            policy.emulator_idle_minutes = Some(value);
        }
        if let Some(value) = entry.emulator_heavy_slots {
            policy.emulator_heavy_slots = value;
        }
        if let Some(value) = entry.heavy_memory_mib {
            policy.heavy_memory_mib = Some(value);
        }
        if let Some(value) = entry.heavy_unsized_memory_mib_per_core {
            policy.heavy_unsized_memory_mib_per_core = Some(value);
        }
        if let Some(value) = entry.minimum_available_memory_mib {
            policy.minimum_available_memory_mib = value;
        }
        if let Some(value) = &entry.browser_admission {
            policy.browser_admission = Some(value.clone());
        }
        if let Some(value) = entry.priority_aging_secs {
            policy.priority_aging_secs = value;
        }
        if let Some(value) = entry.heavy_backfill_secs {
            policy.heavy_backfill_secs = value;
        }
        if entry.whole_host_idle_percent.is_some() {
            policy.whole_host_idle_percent = entry.whole_host_idle_percent;
        }
        if entry.inventory_quiet_rest_secs.is_some() {
            policy.inventory_quiet_rest_secs = entry.inventory_quiet_rest_secs;
        }
        if let Some(value) = &entry.cache_budget_gib {
            policy.cache_budget_gib.clone_from(value);
        }
        if entry.inventory_external_steps_per_second.is_some() {
            policy.inventory_external_steps_per_second = entry.inventory_external_steps_per_second;
        }
        if let Some(value) = entry.quiet_patience_secs {
            policy.quiet_patience_secs = value;
        }
        if let Some(value) = entry.quiet_noise_hold_secs {
            policy.quiet_noise_hold_secs = value;
        }
        if let Some(value) = entry.quiet_admits_narrow {
            policy.quiet_admits_narrow = value;
        }
        if let Some(value) = entry.quiet_background_jobs {
            policy.quiet_background_jobs = value;
        }
        if let Some(value) = entry.quiet_blocks_simulators {
            policy.quiet_blocks_simulators = value;
        }
        if let Some(value) = entry.heavy_tier {
            policy.heavy_tier = value;
        }
        if let Some(value) = entry.priority_aging_step {
            policy.priority_aging_step = value;
        }
        if let Some(value) = entry.priority_aging_ceiling {
            policy.priority_aging_ceiling = Some(value);
        }
        if let Some(value) = &entry.heavy_data_dir {
            policy.heavy_data_dir = Some(value.clone());
        }
        if let Some(value) = &entry.storage_mounts {
            policy.storage_mounts.clone_from(value);
        }
        if let Some(value) = &entry.worktree_root {
            policy.worktree_root = Some(value.clone());
        }
        if let Some(value) = &entry.storage_fallback_root {
            policy.storage_fallback_root = Some(value.clone());
        }
        if let Some(value) = entry.cloud_writer {
            policy.cloud_writer = value;
        }
        if let Some(value) = entry.cloud_route {
            policy.cloud_route = value;
        }
    }
    if machines
        .get(MACHINE_POLICY_DEFAULTS_KEY)
        .and_then(|defaults| defaults.cloud_writer)
        == Some(false)
        && machines
            .get(MACHINE_POLICY_DEFAULTS_KEY)
            .and_then(|defaults| defaults.cloud_route)
            != Some(true)
        && !policy.cloud_writer
    {
        policy.cloud_route = false;
    }
    // maintenance alone prefers identity, label, pool, then defaults; keep the
    // existing sorted own-entry selection for every admission/writer field.
    policy.maintenance_free_disk_gib = [machine_id, label]
        .into_iter()
        .find_map(|name| {
            machines
                .iter()
                .find(|(key, _)| {
                    key.as_str() != MACHINE_POLICY_DEFAULTS_KEY && key.eq_ignore_ascii_case(name)
                })
                .and_then(|(_, entry)| entry.maintenance_free_disk_gib)
        })
        .or_else(|| pool_entry.and_then(|(_, entry)| entry.maintenance_free_disk_gib))
        .or_else(|| {
            machines
                .get(MACHINE_POLICY_DEFAULTS_KEY)
                .and_then(|entry| entry.maintenance_free_disk_gib)
        });

    policy
}

/// A runner group is a set of model names; each launch draws one by the quota
/// its account pool has to spare. `ordered` groups (`who`) list launch
/// selectors to try in order instead. See specs/model-selection.md.
#[derive(Debug, Clone, PartialEq)]
pub struct RunnerGroup {
    pub runners: Vec<String>,
    pub ordered: bool,
}

impl Serialize for RunnerGroup {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        if self.ordered {
            BTreeMap::from([("who", &self.runners)]).serialize(serializer)
        } else {
            self.runners.serialize(serializer)
        }
    }
}

/// A repository whose origin clears contributor models.
#[derive(
    Debug, Clone, PartialEq, Eq, Deserialize, Serialize, utoipa::ToSchema, schemars::JsonSchema,
)]
pub struct ContributorRepo {
    /// normalized origin, `host/owner/name`
    pub origin: String,
    pub scope: ContributorScope,
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Deserialize,
    Serialize,
    utoipa::ToSchema,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ContributorScope {
    /// contributor models may run in this repository.
    All,
    /// they run here only when the launch passes `--contributor`.
    OnRequest,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct OrderedRunnerGroup {
    who: Vec<crate::launch_shorthand::LaunchSelector>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum RunnerGroupValue {
    Runners(Vec<String>),
    Ordered(OrderedRunnerGroup),
}

fn deserialize_runner_groups<'de, D>(
    deserializer: D,
) -> Result<BTreeMap<String, RunnerGroup>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    BTreeMap::<String, serde_json::Value>::deserialize(deserializer)?
        .into_iter()
        .map(|(name, value)| {
            let group = match serde_json::from_value(value) {
                Ok(RunnerGroupValue::Runners(runners)) => RunnerGroup {
                    runners,
                    ordered: false,
                },
                Ok(RunnerGroupValue::Ordered(group)) => RunnerGroup {
                    runners: group.who.into_iter().map(Into::into).collect(),
                    ordered: true,
                },
                Err(_) => {
                    return Err(serde::de::Error::custom(format!(
                        "runner group `{name}` must be a plain list of model names, such as `{name}: [sonnet-high, codex-high]`"
                    )));
                }
            };
            Ok((name, group))
        })
        .collect()
}

impl Default for EngineFile {
    fn default() -> Self {
        Self {
            schema: SCHEMA_VERSION,
            projects: ProjectsSettings::default(),
            runner_groups: BTreeMap::new(),
            lane_profile: None,
            contributor_repos: Vec::new(),
            group_permissions: BTreeMap::new(),
            model_permission_groups: BTreeMap::new(),
            model_permission_floor_groups: BTreeSet::new(),
            effort_levels: BTreeMap::new(),
            accounts: AccountsSettings::default(),
            network: NetworkSettings::default(),
            terminal: TerminalSettings::default(),
            session: SessionSettings::default(),
            search: SearchSettings::default(),
            authorization: AuthorizationSettings::default(),
            presentation: PresentationSettings::default(),
            diagnostics: DiagnosticsSettings::default(),
            placement: PlacementSettings::default(),
            launch: LaunchSettings::default(),
            load_governor: LoadGovernorSettings::default(),
            machine_pools: MachinesSettings::new(),
            machines: MachinesSettings::new(),
            windows: WindowsSettings::default(),
            disk: DiskSettings::default(),
            worktree: WorktreeSettings::default(),
            legacy_inbox_profile: None,
            execution: ExecutionSettings::default(),
            execution_targets: BTreeMap::new(),
            tasks: TasksSettings::default(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ProjectsSettings {
    #[serde(default)]
    pub roots: Vec<PathBuf>,
    /// repositories whose own `.team-machine/` tree loads, by name and root
    /// commit; that tree runs the repository's code, so any other loads none
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub trusted: BTreeMap<String, String>,
}

impl ProjectsSettings {
    pub(crate) fn trusts(&self, bundle: &Path) -> bool {
        let roots = repository_roots(bundle);
        self.trusted.values().any(|root| roots.contains(root))
    }
}

/// The order surfaces offer profiles, runners and groups in. Anything a list does
/// not name keeps its existing relative order behind the named entries, so a
/// partial list is a promotion rather than a whitelist.
///
/// Order IS the default: a surface takes the first entry it can use. That is one
/// mechanism rather than two, so a separately configured default can never drift
/// out of step with the list it is supposed to head. Everything here was
/// previously implicit and alphabetical — `BTreeMap` iteration is what made
/// `coordinator` the default agent purely because `c` sorts before `g` and `r`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq, schemars::JsonSchema)]
pub struct PresentationSettings {
    #[serde(default, rename = "profiles", alias = "agents")]
    pub agents: Vec<String>,
    #[serde(default)]
    pub runners: Vec<String>,
    /// The groups offered as sizes in the launch sheet, in display order.
    #[serde(default)]
    pub groups: Vec<String>,
    /// The app's dock, in order. Empty leaves each app on its own built-in bar.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dock: Vec<DockItem>,
}

/// One dock entry: an app view or a configured profile's live session, drawn as
/// `symbol` (an SF Symbol name on iOS). View ids belong to the app, so the
/// engine passes them through and an app skips one it does not have.
#[derive(
    Debug,
    Clone,
    Default,
    Deserialize,
    Serialize,
    PartialEq,
    Eq,
    utoipa::ToSchema,
    schemars::JsonSchema,
)]
pub struct DockItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "profile",
        alias = "agent"
    )]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
}

impl PresentationSettings {
    /// position in the list, or past the end for an unnamed id. callers sort by (rank, existing order), which is stable.
    fn rank(order: &[String], id: &str) -> usize {
        order
            .iter()
            .position(|entry| entry == id)
            .unwrap_or(order.len())
    }

    pub fn order_by<T>(order: &[String], items: &mut [T], id_of: impl Fn(&T) -> &str) {
        if order.is_empty() {
            return;
        }
        items.sort_by_key(|item| Self::rank(order, id_of(item)));
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct LoadGovernorSettings {
    /// interval between load governor samples.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tick_ms: Option<std::num::NonZeroU32>,
    #[serde(default = "default_load_governor_enabled")]
    pub enabled: bool,
    /// kinds of process the governor may pause, each named by the first class
    /// whose rule matches; empty governs no class.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub heavy_jobs: Vec<HeavyJobClass>,
    /// directories of generation-numbered shared locks (`NNN.owner`,
    /// `NNN.child.*`, `NNN.released`). a job holding one is never paused.
    #[serde(default)]
    pub shared_lock_dirs: Vec<String>,
    /// commands that stay runnable, with their ancestors and descendants
    /// (a capture that must keep its timing, an interactive host).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protect: Vec<ProcessRule>,
    /// commands that stay runnable while the work beneath them remains
    /// governable (a CI runner, a transport carrier, an editor).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pass_through: Vec<ProcessRule>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HeavyJobClass {
    pub class: String,
    /// paused last: work whose own timers fail while frozen, such as tests.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deadline_bound: bool,
    /// processes running under a simulator runtime belong to this class and to no other.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub simulator: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub processes: Vec<ProcessRule>,
}

/// one process match: every regex given must hold. `command` matches the
/// lowercased executable basename, `args` the whole command line, and
/// `unless_command` excludes basenames.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProcessRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unless_command: Option<String>,
}

impl ProcessRule {
    pub(crate) fn compile(&self) -> Result<[Option<regex::Regex>; 3], String> {
        if self.command.is_none() && self.args.is_none() {
            return Err("a process rule needs `command` or `args`".into());
        }
        let compile = |field: &Option<String>| {
            field
                .as_deref()
                .map(regex::Regex::new)
                .transpose()
                .map_err(|error| error.to_string())
        };
        Ok([
            compile(&self.command)?,
            compile(&self.args)?,
            compile(&self.unless_command)?,
        ])
    }
}

fn default_load_governor_enabled() -> bool {
    false
}

impl LoadGovernorSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl Default for LoadGovernorSettings {
    fn default() -> Self {
        Self {
            tick_ms: None,
            enabled: default_load_governor_enabled(),
            heavy_jobs: Vec::new(),
            shared_lock_dirs: Vec::new(),
            protect: Vec::new(),
            pass_through: Vec::new(),
        }
    }
}

/// Resource window policy (docs/placement.md): the quiet bound, the
/// idle-heavy lending preference, and the generic dispatcher path mac work
/// routes through. Portable work goes to automatic execution (`execution`).
/// Empty is neutral: no dispatcher means no forced routing, and the bounds
/// below are the minute-scale admission limits, not owner checkout paths. The
/// dispatcher path resolves against HOME when relative.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct WindowsSettings {
    /// fleet ceiling for quiet and borrowed-quiet leases, and the default
    /// quiet lease without machine or profile terms. zero disables the ceiling.
    #[serde(default = "default_quiet_max_ms")]
    pub quiet_max_ms: u64,
    /// how long a held heavy job must stay idle before its slot is lent.
    #[serde(default = "default_idle_heavy_lend_ms")]
    pub idle_heavy_lend_ms: u64,
    /// cores a held heavy job may average and still lend its reservation to
    /// heavy requests (never to quiet windows) after the lend period. 0
    /// lends only jobs idle by the fixed idle-work threshold.
    #[serde(default)]
    pub idle_heavy_light_cores: f64,
    /// how often a waiting heavy request samples held grants' jobs.
    #[serde(default = "default_idle_heavy_sample_ms")]
    pub idle_heavy_sample_ms: u64,
    /// cores of CPU one outside-tree process may use in a one second sample
    /// before quiet admission waits for it, and before a running quiet window
    /// reports it as possible interference.
    #[serde(default = "default_quiet_foreign_cores")]
    pub quiet_foreign_cores: f64,
    /// cores of CPU one launchd-rooted (ppid 0 or 1) outside-tree process
    /// may use in a one second sample before it counts the same way.
    /// resident-service baseline never blocks a grant; an indexing,
    /// syncing or wedged daemon holds half a core or more.
    #[serde(default = "default_quiet_system_cores")]
    pub quiet_system_cores: f64,
    /// executable names of user-owned processes stopped while a quiet window is
    /// held or waiting and continued when none remains (SIP keeps Apple's
    /// analysis daemons from being unloaded). empty stops nothing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quiet_pause_processes: Vec<String>,
    /// where mac builds route (relative resolves against HOME). absent means
    /// mac builds stay on this machine: no forced routing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac_dispatcher: Option<PathBuf>,
    /// environment added only to heavy jobs explicitly staying on this host.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub local_heavy_environment: BTreeMap<String, String>,
    /// verified model/effort pairs allowed to request a local job without CPU pauses.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub heavy_no_cpu_pause: Vec<tm_policy::ModelEffortRule>,
    /// how long a cpu-idle-only heavy wait is confirmed over before it
    /// refuses (ms). zero refuses at once. staged fleet value 3000.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub heavy_idle_confirm_ms: u64,
    /// how many narrow grants share one heavy slot. one means no sharing.
    /// staged fleet value 2.
    #[serde(
        default = "default_narrow_grants_per_slot",
        skip_serializing_if = "is_one_u32"
    )]
    pub narrow_grants_per_slot: u32,
    /// named grant terms a caller selects with `--profile`: purpose
    /// priority, memory reservation, resource scopes, cores and CPU niceness.
    /// explicit flags override the profile.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, WindowProfile>,
    /// named probes for a parent that holds capacity outside this gate (a CI
    /// lane slot, a Linux cgroup scope). `tm machine grant show` runs each with
    /// `TM_ANCESTOR_PID` set to the asking process; exit 0 means the probe
    /// verified that pid's ancestry itself. a marker variable is never enough.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ancestor_probes: BTreeMap<String, Vec<String>>,
}

/// one named set of grant terms (`windows.profiles.<name>`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct WindowProfile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<crate::windows::WindowKind>,
    /// default and maximum lease for this profile, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ms: Option<std::num::NonZeroU64>,
    /// shell command run under narrow admission before the main window queues.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepare: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mib: Option<u64>,
    /// hard memory limit, without swap, on a narrow grant that names no
    /// `memory_mib`, on a host that runs grants in their own systemd scope.
    /// it reserves nothing in the queue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narrow_memory_max_mib: Option<std::num::NonZeroU64>,
    /// reserve no memory and skip the memory-pressure gate, for work that
    /// compiles nothing, such as promoting a verified artifact.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub memory_exempt: bool,
    /// allow local admission regardless of ordinary heavy windows and job limits.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_when_heavy_disabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cores: Option<u32>,
    /// scheduling niceness for the command; negative needs privilege and a
    /// refusal to apply it fails the start rather than running at default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nice: Option<i32>,
    /// free GiB this profile's windows need on the job volume and on HOME, in
    /// place of both build scratch floors (`minimum_free_disk_gib` and
    /// `minimum_home_free_disk_gib`), for work that compiles nothing, such as
    /// promoting a verified artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_free_disk_gib: Option<f64>,
    /// declare the window a bounded step, not a suite (`--narrow`): it passes
    /// the governor-recovery barrier instead of queueing behind paused jobs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub narrow: bool,
    /// argv prefix the command starts under after admission, for CPU or QoS
    /// classes the platform sets by launcher (`systemd-run --scope -p
    /// CPUWeight=...`, `taskpolicy -c ...`). the grant, process group and
    /// cleanup are unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub launcher: Vec<String>,
}

fn default_quiet_max_ms() -> u64 {
    crate::machine::QUIET_MAX_MS
}
fn default_idle_heavy_lend_ms() -> u64 {
    crate::windows::IDLE_HEAVY_LEND_MS
}
fn default_idle_heavy_sample_ms() -> u64 {
    crate::windows::IDLE_HEAVY_SAMPLE_MS
}
fn default_quiet_foreign_cores() -> f64 {
    crate::process_hygiene::IDLE_BURN_WORK_CORES
}
fn default_quiet_system_cores() -> f64 {
    crate::process_hygiene::QUIET_SYSTEM_CORES
}
fn default_narrow_grants_per_slot() -> u32 {
    1
}
fn is_one_u32(value: &u32) -> bool {
    *value == 1
}

impl Default for WindowsSettings {
    fn default() -> Self {
        Self {
            quiet_max_ms: default_quiet_max_ms(),
            idle_heavy_lend_ms: default_idle_heavy_lend_ms(),
            idle_heavy_light_cores: 0.0,
            idle_heavy_sample_ms: default_idle_heavy_sample_ms(),
            quiet_foreign_cores: default_quiet_foreign_cores(),
            quiet_system_cores: default_quiet_system_cores(),
            quiet_pause_processes: Vec::new(),
            mac_dispatcher: None,
            local_heavy_environment: BTreeMap::new(),
            heavy_no_cpu_pause: Vec::new(),
            heavy_idle_confirm_ms: 0,
            narrow_grants_per_slot: default_narrow_grants_per_slot(),
            profiles: BTreeMap::new(),
            ancestor_probes: BTreeMap::new(),
        }
    }
}

impl WindowsSettings {
    fn is_default(&self) -> bool {
        self == &Self::default()
    }

    pub fn resolve_dispatcher(path: &Path) -> PathBuf {
        if path.is_absolute() {
            return path.to_path_buf();
        }
        match std::env::var_os("HOME") {
            Some(home) => PathBuf::from(home).join(path),
            None => path.to_path_buf(),
        }
    }
}

/// Disk inventory roots behind `tm machine disk report`, as HOME-relative paths (an
/// absolute path is used as-is). Empty is neutral: only worktree registry,
/// trash, sidecar and temporary roots are inventoried.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct DiskSettings {
    #[serde(default)]
    pub cache_roots: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inventory: Option<DiskInventorySettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup_minimum_idle_percent: Option<f64>,
    /// seconds a paused inventory pass waits before the next continuation
    /// pass starts. Absent rests 120 seconds; explicit refreshes bypass rest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_rest_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance: Option<DiskMaintenanceSettings>,
}

impl DiskSettings {
    fn is_default(&self) -> bool {
        self.cache_roots.is_empty()
            && self.inventory.is_none()
            && self.cleanup_minimum_idle_percent.is_none()
            && self.refresh_rest_secs.is_none()
            && self.maintenance.is_none()
    }
}

/// Installing this policy enables periodic inventory. Without it, only
/// an explicit refresh scans, with the engine's bounded pass limits.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct DiskInventorySettings {
    pub freshness_secs: std::num::NonZeroU32,
    pub scan_secs: std::num::NonZeroU32,
    pub preparation_secs: std::num::NonZeroU32,
    pub large_root_secs: std::num::NonZeroU32,
    pub temporary_root_secs: std::num::NonZeroU32,
    #[serde(default)]
    pub discover_child_directories: Vec<String>,
}

/// owner-selected cleanup; omission starts no command or pressure alerts.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct DiskMaintenanceSettings {
    pub machines: Vec<String>,
    /// sampling and alerts do not authorize command execution or trash retirement.
    #[serde(default)]
    pub automatic_passes: bool,
    pub sample_secs: u64,
    pub every_secs: u64,
    pub trigger_free_gib: f64,
    pub trigger_cooldown_secs: u64,
    pub timeout_secs: u64,
    pub working_directory: PathBuf,
    pub command: Vec<String>,
    pub preview_command: Vec<String>,
    pub retire_worktree_trash: bool,
    pub pressure_alert: Option<DiskPressureAlertSettings>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct DiskPressureAlertSettings {
    pub title: String,
    pub message: String,
    pub tier: crate::commands::alert::AlertTier,
    pub severity: crate::commands::alert::AlertSeverity,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, schemars::JsonSchema)]
pub struct AccountsSettings {
    pub reserve_percent: Option<u8>,
    pub default_strategy: Option<crate::accounts::AccountRoutingStrategy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_refresh_machine: Option<String>,
    /// minutes between scheduled usage probes. Omit to disable scheduled probing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_refresh_minutes: Option<u64>,
    /// Additional age allowed for a usage reading after the next probe is due.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_freshness_grace_ms: Option<u64>,
    /// Use measured quota to adjust account selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_bias: Option<AccountUsageBiasSettings>,
    /// milliseconds to honor a quota refusal that gives no reset; zero or unset disables the hold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_refusal_ttl_ms: Option<u64>,
    /// milliseconds to honor a reset-less refusal with installed-credential evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_credential_refusal_ttl_ms: Option<u64>,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderAccountsSettings>,
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct AccountUsageBiasSettings {
    /// Short-window availability at which the account stops being throttled.
    #[schemars(range(min = 1, max = 100))]
    pub short_full_percent: f64,
    /// Maximum relative weight in round-robin selection.
    pub max_round_robin_weight: std::num::NonZeroU8,
    /// Percentage of the unthrottled usage score based on weekly quota.
    #[schemars(range(min = 0, max = 100))]
    pub weekly_weight_percent: f64,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ProviderAccountsSettings {
    /// explicit operator approval to use measured positive credits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_credits_enabled: Option<bool>,
    pub active_account_file: Option<PathBuf>,
    pub default_account: Option<String>,
    #[serde(default, alias = "signin", skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<RunnerSignIn>,
    #[serde(default)]
    pub accounts: BTreeMap<String, AccountSettings>,
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct AccountSettings {
    pub home: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_email: Option<String>,
    #[serde(default, alias = "signin", skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<RunnerSignIn>,
    /// models the account's plan cannot run; automatic routing skips the account for them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unsupported_models: Vec<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CpuClamp {
    Utility,
    Background,
}

impl CpuClamp {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Utility => "utility",
            Self::Background => "background",
        }
    }
}

fn validate_accounts_settings(accounts: &AccountsSettings, path: &Path) -> Vec<ConfigError> {
    let mut errors = Vec::new();
    if let Some(machine) = &accounts.health_refresh_machine
        && let Err(message) = validate_id(machine)
    {
        errors.push(ConfigError::new(
            path,
            "/accounts/health_refresh_machine",
            message,
        ));
    }
    errors.push_if(
        accounts
            .usage_refresh_minutes
            .is_some_and(|minutes| minutes == 0 || minutes > u64::MAX / 60_000),
        path,
        "/accounts/usage_refresh_minutes",
        "usage_refresh_minutes must be positive and fit in milliseconds",
    );
    errors.push_if(
        accounts
            .reserve_percent
            .is_some_and(|reserve| reserve > 100),
        path,
        "/accounts/reserve_percent",
        "reserve_percent must be at most 100",
    );
    if let Some(bias) = &accounts.usage_bias {
        for (field, value, minimum) in [
            ("short_full_percent", bias.short_full_percent, 1.0),
            ("weekly_weight_percent", bias.weekly_weight_percent, 0.0),
        ] {
            errors.push_if(
                !(minimum..=100.0).contains(&value),
                path,
                format!("/accounts/usage_bias/{field}"),
                format!("{field} must be between {minimum} and 100"),
            );
        }
    }
    for (provider, settings) in &accounts.providers {
        if let Some(sign_in) = &settings.sign_in
            && sign_in.all_paths().is_empty()
        {
            errors.push(ConfigError::new(
                path,
                format!("/accounts/providers/{provider}/sign_in/path"),
                "sign_in must declare at least one credential path",
            ));
        }
        if let Err(message) = validate_id(provider) {
            errors.push(ConfigError::new(
                path,
                format!("/accounts/providers/{provider}"),
                message,
            ));
        }
        for (account, value) in &settings.accounts {
            if let Some(sign_in) = &value.sign_in
                && sign_in.all_paths().is_empty()
            {
                errors.push(ConfigError::new(
                    path,
                    format!("/accounts/providers/{provider}/accounts/{account}/sign_in/path"),
                    "sign_in must declare at least one credential path",
                ));
            }
            if let Err(message) = validate_id(account) {
                errors.push(ConfigError::new(
                    path,
                    format!("/accounts/providers/{provider}/accounts/{account}"),
                    message,
                ));
            }
            errors.push_if(
                value.home.as_os_str().is_empty(),
                path,
                format!("/accounts/providers/{provider}/accounts/{account}/home"),
                "account home must not be empty",
            );
        }
        if let Some(default_account) = settings.default_account.as_deref()
            && !settings.accounts.contains_key(default_account)
        {
            errors.push(ConfigError::new(
                path,
                format!("/accounts/providers/{provider}/default_account"),
                format!("unknown account `{default_account}`"),
            ));
        }
    }
    errors
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct DiagnosticsSettings {
    /// tracing directives for daemon and launch-executor logs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_filter: Option<String>,
    /// print detailed CLI and worker diagnostics.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verbose: bool,
    /// print daemon HTTP request and response timing on stderr.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub federation_trace: bool,
}

impl DiagnosticsSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, schemars::JsonSchema)]
pub struct NetworkSettings {
    #[serde(default)]
    pub peer_labels: BTreeMap<String, String>,
    /// what the app shows for a machine, by id; labels stay the handles config, schedules and commands match
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub shown_names: BTreeMap<String, String>,
    /// time between participant heartbeats, capped by the peer liveness protocol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heartbeat_ms: Option<std::num::NonZeroU32>,
    /// Retention for the last share snapshot from a disconnected peer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disconnected_share_retention_ms: Option<u64>,
    /// age at which a peer's bearer rotates, up to the maximum credential lifetime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_rotate_ms: Option<std::num::NonZeroU64>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, schemars::JsonSchema)]
pub struct TerminalSettings {
    pub history_page_kb: Option<u64>,
    pub scrollback_mb: Option<u64>,
    pub pty_log_max_mb: Option<u64>,
}

impl TerminalSettings {
    pub fn history_page_kb(&self) -> u64 {
        self.history_page_kb.unwrap_or(MAX_TERMINAL_HISTORY_PAGE_KB)
    }

    pub fn scrollback_mb(&self) -> u64 {
        self.scrollback_mb.unwrap_or(MAX_TERMINAL_SCROLLBACK_MB)
    }

    pub fn pty_log_max_mb(&self) -> u64 {
        self.pty_log_max_mb.unwrap_or(MAX_TERMINAL_PTY_LOG_MB)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct SessionSettings {
    /// Wait after a finish mark before closing; absent leaves closure to an explicit grace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_grace_ms: Option<u64>,
    /// Idle time before finishing a consenting child; zero or absent disables the ordinary backstop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_backstop_idle_ms: Option<u64>,
    /// Wait before retrying a finish notice the CLI did not send; absent disables retries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_notify_retry_ms: Option<u64>,
    /// Time window for attributing a session death to a shutdown; absent disables time-based attribution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_death_window_ms: Option<u64>,
}

impl SessionSettings {
    fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

/// How long the derived search index keeps a session after its last
/// activity. Past its window a session leaves the index entirely: header,
/// conversation, summaries and bookkeeping. Agent sessions keep
/// `retention_days`, which also ages conversation events out of sessions
/// still kept; job sessions (shell and other commands) keep
/// `job_retention_days`. Unset keeps the compiled defaults so the index is
/// always bounded.
#[derive(Debug, Clone, Default, Deserialize, Serialize, schemars::JsonSchema)]
pub struct SearchSettings {
    pub retention_days: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_retention_days: Option<u64>,
}

impl SearchSettings {
    pub fn retention_days(&self) -> u64 {
        self.retention_days.unwrap_or(MAX_SEARCH_RETENTION_DAYS)
    }

    pub fn job_retention_days(&self) -> u64 {
        self.job_retention_days
            .unwrap_or(DEFAULT_SEARCH_JOB_RETENTION_DAYS)
    }
}

/// Session permissions and the claims the daemon mints to authorize a caller.
#[derive(Debug, Clone, Default, Deserialize, Serialize, schemars::JsonSchema)]
pub struct AuthorizationSettings {
    pub session_actor_ttl_ms: Option<u64>,
    /// global permission set used when a launch has no explicit or group permission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_permissions: Option<String>,
}

impl AuthorizationSettings {
    pub fn session_actor_ttl_ms(&self) -> u64 {
        self.session_actor_ttl_ms
            .unwrap_or(crate::authorization::DEFAULT_SESSION_ACTOR_TTL_MS)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct RunnerDefinition {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_at: Option<u64>,
    pub schema: u16,
    pub adapter: String,
    /// Optional alternate process harnesses for this same provider route. The
    /// top-level adapter and command remain the default, so existing runners
    /// keep one unambiguous execution path.
    #[serde(default)]
    pub harnesses: BTreeMap<String, RunnerHarnessDefinition>,
    #[serde(default)]
    pub execution: RunnerExecution,
    /// Named global provider route used by embedded harnesses. Process-backed
    /// runners continue to own their transport inside the launched program.
    pub provider: Option<String>,
    pub command: Vec<String>,
    pub mode: RunnerMode,
    pub capture_provider_raw: bool,
    #[serde(default, alias = "summarizer")]
    pub sidecars: Option<bool>,
    pub account_provider: Option<String>,
    #[serde(default)]
    pub required_environment: Vec<String>,
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    #[serde(default)]
    pub options: BTreeMap<String, RunnerOptionSchema>,
    #[serde(default)]
    pub defaults: BTreeMap<String, OptionValue>,
    pub request_body: Option<serde_json::Value>,
    pub presentation: RunnerPresentation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction: Option<RunnerCompactionSetting>,
    /// how long a child session of this runner may sit idle after its turn
    /// before the finish backstop takes it (`10m`), for harnesses that cost
    /// the machine while idle. unset: the backstop's usual window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_finish: Option<String>,
    #[serde(default, alias = "signin", skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<RunnerSignIn>,
    /// the macOS QoS ceiling the harness and every process it starts run
    /// under (`taskpolicy -c`). `background` keeps a harness that burns CPU
    /// even at rest on the efficiency cores, so one session can never take
    /// the machine's performance cores. unset: no ceiling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_clamp: Option<CpuClamp>,
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct RunnerHarnessDefinition {
    pub adapter: String,
    pub command: Vec<String>,
    pub account_provider: Option<String>,
    #[serde(default)]
    pub required_environment: Vec<String>,
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    #[serde(default, alias = "signin", skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<RunnerSignIn>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRunnerHarness {
    pub adapter: String,
    pub command: Vec<String>,
    pub account_provider: Option<String>,
    pub required_environment: Vec<String>,
    pub environment: BTreeMap<String, String>,
    pub sign_in: Option<RunnerSignIn>,
}

#[derive(
    Debug, Clone, PartialEq, Eq, Deserialize, Serialize, utoipa::ToSchema, schemars::JsonSchema,
)]
pub struct RunnerCompactionSetting {
    /// the model's maximum context capacity in tokens.
    pub context_window: u64,
    /// the token window this runner compacts at. claude holds back a fixed
    /// buffer below it, while codex takes it as the exact limit.
    pub compact_at: u64,
}

impl RunnerCompactionSetting {
    pub fn validate(&self) -> std::result::Result<(), String> {
        if self.context_window == 0 {
            return Err("context_window must be greater than zero".to_string());
        }
        if self.compact_at == 0 || self.compact_at >= self.context_window {
            return Err(
                "compact_at must be greater than zero and below context_window".to_string(),
            );
        }
        Ok(())
    }
}

/// Sign-in declaration for a runner or account, specifying what credential
/// files must exist on this machine and what command fixes it if missing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct RunnerSignIn {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

impl RunnerSignIn {
    pub fn all_paths(&self) -> Vec<PathBuf> {
        let mut result = Vec::new();
        if let Some(path) = &self.path {
            result.push(path.clone());
        }
        result.extend(self.paths.clone());
        // an empty string names no credential file; drop it so validation rejects an all-empty declaration.
        result
            .into_iter()
            .filter(|path| !path.as_os_str().is_empty())
            .collect()
    }
}

impl<'de> Deserialize<'de> for RunnerSignIn {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Helper {
            Path(PathBuf),
            Structured(StructuredSignIn),
        }

        #[derive(Deserialize)]
        struct StructuredSignIn {
            #[serde(
                default,
                alias = "credential",
                alias = "credential_path",
                alias = "file"
            )]
            path: Option<PathBuf>,
            #[serde(default, alias = "credentials", alias = "files")]
            paths: Vec<PathBuf>,
            #[serde(default, alias = "fix", alias = "fix_command", alias = "login_command")]
            command: Option<CommandHelper>,
        }

        #[derive(Deserialize)]
        #[serde(untagged)]
        enum CommandHelper {
            String(String),
            List(Vec<String>),
        }

        match Helper::deserialize(deserializer)? {
            Helper::Path(path) => Ok(RunnerSignIn {
                path: Some(path),
                paths: Vec::new(),
                command: None,
            }),
            Helper::Structured(s) => {
                let command = s.command.map(|c| match c {
                    CommandHelper::String(str) => str,
                    CommandHelper::List(list) => list.join(" "),
                });
                Ok(RunnerSignIn {
                    path: s.path,
                    paths: s.paths,
                    command,
                })
            }
        }
    }
}

pub(crate) const ACP_TRANSPORT: &str = "acp";

#[derive(
    Debug,
    Clone,
    Default,
    Deserialize,
    Serialize,
    PartialEq,
    Eq,
    utoipa::ToSchema,
    schemars::JsonSchema,
)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunnerExecution {
    #[default]
    Process,
    Embedded {
        engine: EmbeddedEngine,
    },
}

#[derive(
    clap::ValueEnum,
    Debug,
    Clone,
    Copy,
    Deserialize,
    Serialize,
    PartialEq,
    Eq,
    utoipa::ToSchema,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum EmbeddedEngine {
    Fx,
    Grok,
    Acp,
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ProviderDefinition {
    pub schema: u16,
    pub adapter: ProviderAdapter,
    #[serde(default)]
    pub credential_owner: ProviderCredentialOwner,
    pub account_provider: Option<String>,
    pub endpoint: Option<String>,
    #[serde(default)]
    pub required_environment: Vec<String>,
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    pub presentation: ProviderPresentation,
}

#[derive(
    Debug,
    Clone,
    Copy,
    Deserialize,
    Serialize,
    PartialEq,
    Eq,
    utoipa::ToSchema,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ProviderAdapter {
    CodexSubscription,
    GrokSubscription,
    VercelGateway,
    OpenaiCompatible,
    Anthropic,
}

#[derive(
    Debug,
    Clone,
    Default,
    Deserialize,
    Serialize,
    PartialEq,
    Eq,
    utoipa::ToSchema,
    schemars::JsonSchema,
)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProviderCredentialOwner {
    #[default]
    Local,
    Machine {
        machine: String,
    },
}

#[derive(
    Debug, Clone, Deserialize, Serialize, PartialEq, Eq, utoipa::ToSchema, schemars::JsonSchema,
)]
pub struct ProviderPresentation {
    pub label: String,
    pub description: Option<String>,
}

impl RunnerDefinition {
    pub fn resolved_presentation(&self) -> RunnerPresentation {
        let mut presentation = self.presentation.clone();
        presentation
            .provider
            .get_or_insert_with(|| self.adapter.clone());
        presentation
    }

    pub fn adapters(&self) -> Vec<&str> {
        std::iter::once(self.adapter.as_str())
            .chain(
                self.harnesses
                    .values()
                    .map(|harness| harness.adapter.as_str()),
            )
            .collect()
    }

    pub fn resolve_harness(
        &self,
        options: &BTreeMap<String, OptionValue>,
    ) -> Result<ResolvedRunnerHarness> {
        let selected = options
            .get("harness")
            .and_then(|value| match value {
                OptionValue::String(value) => Some(value.as_str()),
                OptionValue::Boolean(_) => None,
            })
            .unwrap_or(self.adapter.as_str());
        if selected == self.adapter {
            return Ok(ResolvedRunnerHarness {
                adapter: self.adapter.clone(),
                command: self.command.clone(),
                account_provider: self.account_provider.clone(),
                required_environment: self.required_environment.clone(),
                environment: self.environment.clone(),
                sign_in: self.sign_in.clone(),
            });
        }
        let harness = self.harnesses.get(selected).with_context(|| {
            format!(
                "runner harness `{selected}` is not configured for default adapter `{}`",
                self.adapter
            )
        })?;
        Ok(ResolvedRunnerHarness {
            adapter: harness.adapter.clone(),
            command: harness.command.clone(),
            account_provider: harness.account_provider.clone(),
            required_environment: harness.required_environment.clone(),
            environment: harness.environment.clone(),
            sign_in: harness.sign_in.clone().or_else(|| self.sign_in.clone()),
        })
    }

    pub fn has_selectable_harness(&self) -> bool {
        !self.harnesses.is_empty()
    }
}

#[derive(
    Debug,
    Clone,
    Copy,
    Deserialize,
    Serialize,
    PartialEq,
    Eq,
    utoipa::ToSchema,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RunnerMode {
    Control,
    Terminal,
}

impl RunnerMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Control => "control",
            Self::Terminal => "terminal",
        }
    }
}

impl std::str::FromStr for RunnerMode {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value {
            "control" => Ok(Self::Control),
            "terminal" => Ok(Self::Terminal),
            _ => Err(format!("unknown runner mode `{value}`")),
        }
    }
}

#[derive(
    Debug, Clone, PartialEq, Eq, Deserialize, Serialize, utoipa::ToSchema, schemars::JsonSchema,
)]
pub struct RunnerOptionSchema {
    #[serde(rename = "type")]
    pub kind: RunnerOptionKind,
    pub label: String,
    #[serde(default)]
    pub values: Vec<RunnerOptionChoice>,
}

#[derive(
    Debug,
    Clone,
    Copy,
    Deserialize,
    Serialize,
    PartialEq,
    Eq,
    utoipa::ToSchema,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RunnerOptionKind {
    Enum,
    String,
    Boolean,
}

#[derive(
    Debug, Clone, PartialEq, Eq, Deserialize, Serialize, utoipa::ToSchema, schemars::JsonSchema,
)]
pub struct RunnerOptionChoice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starts_at: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub new_chat: bool,
    pub value: OptionValue,
    pub label: String,
    pub description: Option<String>,
    /// the most context this choice may hold before compacting; a `model`
    /// entry with a small effective window (haiku) caps every configured
    /// threshold, so a group or agent launch cannot outgrow it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_at: Option<u64>,
    #[serde(default)]
    pub compatible_with: BTreeMap<String, Vec<OptionValue>>,
    /// the provider may train on what this model sees, so it runs only in a
    /// repository the engine's `contributor_repos` clears.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub contributor: bool,
    /// free labels a launch can filter on (`--avoid slow`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// multiplies the model's share of its group's launches; 1 unless set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<f64>")]
    #[schema(value_type = Option<f64>)]
    pub prefer: Option<Preference>,
    /// what the model is good at, in words a launch asks for (`--need video`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub good_for: Vec<String>,
}

/// A positive, finite weight.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct Preference(f64);

impl Eq for Preference {}

impl TryFrom<f64> for Preference {
    type Error = String;

    fn try_from(value: f64) -> std::result::Result<Self, String> {
        if value.is_finite() && value > 0.0 {
            Ok(Self(value))
        } else {
            Err(format!("prefer must be a positive number, not {value}"))
        }
    }
}

impl From<Preference> for f64 {
    fn from(value: Preference) -> Self {
        value.0
    }
}

#[derive(
    Debug,
    Clone,
    Deserialize,
    Serialize,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    utoipa::ToSchema,
    schemars::JsonSchema,
)]
#[serde(untagged)]
pub enum OptionValue {
    String(String),
    Boolean(bool),
}

impl std::fmt::Display for OptionValue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::String(value) => formatter.write_str(value),
            Self::Boolean(value) => value.fmt(formatter),
        }
    }
}

#[derive(
    Debug, Clone, PartialEq, Eq, Deserialize, Serialize, utoipa::ToSchema, schemars::JsonSchema,
)]
pub struct RunnerPresentation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    pub label: String,
    pub description: Option<String>,
    pub icon: Option<String>,
    #[serde(default)]
    pub create_session: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, utoipa::ToSchema)]
pub struct ResolvedRunnerSchema {
    pub presentation: RunnerPresentation,
    pub options: BTreeMap<String, RunnerOptionSchema>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PublicRunnerCatalog {
    pub revision: String,
    pub runners: Vec<PublicRunner>,
}

/// A descriptive capability result. Capabilities are not authorization and
/// never contain the credential, endpoint, prompt, or tool payload that makes
/// a capability usable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CapabilitySupport {
    Native,
    Emulated,
    BestEffort,
    Unsupported,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CapabilityFact {
    pub support: CapabilitySupport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boundary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CapabilityTransport {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_plane: Option<String>,
    pub activity_source: String,
    pub long_lived: bool,
    pub same_process_resume: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CapabilityReasoning {
    pub support: CapabilitySupport,
    pub levels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    pub per_model: bool,
    pub live_update: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CapabilityModel {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<CapabilityReasoning>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub compatible_options: BTreeMap<String, Vec<OptionValue>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CapabilityModels {
    pub discovery: String,
    pub entries: Vec<CapabilityModel>,
    pub accepts_unknown_id: bool,
    pub refresh: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CapabilityPermissions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_requests: Option<CapabilityFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_questions: Option<CapabilityFact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<CapabilityMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_change: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CapabilityMode {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CapabilitySandbox {
    pub support: CapabilitySupport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boundary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CapabilityAttachments {
    pub support: CapabilitySupport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boundary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_input: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_files: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CapabilityInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<CapabilityFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<CapabilityFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steer: Option<CapabilityFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupt: Option<CapabilityFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<CapabilityFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commands: Option<CapabilityFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_input: Option<CapabilityFact>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CapabilityHistory {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<CapabilityFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork: Option<CapabilityFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewind: Option<CapabilityFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoints: Option<CapabilityFact>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CapabilityTranscript {
    pub event_fidelity: String,
    pub tool_calls: String,
    pub tool_results: String,
    pub reasoning: String,
    pub usage: String,
    pub raw_evidence: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CapabilityDegraded {
    pub state: String,
    pub lost: Vec<String>,
    pub fallbacks: Vec<CapabilityFallback>,
    pub ui_policy: String,
    pub raw_evidence_preserved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CapabilityFallback {
    pub operation: String,
    pub replacement: String,
    pub user_visible: bool,
}

/// The stable Team Machine-owned contract for one harness. Provider/model
/// configuration is intentionally absent: it belongs to a route overlay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct HarnessCapabilityDescriptor {
    pub harness: String,
    pub version: u16,
    pub revision: String,
    pub launch_schema: String,
    pub streaming: CapabilityFact,
    pub transport: CapabilityTransport,
    pub permissions: CapabilityPermissions,
    pub sandbox: CapabilitySandbox,
    pub mcp: CapabilityFact,
    pub attachments: CapabilityAttachments,
    pub input: CapabilityInput,
    pub history: CapabilityHistory,
    pub transcript: CapabilityTranscript,
    pub degraded: CapabilityDegraded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ProviderCapabilityEntry {
    /// A configured provider identity, not a Team Machine vendor enum.
    pub provider_id: String,
    pub label: String,
    pub adapter: String,
    pub route_id: String,
    pub runner_ids: Vec<String>,
    pub harnesses: Vec<String>,
    pub descriptor_source: String,
    pub descriptor_version: u16,
    pub descriptor_revision: String,
    pub launch_schema: String,
    pub streaming: CapabilityFact,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub availability_reason: Option<String>,
    /// Wall-clock observation of a real probe. Absent while `probe.state` is
    /// `not_run` so an unchanged config snapshot stays byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_ms: Option<u64>,
    pub probe: CapabilityProbe,
    pub transport: CapabilityTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<CapabilityModels>,
    pub auth: CapabilityAuth,
    pub permissions: CapabilityPermissions,
    pub sandbox: CapabilitySandbox,
    pub mcp: CapabilityFact,
    pub attachments: CapabilityAttachments,
    pub input: CapabilityInput,
    pub history: CapabilityHistory,
    pub transcript: CapabilityTranscript,
    pub degraded: CapabilityDegraded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CapabilityProbe {
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CapabilityAuth {
    pub owner: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_provider: Option<String>,
    pub credential_mode: String,
    pub login_surface: String,
    pub account_listing: String,
    pub session_account_binding: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema, Default)]
pub struct ProviderCapabilityCatalog {
    pub schema: u16,
    pub revision: String,
    pub harness_descriptors: Vec<HarnessCapabilityDescriptor>,
    pub entries: Vec<ProviderCapabilityEntry>,
}

/// Immutable, redacted launch meaning. This is deliberately a separate type
/// from the launch environment and command: neither secrets nor local paths
/// can enter a receipt by construction.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct LaunchReceipt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_at: Option<u64>,
    pub schema: u16,
    pub route_id: String,
    pub machine_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub catalog_revision: String,
    pub capability_revision: String,
    pub harness_descriptor_revision: String,
    pub provider_id: String,
    pub runner_id: String,
    pub harness: String,
    pub transport_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_set: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_permission_floor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// whether structured caller effort replaced runner/agent defaults.
    /// absent on older receipts or raw effort argv, whose provenance is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_is_explicit: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction: Option<RunnerCompactionSetting>,
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_policy: Option<String>,
    pub support_snapshot: BTreeMap<String, CapabilitySupport>,
    pub descriptor_hash: String,
    pub resolved_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<crate::activity::ModelUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<crate::policy::SessionBudget>,
    /// The runner group this launch was selected from, when a group chose its
    /// runner. A replacement for a refused session reselects from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_group: Option<String>,
    /// Lane task associated with this lead launch, including on resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_task: Option<String>,
    /// Task explicitly assigned by the launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// tier, odds, pace and repo class behind a group's draw.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<crate::model_selection::SelectionReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contributor_repo: Option<String>,
}

impl PartialEq for LaunchReceipt {
    fn eq(&self, other: &Self) -> bool {
        self.schema == other.schema
            && self.launch_parent == other.launch_parent
            && self.holder == other.holder
            && self.route_id == other.route_id
            && self.machine_id == other.machine_id
            && self.project_id == other.project_id
            && self.catalog_revision == other.catalog_revision
            && self.capability_revision == other.capability_revision
            && self.harness_descriptor_revision == other.harness_descriptor_revision
            && self.provider_id == other.provider_id
            && self.runner_id == other.runner_id
            && self.harness == other.harness
            && self.transport_kind == other.transport_kind
            && self.account_ref == other.account_ref
            && self.permission_set == other.permission_set
            && self.model_permission_floor == other.model_permission_floor
            && self.model == other.model
            && self.effort == other.effort
            && self.effort_is_explicit == other.effort_is_explicit
            && self.reasoning == other.reasoning
            && self.compaction == other.compaction
            && self.compact_at == other.compact_at
            && self.mode == other.mode
            && self.sandbox == other.sandbox
            && self.mcp_policy == other.mcp_policy
            && self.attachment_policy == other.attachment_policy
            && self.support_snapshot == other.support_snapshot
            && self.descriptor_hash == other.descriptor_hash
            && self.resolved_at_ms == other.resolved_at_ms
            && self.runner_group == other.runner_group
            && self.lane_task == other.lane_task
            && self.task_id == other.task_id
            && self.selection == other.selection
            && self.contributor_repo == other.contributor_repo
    }
}

pub struct LaunchReceiptRequest<'a> {
    pub machine_id: &'a str,
    pub project_id: Option<&'a str>,
    pub runner_id: &'a str,
    pub options: &'a BTreeMap<String, OptionValue>,
    pub account: Option<&'a crate::accounts::LaunchAccountMetadata>,
    pub permission_set: Option<&'a str>,
    pub mode: RunnerMode,
    pub resolved_at_ms: u64,
}

/// A named set of runners selected by capability rather than by name
/// (`xs`/`sm`/`md`/`lg`/`xl`/`xxl` and any custom ones).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PublicRunnerGroup {
    pub id: String,
    pub runners: Vec<String>,
    /// Models selected by members of a group offered in the launch sheet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<Vec<PublicGroupModel>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PublicGroupModel {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PublicRunnerSource {
    Global,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PublicRunner {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_at: Option<u64>,
    pub id: String,
    pub source: PublicRunnerSource,
    pub adapter: String,
    pub execution: RunnerExecution,
    pub provider: Option<String>,
    pub mode: RunnerMode,
    pub capture_provider_raw: bool,
    #[serde(default, alias = "summarizer")]
    pub sidecars: Option<bool>,
    pub options: BTreeMap<String, RunnerOptionSchema>,
    pub defaults: BTreeMap<String, OptionValue>,
    /// whether a person can launch this runner here. account pauses and quota
    /// limits never block a person: the session starts and the provider says.
    pub available: bool,
    pub unavailable_reason: Option<String>,
    /// why automatic agent launches skip this runner here when a person can
    /// still launch it: a paused, exhausted or otherwise unroutable account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_refusal: Option<String>,
    pub account_provider: Option<String>,
    pub account_ids: Vec<String>,
    pub active_account: Option<String>,
    pub default_account: Option<String>,
    pub presentation: RunnerPresentation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction: Option<RunnerCompactionSetting>,
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct AgentPresentation {
    pub label: String,
    pub icon: Option<String>,
    #[serde(default)]
    pub create_session: bool,
    /// Keeps the profile at the top of the session list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    /// Keeps the agent's latest session on the board, dimmed with resume,
    /// after it ends instead of dropping it into recently closed.
    #[serde(default)]
    pub parked: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct PermissionSetDefinition {
    pub schema: u16,
    pub description: Option<String>,
    #[serde(default)]
    pub delegable_to_repository: bool,
    pub extends: Option<String>,
    pub grants: Vec<PermissionGrant>,
    /// Whether a session holding this set, and launched without a profile
    /// definition, leaves what it spawns at top level. An agent definition's
    /// own `spawn_parenting` wins. Lets an ad hoc coordinator (an admin
    /// session started without the coordinator agent) launch independent
    /// lanes, while its helpers still take `--parent-id` explicitly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawn_parenting: Option<SpawnParenting>,
}

#[derive(
    Debug, Clone, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, schemars::JsonSchema,
)]
pub struct PermissionGrant {
    pub action: String,
    pub scope: PermissionScope,
}

#[derive(
    Debug, Clone, Serialize, PartialEq, Eq, PartialOrd, Ord, utoipa::ToSchema, schemars::JsonSchema,
)]
#[serde(untagged)]
pub enum PermissionScope {
    Relationship(RelationshipScope),
    Resource {
        kind: ExplicitResourceKind,
        resource: String,
    },
}

/// a scope is a bare relationship (`scope: network`) or a map naming one resource (`scope: {kind: session, resource: s-1}`).
impl<'de> Deserialize<'de> for PermissionScope {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ScopeVisitor;

        impl<'de> serde::de::Visitor<'de> for ScopeVisitor {
            type Value = PermissionScope;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str(
                    "a relationship scope such as `network`, or a map with `kind` and `resource`",
                )
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                RelationshipScope::deserialize(serde::de::value::StrDeserializer::new(value))
                    .map(PermissionScope::Relationship)
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<Self::Value, A::Error> {
                #[derive(Deserialize)]
                struct ResourceScope {
                    kind: ExplicitResourceKind,
                    resource: String,
                }

                let scope =
                    ResourceScope::deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
                Ok(PermissionScope::Resource {
                    kind: scope.kind,
                    resource: scope.resource,
                })
            }
        }

        deserializer.deserialize_any(ScopeVisitor)
    }
}

#[derive(
    Debug,
    Clone,
    Copy,
    Deserialize,
    Serialize,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    utoipa::ToSchema,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ExplicitResourceKind {
    Machine,
    Project,
    Worktree,
    Task,
    Session,
    SpawnTarget,
}

impl ExplicitResourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Machine => "machine",
            Self::Project => "project",
            Self::Worktree => "worktree",
            Self::Task => "task",
            Self::Session => "session",
            Self::SpawnTarget => "spawn_target",
        }
    }
}

#[derive(
    Debug,
    Clone,
    Copy,
    Deserialize,
    Serialize,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    utoipa::ToSchema,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RelationshipScope {
    #[serde(rename = "self")]
    Self_,
    Parent,
    Children,
    Team,
    Project,
    Machine,
    Network,
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct PrincipalDefinition {
    pub schema: u16,
    pub kind: PrincipalKind,
    pub subject: Option<String>,
    pub permissions: String,
    pub description: Option<String>,
}

#[derive(
    Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalKind {
    LocalCli,
    HumanDevice,
    Service,
}

/// `principals.yaml`: principals keyed by id in one file. A
/// `principals/<id>.yaml` file replaces the entry of the same id.
#[derive(Debug, Deserialize)]
struct PrincipalsFile {
    schema: u16,
    principals: BTreeMap<String, PrincipalEntry>,
}

#[derive(Debug, Deserialize)]
struct PrincipalEntry {
    kind: PrincipalKind,
    subject: Option<String>,
    permissions: String,
    description: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct AgentDefinition {
    pub schema: u16,
    pub description: Option<String>,
    pub permissions: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub who: Vec<crate::launch_shorthand::LaunchSelector>,
    pub runner: Option<String>,
    #[serde(default)]
    pub runners: Vec<String>,
    /// with runner/runners, the operator-selected fallback after all preferences are unavailable.
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_level: Option<String>,
    #[serde(default, deserialize_with = "deserialize_agent_options")]
    pub options: BTreeMap<String, OptionValue>,
    pub account: Option<String>,
    pub account_strategy: Option<crate::accounts::AccountRoutingStrategy>,
    #[serde(default)]
    pub account_pool: Vec<String>,
    #[serde(default, alias = "summarizer")]
    pub sidecars: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbox: Option<AgentInbox>,
    pub isolation: Option<AgentIsolation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub spawn_parenting: SpawnParenting,
    pub lifecycle: AgentLifecycle,
    pub workspace: AgentWorkspace,
    pub presentation: AgentPresentation,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, schemars::JsonSchema)]
pub struct AgentInbox {
    #[serde(
        default,
        skip_serializing_if = "inbox_interval_unset",
        deserialize_with = "deserialize_inbox_interval",
        serialize_with = "serialize_inbox_interval"
    )]
    #[schemars(with = "String")]
    pub interval: u64,
    #[serde(default)]
    pub release: InboxRelease,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

fn inbox_interval_unset(value: &u64) -> bool {
    *value == 0
}

#[derive(
    Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum InboxRelease {
    #[default]
    Interval,
    NextWake,
}

fn deserialize_inbox_interval<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<u64, D::Error> {
    let value = String::deserialize(deserializer)?;
    crate::timeutil::parse_duration_ms(&value)
        .map_err(serde::de::Error::custom)
        .and_then(|ms| {
            if ms > 0 && ms != u64::MAX {
                Ok(ms)
            } else {
                Err(serde::de::Error::custom(
                    "inbox.interval must be positive and within the supported range",
                ))
            }
        })
}

fn serialize_inbox_interval<S: serde::Serializer>(
    value: &u64,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_str(&format!("{}s", value / 1_000))
}

fn deserialize_agent_options<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<BTreeMap<String, OptionValue>, D::Error> {
    let values = BTreeMap::<String, serde_json::Value>::deserialize(deserializer)?;
    values
        .into_iter()
        .map(|(key, value)| {
            let option = if key == "compact_at" {
                let tokens = value
                    .as_u64()
                    .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
                    .filter(|n| *n > 0)
                    .ok_or_else(|| {
                        serde::de::Error::custom("options.compact_at must be a positive integer")
                    })?;
                OptionValue::String(tokens.to_string())
            } else {
                serde_json::from_value(value).map_err(serde::de::Error::custom)?
            };
            Ok((key, option))
        })
        .collect()
}

impl AgentDefinition {
    pub fn runner_options(&self) -> BTreeMap<String, OptionValue> {
        let mut options = self.options.clone();
        options.remove("compact_at");
        options
    }
    pub fn compact_at(&self) -> Option<u64> {
        self.options.get("compact_at").and_then(|v| match v {
            OptionValue::String(tokens) => tokens.parse().ok(),
            _ => None,
        })
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AgentIsolation {
    ReadOnly,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SpawnParenting {
    Owned,
    Independent,
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct AgentLifecycle {
    pub activation: AgentActivation,
    pub placement: Placement,
    pub restart: RestartPolicy,
    #[serde(rename = "idle-restart")]
    pub idle_restart: Option<String>,
    pub auto_reap: bool,
    pub project_activity: bool,
    /// What starts a managed agent's first turn. An on-demand agent waits for
    /// mail; a proactive launch delivers the startup instruction once, then
    /// the agent keeps its own timer.
    #[serde(default)]
    pub start: AgentStart,
}

#[derive(
    Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum AgentStart {
    #[default]
    OnDemand,
    Proactive,
}

impl AgentStart {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OnDemand => "on-demand",
            Self::Proactive => "proactive",
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AgentActivation {
    Manual,
    Always,
    ProjectActive,
}

impl AgentActivation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Always => "always",
            Self::ProjectActive => "project-active",
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    Project,
    Machine,
    Network,
}

impl Placement {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Machine => "machine",
            Self::Network => "network",
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RestartPolicy {
    Never,
    OnFailure,
    Always,
}

impl RestartPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::OnFailure => "on-failure",
            Self::Always => "always",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct AgentWorkspace {
    pub kind: AgentWorkspaceKind,
    pub path: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentWorkspaceKind {
    Project,
    State,
    Path,
}

#[derive(Debug, Clone)]
pub struct AgentRecord {
    pub definition: AgentDefinition,
    pub prompt: String,
    /// the trusted checkout that defines a global agent, when the fleet's own tree does not.
    pub repository: Option<PathBuf>,
}

impl Sourced<AgentRecord> {
    /// a repository's agent keeps a repository's limits even when it runs for the whole fleet.
    pub(crate) fn authority_scope(&self) -> ConfigScope {
        match self.value.repository {
            Some(_) => ConfigScope::Project,
            None => self.scope,
        }
    }
}

#[derive(
    Debug, Clone, Deserialize, Serialize, PartialEq, Eq, utoipa::ToSchema, schemars::JsonSchema,
)]
pub struct WorkflowTrigger {
    #[serde(default)]
    pub interval_seconds: Option<u64>,
    #[serde(default)]
    pub schedule: Option<String>,
    pub scope: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct WorkflowDefinition {
    pub schema: u16,
    pub title: String,
    pub description: Option<String>,
    #[serde(default)]
    pub trigger: Option<WorkflowTrigger>,
    #[serde(default)]
    pub menu: WorkflowMenu,
    #[serde(default)]
    pub context: WorkflowContext,
    pub arguments: Option<serde_json::Value>,
    pub limits: WorkflowLimits,
    #[serde(default)]
    pub allowed_worker_selectors: Vec<WorkflowWorkerSelector>,
    #[serde(default)]
    pub host_calls: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, schemars::JsonSchema)]
pub struct WorkflowMenu {
    #[serde(default)]
    pub surfaces: Vec<String>,
    #[serde(default)]
    pub order: i32,
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct WorkflowContext {
    #[serde(default = "workflow_context_none")]
    pub session: String,
    #[serde(default = "workflow_context_none")]
    pub summary: String,
    #[serde(default)]
    pub recent_output_lines: usize,
    #[serde(default = "workflow_context_none")]
    pub composer_text: String,
}

fn workflow_context_none() -> String {
    "none".to_string()
}

impl Default for WorkflowContext {
    fn default() -> Self {
        Self {
            session: workflow_context_none(),
            summary: workflow_context_none(),
            recent_output_lines: 0,
            composer_text: workflow_context_none(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct WorkflowLimits {
    #[serde(default)]
    pub max_concurrent_agents: usize,
    #[serde(default)]
    pub max_total_agents: usize,
    pub timeout_seconds: u64,
    #[serde(default = "workflow_context_none")]
    pub exclusive: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, schemars::JsonSchema)]
pub struct WorkflowWorkerSelector {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub who: Vec<crate::launch_shorthand::LaunchSelector>,
    pub group: Option<String>,
    #[serde(rename = "profile", alias = "agent")]
    pub agent: Option<String>,
    pub permissions: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WorkflowRecord {
    pub definition: WorkflowDefinition,
    pub module: PathBuf,
    pub definition_revision: String,
    pub script_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct WorkflowCatalog {
    pub revision: String,
    pub workflows: Vec<WorkflowCatalogEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct WorkflowCatalogEntry {
    pub id: String,
    pub name: String,
    pub source: ConfigScope,
    pub title: String,
    pub description: Option<String>,
    pub menu_surfaces: Vec<String>,
    pub menu_order: i32,
    pub definition_revision: String,
    pub script_sha256: String,
    pub recent_output_lines: usize,
    pub composer_text: bool,
    pub arguments: Option<serde_json::Value>,
    #[serde(default)]
    pub trigger: Option<WorkflowTrigger>,
}

fn workflow_argument_schema_errors(arguments: &serde_json::Value) -> Vec<(String, String)> {
    let mut errors = Vec::new();
    let Some(schema) = arguments.as_object() else {
        return vec![(
            "/arguments".to_string(),
            "workflow arguments must be an object schema".to_string(),
        )];
    };
    for key in schema.keys() {
        if !matches!(
            key.as_str(),
            "type" | "properties" | "required" | "additionalProperties"
        ) {
            errors.push((
                format!("/arguments/{key}"),
                format!("unsupported workflow argument schema keyword `{key}`"),
            ));
        }
    }
    if schema.get("type").and_then(serde_json::Value::as_str) != Some("object") {
        errors.push((
            "/arguments/type".to_string(),
            "workflow arguments must use an object schema".to_string(),
        ));
    }
    if schema
        .get("additionalProperties")
        .and_then(serde_json::Value::as_bool)
        != Some(false)
    {
        errors.push((
            "/arguments/additionalProperties".to_string(),
            "workflow arguments must set additionalProperties to false".to_string(),
        ));
    }
    let properties = match schema.get("properties") {
        None => None,
        Some(value) => match value.as_object() {
            Some(properties) => Some(properties),
            None => {
                errors.push((
                    "/arguments/properties".to_string(),
                    "workflow argument properties must be an object".to_string(),
                ));
                None
            }
        },
    };
    if let Some(properties) = properties {
        for (name, property) in properties {
            if let Err(message) = validate_id(name) {
                errors.push((format!("/arguments/properties/{name}"), message));
            }
            let Some(property) = property.as_object() else {
                errors.push((
                    format!("/arguments/properties/{name}"),
                    "workflow argument property must be an object".to_string(),
                ));
                continue;
            };
            for key in property.keys() {
                if !matches!(key.as_str(), "type" | "title" | "description" | "enum") {
                    errors.push((
                        format!("/arguments/properties/{name}/{key}"),
                        format!("unsupported workflow argument property keyword `{key}`"),
                    ));
                }
            }
            if property.get("type").and_then(serde_json::Value::as_str) != Some("string") {
                errors.push((
                    format!("/arguments/properties/{name}/type"),
                    "workflow arguments accept string properties".to_string(),
                ));
            }
            if let Some(values) = property.get("enum") {
                let Some(values) = values.as_array() else {
                    errors.push((
                        format!("/arguments/properties/{name}/enum"),
                        "workflow argument enum must be an array of strings".to_string(),
                    ));
                    continue;
                };
                let mut seen = BTreeSet::new();
                for (index, value) in values.iter().enumerate() {
                    let Some(value) = value.as_str() else {
                        errors.push((
                            format!("/arguments/properties/{name}/enum/{index}"),
                            "workflow argument enum values must be strings".to_string(),
                        ));
                        continue;
                    };
                    if !seen.insert(value) {
                        errors.push((
                            format!("/arguments/properties/{name}/enum/{index}"),
                            format!(
                                "workflow argument enum value `{value}` appears more than once"
                            ),
                        ));
                    }
                }
            }
        }
    }
    if let Some(required) = schema.get("required") {
        let Some(required) = required.as_array() else {
            errors.push((
                "/arguments/required".to_string(),
                "required workflow arguments must be an array of property names".to_string(),
            ));
            return errors;
        };
        let mut seen = BTreeSet::new();
        for (index, name) in required.iter().enumerate() {
            let Some(name) = name.as_str() else {
                errors.push((
                    format!("/arguments/required/{index}"),
                    "required workflow argument names must be strings".to_string(),
                ));
                continue;
            };
            if !seen.insert(name) {
                errors.push((
                    format!("/arguments/required/{index}"),
                    format!("required workflow argument `{name}` appears more than once"),
                ));
            }
            if properties.is_none_or(|properties| !properties.contains_key(name)) {
                errors.push((
                    format!("/arguments/required/{index}"),
                    format!("required workflow argument `{name}` has no property schema"),
                ));
            }
        }
    }
    errors
}

pub(crate) fn validate_workflow_argument_values(
    arguments: Option<&serde_json::Value>,
    values: &BTreeMap<String, String>,
) -> Result<()> {
    let Some(arguments) = arguments else {
        if values.is_empty() {
            return Ok(());
        }
        bail!("workflow does not accept arguments");
    };
    let schema_errors = workflow_argument_schema_errors(arguments);
    if let Some((pointer, message)) = schema_errors.first() {
        bail!("invalid workflow argument schema at {pointer}: {message}");
    }
    let schema = arguments.as_object().expect("validated object schema");
    let properties = schema
        .get("properties")
        .and_then(serde_json::Value::as_object);
    for (name, value) in values {
        let Some(property) = properties.and_then(|properties| properties.get(name)) else {
            bail!("unknown workflow argument `{name}`");
        };
        if let Some(allowed) = property.get("enum").and_then(serde_json::Value::as_array)
            && !allowed
                .iter()
                .any(|candidate| candidate.as_str() == Some(value))
        {
            bail!("invalid value `{value}` for workflow argument `{name}`");
        }
    }
    if let Some(required) = schema.get("required").and_then(serde_json::Value::as_array) {
        for name in required.iter().filter_map(serde_json::Value::as_str) {
            if !values.contains_key(name) {
                bail!("missing required workflow argument `{name}`");
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct EngineExplainSources {
    base_path: PathBuf,
    base: serde_json::Value,
    overlays: BTreeMap<String, EngineOverlaySource>,
}

#[derive(Debug, Clone)]
struct EngineOverlaySource {
    path: PathBuf,
    replaces_subtree: bool,
}

fn engine_overlay_source<'a>(
    sources: &'a BTreeMap<String, EngineOverlaySource>,
    key: &str,
) -> Option<&'a EngineOverlaySource> {
    if let Some(source) = sources.get(key) {
        return Some(source);
    }
    let mut key = key;
    while let Some((parent, _)) = key.rsplit_once('/') {
        if let Some(source) = sources.get(parent)
            && source.replaces_subtree
        {
            return Some(source);
        }
        key = parent;
    }
    None
}

#[derive(Debug, Clone, Default)]
struct ExplainIndex {
    origins: BTreeMap<String, ConfigOrigin>,
    values: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone)]
pub struct EffectiveConfigSnapshot {
    pub revision: String,
    pub loaded_at_ms: u64,
    pub global_root: PathBuf,
    pub project_root: Option<PathBuf>,
    pub engine: Option<Sourced<EngineFile>>,
    pub providers: BTreeMap<String, Sourced<ProviderDefinition>>,
    pub runners: BTreeMap<String, Sourced<RunnerDefinition>>,
    pub permissions: BTreeMap<String, Sourced<PermissionSetDefinition>>,
    pub principals: BTreeMap<String, Sourced<PrincipalDefinition>>,
    pub agents: BTreeMap<String, Sourced<AgentRecord>>,
    pub effective_agents: BTreeMap<String, String>,
    pub workflows: BTreeMap<String, Sourced<WorkflowRecord>>,
    pub effective_workflows: BTreeMap<String, String>,
    pub(crate) plugins: BTreeMap<ConfigScope, Vec<crate::tree::Plugin>>,
    pub hooks: Vec<Sourced<tm_policy::hooks::Hook>>,
    engine_explain: Option<EngineExplainSources>,
    shadowed_runner_variants: BTreeMap<String, String>,
    explain_index: Arc<OnceLock<ExplainIndex>>,
    /// agent files that did not validate. the snapshot still loads so
    /// launches that do not use them proceed; launches that do fail with these.
    pub warnings: Vec<ConfigError>,
    /// qualified agent id -> errors for definitions that did not validate, including parse failures with no record.
    pub invalid_agents: BTreeMap<String, Vec<ConfigError>>,
}

impl EffectiveConfigSnapshot {
    pub(crate) fn local_machine_policy(&self) -> Option<MachinePolicy> {
        let engine = &self.engine.as_ref()?.value;
        let machine = crate::machine::Machine::load_or_init().ok()?;
        Some(engine.machine_policy(machine.id(), machine.label()))
    }

    pub(crate) fn machine_account_refusal(
        &self,
        provider: Option<&str>,
        account: Option<&str>,
    ) -> Option<String> {
        (!self
            .local_machine_policy()?
            .allows_account(provider, account))
        .then(|| {
            format!(
                "machine account policy refuses provider `{}` account `{}`",
                provider.unwrap_or("unrouted"),
                account.unwrap_or("unspecified"),
            )
        })
    }

    /// why this machine runs no agent runner: its machine policy is `excluded` (a CI or builder host). pinned launches are refused too; shell commands still run.
    pub(crate) fn machine_refuses_runners(&self) -> Option<String> {
        let engine = &self.engine.as_ref()?.value;
        let machine = crate::machine::Machine::load_or_init().ok()?;
        let label = machine.label();
        let policy = engine.machine_policy(machine.id(), label);
        excluded_machine_refusal(label, &policy)
    }

    pub(crate) fn machine_excludes_adapter(&self, adapter: &str) -> Option<String> {
        let placement = &self.engine.as_ref()?.value.placement;
        if placement.machine_runner_exclusions.is_empty() {
            return None;
        }
        let machine = crate::machine::Machine::load_or_init().ok()?;
        let label = machine.label();
        placement
            .machine_runner_exclusions
            .iter()
            .find(|rule| {
                rule.adapters
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case(adapter))
                    && rule.machines.iter().any(|name| {
                        name.eq_ignore_ascii_case(machine.id()) || name.eq_ignore_ascii_case(label)
                    })
            })
            .map(|rule| format!("`{adapter}` never runs on {label}: {}", rule.reason))
    }

    /// whether the runner brings its own credential, so its quota failures belong to the runner rather than the harness's active account.
    pub fn runner_brings_credential(&self, runner_id: &str) -> bool {
        self.runners.get(runner_id).is_some_and(|runner| {
            !runner.value.required_environment.is_empty()
                || runner
                    .value
                    .provider
                    .as_deref()
                    .and_then(|provider| self.providers.get(provider))
                    .is_some_and(|provider| !provider.value.required_environment.is_empty())
        })
    }

    pub fn public_runner_catalog(&self) -> PublicRunnerCatalog {
        let machine_refusal = self.machine_refuses_runners();
        let mut runners: Vec<PublicRunner> = self
            .runners
            .values()
            .map(|runner| {
                let account_provider = runner
                    .value
                    .provider
                    .as_deref()
                    .and_then(|provider| self.providers.get(provider))
                    .and_then(|provider| provider.value.account_provider.as_deref())
                    .or(runner.value.account_provider.as_deref());
                let unavailable_reason = runner
                    .value
                    .required_environment
                    .iter()
                    .find_map(|key| {
                        let value =
                            runner.value.environment.get(key).and_then(|value| {
                                crate::commands::resume::resolve_env_value(value)
                            });
                        value
                            .is_none_or(|value| value.trim().is_empty())
                            .then(|| format!("required environment `{key}` is unavailable"))
                    })
                    .or_else(|| {
                        let provider = self.providers.get(runner.value.provider.as_deref()?)?;
                        provider.value.required_environment.iter().find_map(|key| {
                            let value = provider.value.environment.get(key).and_then(|value| {
                                crate::commands::resume::resolve_env_value(value)
                            });
                            value.is_none_or(|value| value.trim().is_empty()).then(|| {
                                format!(
                                    "provider route `{}` requires environment `{key}`",
                                    provider.id
                                )
                            })
                        })
                    })
                    .or_else(|| machine_refusal.clone())
                    .or_else(|| self.machine_excludes_adapter(&runner.value.adapter))
                    .or_else(|| self.machine_account_refusal(account_provider, None));
                let provider = account_provider.and_then(|provider| {
                    self.engine
                        .as_ref()?
                        .value
                        .accounts
                        .providers
                        .get(provider)
                        .map(|settings| (provider, settings))
                });
                let account_ids = provider
                    .map(|(provider, settings)| {
                        settings
                            .accounts
                            .keys()
                            .filter(|name| {
                                self.machine_account_refusal(Some(provider), Some(name.as_str()))
                                    .is_none()
                            })
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                let active_account = account_provider
                    .and_then(|provider| crate::accounts::AccountProvider::parse(provider).ok())
                    .and_then(|provider| {
                        crate::accounts::AccountConfiguration::active_account_name(self, &provider)
                            .ok()
                            .flatten()
                    });
                PublicRunner {
                    id: runner.id.clone(),
                    source: PublicRunnerSource::Global,
                    adapter: runner.value.adapter.clone(),
                    execution: runner.value.execution.clone(),
                    provider: runner.value.provider.clone(),
                    mode: runner.value.mode,
                    capture_provider_raw: runner.value.capture_provider_raw,
                    sidecars: runner.value.sidecars,
                    options: runner.value.options.clone(),
                    defaults: runner.value.defaults.clone(),
                    available: unavailable_reason.is_none(),
                    unavailable_reason,
                    agent_refusal: None,
                    account_provider: account_provider.map(str::to_string),
                    account_ids,
                    active_account,
                    default_account: provider
                        .and_then(|(_, settings)| settings.default_account.clone()),
                    presentation: runner.value.resolved_presentation(),
                    compaction: runner.value.compaction.clone(),
                    compact_at: runner.value.compact_at,
                }
            })
            .collect();
        PresentationSettings::order_by(&self.presentation().runners, &mut runners, |runner| {
            runner.id.as_str()
        });
        PublicRunnerCatalog {
            revision: self.revision.clone(),
            runners,
        }
    }

    pub fn presentation(&self) -> PresentationSettings {
        self.engine
            .as_ref()
            .map(|engine| engine.value.presentation.clone())
            .unwrap_or_default()
    }

    pub fn runner_group(&self, id: &str) -> Option<&RunnerGroup> {
        self.engine.as_ref()?.value.runner_groups.get(id)
    }

    pub(crate) fn group_has_selectors(&self, id: &str) -> bool {
        use crate::launch_shorthand::{LaunchChoice, LaunchSelector};
        self.runner_group(id).is_some_and(|group| {
            group.ordered
                || group.runners.iter().any(|member| {
                    member.starts_with("model:")
                        || member.parse::<LaunchSelector>().is_ok_and(|selector| {
                            matches!(
                                selector.resolve(self),
                                Ok(LaunchChoice::Group(_) | LaunchChoice::Agent(_))
                            )
                        })
                })
        })
    }

    pub fn public_runner_groups(&self) -> Vec<PublicRunnerGroup> {
        let Some(engine) = self.engine.as_ref() else {
            return Vec::new();
        };
        let sizes = &engine.value.presentation.groups;
        let mut groups = engine
            .value
            .runner_groups
            .iter()
            .map(|(id, group)| PublicRunnerGroup {
                id: id.clone(),
                runners: group.runners.clone(),
                models: (sizes.is_empty() || sizes.contains(id))
                    .then(|| self.public_group_models(id)),
            })
            .collect::<Vec<_>>();
        PresentationSettings::order_by(sizes, &mut groups, |group| group.id.as_str());
        groups
    }

    fn public_group_models(&self, group: &str) -> Vec<PublicGroupModel> {
        let Ok(selector) = format!("group:{group}").parse() else {
            return Vec::new();
        };
        let mut seen = BTreeSet::new();
        let mut models = Vec::new();
        let _ = self.collect_configured_runners(
            &selector,
            None,
            &mut BTreeSet::new(),
            &mut |spec, agent| {
                let Ok((runner, overrides)) = crate::launch_plan::configured_runner(self, spec)
                else {
                    return;
                };
                let model = agent
                    .and_then(|agent| agent.value.definition.options.get("model"))
                    .or_else(|| overrides.get("model"))
                    .or_else(|| runner.value.defaults.get("model"));
                let Some(OptionValue::String(id)) = model else {
                    return;
                };
                if seen.insert(id.clone()) {
                    let label = runner.value.options.get("model").and_then(|schema| {
                        schema.values.iter().find_map(|choice| {
                            (Some(&choice.value) == model).then(|| choice.label.clone())
                        })
                    });
                    models.push(PublicGroupModel {
                        id: id.clone(),
                        label: label.unwrap_or_else(|| id.clone()),
                    });
                }
            },
        );
        models
    }

    fn explain_index(&self) -> &ExplainIndex {
        self.explain_index
            .get_or_init(|| ExplainIndex::from_snapshot(self))
    }

    pub fn explain(&self, path: &str) -> Option<ConfigExplanation> {
        let index = self.explain_index();
        let normalized = normalize_effective_path(path);
        let origin = index.origins.get(&normalized)?.clone();
        let mut value = index.values.get(&normalized)?.clone();
        if normalized
            .split('/')
            .any(|segment| matches!(segment, "environment" | "peer_environment"))
        {
            value = serde_json::Value::String("<redacted>".to_string());
        }
        let mut origins = Vec::new();
        if normalized.ends_with("/permissions")
            && let Some(reference) = value.as_str()
            && let Some(scope) = origin.scope.definition_scope()
            && let Some(permission_id) = resolve_definition_ref(reference, scope, &self.permissions)
            && let Some(permission) = self.permissions.get(&permission_id)
        {
            if let Some(base_id) = permission.value.extends.as_deref()
                && let Some(base_origin) = index.origins.get(&format!("permissions/{base_id}"))
            {
                origins.push(base_origin.clone());
            }
            if let Some(permission_origin) =
                index.origins.get(&format!("permissions/{permission_id}"))
            {
                origins.push(permission_origin.clone());
            }
        }
        if let Some(agent_path) = normalized.strip_prefix("agents/")
            && let Some((agent_id, field_path)) = agent_path.split_once('/')
            && let Some(qualified) = self.effective_agents.get(agent_id)
        {
            if let Some(option_id) = field_path.strip_prefix("options/")
                && !option_id.contains('/')
                && let Some(agent) = self.agents.get(qualified)
                && let Ok(runner_ids) = self.runner_ids_for_agent(&agent.value.definition)
            {
                for runner_id in runner_ids {
                    if let Some(default_origin) = index
                        .origins
                        .get(&format!("runners/{runner_id}/defaults/{option_id}"))
                    {
                        origins.push(default_origin.clone());
                    }
                }
            }
            if qualified.starts_with("project:")
                && self.agents.contains_key(&format!("global:{agent_id}"))
                && let Some(global_origin) = index
                    .origins
                    .get(&format!("agents/global:{agent_id}/{field_path}"))
            {
                origins.push(global_origin.clone());
            }
        }
        if normalized == "engine" || normalized.starts_with("engine/") {
            let base_key = normalized.replacen("engine", "engine:base", 1);
            let base = index.origins.get(&base_key);
            if let Some(base) = base
                && base.path != origin.path
            {
                origins.push(base.clone());
            }
            let original = origin.operation == OriginOperation::Define;
            if original {
                origins.push(origin.clone());
            }
            let child_start = format!("{normalized}/");
            let child_end = format!("{normalized}0");
            let contributing = index
                .origins
                .range(child_start..child_end)
                .map(|(_, child)| &child.path)
                .filter(|path| **path != origin.path && base.is_none_or(|base| base.path != **path))
                .collect::<BTreeSet<_>>();
            for path in contributing {
                origins.push(ConfigOrigin {
                    scope: ConfigScope::Global.into(),
                    path: path.clone(),
                    pointer: origin.pointer.clone(),
                    operation: OriginOperation::Replace,
                });
            }
            if !original {
                origins.push(origin);
            }
        } else {
            origins.push(origin);
        }
        if let Some(runner_path) = normalized.strip_prefix("runners/") {
            let runner_id = runner_path.split('/').next().unwrap_or(runner_path);
            if let Some(shadow_origin) = index.origins.get(&format!("runners/{runner_id}/shadowed"))
            {
                origins.push(shadow_origin.clone());
            }
        }
        origins.dedup();
        Some(ConfigExplanation {
            path: normalized,
            value,
            revision: self.revision.clone(),
            origins,
        })
    }

    pub fn permission_set(&self, reference: &str) -> Option<&Sourced<PermissionSetDefinition>> {
        self.permissions.get(reference)
    }

    pub fn resolve_permission_set(
        &self,
        reference: &str,
        scope: ConfigScope,
    ) -> Option<&Sourced<PermissionSetDefinition>> {
        let id = resolve_definition_ref(reference, scope, &self.permissions)?;
        self.permissions.get(&id)
    }

    pub(crate) fn default_launch_permissions(&self) -> Option<&str> {
        let reference = self
            .engine
            .as_ref()?
            .value
            .authorization
            .default_permissions
            .as_deref()?;
        let permission = self.resolve_permission_set(reference, ConfigScope::Global)?;
        (permission.scope == ConfigScope::Global).then_some(permission.qualified_id.as_str())
    }

    pub(crate) fn legacy_inbox_profile(
        &self,
    ) -> Option<(&Sourced<AgentRecord>, &LegacyInboxProfile)> {
        let settings = self.engine.as_ref()?.value.legacy_inbox_profile.as_ref()?;
        let profile = self.agents.get(&settings.profile)?;
        (profile.scope == ConfigScope::Global).then_some((profile, settings))
    }

    pub fn resolve_agent(&self, reference: &str) -> Option<&Sourced<AgentRecord>> {
        let reference = reference.trim();
        if reference.starts_with("global:") || reference.starts_with("project:") {
            return self.agents.get(reference);
        }
        self.effective_agents
            .get(reference)
            .and_then(|qualified| self.agents.get(qualified))
    }

    pub(crate) fn parent_profile_id(&self, agent: &Sourced<AgentRecord>) -> Option<String> {
        resolve_agent_ref(
            agent.value.definition.parent.as_deref()?,
            agent.scope,
            &self.agents,
            &self.effective_agents,
            &self.invalid_agents,
        )
    }

    /// errors for the selected definition, including failed parses with no record.
    /// project definitions shadow global definitions even when invalid; an
    /// explicit qualifier selects only that scope's errors.
    pub fn invalid_agent_errors(&self, reference: &str) -> Option<&Vec<ConfigError>> {
        let reference = reference.trim();
        if reference.starts_with("global:") || reference.starts_with("project:") {
            return self.invalid_agents.get(reference);
        }
        let project = format!("project:{reference}");
        if self.agents.contains_key(&project) || self.invalid_agents.contains_key(&project) {
            return self.invalid_agents.get(&project);
        }
        self.invalid_agents.get(&format!("global:{reference}"))
    }

    pub fn ensure_agent_usable(&self, reference: &str) -> anyhow::Result<()> {
        if let Some(errors) = self.invalid_agent_errors(reference) {
            anyhow::bail!(
                "configuration is invalid:\n{}",
                errors
                    .iter()
                    .map(|error| format!(
                        "{}{}: {}",
                        error.path.display(),
                        error.pointer,
                        error.message
                    ))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
        Ok(())
    }

    pub fn effective_agent_records(&self) -> impl Iterator<Item = &Sourced<AgentRecord>> {
        self.effective_agents
            .values()
            .filter_map(|qualified| self.agents.get(qualified))
    }

    pub fn resolve_workflow(&self, reference: &str) -> Option<&Sourced<WorkflowRecord>> {
        let reference = reference.trim();
        if reference.starts_with("global:") || reference.starts_with("project:") {
            return self.workflows.get(reference);
        }
        self.effective_workflows
            .get(reference)
            .and_then(|qualified| self.workflows.get(qualified))
    }

    pub fn effective_workflow_records(&self) -> impl Iterator<Item = &Sourced<WorkflowRecord>> {
        self.effective_workflows
            .values()
            .filter_map(|qualified| self.workflows.get(qualified))
    }

    pub fn workflow_catalog(&self) -> WorkflowCatalog {
        let mut workflows = self
            .effective_workflow_records()
            .map(|workflow| WorkflowCatalogEntry {
                id: workflow.qualified_id.clone(),
                name: workflow.id.clone(),
                source: workflow.scope,
                title: workflow.value.definition.title.clone(),
                description: workflow.value.definition.description.clone(),
                menu_surfaces: workflow.value.definition.menu.surfaces.clone(),
                menu_order: workflow.value.definition.menu.order,
                definition_revision: workflow.value.definition_revision.clone(),
                script_sha256: workflow.value.script_sha256.clone(),
                recent_output_lines: workflow.value.definition.context.recent_output_lines,
                composer_text: workflow.value.definition.context.composer_text == "optional",
                arguments: workflow.value.definition.arguments.clone(),
                trigger: workflow.value.definition.trigger.clone(),
            })
            .collect::<Vec<_>>();
        workflows.sort_by(|left, right| {
            left.menu_order
                .cmp(&right.menu_order)
                .then_with(|| left.title.cmp(&right.title))
                .then_with(|| left.name.cmp(&right.name))
        });
        WorkflowCatalog {
            revision: self.revision.clone(),
            workflows,
        }
    }

    pub fn runner_ids_for_agent(
        &self,
        agent: &AgentDefinition,
    ) -> std::result::Result<Vec<String>, String> {
        let candidates = agent
            .who
            .iter()
            .cloned()
            .chain(
                agent
                    .runner
                    .iter()
                    .chain(&agent.runners)
                    .filter_map(|runner| runner.parse().ok()),
            )
            .chain(
                agent
                    .group
                    .iter()
                    .filter_map(|group| format!("group:{group}").parse().ok()),
            );
        let mut visited = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut runners = Vec::new();
        for selector in candidates {
            self.collect_configured_runners(&selector, None, &mut visited, &mut |runner, _| {
                let runner = runner.to_string();
                if seen.insert(runner.clone()) {
                    runners.push(runner);
                }
            })?;
        }
        Ok(runners)
    }

    fn collect_configured_runners(
        &self,
        selector: &crate::launch_shorthand::LaunchSelector,
        owner: Option<&Sourced<AgentRecord>>,
        visited: &mut BTreeSet<(String, Option<String>)>,
        visit: &mut impl FnMut(&str, Option<&Sourced<AgentRecord>>),
    ) -> std::result::Result<(), String> {
        use crate::launch_shorthand::{LaunchChoice, LaunchSelector};
        if !visited.insert((
            selector.to_string(),
            owner.map(|agent| agent.qualified_id.clone()),
        )) {
            return Ok(());
        }
        match selector.resolve(self).map_err(|error| error.to_string())? {
            LaunchChoice::Runner(runner) => visit(runner, owner),
            LaunchChoice::Group(group) => {
                let definition = self
                    .runner_group(group)
                    .ok_or_else(|| format!("unknown runner group `{group}`"))?;
                for entry in &definition.runners {
                    let entry = entry
                        .parse::<LaunchSelector>()
                        .map_err(|error| error.to_string())?;
                    self.collect_configured_runners(&entry, owner, visited, visit)?;
                }
            }
            LaunchChoice::Agent(reference) => {
                let agent = self
                    .resolve_agent(reference)
                    .ok_or_else(|| format!("unknown profile `{reference}`"))?;
                let definition = &agent.value.definition;
                let owner = owner.or(Some(agent));
                for entry in &definition.who {
                    self.collect_configured_runners(entry, owner, visited, visit)?;
                }
                for entry in definition.runner.iter().chain(&definition.runners) {
                    let entry = entry
                        .parse::<LaunchSelector>()
                        .map_err(|error| error.to_string())?;
                    self.collect_configured_runners(&entry, owner, visited, visit)?;
                }
                if let Some(group) = &definition.group {
                    let entry = format!("group:{group}")
                        .parse::<LaunchSelector>()
                        .map_err(|error| error.to_string())?;
                    self.collect_configured_runners(&entry, owner, visited, visit)?;
                }
            }
        }
        Ok(())
    }

    /// the runners an agent launches on before any fallback group, and whether
    /// they are tried in order rather than drawn.
    pub fn preferred_runners_for_agent(
        &self,
        agent: &AgentDefinition,
    ) -> std::result::Result<(Vec<String>, bool), String> {
        if !agent.who.is_empty()
            || agent
                .group
                .as_deref()
                .is_some_and(|group| self.group_has_selectors(group))
        {
            return Ok((self.runner_ids_for_agent(agent)?, true));
        }
        if agent.runner.is_none()
            && agent.runners.is_empty()
            && let Some(group) = &agent.group
        {
            return self
                .runner_group(group)
                .map(|group| (group.runners.clone(), false))
                .ok_or_else(|| format!("unknown runner group `{group}`"));
        }
        Ok((
            agent.runner.iter().chain(&agent.runners).cloned().collect(),
            true,
        ))
    }

    pub fn principal_by_identity(
        &self,
        kind: PrincipalKind,
        subject: Option<&str>,
    ) -> Option<&Sourced<PrincipalDefinition>> {
        self.principals.values().find(|principal| {
            principal.value.kind == kind
                && match kind {
                    PrincipalKind::LocalCli => subject.is_none(),
                    PrincipalKind::HumanDevice | PrincipalKind::Service => {
                        principal.value.subject.as_deref() == subject
                    }
                }
        })
    }

    /// route identity includes the owning machine, so an empty identity is refused rather than hashed as "".
    pub fn provider_capability_catalog(
        &self,
        machine_id: &str,
    ) -> Result<ProviderCapabilityCatalog> {
        if machine_id.trim().is_empty() {
            bail!("machine identity is required to construct provider capability routes");
        }
        Ok(provider_capability_catalog(self, machine_id))
    }

    /// resolve one exact configured route into the receipt written with a new session; never searches or falls back.
    pub fn launch_receipt(&self, request: LaunchReceiptRequest<'_>) -> Result<LaunchReceipt> {
        let LaunchReceiptRequest {
            machine_id,
            project_id,
            runner_id,
            options,
            account,
            permission_set,
            mode,
            resolved_at_ms,
        } = request;
        let catalog = self.provider_capability_catalog(machine_id)?;
        let route = self
            .runners
            .get(runner_id)
            .with_context(|| format!("configured launch route `{runner_id}` is missing"))?;
        let selected_harness = route.value.resolve_harness(options)?;
        let entry = catalog
            .entries
            .iter()
            .find(|entry| entry.runner_ids.iter().any(|id| id == runner_id))
            .with_context(|| {
                format!(
                    "configured launch route `{runner_id}` is absent from the capability catalog"
                )
            })?;
        let harness = crate::harness::Harness::parse(&selected_harness.adapter)
            .unwrap_or(crate::harness::Harness::Other);
        let descriptor = harness_descriptor(harness);
        let string_option = |key: &str| {
            options.get(key).and_then(|value| match value {
                OptionValue::String(value) if !value.trim().is_empty() => Some(value.clone()),
                _ => None,
            })
        };
        let model = string_option("model");
        let effort = string_option("effort");
        let reasoning = string_option("reasoning").or_else(|| effort.clone());
        let mut support_snapshot = BTreeMap::new();
        for (operation, support) in [
            ("steer", support_of(&descriptor.input.steer)),
            ("interrupt", support_of(&descriptor.input.interrupt)),
            ("resume", support_of(&descriptor.history.resume)),
            ("fork", support_of(&descriptor.history.fork)),
            ("rewind", support_of(&descriptor.history.rewind)),
            ("checkpoints", support_of(&descriptor.history.checkpoints)),
            ("attachments", descriptor.attachments.support),
            ("sandbox", descriptor.sandbox.support),
            ("mcp", descriptor.mcp.support),
        ] {
            support_snapshot.insert(operation.to_string(), support);
        }
        Ok(LaunchReceipt {
            launch_parent: None,
            holder: None,
            schema: 1,
            route_id: stable_route_id_for_harness(machine_id, route, &selected_harness.adapter),
            machine_id: machine_id.to_string(),
            project_id: project_id.map(str::to_string),
            catalog_revision: self.revision.clone(),
            capability_revision: catalog.revision,
            harness_descriptor_revision: descriptor.revision.clone(),
            provider_id: entry.provider_id.clone(),
            runner_id: runner_id.to_string(),
            harness: selected_harness.adapter,
            transport_kind: match route.value.execution {
                RunnerExecution::Embedded { .. } => ACP_TRANSPORT.to_owned(),
                RunnerExecution::Process => descriptor.transport.kind.clone(),
            },
            account_ref: account.and_then(|account| {
                account.name.clone().or_else(|| {
                    (!account.requested.trim().is_empty()).then(|| account.requested.clone())
                })
            }),
            permission_set: permission_set.map(str::to_string),
            model_permission_floor: None,
            model,
            effort,
            reasoning,
            compaction: route.value.compaction.clone(),
            compact_at: route
                .value
                .compact_at
                .or_else(|| route.value.compaction.as_ref().map(|c| c.compact_at)),
            mode: mode.as_str().to_string(),
            sandbox: descriptor.sandbox.default.clone(),
            mcp_policy: Some("descriptor".to_string()),
            attachment_policy: descriptor.attachments.transport.clone(),
            support_snapshot,
            descriptor_hash: descriptor.revision,
            resolved_at_ms,
            usage: None,
            cost_usd: None,
            budget: None,
            runner_group: None,
            lane_task: None,
            task_id: None,
            selection: None,
            contributor_repo: None,
            effort_is_explicit: None,
        })
    }
}

fn support_of(fact: &Option<CapabilityFact>) -> CapabilitySupport {
    fact.as_ref()
        .map(|fact| fact.support)
        .unwrap_or(CapabilitySupport::Unknown)
}

fn fact(support: CapabilitySupport, boundary: &str, reason: Option<&str>) -> CapabilityFact {
    CapabilityFact {
        support,
        boundary: (!boundary.is_empty()).then(|| boundary.to_string()),
        reason: reason.map(str::to_string),
        requires: Vec::new(),
    }
}

fn harness_descriptor(harness: crate::harness::Harness) -> HarnessCapabilityDescriptor {
    let known = harness != crate::harness::Harness::Other;
    let native_activity = crate::activity::source_for(harness).as_str() == "native";
    let interactive = matches!(
        harness,
        crate::harness::Harness::Claude
            | crate::harness::Harness::Codex
            | crate::harness::Harness::OpenCode
            | crate::harness::Harness::Pi
            | crate::harness::Harness::Grok
            | crate::harness::Harness::Agy
            | crate::harness::Harness::Muse
    );
    let primary = if !known {
        CapabilitySupport::Unknown
    } else if native_activity {
        CapabilitySupport::Native
    } else {
        CapabilitySupport::BestEffort
    };
    let fallback = if native_activity {
        Vec::new()
    } else if interactive {
        vec![CapabilityFallback {
            operation: "steer".to_string(),
            replacement: "queue_next_turn".to_string(),
            user_visible: true,
        }]
    } else {
        Vec::new()
    };
    let degraded_state = if !known {
        "unavailable"
    } else if native_activity {
        "none"
    } else {
        "partial"
    };
    let lost = if native_activity {
        Vec::new()
    } else if known {
        vec!["steer".to_string(), "answers".to_string()]
    } else {
        vec!["runtime_contract".to_string()]
    };
    let degraded = CapabilityDegraded {
        state: degraded_state.to_string(),
        lost,
        fallbacks: fallback,
        ui_policy: if known {
            "allow_best_effort"
        } else {
            "disable_with_reason"
        }
        .to_string(),
        raw_evidence_preserved: true,
    };
    let transport = CapabilityTransport {
        kind: if native_activity {
            "native_stdio"
        } else {
            "pty"
        }
        .to_string(),
        control_plane: Some(if interactive { "pty_control" } else { "none" }.to_string()),
        activity_source: harness.activity_source().to_string(),
        long_lived: true,
        same_process_resume: matches!(harness, crate::harness::Harness::Fx),
    };
    let permissions = CapabilityPermissions {
        approval_requests: Some(fact(primary, "turn", None)),
        user_questions: Some(fact(primary, "turn", None)),
        modes: Vec::new(),
        mode_change: Some("next_turn".to_string()),
    };
    let sandbox = CapabilitySandbox {
        support: if known {
            CapabilitySupport::Native
        } else {
            CapabilitySupport::Unknown
        },
        boundary: Some("launch".to_string()),
        reason: None,
        requires: Vec::new(),
        modes: Vec::new(),
        default: None,
        change: Some("launch_only".to_string()),
    };
    let attachments = CapabilityAttachments {
        support: if known {
            CapabilitySupport::BestEffort
        } else {
            CapabilitySupport::Unknown
        },
        boundary: Some("prompt".to_string()),
        reason: None,
        requires: Vec::new(),
        kinds: vec!["file".to_string(), "image".to_string()],
        image_input: Some("route_dependent".to_string()),
        max_bytes: None,
        max_files: None,
        transport: Some("owner_local".to_string()),
    };
    let input = CapabilityInput {
        prompt: Some(fact(primary, "turn", None)),
        queue: Some(fact(primary, "turn_boundary", None)),
        steer: Some(fact(primary, "turn", None)),
        interrupt: Some(fact(primary, "provider_boundary", None)),
        answers: Some(fact(primary, "question", None)),
        commands: Some(fact(primary, "control", None)),
        terminal_input: Some(fact(primary, "pty", None)),
    };
    let history = CapabilityHistory {
        resume: Some(fact(
            if matches!(
                harness,
                crate::harness::Harness::Claude
                    | crate::harness::Harness::Codex
                    | crate::harness::Harness::OpenCode
                    | crate::harness::Harness::Grok
                    | crate::harness::Harness::Muse
            ) {
                CapabilitySupport::Native
            } else if known {
                CapabilitySupport::Emulated
            } else {
                CapabilitySupport::Unknown
            },
            "harness_session_id",
            None,
        )),
        fork: Some(fact(
            if known {
                CapabilitySupport::Emulated
            } else {
                CapabilitySupport::Unknown
            },
            "new_session",
            None,
        )),
        rewind: Some(fact(CapabilitySupport::Unsupported, "", None)),
        checkpoints: Some(fact(CapabilitySupport::Unsupported, "", None)),
    };
    let transcript = CapabilityTranscript {
        event_fidelity: if native_activity {
            "structured"
        } else {
            "pty_derived"
        }
        .to_string(),
        tool_calls: if native_activity {
            "structured"
        } else {
            "bounded_preview"
        }
        .to_string(),
        tool_results: if native_activity {
            "structured"
        } else {
            "bounded_preview"
        }
        .to_string(),
        reasoning: if native_activity {
            "metadata_only"
        } else {
            "unknown"
        }
        .to_string(),
        usage: if native_activity {
            "structured"
        } else {
            "unknown"
        }
        .to_string(),
        raw_evidence: "owner_local".to_string(),
    };
    let value = HarnessCapabilityDescriptor {
        harness: harness.as_str().to_string(),
        version: 1,
        revision: String::new(),
        launch_schema: "configured_runner_options".to_string(),
        streaming: fact(primary, "turn", None),
        transport,
        permissions,
        sandbox,
        mcp: fact(
            if known {
                CapabilitySupport::BestEffort
            } else {
                CapabilitySupport::Unknown
            },
            "owner_local",
            None,
        ),
        attachments,
        input,
        history,
        transcript,
        degraded,
    };
    let mut value = value;
    value.revision = descriptor_revision(&value);
    value
}

fn descriptor_revision(descriptor: &HarnessCapabilityDescriptor) -> String {
    let mut descriptor = descriptor.clone();
    descriptor.revision.clear();
    let bytes = serde_json::to_vec(&descriptor).expect("capability descriptor is serializable");
    format!("harness-v1-{}", crate::crypto::sha256_hex(bytes))
}

fn stable_route_id(machine_id: &str, runner: &Sourced<RunnerDefinition>) -> String {
    stable_route_id_for_harness(machine_id, runner, &runner.value.adapter)
}

fn stable_route_id_for_harness(
    machine_id: &str,
    runner: &Sourced<RunnerDefinition>,
    harness: &str,
) -> String {
    // Presentation labels/icons and availability are intentionally excluded so
    // copy edits do not make an existing configured route look like a new one.
    let identity = serde_json::json!({
        "machine_id": machine_id,
        "harness": harness,
        "provider": runner.value.provider.clone(),
        "account_provider": runner.value.account_provider.clone(),
        "runner": runner.id.clone(),
        "execution": runner.value.execution.clone(),
        "mode": runner.value.mode,
        "capture_provider_raw": runner.value.capture_provider_raw,
        "options": runner.value.options.clone(),
        "defaults": runner.value.defaults.clone(),
        "compaction": runner.value.compaction.clone(),
        "compact_at": runner.value.compact_at,
    });
    format!(
        "route-{}",
        crate::crypto::sha256_hex(serde_json::to_vec(&identity).unwrap())
    )
}

fn configured_models(runner: &RunnerDefinition) -> Option<CapabilityModels> {
    let schema = runner.options.get("model")?;
    let (entries, accepts_unknown_id) = match schema.kind {
        RunnerOptionKind::Enum => (
            schema
                .values
                .iter()
                .filter_map(|choice| match &choice.value {
                    OptionValue::String(value) => Some(CapabilityModel {
                        id: value.clone(),
                        label: choice.label.clone(),
                        context_window: None,
                        reasoning: configured_reasoning(runner, value),
                        compatible_options: choice.compatible_with.clone(),
                    }),
                    OptionValue::Boolean(_) => None,
                })
                .collect(),
            false,
        ),
        RunnerOptionKind::String => (Vec::new(), true),
        RunnerOptionKind::Boolean => (Vec::new(), false),
    };
    Some(CapabilityModels {
        discovery: "runner_configured".to_string(),
        entries,
        accepts_unknown_id,
        refresh: "config_revision".to_string(),
    })
}

fn configured_reasoning(runner: &RunnerDefinition, model: &str) -> Option<CapabilityReasoning> {
    let (name, schema) = ["effort", "reasoning"]
        .into_iter()
        .find_map(|name| runner.options.get(name).map(|schema| (name, schema)))?;
    let levels = schema
        .values
        .iter()
        .filter(|choice| {
            let selected = BTreeMap::from([
                ("model".to_string(), OptionValue::String(model.to_string())),
                (name.to_string(), choice.value.clone()),
            ]);
            option_compatibility_errors(&runner.options, &selected).is_empty()
        })
        .filter_map(|choice| match &choice.value {
            OptionValue::String(value) => Some(value.clone()),
            OptionValue::Boolean(_) => None,
        })
        .collect::<Vec<_>>();
    Some(CapabilityReasoning {
        support: if schema.kind == RunnerOptionKind::String {
            CapabilitySupport::Unknown
        } else {
            CapabilitySupport::Native
        },
        levels,
        default: runner.defaults.get(name).and_then(|value| match value {
            OptionValue::String(value) => Some(value.clone()),
            OptionValue::Boolean(_) => None,
        }),
        per_model: true,
        live_update: "next_turn".to_string(),
    })
}

fn provider_capability_catalog(
    snapshot: &EffectiveConfigSnapshot,
    machine_id: &str,
) -> ProviderCapabilityCatalog {
    let mut descriptors = BTreeMap::new();
    let mut entries = Vec::new();
    let public = snapshot.public_runner_catalog();
    // every emitted entry is one concrete configured route; `create_session: false` recipes stay valid exact targets for groups, resume and server-side launches.
    for runner in snapshot.runners.values() {
        let harness = crate::harness::Harness::parse(&runner.value.adapter)
            .unwrap_or(crate::harness::Harness::Other);
        let descriptor = descriptors
            .entry(harness.as_str().to_string())
            .or_insert_with(|| harness_descriptor(harness))
            .clone();
        for adapter in runner.value.adapters() {
            let harness =
                crate::harness::Harness::parse(adapter).unwrap_or(crate::harness::Harness::Other);
            descriptors
                .entry(harness.as_str().to_string())
                .or_insert_with(|| harness_descriptor(harness));
        }
        let public_runner = public
            .runners
            .iter()
            .find(|candidate| candidate.id == runner.id);
        let provider_id = runner
            .value
            .resolved_presentation()
            .provider
            .unwrap_or_else(|| runner.value.adapter.clone());
        let route_id = stable_route_id(machine_id, runner);
        let available = public_runner.is_none_or(|runner| runner.available);
        let availability_reason =
            public_runner.and_then(|runner| runner.unavailable_reason.clone());
        let account_provider = public_runner.and_then(|runner| runner.account_provider.clone());
        let mut permissions = descriptor.permissions.clone();
        permissions.modes.push(CapabilityMode {
            id: runner.value.mode.as_str().to_string(),
            label: runner.value.mode.as_str().to_string(),
            approval_policy: None,
            sandbox_ref: None,
        });
        entries.push(ProviderCapabilityEntry {
            provider_id: provider_id.clone(),
            label: runner.value.presentation.label.clone(),
            adapter: runner.value.adapter.clone(),
            route_id,
            runner_ids: vec![runner.id.clone()],
            harnesses: runner
                .value
                .adapters()
                .into_iter()
                .map(str::to_string)
                .collect(),
            descriptor_source: "configured_overlay".to_string(),
            descriptor_version: descriptor.version,
            descriptor_revision: descriptor.revision.clone(),
            launch_schema: descriptor.launch_schema.clone(),
            streaming: descriptor.streaming.clone(),
            available,
            availability_reason,
            observed_at_ms: None,
            probe: CapabilityProbe {
                state: "not_run".to_string(),
                revision: Some(snapshot.revision.clone()),
                expires_at_ms: None,
            },
            transport: descriptor.transport.clone(),
            models: configured_models(&runner.value),
            auth: CapabilityAuth {
                owner: if account_provider.is_some() {
                    "account"
                } else {
                    "machine"
                }
                .to_string(),
                account_provider,
                credential_mode: "target_machine".to_string(),
                login_surface: "target_machine".to_string(),
                account_listing: if public_runner
                    .is_some_and(|runner| !runner.account_ids.is_empty())
                {
                    "configured_ids"
                } else {
                    "unknown"
                }
                .to_string(),
                session_account_binding: "launch_receipt".to_string(),
            },
            permissions,
            sandbox: descriptor.sandbox.clone(),
            mcp: descriptor.mcp.clone(),
            attachments: descriptor.attachments.clone(),
            input: descriptor.input.clone(),
            history: descriptor.history.clone(),
            transcript: descriptor.transcript.clone(),
            degraded: descriptor.degraded.clone(),
        });
    }
    let runner_order = public
        .runners
        .iter()
        .map(|runner| runner.id.as_str())
        .collect::<Vec<_>>();
    entries.sort_by_key(|entry| {
        entry
            .runner_ids
            .first()
            .and_then(|id| runner_order.iter().position(|candidate| candidate == id))
            .unwrap_or(usize::MAX)
    });
    let mut harness_descriptors = descriptors.into_values().collect::<Vec<_>>();
    harness_descriptors.sort_by(|left, right| left.harness.cmp(&right.harness));
    ProviderCapabilityCatalog {
        schema: 1,
        revision: snapshot.revision.clone(),
        harness_descriptors,
        entries,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ConfigExplanation {
    pub path: String,
    pub value: serde_json::Value,
    pub revision: String,
    pub origins: Vec<ConfigOrigin>,
}

#[derive(Debug, Clone)]
pub struct ConfigLoadReport {
    pub snapshot: Option<Arc<EffectiveConfigSnapshot>>,
    pub errors: Vec<ConfigError>,
    pub warnings: Vec<ConfigError>,
    pub sources: SourceStamps,
}

#[derive(clap::Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum ConfigRequest {
    #[command(about = "Read a value from the global settings file")]
    Get {
        #[arg(value_name = "KEY")]
        key: Option<String>,
    },
    #[command(about = "Set a global setting from a YAML value")]
    Set {
        #[arg(value_name = "KEY")]
        key: String,
        #[arg(value_name = "VALUE", allow_hyphen_values = true)]
        value: String,
    },
    #[command(about = "Edit global settings in $VISUAL or $EDITOR")]
    Edit,
    #[command(about = "Print the configuration JSON Schema")]
    Schema,
    #[command(about = "Show an effective value and its source")]
    Explain {
        #[arg(value_name = "PATH")]
        path: String,
        #[arg(long, value_name = "PATH", help = "Repository path (default: cwd)")]
        cwd: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Merge a YAML or JSON preferences file into this machine's settings.json")]
    Import {
        #[arg(value_name = "FILE")]
        file: PathBuf,
    },
    #[command(about = "Show context Git history for a configuration file")]
    History {
        #[arg(value_name = "FILE")]
        file: PathBuf,
    },
}

pub fn run_command(request: ConfigRequest) -> Result<i32> {
    match request {
        ConfigRequest::Get { key } => crate::config::get_setting(key.as_deref()),
        ConfigRequest::Set { key, value } => crate::config::set_setting(&key, &value),
        ConfigRequest::Edit => crate::config::edit_settings(),
        ConfigRequest::Schema => {
            println!("{}", serde_json::to_string_pretty(&config_schema())?);
            Ok(0)
        }
        ConfigRequest::Explain { cwd, path, json } => {
            let cwd = cwd.map_or_else(std::env::current_dir, Ok)?;
            let _ = refresh_runtime_snapshot(&cwd);
            let status = runtime_status(&cwd, Some(&path))?;
            let Some(explanation) = status.explanation else {
                if !status.candidate_errors.is_empty() {
                    print_errors(&status.candidate_errors, json)?;
                    return Ok(1);
                }
                bail!("effective configuration path `{path}` does not exist");
            };
            if status.active_revision.is_none() {
                print_errors(&status.candidate_errors, json)?;
                return Ok(1);
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&explanation)?);
            } else {
                println!("path: {}", explanation.path);
                println!("value: {}", explanation.value);
                println!("revision: {}", explanation.revision);
                for origin in explanation.origins {
                    println!(
                        "source: {} {} {} {:?}",
                        origin.scope.label(),
                        origin.path.display(),
                        origin.pointer,
                        origin.operation
                    );
                }
            }
            Ok(0)
        }
        ConfigRequest::Import { file } => {
            let keys = crate::config::apply_global_config_yaml(&file)?;
            println!(
                "applied {} to {}",
                keys.join(", "),
                crate::config::config_path()?.display()
            );
            Ok(0)
        }
        ConfigRequest::History { file } => config_history(&file),
    }
}

pub(crate) fn check_context(
    cwd: Option<PathBuf>,
    json: bool,
    mode: crate::cli::ContextCheckMode,
) -> Result<i32> {
    use crate::cli::ContextCheckMode;
    use crate::global_context;

    let repo = global_context::context_repo()?;
    let synced =
        mode == ContextCheckMode::Synced || (mode == ContextCheckMode::All && repo.try_exists()?);
    let context_error = if synced {
        match global_context::validate_context(None) {
            Ok(snapshot) => {
                if !json {
                    println!(
                        "valid context commit {} ({} files, sets: {})",
                        snapshot.desired.commit,
                        snapshot.files_len(),
                        snapshot.desired.selected_sets.join(", ")
                    );
                }
                None
            }
            Err(error) if mode == ContextCheckMode::Synced => return Err(error),
            Err(error) => Some(error),
        }
    } else {
        None
    };
    if mode == ContextCheckMode::Synced {
        return Ok(0);
    }

    let cwd = cwd.map_or_else(std::env::current_dir, Ok)?;
    let mut report = load(&cwd)?;
    if report.snapshot.is_some() {
        let preferences = crate::config::Config::load_for_cwd(&cwd).map(|_| ());
        let models = tm_policy::load_model_settings_for(&cwd).map(|_| ());
        for result in [preferences, models] {
            if let Err(error) = result {
                report
                    .errors
                    .push(ConfigError::new(&cwd, "", format!("{error:#}")));
            }
        }
    }
    let files = global_context::check_config_files();
    if let Some(error) = files.err().or(context_error) {
        report
            .errors
            .push(ConfigError::new(&repo, "", format!("{error:#}")));
    }
    for path in global_context::unmanaged_skills()? {
        report.errors.push(ConfigError::new(
            path,
            "",
            "skill installed outside synced context, so other harnesses and machines never get it: stage it with `tm context skill add` or delete it",
        ));
    }
    if !report.errors.is_empty() {
        print_errors(&report.errors, json)?;
        if !json {
            print_warnings(&report.warnings)?;
        }
        return Ok(i32::from(!report.errors.is_empty()));
    }

    let mut warnings = report.warnings;
    warnings.extend(
        tm_machine::config_file::warnings()
            .into_iter()
            .map(|warning| ConfigError::new(warning.path, warning.pointer, warning.message)),
    );
    warnings
        .sort_by(|a, b| (&a.path, &a.pointer, &a.message).cmp(&(&b.path, &b.pointer, &b.message)));
    warnings.dedup();
    let snapshot = report.snapshot.context("configuration snapshot missing")?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "valid": true,
                "revision": snapshot.revision,
                "global_root": snapshot.global_root,
                "project_root": snapshot.project_root,
                "warnings": warnings,
                "counts": {
                    "runners": snapshot.runners.len(),
                    "permissions": snapshot.permissions.len(),
                    "principals": snapshot.principals.len(),
                    "profiles": snapshot.effective_agents.len(),
                    "scripts": snapshot.effective_workflows.len(),
                }
            }))?
        );
    } else {
        println!(
            "configuration valid ({})\nrunners={} permissions={} principals={} agents={} scripts={}",
            snapshot.revision,
            snapshot.runners.len(),
            snapshot.permissions.len(),
            snapshot.principals.len(),
            snapshot.effective_agents.len(),
            snapshot.effective_workflows.len(),
        );
        print_warnings(&warnings)?;
    }
    Ok(0)
}

fn config_schema() -> schemars::Schema {
    let mut generator = schemars::SchemaGenerator::default();
    let _ = generator.subschema_for::<EngineFile>();
    let _ = generator.subschema_for::<ProviderDefinition>();
    let _ = generator.subschema_for::<RunnerDefinition>();
    let _ = generator.subschema_for::<PermissionSetDefinition>();
    let _ = generator.subschema_for::<PrincipalDefinition>();
    let _ = generator.subschema_for::<AgentDefinition>();
    let _ = generator.subschema_for::<WorkflowDefinition>();
    let _ = generator.subschema_for::<tm_policy::hooks::HookFile>();
    let _ = generator.subschema_for::<crate::commands::alert::MachineAlertPolicy>();
    generator.into_root_schema_for::<crate::config::Config>()
}

fn config_history(file: &Path) -> Result<i32> {
    let state = crate::paths::config_dir()?;
    let installed = if file.is_absolute() {
        file.to_path_buf()
    } else {
        state.join(file)
    };
    let applied = crate::global_context::load_applied()?
        .context("no context has been applied on this machine")?;
    let mut paths = applied
        .entries
        .iter()
        .find(|entry| Path::new(&entry.path) == installed)
        .map(|entry| vec![entry.source.clone()])
        .unwrap_or_default();
    if let Ok(relative) = installed.strip_prefix(&state) {
        let archive = if relative == Path::new("engine.yaml") && !paths.is_empty() {
            Some("engine")
        } else if relative == Path::new("config.yaml") {
            Some("config")
        } else if relative.starts_with("hooks.d") && !paths.is_empty() {
            Some("policy")
        } else {
            None
        };
        if let Some(archive) = archive {
            paths.push(format!(
                "config/history-import/{}/{archive}",
                applied.machine_id
            ));
        }
    }
    if paths.is_empty() {
        bail!("{} is not managed by context", installed.display());
    }
    let mut command = vec![
        "git".to_string(),
        "--no-pager".to_string(),
        "log".to_string(),
        "--all".to_string(),
        "--".to_string(),
    ];
    command.extend(paths);
    let script = format!(
        "cd \"${{TM_HOME:-$HOME/.team-machine}}/context\" && exec {}",
        crate::commands::spawn::shell_words(&command)
    );
    crate::commands::execution::run(crate::commands::execution::ExecRequest {
        machine: Some(crate::global_context::credential_writer()?),
        pool: None,
        local: false,
        cores: None,
        kind: None,
        params: BTreeMap::new(),
        cwd: Some(PathBuf::from("/")),
        timeout: None,
        local_command_timeout: None,
        permissions: None,
        wait_stdin: false,
        command: vec!["/bin/sh".to_string(), "-c".to_string(), script],
    })
}

fn print_errors(errors: &[ConfigError], json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(errors)?);
    } else if errors.is_empty() {
        println!("no configuration errors");
    } else {
        for error in errors {
            println!(
                "{}{}: {}",
                error.path.display(),
                error.pointer,
                error.message
            );
        }
    }
    Ok(())
}

fn print_warnings(warnings: &[ConfigError]) -> Result<()> {
    for warning in warnings {
        println!(
            "warning: {}{}: {}",
            warning.path.display(),
            warning.pointer,
            warning.message
        );
    }
    Ok(())
}

pub fn format_warnings(warnings: &[ConfigError]) -> String {
    warnings
        .iter()
        .map(|warning| {
            format!(
                "warning: {}{}: {}",
                warning.path.display(),
                warning.pointer,
                warning.message
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// the warnings one config context last printed, with the stamps of everything that load read. unchanged configuration answers from a stat instead of a full load; the build that wrote them is part of the key so an upgrade does not keep the old binary's unknown-key warning.
#[derive(Serialize, Deserialize)]
struct CwdWarnings {
    #[serde(default)]
    build: String,
    sources: SourceStamps,
    warnings: String,
}

/// print the checkout's agent warnings to stderr and never fail; a snapshot that does not load reports its own error from the command.
pub fn warn_for_cwd_best_effort(cwd: &Path) {
    let Ok(context) = config_context(cwd) else {
        return;
    };
    let Ok(state) = crate::paths::state_dir() else {
        return;
    };
    let cache = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        context.hash(&mut hasher);
        state
            .join("cache")
            .join(format!("cwd-warnings-{:016x}.json", hasher.finish()))
    };
    let build = {
        let info = crate::build_info::current();
        format!("{}@{}", info.git_sha, info.build_time)
    };
    let cached = std::fs::read(&cache)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<CwdWarnings>(&bytes).ok())
        .filter(|cached| cached.build == build && !cached.sources.moved());
    let warnings = match cached {
        Some(cached) => cached.warnings,
        None => {
            let Ok(snapshot) = runtime_snapshot(cwd) else {
                return;
            };
            let warnings = format_warnings(&snapshot.warnings);
            let sources = runtime_snapshots()
                .read()
                .expect("runtime config snapshot lock poisoned")
                .get(&context)
                .and_then(|entry| entry.sources.clone());
            if let Some(sources) = sources
                && let Ok(bytes) = serde_json::to_vec(&CwdWarnings {
                    build,
                    sources: (*sources).clone(),
                    warnings: warnings.clone(),
                })
            {
                let _ = crate::paths::atomic_write_private(&cache, &bytes);
            }
            warnings
        }
    };
    if !warnings.is_empty() {
        eprintln!("{warnings}");
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ConfigRuntimeStatus {
    pub active_revision: Option<String>,
    pub loaded_at_ms: Option<u64>,
    pub candidate_errors: Vec<ConfigError>,
    #[serde(default)]
    pub warnings: Vec<ConfigError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<ConfigExplanation>,
}

pub fn load(cwd: &Path) -> Result<ConfigLoadReport> {
    let context = config_context(cwd)?;
    Ok(load_from_roots(
        &context.global_root,
        context.project_root.as_deref(),
    ))
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct ConfigContextKey {
    global_root: PathBuf,
    project_root: Option<PathBuf>,
}

/// the files and directories a load read, compared by size and modification time. authorization refreshes on each authenticated request, so the common answer comes from stat rather than re-reading and hashing everything.
/// a stamp is recorded when a path is first observed and never overwritten, so a file modified during the load keeps its pre-modification stamp and the next refresh reloads.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceStamps {
    /// directories the loader enumerated, whether or not they existed; a directory that appears later must invalidate the stamps.
    dirs: BTreeSet<PathBuf>,
    /// `None` records a path the loader looked for and did not find, so its later creation counts as a change (`engine.yaml` is read by path, not by listing).
    stamps: BTreeMap<PathBuf, Option<FileStamp>>,
}

type FileStamp = (u64, std::time::SystemTime);

/// stamp what the loader would read at this path. follows symlinks, as the loader does, so rewriting a link's target registers as a change.
fn stamp_of(path: &Path) -> Option<FileStamp> {
    let metadata = std::fs::metadata(path)
        .or_else(|_| std::fs::symlink_metadata(path))
        .ok()?;
    Some(file_stamp(&metadata))
}

fn file_stamp(metadata: &std::fs::Metadata) -> FileStamp {
    (
        metadata.len(),
        metadata.modified().unwrap_or(std::time::UNIX_EPOCH),
    )
}

impl SourceStamps {
    pub(crate) fn record_dir(&mut self, path: &Path) {
        self.record(path);
        self.dirs.insert(path.to_path_buf());
    }

    pub(crate) fn record_file(&mut self, path: &Path, metadata: &std::fs::Metadata) {
        self.stamps
            .entry(path.to_path_buf())
            .or_insert_with(|| Some(file_stamp(metadata)));
    }

    pub(crate) fn record(&mut self, path: &Path) {
        self.stamps
            .entry(path.to_path_buf())
            .or_insert_with(|| stamp_of(path));
    }

    /// check directory membership and known contents without enumerating them; directory metadata changes when an entry is added, removed or renamed.
    fn moved(&self) -> bool {
        self.moved_reporting(&mut || {})
    }

    fn moved_under(&self, roots: &[PathBuf]) -> bool {
        roots.iter().any(|root| {
            self.stamps
                .range(root.clone()..)
                .take_while(|(path, _)| path.starts_with(root))
                .any(|(path, stamp)| stamp_of(path) != *stamp)
        })
    }

    fn moved_reporting(&self, progress: &mut dyn FnMut()) -> bool {
        self.stamps.iter().any(|(path, stamp)| {
            let current = stamp_of(path);
            progress();
            current != *stamp
        })
    }
}

#[derive(Debug, Clone, Default)]
struct RuntimeSnapshotEntry {
    current: Option<Arc<EffectiveConfigSnapshot>>,
    candidate_errors: Vec<ConfigError>,
    sources: Option<Arc<SourceStamps>>,
    last_refresh: Option<Instant>,
}

/// what a refresh found on disk. most consumers treat `Stale` as success; authorization does not, see [`authorization_snapshot`].
enum RefreshOutcome {
    Valid(Arc<EffectiveConfigSnapshot>),
    Stale {
        snapshot: Arc<EffectiveConfigSnapshot>,
        errors: Vec<ConfigError>,
    },
    Invalid(Vec<ConfigError>),
}

impl RuntimeSnapshotEntry {
    fn outcome(&self) -> RefreshOutcome {
        match (&self.current, self.candidate_errors.is_empty()) {
            (Some(snapshot), true) => RefreshOutcome::Valid(snapshot.clone()),
            (Some(snapshot), false) => RefreshOutcome::Stale {
                snapshot: snapshot.clone(),
                errors: self.candidate_errors.clone(),
            },
            (None, _) => RefreshOutcome::Invalid(self.candidate_errors.clone()),
        }
    }

    fn publish(&mut self, report: ConfigLoadReport, checked_at: Instant) -> RefreshOutcome {
        self.last_refresh = Some(checked_at);
        self.sources = Some(Arc::new(report.sources));
        let Some(snapshot) = report.snapshot else {
            self.candidate_errors = report.errors;
            return self.outcome();
        };
        self.current = Some(snapshot.clone());
        self.candidate_errors.clear();
        RefreshOutcome::Valid(snapshot)
    }
}

fn runtime_snapshots() -> &'static RwLock<BTreeMap<ConfigContextKey, RuntimeSnapshotEntry>> {
    static SNAPSHOTS: OnceLock<RwLock<BTreeMap<ConfigContextKey, RuntimeSnapshotEntry>>> =
        OnceLock::new();
    SNAPSHOTS.get_or_init(|| RwLock::new(BTreeMap::new()))
}

const PROJECT_BUNDLE_TTL: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_secs(15)
};
const PROJECT_BUNDLE_CACHE_MAX: usize = 2_048;

type ProjectBundleCache = RwLock<std::collections::HashMap<PathBuf, (Instant, Option<PathBuf>)>>;

static PROJECT_BUNDLE_CACHE: OnceLock<ProjectBundleCache> = OnceLock::new();

pub(crate) fn forget_project_bundle_cache() {
    if let Some(cache) = PROJECT_BUNDLE_CACHE.get() {
        cache.write().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

pub(crate) fn project_config_bundle(cwd: &Path) -> Result<Option<PathBuf>> {
    project_config_bundle_with_ttl(cwd, PROJECT_BUNDLE_TTL)
}

fn project_config_bundle_with_ttl(cwd: &Path, ttl: Duration) -> Result<Option<PathBuf>> {
    if !ttl.is_zero() {
        let cached = PROJECT_BUNDLE_CACHE
            .get_or_init(Default::default)
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(cwd)
            .filter(|(checked, _)| checked.elapsed() < ttl)
            .map(|(_, root)| root.clone());
        if let Some(root) = cached {
            return Ok(root);
        }
    }
    let root = project_config_bundle_uncached(cwd)?;
    if !ttl.is_zero() {
        let mut cache = PROJECT_BUNDLE_CACHE
            .get_or_init(Default::default)
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if cache.len() >= PROJECT_BUNDLE_CACHE_MAX {
            cache.retain(|_, (checked, _)| checked.elapsed() < ttl);
            if cache.len() >= PROJECT_BUNDLE_CACHE_MAX {
                cache.clear();
            }
        }
        cache.insert(cwd.to_path_buf(), (Instant::now(), root.clone()));
    }
    Ok(root)
}

fn project_config_bundle_uncached(cwd: &Path) -> Result<Option<PathBuf>> {
    let context = crate::config::config_resolution_cwd(cwd)?;
    let global_root = crate::paths::home_dir()?;
    let Some(bundle) = crate::bundle::find_bundle(&context)
        .filter(|path| !crate::bundle::is_same_dir(path, &global_root))
    else {
        return Ok(None);
    };
    // a fleet that does not load trusts no repository
    let trusted = runtime_snapshot_for_context(global_config_context()?, REFRESH_DEBOUNCE)
        .is_ok_and(|fleet| {
            fleet
                .engine
                .as_ref()
                .is_some_and(|engine| engine.value.projects.trusts(&bundle))
        });
    Ok(trusted.then_some(bundle))
}

#[cfg(test)]
pub(crate) fn trust_repository_for_tests(repo: &Path) {
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .unwrap()
    };
    if !git(&["rev-parse", "--verify", "HEAD"]).status.success() {
        if !repo.join(".git").exists() {
            assert!(git(&["init", "-q"]).status.success());
        }
        let commit = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        let args = [
            &commit[..],
            &["commit", "-q", "--allow-empty", "-m", "root"],
        ]
        .concat();
        assert!(git(&args).status.success());
    }
    if let Some(cache) = REPOSITORY_ROOTS_CACHE.get() {
        cache.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    forget_project_bundle_cache();
    let stdout = git(&["rev-list", "--max-parents=0", "HEAD"]).stdout;
    let root = String::from_utf8_lossy(&stdout)
        .lines()
        .next()
        .unwrap()
        .to_string();
    crate::tree::update_local_settings(|settings| {
        let projects = settings
            .entry("projects")
            .or_insert_with(|| serde_json::json!({}));
        projects
            .as_object_mut()
            .unwrap()
            .entry("trusted")
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
            .unwrap()
            .insert(root.clone(), serde_json::Value::String(root));
        Ok(())
    })
    .unwrap();
}

const REPO_ROOTS_POSITIVE_TTL: Duration = Duration::from_secs(3600);
const REPO_ROOTS_NEGATIVE_TTL: Duration = Duration::from_secs(15);
#[cfg(not(test))]
const REPO_ROOTS_DISK_TTL: Duration = Duration::from_secs(24 * 3600);

type RepoRootsCache = BTreeMap<PathBuf, (Instant, Arc<Vec<String>>)>;

static REPOSITORY_ROOTS_CACHE: OnceLock<Mutex<RepoRootsCache>> = OnceLock::new();

/// resolve the shared git common dir without spawning `git`, so every worktree
/// of a repository shares one cache key.
fn git_common_dir(repo: &Path) -> Option<PathBuf> {
    let dot_git = repo.join(".git");
    if dot_git.is_dir() {
        return std::fs::canonicalize(&dot_git).ok().or(Some(dot_git));
    }
    let content = std::fs::read_to_string(&dot_git).ok()?;
    let raw = content.trim().strip_prefix("gitdir:")?.trim();
    if raw.is_empty() {
        return None;
    }
    let gitdir = {
        let p = PathBuf::from(raw);
        if p.is_absolute() { p } else { repo.join(p) }
    };
    let common = std::fs::read_to_string(gitdir.join("commondir"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|rel| {
            let p = PathBuf::from(rel);
            if p.is_absolute() { p } else { gitdir.join(p) }
        })
        .unwrap_or(gitdir);
    std::fs::canonicalize(&common).ok().or(Some(common))
}

#[cfg(not(test))]
fn repo_roots_disk_cache_path(key: &Path) -> Option<PathBuf> {
    let dir = crate::paths::state_dir()
        .ok()?
        .join("cache")
        .join("repo-roots");
    let hash = crate::crypto::sha256_hex(key.as_os_str().as_encoded_bytes());
    Some(dir.join(format!("{hash}.txt")))
}

#[cfg(not(test))]
fn read_repo_roots_disk_cache(key: &Path) -> Option<Vec<String>> {
    let path = repo_roots_disk_cache_path(key)?;
    let meta = std::fs::metadata(&path).ok()?;
    if meta.modified().ok()?.elapsed().ok()? > REPO_ROOTS_DISK_TTL {
        return None;
    }
    let text = std::fs::read_to_string(&path).ok()?;
    let roots: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();
    (!roots.is_empty()).then_some(roots)
}

#[cfg(not(test))]
fn write_repo_roots_disk_cache(key: &Path, roots: &[String]) {
    if roots.is_empty() {
        return;
    }
    let Some(path) = repo_roots_disk_cache_path(key) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut payload = roots.join("\n");
    payload.push('\n');
    let _ = tm_machine::paths::atomic_write_private(&path, payload.as_bytes());
}

/// the root commits of the repository holding `bundle`; they never change, so
/// worktrees share one common-dir key and persist positive results across CLI
/// and hook invocations instead of walking full git history on every tool call.
fn repository_roots(bundle: &Path) -> Arc<Vec<String>> {
    let repository = bundle.parent().unwrap_or(bundle);
    let key = git_common_dir(repository).unwrap_or_else(|| bundle.to_path_buf());
    let cache = REPOSITORY_ROOTS_CACHE.get_or_init(Default::default);
    if let Some((at, roots)) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        let ttl = if roots.is_empty() {
            REPO_ROOTS_NEGATIVE_TTL
        } else {
            REPO_ROOTS_POSITIVE_TTL
        };
        if at.elapsed() < ttl {
            return roots.clone();
        }
    }
    #[cfg(not(test))]
    if let Some(cached) = read_repo_roots_disk_cache(&key) {
        let roots = Arc::new(cached);
        cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, (Instant::now(), roots.clone()));
        return roots;
    }
    let roots = Arc::new(
        std::process::Command::new("git")
            .arg("-C")
            .arg(repository)
            .args(["rev-list", "--max-parents=0", "HEAD"])
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| {
                String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
    );
    #[cfg(not(test))]
    write_repo_roots_disk_cache(&key, &roots);
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, (Instant::now(), roots.clone()));
    roots
}

fn config_context(cwd: &Path) -> Result<ConfigContextKey> {
    let key = cwd.to_string_lossy();
    if let Some(context) = crate::diag::startup_memo_get::<ConfigContextKey>("config_context", &key)
    {
        return Ok(context);
    }
    let context = config_context_uncached(cwd)?;
    crate::diag::startup_memo_insert("config_context", &key, context.clone());
    Ok(context)
}

fn config_context_uncached(cwd: &Path) -> Result<ConfigContextKey> {
    let global_root = crate::paths::config_dir()?;
    let project_root = project_config_bundle(cwd)?;
    Ok(ConfigContextKey {
        global_root,
        project_root,
    })
}

fn global_config_context() -> Result<ConfigContextKey> {
    Ok(ConfigContextKey {
        global_root: crate::paths::config_dir()?,
        project_root: None,
    })
}

const REFRESH_DEBOUNCE: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_secs(2)
};
const GLOBAL_REFRESH_INTERVAL: Duration = Duration::from_secs(2);

fn recent_outcome(context: &ConfigContextKey, max_age: Duration) -> Option<RefreshOutcome> {
    if max_age.is_zero() {
        return None;
    }
    runtime_snapshots()
        .read()
        .expect("runtime config snapshot lock poisoned")
        .get(context)
        .filter(|entry| entry.last_refresh.is_some_and(|at| at.elapsed() < max_age))
        .map(RuntimeSnapshotEntry::outcome)
}

fn runtime_snapshot_for_context(
    context: ConfigContextKey,
    max_age: Duration,
) -> Result<Arc<EffectiveConfigSnapshot>> {
    snapshot_from_refresh(refresh_outcome(context, max_age), true)
}

pub fn runtime_snapshot(cwd: &Path) -> Result<Arc<EffectiveConfigSnapshot>> {
    crate::diag::startup_operation("config_runtime_snapshot", cwd, || {
        runtime_snapshot_for_context(config_context(cwd)?, REFRESH_DEBOUNCE)
    })
}

pub fn runtime_global_snapshot() -> Result<Arc<EffectiveConfigSnapshot>> {
    let context = global_config_context()?;
    let root = context.global_root.clone();
    crate::diag::startup_operation("config_global_snapshot", &root, || {
        runtime_snapshot_for_context(context, GLOBAL_REFRESH_INTERVAL)
    })
}

/// policy decisions require a valid current candidate, not a last-good snapshot.
pub fn current_runtime_global_snapshot() -> Result<Arc<EffectiveConfigSnapshot>> {
    let context = global_config_context()?;
    let root = context.global_root.clone();
    crate::diag::startup_operation("config_current_global_snapshot", &root, || {
        snapshot_from_refresh(refresh_outcome(context, Duration::ZERO), false)
    })
}

pub fn runtime_snapshot_at_revision(
    cwd: &Path,
    expected_revision: &str,
) -> Result<Arc<EffectiveConfigSnapshot>> {
    let snapshot = runtime_snapshot(cwd)?;
    if snapshot.revision != expected_revision {
        return Err(ConfigRevisionChanged {
            expected: expected_revision.to_string(),
            found: snapshot.revision.clone(),
        }
        .into());
    }
    Ok(snapshot)
}

/// a request pinned to a revision that a configuration write has since replaced.
#[derive(Debug, Serialize, Deserialize)]
pub struct ConfigRevisionChanged {
    pub expected: String,
    pub found: String,
}

impl ConfigRevisionChanged {
    pub(crate) fn startup_diagnostic(&self) -> String {
        format!("config_revision_changed {}", serde_json::json!(self))
    }

    pub(crate) fn from_startup_diagnostic(line: &str) -> Option<Self> {
        let payload =
            crate::diag::strip_message_prefix(line)?.strip_prefix(" config_revision_changed ")?;
        serde_json::from_str(payload).ok()
    }
}

impl std::fmt::Display for ConfigRevisionChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "configuration changed while preparing the request (expected revision `{}`, found `{}`); resolve the request again",
            self.expected, self.found
        )
    }
}

impl std::error::Error for ConfigRevisionChanged {}

pub(crate) fn worktree_setting<T>(get: impl FnOnce(&WorktreeSettings) -> Option<T>) -> Option<T> {
    let snapshot = runtime_global_snapshot().ok()?;
    get(&snapshot.engine.as_ref()?.value.worktree)
}

/// a zero-copy handle onto the cached global [`EngineFile`] inside an [`EffectiveConfigSnapshot`].
#[derive(Clone, Debug)]
pub struct RuntimeGlobalEngine(Arc<EffectiveConfigSnapshot>);

impl std::ops::Deref for RuntimeGlobalEngine {
    type Target = EngineFile;

    fn deref(&self) -> &Self::Target {
        static DEFAULT: OnceLock<EngineFile> = OnceLock::new();
        self.0
            .engine
            .as_ref()
            .map(|engine| &engine.value)
            .unwrap_or_else(|| DEFAULT.get_or_init(EngineFile::default))
    }
}

pub fn runtime_global_engine() -> Result<RuntimeGlobalEngine> {
    Ok(RuntimeGlobalEngine(runtime_global_snapshot()?))
}

pub(crate) fn runtime_global_project_roots() -> Result<Vec<PathBuf>> {
    let context = global_config_context()?;
    let reusable = runtime_snapshots()
        .read()
        .expect("runtime config snapshot lock poisoned")
        .get(&context)
        .and_then(|entry| Some((entry.current.clone()?, entry.sources.clone()?)));
    let snapshot = match reusable {
        Some((snapshot, sources))
            if !sources.moved_under(&[
                context.global_root.join("fleet.ts"),
                context.global_root.join("fleet"),
                crate::tree::local_settings_path()?,
            ]) =>
        {
            snapshot
        }
        _ => refresh_runtime_context(context)?,
    };
    Ok(snapshot
        .engine
        .as_ref()
        .map(|engine| engine.value.projects.roots.clone())
        .unwrap_or_default())
}

/// a cold boot starts without an in-process config snapshot; tests must discard any snapshot read while their fixture was still writing `engine.yaml`.
#[cfg(test)]
pub(crate) fn forget_runtime_global_snapshot_for_test() -> Result<()> {
    let context = global_config_context()?;
    runtime_snapshots()
        .write()
        .expect("runtime config snapshot lock poisoned")
        .remove(&context);
    Ok(())
}

/// Change this machine's engine settings: the change lands in its
/// `settings.json` as a merge patch over the fleet tree, never in the tree.
fn update_engine<T>(update: impl FnOnce(&mut EngineFile) -> Result<T>) -> Result<T> {
    let path = crate::tree::local_settings_path()?;
    let result = crate::tree::update_local_settings(|patch| {
        let base = crate::tree::fleet_base()?;
        let mut effective = base.engine.clone();
        crate::tree::merge(
            &mut effective,
            serde_json::Value::Object(patch.clone()),
            false,
        );
        let mut engine = tm_machine::config_file::parse::<EngineFile>(effective, &path)?.value;
        let before = serde_json::to_value(&engine)?;
        let result = update(&mut engine)?;
        let errors = validate_accounts_settings(&engine.accounts, &path);
        if !errors.is_empty() {
            bail!(
                "account update is invalid:\n{}",
                render_config_errors(&errors)
            );
        }
        if let Some(change) = crate::tree::diff(&before, &serde_json::to_value(&engine)?) {
            let mut stored = serde_json::Value::Object(std::mem::take(patch));
            crate::tree::compose(&mut stored, change, &base.engine);
            if let serde_json::Value::Object(stored) = stored {
                *patch = stored;
            }
        }
        Ok(result)
    })?;
    current_runtime_global_snapshot()?;
    Ok(result)
}

pub fn update_accounts<T>(update: impl FnOnce(&mut AccountsSettings) -> Result<T>) -> Result<T> {
    update_engine(|engine| update(&mut engine.accounts))
}

pub fn update_network<T>(update: impl FnOnce(&mut NetworkSettings) -> Result<T>) -> Result<T> {
    update_engine(|engine| update(&mut engine.network))
}

pub fn update_projects<T>(update: impl FnOnce(&mut ProjectsSettings) -> Result<T>) -> Result<T> {
    update_engine(|engine| update(&mut engine.projects))
}

pub fn refresh_runtime_snapshot(cwd: &Path) -> Result<Arc<EffectiveConfigSnapshot>> {
    refresh_runtime_context(config_context(cwd)?)
}

pub fn refresh_runtime_global_snapshot() -> Result<Arc<EffectiveConfigSnapshot>> {
    refresh_runtime_context(global_config_context()?)
}

/// the global snapshot as current as [`refresh_runtime_global_snapshot`] for principal resolution, which reads only principal and permission-set definitions. authorization resolves a principal on every request and frame and a revocation must land on the next one, so only those two directories are checked before reuse.
pub fn principal_global_snapshot() -> Result<Arc<EffectiveConfigSnapshot>> {
    let context = global_config_context()?;
    let reusable = runtime_snapshots()
        .read()
        .expect("runtime config snapshot lock poisoned")
        .get(&context)
        .and_then(|entry| Some((entry.current.clone()?, entry.sources.clone()?)));
    if let Some((snapshot, sources)) = reusable
        && !sources.moved_under(&[
            context.global_root.join("principals"),
            context.global_root.join("principals.yaml"),
            context.global_root.join("fleet/permissions"),
        ])
    {
        return Ok(snapshot);
    }
    refresh_runtime_context(context)
}

/// the last load's outcome, when nothing it read has moved. authorization asks for a fresh snapshot on every authenticated request, so stat the same paths and reuse the outcome when size and modification time are unchanged. both outcomes are reusable, so a persistently invalid configuration does not re-read the tree either.
/// `Err` is a startup stamp check that stalled or lost its worker; it carries the candidate error over the last valid snapshot, if any, and is neither published nor treated as unchanged.
fn unchanged_since_last_load(
    context: &ConfigContextKey,
) -> std::result::Result<Option<RefreshOutcome>, RefreshOutcome> {
    // check metadata outside the snapshot lock so filesystem latency does not
    // block publication or refresh timestamps for other contexts.
    let (sources, current) = {
        let snapshots = runtime_snapshots()
            .read()
            .expect("runtime config snapshot lock poisoned");
        let Some(entry) = snapshots.get(context) else {
            return Ok(None);
        };
        let Some(sources) = entry.sources.clone() else {
            return Ok(None);
        };
        (sources, entry.current.clone())
    };
    let moved = if crate::diag::in_startup_progress() {
        let owned = sources.clone();
        let anchor = sources.stamps.keys().next().cloned().unwrap_or_default();
        crate::diag::startup_path("config_entry", &anchor);
        match complete_with_progress_as(
            &anchor,
            "entry",
            "config_entry",
            config_dir_startup_timeout(),
            move |progress| owned.moved_reporting(progress),
        ) {
            Ok(moved) => moved,
            Err(error) => {
                let errors = vec![error];
                return Err(match current {
                    Some(snapshot) => RefreshOutcome::Stale { snapshot, errors },
                    None => RefreshOutcome::Invalid(errors),
                });
            }
        }
    } else {
        sources.moved()
    };
    if moved {
        return Ok(None);
    }
    // a concurrent publication may have changed the outcome with equal stamps.
    // reuse only the publication whose stamps we checked.
    let snapshots = runtime_snapshots()
        .read()
        .expect("runtime config snapshot lock poisoned");
    let Some(entry) = snapshots.get(context) else {
        return Ok(None);
    };
    match entry.sources.as_ref() {
        Some(latest) if Arc::ptr_eq(latest, &sources) => Ok(Some(entry.outcome())),
        _ => Ok(None),
    }
}

fn context_refresh_lock(context: &ConfigContextKey) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<BTreeMap<ConfigContextKey, Arc<Mutex<()>>>>> = OnceLock::new();
    LOCKS
        .get_or_init(|| Mutex::new(BTreeMap::new()))
        .lock()
        .expect("runtime config refresh lock map poisoned")
        .entry(context.clone())
        .or_default()
        .clone()
}

fn refresh_outcome(context: ConfigContextKey, max_age: Duration) -> RefreshOutcome {
    if let Some(outcome) = recent_outcome(&context, max_age) {
        return outcome;
    }
    let refresh_lock = context_refresh_lock(&context);
    let _guard = refresh_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(outcome) = recent_outcome(&context, max_age) {
        return outcome;
    }
    let checked_at = Instant::now();
    match unchanged_since_last_load(&context) {
        Ok(Some(unchanged)) => {
            if let Some(entry) = runtime_snapshots()
                .write()
                .expect("runtime config snapshot lock poisoned")
                .get_mut(&context)
            {
                entry.last_refresh = Some(checked_at);
            }
            return unchanged;
        }
        Ok(None) => {}
        Err(failed) => return failed,
    }
    let is_global = context.project_root.is_none();
    let report = load_from_roots(&context.global_root, context.project_root.as_deref());
    let outcome = runtime_snapshots()
        .write()
        .expect("runtime config snapshot lock poisoned")
        .entry(context)
        .or_default()
        .publish(report, checked_at);
    if is_global {
        forget_project_bundle_cache();
    }
    outcome
}

fn refresh_runtime_context(context: ConfigContextKey) -> Result<Arc<EffectiveConfigSnapshot>> {
    snapshot_from_refresh(refresh_outcome(context, Duration::ZERO), true)
}

fn snapshot_from_refresh(
    outcome: RefreshOutcome,
    allow_stale: bool,
) -> Result<Arc<EffectiveConfigSnapshot>> {
    match outcome {
        RefreshOutcome::Valid(snapshot) => Ok(snapshot),
        RefreshOutcome::Stale { snapshot, .. } if allow_stale => Ok(snapshot),
        RefreshOutcome::Stale { errors, .. } | RefreshOutcome::Invalid(errors) => bail!(
            "configuration could not be loaded:\n{}",
            render_config_errors(&errors)
        ),
    }
}

/// the snapshot a session actor's grants are resolved from. other consumers keep serving the last configuration that loaded when a candidate fails; here that is wrong, because the repository layer is writable by the sessions whose authority this resolves, so an agent facing revocation could drop one unparseable file into `<repo>/.team-machine/permissions/` and pin its old grants for the daemon's lifetime.
/// so a session actor requires authorization inputs that actually loaded. when the full merged candidate fails, authorization is loaded from only the engine, runners, permissions and agents, so an unfinished workflow or team cannot erase a valid project agent. if that fails too, the repository layer is dropped and the global layer resolves alone; when that fails, actor construction fails. both paths fail closed.
/// principals keep last-valid behaviour: they resolve from the global root alone, and failing them closed would lock an operator out over their own typo.
/// dropping the repository layer cannot widen anything: a session record stores its qualified agent id, so a `project:` binding resolves no grants in the global layer and a `global:` one names the definition it would have resolved anyway.
pub fn session_authorization_snapshot(cwd: &Path) -> Result<Arc<EffectiveConfigSnapshot>> {
    session_authorization_for_context(config_context(cwd)?, Duration::ZERO)
}

/// per-request authority resolution; reuses a snapshot checked within the last debounce window, so a revocation lands within that window.
pub fn session_authorization_snapshot_debounced(
    cwd: &Path,
) -> Result<Arc<EffectiveConfigSnapshot>> {
    session_authorization_for_context(config_context(cwd)?, REFRESH_DEBOUNCE)
}

fn session_authorization_for_context(
    context: ConfigContextKey,
    max_age: Duration,
) -> Result<Arc<EffectiveConfigSnapshot>> {
    let layered = context.project_root.is_some();
    let authorization_context = context.clone();
    let candidate_errors = match refresh_outcome(context, max_age) {
        RefreshOutcome::Valid(snapshot) => return Ok(snapshot),
        RefreshOutcome::Stale { errors, .. } | RefreshOutcome::Invalid(errors) => errors,
    };
    if layered {
        let authorization = load_authorization_from_roots(
            &authorization_context.global_root,
            authorization_context.project_root.as_deref(),
        );
        if let Some(snapshot) = authorization.snapshot {
            return Ok(snapshot);
        }
    }
    if layered
        && let RefreshOutcome::Valid(snapshot) =
            refresh_outcome(global_config_context()?, Duration::ZERO)
    {
        return Ok(snapshot);
    }
    bail!(
        "configuration could not be loaded, so session authority cannot be resolved:\n{}",
        render_config_errors(&candidate_errors)
    )
}

/// the authorization projection read fresh from disk, without publishing it. a session wrapper about to re-execute decides its macOS identity from the agent and its permission set alone, so only those inputs are read, and any invalid input fails the decision.
#[cfg(target_os = "macos")]
pub fn startup_authorization_snapshot(cwd: &Path) -> Result<Arc<EffectiveConfigSnapshot>> {
    let context = config_context(cwd)?;
    let report =
        load_authorization_from_roots(&context.global_root, context.project_root.as_deref());
    report.snapshot.ok_or_else(|| {
        anyhow::anyhow!(
            "configuration could not be loaded, so session authority cannot be resolved:\n{}",
            render_config_errors(&report.errors)
        )
    })
}

pub fn runtime_status(cwd: &Path, path: Option<&str>) -> Result<ConfigRuntimeStatus> {
    let context = config_context(cwd)?;
    let snapshots = runtime_snapshots()
        .read()
        .expect("runtime config snapshot lock poisoned");
    let entry = snapshots.get(&context);
    let explanation =
        match (entry.and_then(|entry| entry.current.as_ref()), path) {
            (Some(snapshot), Some(path)) => Some(snapshot.explain(path).with_context(|| {
                format!("effective configuration path `{path}` does not exist")
            })?),
            _ => None,
        };
    Ok(ConfigRuntimeStatus {
        active_revision: entry
            .and_then(|entry| entry.current.as_ref())
            .map(|snapshot| snapshot.revision.clone()),
        loaded_at_ms: entry
            .and_then(|entry| entry.current.as_ref())
            .map(|snapshot| snapshot.loaded_at_ms),
        candidate_errors: entry
            .map(|entry| entry.candidate_errors.clone())
            .unwrap_or_default(),
        warnings: entry
            .and_then(|entry| entry.current.as_ref())
            .map(|snapshot| snapshot.warnings.clone())
            .unwrap_or_default(),
        explanation,
    })
}

pub(crate) fn render_config_errors(errors: &[ConfigError]) -> String {
    errors
        .iter()
        .map(|error| {
            format!(
                "{}{}: {}",
                error.path.display(),
                error.pointer,
                error.message
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn load_from_roots(global_root: &Path, project_root: Option<&Path>) -> ConfigLoadReport {
    let mut loader = Loader::new(
        global_root.to_path_buf(),
        project_root.map(Path::to_path_buf),
    );
    loader.load();
    loader.finish()
}

/// copy only paths observed by the engine loader, without context ownership
/// metadata whose absolute destinations belong to the original root.
pub(crate) fn materialize_global_config(global_root: &Path, destination: &Path) -> Result<()> {
    let report = load_from_roots(global_root, None);
    let paths = report
        .sources
        .stamps
        .keys()
        .chain(&report.sources.dirs)
        .collect::<BTreeSet<_>>();
    for path in paths {
        let Ok(relative) = path.strip_prefix(global_root) else {
            continue;
        };
        if relative.starts_with("context") || relative.starts_with("context-state") {
            continue;
        }
        let target = destination.join(relative);
        if path.is_dir() {
            std::fs::create_dir_all(&target)?;
        } else if path.exists() {
            std::fs::create_dir_all(target.parent().context("config path has no parent")?)?;
            std::fs::copy(path, &target)
                .with_context(|| format!("stage configuration {}", path.display()))?;
        }
    }
    Ok(())
}

fn load_authorization_from_roots(
    global_root: &Path,
    project_root: Option<&Path>,
) -> ConfigLoadReport {
    let mut loader = Loader::new(
        global_root.to_path_buf(),
        project_root.map(Path::to_path_buf),
    );
    loader.load_authorization();
    loader.finish()
}

#[derive(Debug, Clone)]
struct ShadowedRunnerInfo {
    unmanaged_path: PathBuf,
    managed_variant: String,
}

// bound silence during a directory read so the parent can receive a useful failure; the environment override is read before loading config.
pub(crate) fn config_dir_startup_timeout() -> Duration {
    std::env::var("TM_CONFIG_DIR_TIMEOUT_MS")
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
        .unwrap_or(crate::commands::spawn::SESSION_START_TIMEOUT / 2)
}

fn startup_dir_timeout_error(dir: &Path, silence: Duration, kind: &str) -> ConfigError {
    let volume = dir
        .strip_prefix("/Volumes")
        .ok()
        .and_then(|relative| relative.components().next())
        .map(|name| Path::new("/Volumes").join(name))
        .unwrap_or_else(|| PathBuf::from("/"));
    ConfigError::new(
        dir,
        "/",
        format!(
            "{kind} read made no progress for {silence:?}; possible slow storage on volume {} or a blocked reader: {}",
            volume.display(),
            dir.display()
        ),
    )
}

// only real read progress resets the budget. a blocked kernel call cannot be
// cancelled; the worker exits when it returns or when the wrapper exits.
fn complete_with_progress<T: Send + 'static>(
    dir: &Path,
    silence: Duration,
    work: impl FnOnce(&mut dyn FnMut()) -> T + Send + 'static,
) -> std::result::Result<T, ConfigError> {
    complete_with_progress_as(dir, "directory", "config_directory", silence, work)
}

// kind and phase label the path being read so a stalled file is not reported as a directory.
fn complete_with_progress_as<T: Send + 'static>(
    path: &Path,
    kind: &str,
    phase: &str,
    silence: Duration,
    work: impl FnOnce(&mut dyn FnMut()) -> T + Send + 'static,
) -> std::result::Result<T, ConfigError> {
    enum Event<T> {
        Progress,
        Complete(T),
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = work(&mut || {
            let _ = sender.send(Event::Progress);
        });
        let _ = sender.send(Event::Complete(result));
    });
    loop {
        match receiver.recv_timeout(silence) {
            Ok(Event::Progress) => crate::diag::startup_path(phase, path),
            Ok(Event::Complete(result)) => return Ok(result),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                return Err(startup_dir_timeout_error(path, silence, kind));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(ConfigError::new(
                    path,
                    "/",
                    format!("{kind} reader stopped before completing"),
                ));
            }
        }
    }
}

fn read_directory(
    dir: &Path,
    progress: &mut dyn FnMut(),
) -> std::io::Result<Vec<std::io::Result<std::fs::DirEntry>>> {
    let entries = std::fs::read_dir(dir)?;
    progress();
    Ok(entries
        .inspect(|_| {
            progress();
        })
        .collect())
}

// directory listing with its metadata captured inside the startup silence bound; the directory stamp stays pre-read so a missing directory is still watched.
struct StampedDirectory {
    dir_stamp: Option<FileStamp>,
    entries: std::io::Result<Vec<std::io::Result<std::fs::DirEntry>>>,
    entry_stamps: Vec<(PathBuf, Option<FileStamp>)>,
}

fn read_file_stamped(
    path: &Path,
    progress: &mut dyn FnMut(),
) -> (Option<FileStamp>, std::io::Result<Vec<u8>>) {
    let stamp = stamp_of(path);
    progress();
    let bytes = std::fs::read(path);
    progress();
    (stamp, bytes)
}

fn read_directory_stamped(dir: &Path, progress: &mut dyn FnMut()) -> StampedDirectory {
    let dir_stamp = stamp_of(dir);
    progress();
    let entries = read_directory(dir, progress);
    let mut entry_stamps = Vec::new();
    if let Ok(entries) = &entries {
        for entry in entries.iter().flatten() {
            let path = entry.path();
            let stamp = stamp_of(&path);
            progress();
            entry_stamps.push((path, stamp));
        }
    }
    StampedDirectory {
        dir_stamp,
        entries,
        entry_stamps,
    }
}

struct Loader {
    global_root: PathBuf,
    project_root: Option<PathBuf>,
    errors: Vec<ConfigError>,
    agent_warnings: Vec<ConfigError>,
    runner_warnings: Vec<ConfigError>,
    invalid_agents: BTreeMap<String, Vec<ConfigError>>,
    shadowed_runners: BTreeMap<String, ShadowedRunnerInfo>,
    failed_unmanaged_runners: BTreeMap<String, (PathBuf, String)>,
    sources: SourceStamps,
    source_bytes: BTreeMap<PathBuf, Vec<u8>>,
    engine: Option<Sourced<EngineFile>>,
    providers: BTreeMap<String, Sourced<ProviderDefinition>>,
    runners: BTreeMap<String, Sourced<RunnerDefinition>>,
    permissions: BTreeMap<String, Sourced<PermissionSetDefinition>>,
    principals: BTreeMap<String, Sourced<PrincipalDefinition>>,
    agents: BTreeMap<String, Sourced<AgentRecord>>,
    effective_agents: BTreeMap<String, String>,
    workflows: BTreeMap<String, Sourced<WorkflowRecord>>,
    effective_workflows: BTreeMap<String, String>,
    plugins: BTreeMap<ConfigScope, Vec<crate::tree::Plugin>>,
    hooks: Vec<Sourced<tm_policy::hooks::Hook>>,
    engine_explain: Option<EngineExplainSources>,
    engine_overlay_paths: BTreeMap<String, EngineOverlaySource>,
}

impl Loader {
    fn new(global_root: PathBuf, project_root: Option<PathBuf>) -> Self {
        Self {
            global_root,
            project_root,
            errors: Vec::new(),
            agent_warnings: Vec::new(),
            runner_warnings: Vec::new(),
            invalid_agents: BTreeMap::new(),
            shadowed_runners: BTreeMap::new(),
            failed_unmanaged_runners: BTreeMap::new(),
            sources: SourceStamps::default(),
            source_bytes: BTreeMap::new(),
            engine: None,
            providers: BTreeMap::new(),
            runners: BTreeMap::new(),
            permissions: BTreeMap::new(),
            principals: BTreeMap::new(),
            agents: BTreeMap::new(),
            effective_agents: BTreeMap::new(),
            workflows: BTreeMap::new(),
            effective_workflows: BTreeMap::new(),
            plugins: BTreeMap::new(),
            hooks: Vec::new(),
            engine_explain: None,
            engine_overlay_paths: BTreeMap::new(),
        }
    }

    fn push_agent_warning(&mut self, scope: ConfigScope, id: Option<&str>, error: ConfigError) {
        self.agent_warnings.push(error.clone());
        if let Some(id) = id {
            self.invalid_agents
                .entry(format!("{}:{id}", scope.qualifier()))
                .or_default()
                .push(error);
        }
    }

    fn load(&mut self) {
        let global_root = self.global_root.clone();
        if let Ok(settings) = crate::tree::local_settings_path() {
            self.sources.record(&settings);
        }
        let fleet = match crate::tree::load_tree(&global_root, Some(&mut self.sources)) {
            Ok(document) => {
                self.load_document(&document, ConfigScope::Global);
                Some(document)
            }
            Err(error) => {
                self.errors.push(ConfigError::new(
                    global_root.join("fleet.ts"),
                    "/",
                    format!("{error:#}"),
                ));
                None
            }
        };
        self.load_principals();
        if let Some(project_root) = self.project_root.clone() {
            match crate::tree::project(&project_root, fleet.as_deref(), Some(&mut self.sources)) {
                Ok(document) => self.load_document(&document, ConfigScope::Project),
                Err(error) => {
                    self.errors
                        .push(ConfigError::new(&project_root, "/", format!("{error:#}")))
                }
            }
        }
        self.validate();
    }

    fn load_authorization(&mut self) {
        self.load();
    }

    /// identities the engine writes at enrollment, kept beside the tree and never part of it.
    fn load_principals(&mut self) {
        let root = self.global_root.clone();
        self.load_principals_file(&root.join("principals.yaml"));
        self.load_yaml_dir::<PrincipalDefinition>(&root.join("principals"), ConfigScope::Global);
    }

    fn load_document(&mut self, document: &crate::tree::Document, scope: ConfigScope) {
        for input in &document.inputs {
            if !self.sources.dirs.contains(input)
                && let Ok(bytes) = std::fs::read(input)
            {
                self.source_bytes.insert(input.clone(), bytes);
            }
        }
        let fleet = document.fleet_file();
        if scope == ConfigScope::Global {
            if let Ok(settings) = crate::tree::local_settings_path()
                && let Ok(bytes) = std::fs::read(&settings)
            {
                self.source_bytes.insert(settings, bytes);
            }
            match tm_machine::config_file::parse::<EngineFile>(document.engine.clone(), &fleet) {
                Ok(parsed) => {
                    self.engine_explain = Some(EngineExplainSources {
                        base_path: fleet.clone(),
                        base: document.engine.clone(),
                        overlays: BTreeMap::new(),
                    });
                    self.engine = Some(Sourced {
                        id: "engine".to_string(),
                        qualified_id: "global:engine".to_string(),
                        scope,
                        path: fleet.clone(),
                        value: parsed.value,
                    });
                }
                Err(error) => {
                    self.errors
                        .push(ConfigError::new(&fleet, "/settings", format!("{error:#}")))
                }
            }
            self.insert_values::<ProviderDefinition>(&document.transports, &fleet, scope);
            self.insert_values::<RunnerDefinition>(&document.runners, &fleet, scope);
        }
        self.insert_values::<PermissionSetDefinition>(&document.permissions, &fleet, scope);
        for (file, message) in &document.notices {
            let notice = ConfigError::new(file, "/", message.clone());
            self.push_agent_warning(scope, None, notice);
        }
        for (id, agent) in &document.agents {
            // one copy for the whole fleet: the global tree has it.
            if scope == ConfigScope::Project && agent.runs_once() {
                if !self.agents.contains_key(&format!("global:{id}")) {
                    let error = ConfigError::new(
                        document.original(&agent.file),
                        "/lifecycle/placement",
                        "an agent with scope 'network' needs its repository in projects.roots",
                    );
                    self.push_agent_warning(scope, Some(id), error);
                }
                continue;
            }
            match tm_machine::config_file::parse::<AgentDefinition>(
                agent.definition.clone(),
                &agent.file,
            ) {
                Ok(definition) => {
                    let qualified_id = format!("{}:{id}", scope.qualifier());
                    self.agents.insert(
                        qualified_id.clone(),
                        Sourced {
                            id: id.clone(),
                            qualified_id: qualified_id.clone(),
                            scope,
                            path: document.original(&agent.file),
                            value: AgentRecord {
                                definition: definition.value,
                                prompt: agent.instructions.trim().to_string(),
                                repository: agent.repository.clone(),
                            },
                        },
                    );
                    self.effective_agents.insert(id.clone(), qualified_id);
                }
                Err(error) => {
                    let error =
                        ConfigError::new(document.original(&agent.file), "/", format!("{error:#}"));
                    self.push_agent_warning(scope, Some(id), error);
                }
            }
        }
        for (id, command) in &document.scripts {
            let definition = match tm_machine::config_file::parse::<WorkflowDefinition>(
                command.definition.clone(),
                &command.file,
            ) {
                Ok(definition) => definition.value,
                Err(error) => {
                    self.errors
                        .push(ConfigError::new(&command.file, "/", format!("{error:#}")));
                    continue;
                }
            };
            let bytes = match std::fs::read(&command.file) {
                Ok(bytes) => bytes,
                Err(error) => {
                    self.errors.push(ConfigError::new(
                        &command.file,
                        "/",
                        format!("read command: {error}"),
                    ));
                    continue;
                }
            };
            let mut revision = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
            revision.update(b"team-machine-command-v1\0");
            revision.update(command.definition.to_string().as_bytes());
            revision.update(&[0xff]);
            revision.update(&bytes);
            let qualified_id = format!("{}:{id}", scope.qualifier());
            self.workflows.insert(
                qualified_id.clone(),
                Sourced {
                    id: id.clone(),
                    qualified_id: qualified_id.clone(),
                    scope,
                    path: document.original(&command.file),
                    value: WorkflowRecord {
                        definition,
                        module: command.file.clone(),
                        definition_revision: crate::crypto::hex(revision.finish().as_ref()),
                        script_sha256: crate::crypto::sha256_hex(&bytes),
                    },
                },
            );
            self.effective_workflows.insert(id.clone(), qualified_id);
        }
        self.plugins.insert(scope, document.plugins.clone());
        let hooks = serde_json::json!({ "hooks": document.hooks });
        match tm_policy::hooks::HookFile::from_value(&fleet, hooks) {
            Ok(file) => self.hooks.extend(file.hooks.into_iter().map(|hook| {
                Sourced {
                    id: hook.id.clone(),
                    qualified_id: format!("{}:{}", scope.qualifier(), hook.id),
                    scope,
                    path: hook
                        .module()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| fleet.clone()),
                    value: hook,
                }
            })),
            Err(error) => self
                .errors
                .push(ConfigError::new(&fleet, "/", format!("{error:#}"))),
        }
    }

    fn insert_values<T>(
        &mut self,
        values: &BTreeMap<String, serde_json::Value>,
        path: &Path,
        scope: ConfigScope,
    ) where
        T: DeserializeOwned + IntoLoadedDefinition,
    {
        for (id, value) in values {
            if let Err(message) = validate_id(id) {
                self.errors
                    .push(ConfigError::new(path, format!("/{id}"), message));
                continue;
            }
            match tm_machine::config_file::parse::<T>(value.clone(), path) {
                Ok(parsed) => T::insert(
                    self,
                    Sourced {
                        id: id.clone(),
                        qualified_id: format!("{}:{id}", scope.qualifier()),
                        scope,
                        path: path.to_path_buf(),
                        value: parsed.value,
                    },
                ),
                Err(error) => self.errors.push(ConfigError::new(
                    path,
                    format!("/{id}"),
                    format!("{error:#}"),
                )),
            }
        }
    }

    fn load_principals_file(&mut self, path: &Path) {
        let Some(file) = self.read_yaml::<PrincipalsFile>(path) else {
            return;
        };
        for (id, entry) in file.principals {
            if let Err(message) = validate_id(&id) {
                self.errors
                    .push(ConfigError::new(path, format!("/principals/{id}"), message));
                continue;
            }
            let scope = ConfigScope::Global;
            PrincipalDefinition::insert(
                self,
                Sourced {
                    qualified_id: format!("{}:{id}", scope.qualifier()),
                    id,
                    scope,
                    path: path.to_path_buf(),
                    value: PrincipalDefinition {
                        schema: file.schema,
                        kind: entry.kind,
                        subject: entry.subject,
                        permissions: entry.permissions,
                        description: entry.description,
                    },
                },
            );
        }
    }

    fn load_yaml_dir<T>(&mut self, dir: &Path, scope: ConfigScope)
    where
        T: DeserializeOwned + IntoLoadedDefinition,
    {
        let Some(entries) = self.sorted_entries(dir) else {
            return;
        };
        for entry in entries {
            let path = entry.path();
            let Some(is_file) = self.entry_is_file(&path) else {
                continue;
            };
            if !is_file {
                if self.entry_is_dir(&path) == Some(true) {
                    self.errors.push(ConfigError::new(
                        &path,
                        "/",
                        "definition must be a .yaml file",
                    ));
                }
                continue;
            }
            let extension = path.extension().and_then(|value| value.to_str());
            if extension != Some("yaml") {
                if matches!(extension, Some("yml" | "md" | "js")) {
                    self.errors.push(ConfigError::new(
                        &path,
                        "/",
                        "recognized definition uses a non-canonical extension; expected .yaml",
                    ));
                }
                continue;
            }
            let Some(id) = path.file_stem().and_then(|value| value.to_str()) else {
                self.errors
                    .push(ConfigError::new(&path, "/", "definition id is not UTF-8"));
                continue;
            };
            if let Err(message) = validate_id(id) {
                self.errors.push(ConfigError::new(&path, "/", message));
                continue;
            }
            let Some(value) = self.read_yaml::<T>(&path) else {
                continue;
            };
            let qualified_id = format!("{}:{id}", scope.qualifier());
            let sourced = Sourced {
                id: id.to_string(),
                qualified_id,
                scope,
                path,
                value,
            };
            T::insert(self, sourced);
        }
    }

    fn entry_is_file(&mut self, path: &Path) -> Option<bool> {
        self.entry_type_is(path, std::fs::Metadata::is_file, Path::is_file)
    }

    fn entry_is_dir(&mut self, path: &Path) -> Option<bool> {
        self.entry_type_is(path, std::fs::Metadata::is_dir, Path::is_dir)
    }

    // metadata follows symlinks like the Path predicates; a missing entry is absent and any other startup failure is a ConfigError, never false.
    fn entry_type_is(
        &mut self,
        path: &Path,
        test: fn(&std::fs::Metadata) -> bool,
        direct: fn(&Path) -> bool,
    ) -> Option<bool> {
        if !crate::diag::in_startup_progress() {
            return Some(direct(path));
        }
        let owned = path.to_path_buf();
        let metadata = match complete_with_progress_as(
            path,
            "entry",
            "config_entry",
            config_dir_startup_timeout(),
            move |progress| {
                let metadata = std::fs::metadata(&owned);
                progress();
                metadata
            },
        ) {
            Ok(metadata) => metadata,
            Err(error) => {
                self.errors.push(error);
                return None;
            }
        };
        match metadata {
            Ok(metadata) => Some(test(&metadata)),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                Some(false)
            }
            Err(error) => {
                self.errors.push(ConfigError::new(
                    path,
                    "/",
                    format!("read entry type: {error}"),
                ));
                None
            }
        }
    }

    fn read_bytes(&mut self, path: &Path) -> Option<std::io::Result<Vec<u8>>> {
        crate::diag::startup_path("config_file", path);
        let read = if crate::diag::in_startup_progress() {
            let owned = path.to_path_buf();
            match complete_with_progress_as(
                path,
                "file",
                "config_file",
                config_dir_startup_timeout(),
                move |progress| read_file_stamped(&owned, progress),
            ) {
                Ok((stamp, bytes)) => {
                    self.sources
                        .stamps
                        .entry(path.to_path_buf())
                        .or_insert(stamp);
                    bytes
                }
                Err(error) => {
                    // worker stalled: watch the path so its later change
                    // invalidates; None forces a reload when it exists.
                    self.sources
                        .stamps
                        .entry(path.to_path_buf())
                        .or_insert(None);
                    self.errors.push(error);
                    return None;
                }
            }
        } else {
            self.sources.record(path);
            std::fs::read(path)
        };
        Some(read)
    }

    fn read_yaml<T: DeserializeOwned>(&mut self, path: &Path) -> Option<T> {
        self.read_yaml_document(path).map(|document| document.value)
    }

    fn read_yaml_document<T: DeserializeOwned>(
        &mut self,
        path: &Path,
    ) -> Option<tm_machine::config_file::Document<T>> {
        let read = self.read_bytes(path)?;
        let bytes = match read {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => {
                self.errors.push(ConfigError::new(
                    path,
                    "/",
                    format!("read definition: {error}"),
                ));
                return None;
            }
        };
        self.source_bytes.insert(path.to_path_buf(), bytes.clone());
        match serde_yaml::from_slice::<serde_json::Value>(&bytes)
            .map_err(anyhow::Error::from)
            .and_then(|raw| {
                tm_machine::config_file::parse_with(
                    raw,
                    path,
                    serde_yaml::Deserializer::from_slice(&bytes),
                )
            }) {
            Ok(document) => Some(document),
            Err(error) => {
                self.errors.push(ConfigError::new(
                    path,
                    "/",
                    format!("parse YAML: {error:#}"),
                ));
                None
            }
        }
    }

    fn sorted_entries(&mut self, dir: &Path) -> Option<Vec<std::fs::DirEntry>> {
        crate::diag::startup_path("config_directory", dir);
        // recorded before the read so a directory that does not exist yet is
        // still watched; its later creation is a configuration change.
        self.sources.dirs.insert(dir.to_path_buf());
        let (entries, captured) = if crate::diag::in_startup_progress() {
            let path = dir.to_path_buf();
            let stamped =
                match complete_with_progress(dir, config_dir_startup_timeout(), move |progress| {
                    read_directory_stamped(&path, progress)
                }) {
                    Ok(stamped) => stamped,
                    Err(error) => {
                        self.sources.stamps.entry(dir.to_path_buf()).or_insert(None);
                        self.errors.push(error);
                        return None;
                    }
                };
            self.sources
                .stamps
                .entry(dir.to_path_buf())
                .or_insert(stamped.dir_stamp);
            (stamped.entries, Some(stamped.entry_stamps))
        } else {
            self.sources.record(dir);
            (read_directory(dir, &mut || {}), None)
        };
        let entries = match entries {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => {
                self.errors.push(ConfigError::new(
                    dir,
                    "/",
                    format!("read directory: {error}"),
                ));
                return None;
            }
        };
        let mut valid = Vec::new();
        for entry in entries {
            match entry {
                Ok(entry) => valid.push(entry),
                Err(error) => self.errors.push(ConfigError::new(
                    dir,
                    "/",
                    format!("read directory entry: {error}"),
                )),
            }
        }
        if let Some(captured) = captured {
            for (path, stamp) in captured {
                self.sources.stamps.entry(path).or_insert(stamp);
            }
        } else {
            for entry in &valid {
                self.sources.record(&entry.path());
            }
        }
        valid.sort_by_key(std::fs::DirEntry::file_name);
        Some(valid)
    }

    fn validate_runner_adapter(
        &self,
        path: &Path,
        prefix: &str,
        adapter: &str,
        account_provider: Option<&str>,
        errors: &mut Vec<ConfigError>,
    ) {
        use crate::accounts::{AccountAdapter, AccountProvider};
        use crate::harness::Harness;

        if !Harness::parse(adapter)
            .is_some_and(|harness| harness != Harness::Other && harness.as_str() == adapter)
        {
            errors.push(ConfigError::new(
                path,
                format!("{prefix}/adapter"),
                format!("unknown adapter `{adapter}`"),
            ));
            return;
        }
        if let Some(id) = account_provider
            && !AccountProvider::parse(id).is_ok_and(|provider| {
                provider.as_str() == id
                    && match provider.adapter() {
                        AccountAdapter::Unsupported => self
                            .engine
                            .as_ref()
                            .is_some_and(|engine| engine.value.accounts.providers.contains_key(id)),
                        _ => id == adapter,
                    }
            })
        {
            errors.push(ConfigError::new(
                path,
                format!("{prefix}/account_provider"),
                format!("adapter `{adapter}` cannot use account provider `{id}`"),
            ));
        }
    }

    fn validate(&mut self) {
        let mut errors = Vec::new();
        let mut unresolved_members: Vec<(String, String, ConfigError)> = Vec::new();
        let model_catalog = crate::launch_shorthand::ModelCatalog::from_runner_options(
            self.runners
                .iter()
                .map(|(id, runner)| (id.as_str(), &runner.value.options)),
        );
        if let Some(engine) = &self.engine {
            require_schema(engine.value.schema, &engine.path, "/schema", &mut errors);
            if let Some(filter) = &engine.value.diagnostics.log_filter
                && let Err(error) = tracing_subscriber::EnvFilter::try_new(filter)
            {
                let path = self
                    .engine_overlay_paths
                    .get("engine/diagnostics/log_filter")
                    .map(|source| &source.path)
                    .unwrap_or(&engine.path);
                errors.push(ConfigError::new(
                    path,
                    "/diagnostics/log_filter",
                    error.to_string(),
                ));
            }
            errors.extend(validate_accounts_settings(
                &engine.value.accounts,
                &engine.path,
            ));
            let governor = &engine.value.load_governor;
            let classes = governor
                .heavy_jobs
                .iter()
                .enumerate()
                .map(|(index, class)| (format!("heavy_jobs/{index}/processes"), &class.processes));
            for (list, rules) in [
                ("protect".to_string(), &governor.protect),
                ("pass_through".to_string(), &governor.pass_through),
            ]
            .into_iter()
            .chain(classes)
            {
                for (index, rule) in rules.iter().enumerate() {
                    if let Err(message) = rule.compile() {
                        errors.push(ConfigError::new(
                            &engine.path,
                            format!("/load_governor/{list}/{index}"),
                            message,
                        ));
                    }
                }
            }
            if let Some(duration) = &engine.value.worktree.exit_idle
                && !crate::timeutil::parse_duration_ms(duration).is_ok_and(|ms| ms != u64::MAX)
            {
                let path = self
                    .engine_overlay_paths
                    .get("engine/worktree/exit_idle")
                    .map(|source| &source.path)
                    .unwrap_or(&engine.path);
                errors.push(ConfigError::new(
                    path,
                    "/worktree/exit_idle",
                    "expected a finite duration such as 10m or 0s",
                ));
            }
            let validate_machine_entry =
                |section: &str,
                 name: &str,
                 entry: &MachinePolicyOverride,
                 errors: &mut Vec<ConfigError>| {
                    for pattern in entry.exec_refusals.keys() {
                        if let Err(error) = regex::Regex::new(pattern) {
                            errors.push(ConfigError::new(
                                &engine.path,
                                format!("/{section}/{name}/exec_refusals"),
                                error.to_string(),
                            ));
                        }
                    }
                    let mut validate = |role: Option<&str>, field, value: Option<f64>, maximum| {
                        if let Some(value) = value
                            && (!value.is_finite() || !(0.0..=maximum).contains(&value))
                        {
                            let path = match role {
                                Some(role) => {
                                    format!("/{section}/{name}/admission_by_role/{role}/{field}")
                                }
                                None => format!("/{section}/{name}/{field}"),
                            };
                            errors.push(ConfigError::new(
                                &engine.path,
                                path,
                                format!("value must be finite and between 0 and {maximum}"),
                            ));
                        }
                    };
                    for (field, value, maximum) in [
                        ("minimum_free_disk_gib", entry.minimum_free_disk_gib, 1e6),
                        (
                            "maintenance_free_disk_gib",
                            entry.maintenance_free_disk_gib,
                            1e6,
                        ),
                        (
                            "minimum_home_free_disk_gib",
                            entry.minimum_home_free_disk_gib,
                            1e6,
                        ),
                        (
                            "existing_agent_disk_reserve_percent",
                            entry.existing_agent_disk_reserve_percent,
                            100.0,
                        ),
                        (
                            "maximum_external_disk_used_percent",
                            entry.maximum_external_disk_used_percent,
                            100.0,
                        ),
                    ] {
                        validate(None, field, value, maximum);
                    }
                    for (role, rule) in &entry.admission_by_role {
                        validate(
                            Some(role),
                            "minimum_free_disk_gib",
                            rule.minimum_free_disk_gib,
                            1e6,
                        );
                        validate(
                            Some(role),
                            "minimum_home_free_disk_gib",
                            rule.minimum_home_free_disk_gib,
                            1e6,
                        );
                        validate(
                            Some(role),
                            "minimum_cpu_idle_percent",
                            rule.minimum_cpu_idle_percent,
                            100.0,
                        );
                    }
                };
            for (pool, entry) in &engine.value.machine_pools {
                errors.push_if(
                    entry.pool.is_some(),
                    &engine.path,
                    format!("/machine_pools/{pool}/pool"),
                    "a machine pool cannot inherit from another pool",
                );
                validate_machine_entry("machine_pools", pool, entry, &mut errors);
            }
            for (machine, entry) in &engine.value.machines {
                if let Some(pool) = &entry.pool
                    && !engine
                        .value
                        .machine_pools
                        .keys()
                        .any(|key| key.eq_ignore_ascii_case(pool))
                {
                    errors.push(ConfigError::new(
                        &engine.path,
                        format!("/machines/{machine}/pool"),
                        format!("unknown machine pool `{pool}`"),
                    ));
                }
                validate_machine_entry("machines", machine, entry, &mut errors);
            }
            if let Err(error) =
                tm_policy::validate_model_effort_rules(&engine.value.windows.heavy_no_cpu_pause)
            {
                errors.push(ConfigError::new(
                    &engine.path,
                    "/windows/heavy_no_cpu_pause",
                    format!("{error:#}"),
                ));
            }
            errors.push_if(
                engine
                    .value
                    .windows
                    .mac_dispatcher
                    .as_ref()
                    .is_some_and(|path| path.as_os_str().is_empty()),
                &engine.path,
                "/windows/mac_dispatcher",
                "dispatcher path must not be empty",
            );
            for (path, environment) in [
                (
                    "windows/local_heavy_environment",
                    &engine.value.windows.local_heavy_environment,
                ),
                (
                    "execution/peer_environment",
                    &engine.value.execution.peer_environment,
                ),
            ] {
                for (name, value) in environment {
                    errors.push_if(
                        !valid_environment_name(name)
                            || value.contains('\0')
                            || matches!(name.as_str(), "TM_WINDOW" | "TM_HEAVY_DATA_DIR"),
                        &engine.path,
                        format!("/{path}/{name}"),
                        "environment requires a valid name, a value without null bytes, and cannot replace window protocol fields",
                    );
                }
            }
            errors.push_if(
                engine
                    .value
                    .disk
                    .cleanup_minimum_idle_percent
                    .is_some_and(|percent| !(0.0..=100.0).contains(&percent)),
                &engine.path,
                "/disk/cleanup_minimum_idle_percent",
                "must be between 0 and 100",
            );
            if let Some(inventory) = &engine.value.disk.inventory {
                for (index, name) in inventory.discover_child_directories.iter().enumerate() {
                    let mut components = Path::new(name).components();
                    errors.push_if(
                        !matches!(components.next(), Some(std::path::Component::Normal(_)))
                            || components.next().is_some(),
                        &engine.path,
                        format!("/disk/inventory/discover_child_directories/{index}"),
                        "must be a directory name",
                    );
                }
            }
            if let Some(settings) = &engine.value.disk.maintenance {
                for (field, value) in [
                    ("sample_secs", settings.sample_secs),
                    ("every_secs", settings.every_secs),
                    ("trigger_cooldown_secs", settings.trigger_cooldown_secs),
                    ("timeout_secs", settings.timeout_secs),
                ] {
                    errors.push_if(
                        value == 0,
                        &engine.path,
                        format!("/disk/maintenance/{field}"),
                        "duration must be positive",
                    );
                }
                errors.push_if(
                    !settings.trigger_free_gib.is_finite() || settings.trigger_free_gib < 0.0,
                    &engine.path,
                    "/disk/maintenance/trigger_free_gib",
                    "free-space trigger must be finite and nonnegative",
                );
                for (field, command) in [
                    ("command", &settings.command),
                    ("preview_command", &settings.preview_command),
                ] {
                    errors.push_if(
                        command
                            .first()
                            .is_none_or(|program| program.trim().is_empty()),
                        &engine.path,
                        format!("/disk/maintenance/{field}"),
                        "command must name an executable",
                    );
                }
                errors.push_if(
                    settings.working_directory.as_os_str().is_empty(),
                    &engine.path,
                    "/disk/maintenance/working_directory",
                    "working directory must not be empty",
                );
                errors.push_if(
                    settings.machines.iter().any(|name| name.trim().is_empty()),
                    &engine.path,
                    "/disk/maintenance/machines",
                    "machine selector must not be empty",
                );
            }
            for root in &engine.value.disk.cache_roots {
                if root.is_empty() {
                    errors.push(ConfigError::new(
                        &engine.path,
                        "/disk/cache_roots",
                        "cache root must not be empty",
                    ));
                    break;
                }
            }
            for (field, value, maximum) in [
                (
                    "history_page_kb",
                    engine.value.terminal.history_page_kb,
                    MAX_TERMINAL_HISTORY_PAGE_KB,
                ),
                (
                    "scrollback_mb",
                    engine.value.terminal.scrollback_mb,
                    MAX_TERMINAL_SCROLLBACK_MB,
                ),
                (
                    "pty_log_max_mb",
                    engine.value.terminal.pty_log_max_mb,
                    MAX_TERMINAL_PTY_LOG_MB,
                ),
            ] {
                if let Some(value) = value
                    && (value == 0 || value > maximum)
                {
                    errors.push(ConfigError::new(
                        &engine.path,
                        format!("/terminal/{field}"),
                        format!("value must be between 1 and the engine maximum {maximum}"),
                    ));
                }
            }
            for (field, days) in [
                ("retention_days", engine.value.search.retention_days),
                ("job_retention_days", engine.value.search.job_retention_days),
            ] {
                if let Some(days) = days
                    && (days == 0 || days > MAX_SEARCH_RETENTION_DAYS)
                {
                    errors.push(ConfigError::new(
                        &engine.path,
                        format!("/search/{field}"),
                        format!(
                            "value must be between 1 and the engine maximum {MAX_SEARCH_RETENTION_DAYS}"
                        ),
                    ));
                }
            }
            if let Some(reference) = engine.value.authorization.default_permissions.as_deref()
                && resolve_definition_ref(reference, ConfigScope::Global, &self.permissions)
                    .is_none_or(|id| !id.starts_with("global:"))
            {
                let path = self
                    .engine_overlay_paths
                    .get("engine/authorization/default_permissions")
                    .map(|source| &source.path)
                    .unwrap_or(&engine.path);
                errors.push(ConfigError::new(
                    path,
                    "/authorization/default_permissions",
                    format!("must name a configured global permission set, found `{reference}`"),
                ));
            }
            if let Some(ttl) = engine.value.authorization.session_actor_ttl_ms
                && (ttl == 0 || ttl > crate::authorization::MAX_SESSION_ACTOR_TTL_MS)
            {
                errors.push(ConfigError::new(
                    &engine.path,
                    "/authorization/session_actor_ttl_ms",
                    format!(
                        "value must be between 1 and the engine maximum {}",
                        crate::authorization::MAX_SESSION_ACTOR_TTL_MS
                    ),
                ));
            }
            for (index, item) in engine.value.presentation.dock.iter().enumerate() {
                let named = [&item.view, &item.agent, &item.symbol];
                if item.view.is_some() == item.agent.is_some() {
                    errors.push(ConfigError::new(
                        &engine.path,
                        format!("/presentation/dock/{index}"),
                        "dock item must name exactly one of view or profile",
                    ));
                } else if named
                    .iter()
                    .any(|value| value.as_deref().is_some_and(|v| v.trim().is_empty()))
                {
                    errors.push(ConfigError::new(
                        &engine.path,
                        format!("/presentation/dock/{index}"),
                        "dock item values must not be empty",
                    ));
                }
            }
            if let Some(agent) = engine.value.lane_profile.as_deref()
                && (!agent.starts_with("global:") || !self.agents.contains_key(agent))
            {
                let path = self
                    .engine_overlay_paths
                    .get("engine/lane_profile")
                    .map(|source| &source.path)
                    .unwrap_or(&engine.path);
                errors.push(ConfigError::new(
                    path,
                    "/lane_profile",
                    format!("unknown global agent `{agent}`"),
                ));
            }
            for (group, definition) in &engine.value.runner_groups {
                let group_path = self
                    .engine_overlay_paths
                    .get(&format!("engine/runner_groups/{group}"))
                    .map(|source| &source.path)
                    .unwrap_or(&engine.path);
                if let Err(message) = validate_id(group) {
                    errors.push(ConfigError::new(
                        group_path,
                        format!("/runner_groups/{group}"),
                        message,
                    ));
                }
                errors.push_if(
                    definition.runners.is_empty(),
                    group_path,
                    format!("/runner_groups/{group}"),
                    "runner group must contain at least one runner",
                );
                let mut seen = BTreeSet::new();
                for runner in &definition.runners {
                    errors.push_if(
                        !seen.insert(runner),
                        group_path,
                        format!("/runner_groups/{group}"),
                        format!("runner `{runner}` appears more than once"),
                    );
                    let member = runner.strip_prefix("model:").unwrap_or(runner);
                    if let Some(reference) = runner.strip_prefix("group:") {
                        errors.push_if(
                            !engine.value.runner_groups.contains_key(reference),
                            group_path,
                            format!("/runner_groups/{group}"),
                            format!("unknown runner group `{reference}`"),
                        );
                        continue;
                    }
                    if runner.starts_with("profile:")
                        || self.effective_agents.contains_key(runner)
                        || self.agents.contains_key(runner)
                    {
                        continue;
                    }
                    if self.runners.contains_key(member) {
                    } else if let Ok(spec) = crate::launch_shorthand::resolve_runner_spec_lookup(
                        member,
                        |r| self.runners.contains_key(r),
                        |g| engine.value.runner_groups.contains_key(g),
                        &model_catalog,
                    ) {
                        if spec.group.is_some() {
                            continue;
                        } else if let Some(base_id) = spec.runner.as_deref()
                            && let Some(base_runner) = self.runners.get(base_id)
                        {
                            let shadow = self.shadowed_runners.get(base_id);
                            let runner_note = shadow
                                .map(|s| {
                                    format!(
                                        " (from unmanaged file {} shadowing {})",
                                        s.unmanaged_path.display(),
                                        s.managed_variant
                                    )
                                })
                                .unwrap_or_default();
                            for (option_id, value) in &spec.options {
                                match base_runner.value.options.get(option_id) {
                                    Some(option) if option_accepts(option, value) => {}
                                    Some(_) => {
                                        unresolved_members.push((group.clone(), runner.clone(), ConfigError::new(
                                            group_path,
                                            format!("/runner_groups/{group}"),
                                            format!(
                                                "runner `{runner}`{runner_note} option `{option_id}` does not accept `{value}`"
                                            ),
                                        )));
                                    }
                                    None => {
                                        unresolved_members.push((group.clone(), runner.clone(), ConfigError::new(
                                            group_path,
                                            format!("/runner_groups/{group}"),
                                            format!("runner `{runner}`{runner_note} does not expose option `{option_id}`"),
                                        )));
                                    }
                                }
                            }
                        } else {
                            let unmanaged_info = self.failed_unmanaged_runners.get(runner);
                            let msg = if let Some((path, variant)) = unmanaged_info {
                                format!(
                                    "unknown runner `{runner}` (failed to load from unmanaged file {} shadowing {variant})",
                                    path.display()
                                )
                            } else {
                                format!("unknown runner `{runner}`")
                            };
                            unresolved_members.push((
                                group.clone(),
                                runner.clone(),
                                ConfigError::new(
                                    group_path,
                                    format!("/runner_groups/{group}"),
                                    msg,
                                ),
                            ));
                        }
                    } else {
                        let unmanaged_info = self.failed_unmanaged_runners.get(runner);
                        let msg = if let Some((path, variant)) = unmanaged_info {
                            format!(
                                "unknown runner `{runner}` (failed to load from unmanaged file {} shadowing {variant})",
                                path.display()
                            )
                        } else {
                            format!("unknown runner `{runner}`")
                        };
                        unresolved_members.push((
                            group.clone(),
                            runner.clone(),
                            ConfigError::new(group_path, format!("/runner_groups/{group}"), msg),
                        ));
                    }
                }
            }
            for (group, permission_set) in &engine.value.group_permissions {
                let group_path = self
                    .engine_overlay_paths
                    .get(&format!("engine/group_permissions/{group}"))
                    .map(|source| &source.path)
                    .unwrap_or(&engine.path);
                if let Err(message) = validate_id(group) {
                    errors.push(ConfigError::new(
                        group_path,
                        format!("/group_permissions/{group}"),
                        message,
                    ));
                }
                errors.push_if(
                    resolve_definition_ref(permission_set, ConfigScope::Global, &self.permissions)
                        .is_none(),
                    group_path,
                    format!("/group_permissions/{group}"),
                    format!("unknown permission set `{permission_set}`"),
                );
            }
            for (model, group) in &engine.value.model_permission_groups {
                if !engine.value.group_permissions.contains_key(group) {
                    let path = self
                        .engine_overlay_paths
                        .get(&format!("engine/model_permission_groups/{model}"))
                        .map(|source| &source.path)
                        .unwrap_or(&engine.path);
                    errors.push(ConfigError::new(
                        path,
                        format!("/model_permission_groups/{model}"),
                        format!("group `{group}` has no default permission set"),
                    ));
                }
            }
            for group in &engine.value.model_permission_floor_groups {
                if !engine.value.group_permissions.contains_key(group) {
                    let key = "engine/model_permission_floor_groups";
                    errors.push(ConfigError::new(
                        self.engine_overlay_paths
                            .get(key)
                            .map(|source| &source.path)
                            .unwrap_or(&engine.path),
                        "/model_permission_floor_groups",
                        format!("group `{group}` has no default permission set"),
                    ));
                }
            }
        }

        for provider in self.providers.values() {
            require_schema(
                provider.value.schema,
                &provider.path,
                "/schema",
                &mut errors,
            );
            let expected_account_provider = match provider.value.adapter {
                ProviderAdapter::CodexSubscription => Some("codex"),
                ProviderAdapter::GrokSubscription => Some("grok"),
                ProviderAdapter::VercelGateway
                | ProviderAdapter::OpenaiCompatible
                | ProviderAdapter::Anthropic => None,
            };
            if provider.value.account_provider.as_deref() != expected_account_provider {
                errors.push(ConfigError::new(
                    &provider.path,
                    "/account_provider",
                    match expected_account_provider {
                        Some(expected) => format!(
                            "provider adapter `{:?}` requires account provider `{expected}`",
                            provider.value.adapter
                        ),
                        None => format!(
                            "provider adapter `{:?}` does not use an account provider",
                            provider.value.adapter
                        ),
                    },
                ));
            }
            if let ProviderCredentialOwner::Machine { .. } = &provider.value.credential_owner {
                errors.push(ConfigError::new(
                    &provider.path,
                    "/credential_owner",
                    "machine credential owners require the fleet inference transport, which is not available yet; use kind: local",
                ));
            }
            match provider.value.endpoint.as_deref() {
                Some(endpoint) => match reqwest::Url::parse(endpoint) {
                    Ok(url) if matches!(url.scheme(), "http" | "https") => {}
                    Ok(_) => errors.push(ConfigError::new(
                        &provider.path,
                        "/endpoint",
                        "provider endpoint must use http or https",
                    )),
                    Err(error) => errors.push(ConfigError::new(
                        &provider.path,
                        "/endpoint",
                        format!("invalid provider endpoint: {error}"),
                    )),
                },
                None if matches!(
                    provider.value.adapter,
                    ProviderAdapter::OpenaiCompatible | ProviderAdapter::Anthropic
                ) =>
                {
                    errors.push(ConfigError::new(
                        &provider.path,
                        "/endpoint",
                        format!(
                            "provider adapter `{:?}` requires an endpoint",
                            provider.value.adapter
                        ),
                    ));
                }
                None => {}
            }
            errors.push_if(
                matches!(
                    provider.value.adapter,
                    ProviderAdapter::OpenaiCompatible | ProviderAdapter::Anthropic
                ) && provider.value.required_environment.is_empty(),
                &provider.path,
                "/required_environment",
                "compatible provider requires required_environment with the API key variable",
            );
            errors.push_if(
                provider.value.presentation.label.trim().is_empty(),
                &provider.path,
                "/presentation/label",
                "presentation label must not be empty",
            );
            let mut required = BTreeSet::new();
            for name in &provider.value.required_environment {
                errors.push_if(
                    !valid_environment_name(name),
                    &provider.path,
                    "/required_environment",
                    format!("invalid environment name `{name}`"),
                );
                errors.push_if(
                    !required.insert(name),
                    &provider.path,
                    "/required_environment",
                    format!("environment name `{name}` appears more than once"),
                );
            }
            for name in provider.value.environment.keys() {
                errors.push_if(
                    !valid_environment_name(name),
                    &provider.path,
                    format!("/environment/{name}"),
                    format!("invalid environment name `{name}`"),
                );
            }
        }

        for runner in self.runners.values() {
            require_schema(runner.value.schema, &runner.path, "/schema", &mut errors);
            self.validate_runner_adapter(
                &runner.path,
                "",
                &runner.value.adapter,
                runner.value.account_provider.as_deref(),
                &mut errors,
            );
            if runner.value.harnesses.is_empty() {
                errors.push_if(
                    runner.value.options.contains_key("harness"),
                    &runner.path,
                    "/options/harness",
                    "harness is reserved for a runner with alternate harnesses",
                );
                errors.push_if(
                    runner.value.defaults.contains_key("harness"),
                    &runner.path,
                    "/defaults/harness",
                    "harness is reserved for a runner with alternate harnesses",
                );
            } else {
                let choices = runner.value.options.get("harness");
                errors.push_if(
                    choices.is_none_or(|schema| schema.kind != RunnerOptionKind::Enum),
                    &runner.path,
                    "/options/harness",
                    "alternate harnesses require an enum harness option",
                );
                let selected = runner.value.defaults.get("harness");
                errors.push_if(
                    selected != Some(&OptionValue::String(runner.value.adapter.clone())),
                    &runner.path,
                    "/defaults/harness",
                    format!(
                        "alternate harnesses must default to the top-level adapter `{}`",
                        runner.value.adapter
                    ),
                );
                let choice_ids = choices
                    .filter(|schema| schema.kind == RunnerOptionKind::Enum)
                    .map(|schema| {
                        schema
                            .values
                            .iter()
                            .filter_map(|choice| match &choice.value {
                                OptionValue::String(value) => Some(value.as_str()),
                                OptionValue::Boolean(_) => None,
                            })
                            .collect::<BTreeSet<_>>()
                    })
                    .unwrap_or_default();
                for adapter in runner.value.adapters() {
                    errors.push_if(
                        !choice_ids.contains(adapter),
                        &runner.path,
                        "/options/harness",
                        format!("harness option does not offer configured adapter `{adapter}`"),
                    );
                }
                for choice in &choice_ids {
                    errors.push_if(
                        !runner.value.adapters().contains(choice),
                        &runner.path,
                        "/options/harness",
                        format!("harness option `{choice}` has no configured harness"),
                    );
                }
            }
            for (id, harness) in &runner.value.harnesses {
                let prefix = format!("/harnesses/{id}");
                errors.push_if(
                    id == &runner.value.adapter,
                    &runner.path,
                    &prefix,
                    "the top-level adapter is already the default harness",
                );
                errors.push_if(
                    id != &harness.adapter,
                    &runner.path,
                    format!("{prefix}/adapter"),
                    format!(
                        "harness key `{id}` must match adapter `{}`",
                        harness.adapter
                    ),
                );
                self.validate_runner_adapter(
                    &runner.path,
                    &prefix,
                    &harness.adapter,
                    harness.account_provider.as_deref(),
                    &mut errors,
                );
                errors.push_if(
                    harness.command.is_empty()
                        || harness
                            .command
                            .iter()
                            .any(|argument| argument.trim().is_empty()),
                    &runner.path,
                    format!("{prefix}/command"),
                    "process command must contain non-empty argv values",
                );
                let mut required_environment = BTreeSet::new();
                for name in &harness.required_environment {
                    errors.push_if(
                        !valid_environment_name(name),
                        &runner.path,
                        format!("{prefix}/required_environment"),
                        format!("invalid environment name `{name}`"),
                    );
                    errors.push_if(
                        !required_environment.insert(name),
                        &runner.path,
                        format!("{prefix}/required_environment"),
                        format!("environment name `{name}` appears more than once"),
                    );
                }
                for name in harness.environment.keys() {
                    errors.push_if(
                        !valid_environment_name(name),
                        &runner.path,
                        format!("{prefix}/environment/{name}"),
                        format!("invalid environment name `{name}`"),
                    );
                }
                if let Some(sign_in) = &harness.sign_in
                    && sign_in.all_paths().is_empty()
                {
                    errors.push(ConfigError::new(
                        &runner.path,
                        format!("{prefix}/sign_in/path"),
                        "sign_in must declare at least one credential path",
                    ));
                }
            }
            if let Some(duration) = runner.value.idle_finish.as_deref()
                && !crate::timeutil::parse_duration_ms(duration).is_ok_and(|ms| ms > 0)
            {
                errors.push(ConfigError::new(
                    &runner.path,
                    "/idle_finish",
                    "duration must be a positive number followed by s, m, h, or d",
                ));
            }
            if let Some(tokens) = runner.value.compact_at {
                let valid = tokens > 0
                    && runner.value.adapters().into_iter().all(|adapter| {
                        crate::harness::Harness::parse(adapter)
                            .is_some_and(crate::harness::Harness::supports_native_compaction)
                    })
                    && runner
                        .value
                        .compaction
                        .as_ref()
                        .is_none_or(|c| tokens < c.context_window);
                errors.push_if(
                    !valid,
                    &runner.path, "/compact_at", "compact_at must be positive, below the configured context_window, and use a harness with native compaction"
                );
                errors.push_if(
                    runner.value.compaction.is_some(),
                    &runner.path,
                    "/compact_at",
                    "set compact_at once: use compaction.compact_at when declaring context_window",
                );
            }
            if let Some(compaction) = &runner.value.compaction {
                if let Some(adapter) = runner.value.adapters().into_iter().find(|adapter| {
                    !crate::harness::Harness::parse(adapter)
                        .is_some_and(crate::harness::Harness::supports_native_compaction)
                }) {
                    errors.push(ConfigError::new(
                        &runner.path,
                        "/compaction",
                        format!("harness `{adapter}` does not support native compaction"),
                    ));
                } else if let Err(message) = compaction.validate() {
                    errors.push(ConfigError::new(&runner.path, "/compaction", message));
                }
            }
            if let Some(sign_in) = &runner.value.sign_in
                && sign_in.all_paths().is_empty()
            {
                errors.push(ConfigError::new(
                    &runner.path,
                    "/sign_in/path",
                    "sign_in must declare at least one credential path",
                ));
            }
            errors.push_if(
                runner.value.request_body.is_some(),
                &runner.path,
                "/request_body",
                format!(
                    "adapter `{}` does not register a request_body schema",
                    runner.value.adapter
                ),
            );
            match &runner.value.execution {
                RunnerExecution::Process => {
                    errors.push_if(
                        runner.value.provider.is_some(),
                        &runner.path,
                            "/provider",
                            "process runner owns its provider transport and cannot select a Team Machine provider route",
                    );
                    errors.push_if(
                        runner.value.command.is_empty()
                            || runner
                                .value
                                .command
                                .iter()
                                .any(|argument| argument.trim().is_empty()),
                        &runner.path,
                        "/command",
                        "process command must contain non-empty argv values",
                    );
                    errors.push_if(
                        runner.value.adapter == "fx",
                        &runner.path,
                        "/execution",
                        "fx is embedded in tm and cannot run as a process adapter",
                    );
                }
                RunnerExecution::Embedded { engine } => {
                    errors.push_if(
                        !runner.value.harnesses.is_empty(),
                        &runner.path,
                        "/harnesses",
                        "alternate harnesses require a process runner",
                    );
                    let valid_engine = matches!(
                        (runner.value.adapter.as_str(), *engine),
                        ("fx", EmbeddedEngine::Fx)
                            | ("grok", EmbeddedEngine::Grok)
                            | ("agy", EmbeddedEngine::Acp)
                    );
                    errors.push_if(
                        !valid_engine,
                        &runner.path,
                        "/execution/engine",
                        "embedded engine must match its runner adapter",
                    );
                    errors.push_if(
                        *engine == EmbeddedEngine::Fx && !runner.value.command.is_empty(),
                        &runner.path,
                        "/command",
                        "embedded fx runner command must be empty",
                    );
                    errors.push_if(
                        *engine != EmbeddedEngine::Fx
                            && (runner.value.command.is_empty()
                                || runner
                                    .value
                                    .command
                                    .iter()
                                    .any(|argument| argument.trim().is_empty())),
                        &runner.path,
                        "/command",
                        "embedded ACP runner requires a non-empty command",
                    );
                    errors.push_if(
                        *engine != EmbeddedEngine::Fx && runner.value.mode != RunnerMode::Control,
                        &runner.path,
                        "/mode",
                        "embedded ACP sessions require control mode",
                    );
                    match (*engine, runner.value.provider.as_deref()) {
                        (EmbeddedEngine::Acp | EmbeddedEngine::Grok, None) => {}
                        (EmbeddedEngine::Acp | EmbeddedEngine::Grok, Some(_)) => {
                            errors.push(ConfigError::new(
                                &runner.path,
                                "/provider",
                                "the ACP child owns its provider transport",
                            ))
                        }
                        (EmbeddedEngine::Fx, Some(provider))
                            if self.providers.contains_key(provider) => {}
                        (EmbeddedEngine::Fx, Some(provider)) => errors.push(ConfigError::new(
                            &runner.path,
                            "/provider",
                            format!("unknown provider route `{provider}`"),
                        )),
                        (EmbeddedEngine::Fx, None) => errors.push(ConfigError::new(
                            &runner.path,
                            "/provider",
                            "embedded runner requires a provider route",
                        )),
                    }
                }
            }
            errors.push_if(
                runner.value.presentation.label.trim().is_empty(),
                &runner.path,
                "/presentation/label",
                "presentation label must not be empty",
            );
            errors.push_if(
                runner
                    .value
                    .presentation
                    .provider
                    .as_deref()
                    .is_some_and(|provider| provider.trim().is_empty()),
                &runner.path,
                "/presentation/provider",
                "presentation provider must not be empty",
            );
            let mut environment_names = BTreeSet::new();
            for name in &runner.value.required_environment {
                errors.push_if(
                    !valid_environment_name(name),
                    &runner.path,
                    "/required_environment",
                    format!("invalid environment name `{name}`"),
                );
                errors.push_if(
                    !environment_names.insert(name),
                    &runner.path,
                    "/required_environment",
                    format!("environment name `{name}` appears more than once"),
                );
            }
            for name in runner.value.environment.keys() {
                errors.push_if(
                    !valid_environment_name(name),
                    &runner.path,
                    format!("/environment/{name}"),
                    format!("invalid environment name `{name}`"),
                );
            }
            for (option_id, option) in &runner.value.options {
                if let Err(message) = validate_id(option_id) {
                    errors.push(ConfigError::new(
                        &runner.path,
                        format!("/options/{option_id}"),
                        message,
                    ));
                }
                errors.push_if(
                    option.label.trim().is_empty(),
                    &runner.path,
                    format!("/options/{option_id}/label"),
                    "option label must not be empty",
                );
                let supported = option_id == "harness" && runner.value.has_selectable_harness()
                    || match runner.value.adapter.as_str() {
                        "claude" => matches!(option_id.as_str(), "model" | "effort" | "approval"),
                        "codex" => matches!(
                            option_id.as_str(),
                            "model" | "effort" | "service-tier" | "approval"
                        ),
                        "fx" => matches!(
                            option_id.as_str(),
                            "model" | "effort" | "service-tier" | "approval" | "tools"
                        ),
                        "opencode" => option_id == "model",
                        "pi" | "shell" => false,
                        _ => true,
                    };
                errors.push_if(
                    !supported,
                    &runner.path,
                    format!("/options/{option_id}"),
                    format!(
                        "adapter `{}` does not encode option `{option_id}`",
                        runner.value.adapter
                    ),
                );
                match option.kind {
                    RunnerOptionKind::Enum if option.values.is_empty() => {
                        errors.push(ConfigError::new(
                            &runner.path,
                            format!("/options/{option_id}/values"),
                            "enum option must contain at least one value",
                        ));
                    }
                    RunnerOptionKind::String | RunnerOptionKind::Boolean
                        if !option.values.is_empty() =>
                    {
                        errors.push(ConfigError::new(
                            &runner.path,
                            format!("/options/{option_id}/values"),
                            "only enum options may declare values",
                        ));
                    }
                    _ => {}
                }
                let mut values = BTreeSet::new();
                for (index, choice) in option.values.iter().enumerate() {
                    errors.push_if(
                        !values.insert(choice.value.clone()),
                        &runner.path,
                        format!("/options/{option_id}/values/{index}/value"),
                        format!("duplicate option value `{}`", choice.value),
                    );
                    errors.push_if(
                        choice.label.trim().is_empty(),
                        &runner.path,
                        format!("/options/{option_id}/values/{index}/label"),
                        "option value label must not be empty",
                    );
                    for (other_id, allowed) in &choice.compatible_with {
                        let Some(other) = runner.value.options.get(other_id) else {
                            errors.push(ConfigError::new(
                                &runner.path,
                                format!(
                                    "/options/{option_id}/values/{index}/compatible_with/{other_id}"
                                ),
                                format!("unknown option `{other_id}`"),
                            ));
                            continue;
                        };
                        for value in allowed {
                            errors.push_if(
                                !option_accepts(other, value),
                                &runner.path,
                                format!(
                                    "/options/{option_id}/values/{index}/compatible_with/{other_id}"
                                ),
                                format!("option `{other_id}` does not accept `{value}`"),
                            );
                        }
                    }
                }
            }
            for (option_id, value) in &runner.value.defaults {
                match runner.value.options.get(option_id) {
                    Some(option) if option_accepts(option, value) => {}
                    Some(_) => errors.push(ConfigError::new(
                        &runner.path,
                        format!("/defaults/{option_id}"),
                        format!("option `{option_id}` does not accept `{value}`"),
                    )),
                    None => errors.push(ConfigError::new(
                        &runner.path,
                        format!("/defaults/{option_id}"),
                        format!("unknown option `{option_id}`"),
                    )),
                }
            }
            for message in
                option_compatibility_errors(&runner.value.options, &runner.value.defaults)
            {
                errors.push(ConfigError::new(&runner.path, "/defaults", message));
            }
        }

        for permission in self.permissions.values() {
            require_schema(
                permission.value.schema,
                &permission.path,
                "/schema",
                &mut errors,
            );
            match permission.scope {
                ConfigScope::Global => {
                    errors.push_if(
                        permission.value.extends.is_some(),
                        &permission.path,
                        "/extends",
                        "global permission sets cannot extend another set",
                    );
                }
                ConfigScope::Project => {
                    errors.push_if(
                        permission.value.delegable_to_repository,
                        &permission.path,
                        "/delegable_to_repository",
                        "repository permission sets cannot delegate authority",
                    );
                    match permission.value.extends.as_deref() {
                        None => errors.push(ConfigError::new(
                            &permission.path,
                            "/extends",
                            "repository permission set must extend a global set",
                        )),
                        Some(base_id) => match self.permissions.get(base_id) {
                            None => errors.push(ConfigError::new(
                                &permission.path,
                                "/extends",
                                format!("unknown permission set `{base_id}`"),
                            )),
                            Some(base) => {
                                if base.scope != ConfigScope::Global {
                                    errors.push(ConfigError::new(
                                        &permission.path,
                                        "/extends",
                                        "repository permission set must extend a global set",
                                    ));
                                } else if !base.value.delegable_to_repository {
                                    errors.push(ConfigError::new(
                                        &permission.path,
                                        "/extends",
                                        format!(
                                            "permission set `{base_id}` is not delegable to repositories"
                                        ),
                                    ));
                                }
                                for (index, grant) in permission.value.grants.iter().enumerate() {
                                    errors.push_if(
                                        !base
                                            .value
                                            .grants
                                            .iter()
                                            .any(|candidate| grant_is_subset(grant, candidate)),
                                        &permission.path,
                                        format!("/grants/{index}"),
                                        format!(
                                            "grant {} on {:?} is not a subset of `{base_id}`",
                                            grant.action, grant.scope
                                        ),
                                    );
                                }
                            }
                        },
                    }
                }
            }
            let mut grants = BTreeSet::new();
            for (index, grant) in permission.value.grants.iter().enumerate() {
                let action = grant.action.parse::<crate::authorization::Action>();
                let Ok(action) = action else {
                    errors.push(ConfigError::new(
                        &permission.path,
                        format!("/grants/{index}/action"),
                        format!("unknown action `{}`", grant.action),
                    ));
                    continue;
                };
                if let PermissionScope::Resource { resource, .. } = &grant.scope
                    && resource.trim().is_empty()
                {
                    errors.push(ConfigError::new(
                        &permission.path,
                        format!("/grants/{index}/scope/resource"),
                        "resource id must not be empty",
                    ));
                }
                errors.push_if(
                    !scope_compatible(action, &grant.scope),
                    &permission.path,
                    format!("/grants/{index}/scope"),
                    format!("scope is incompatible with action `{}`", grant.action),
                );
                errors.push_if(
                    !grants.insert(grant),
                    &permission.path,
                    format!("/grants/{index}"),
                    "duplicate grant",
                );
            }
        }

        let mut principal_identities = BTreeSet::new();
        for principal in self.principals.values() {
            require_schema(
                principal.value.schema,
                &principal.path,
                "/schema",
                &mut errors,
            );
            let identity = match principal.value.kind {
                PrincipalKind::LocalCli => {
                    errors.push_if(
                        principal.value.subject.is_some(),
                        &principal.path,
                        "/subject",
                        "local_cli principal cannot declare a subject",
                    );
                    Some("local_cli".to_string())
                }
                PrincipalKind::HumanDevice | PrincipalKind::Service => {
                    let subject = principal
                        .value
                        .subject
                        .as_deref()
                        .map(str::trim)
                        .filter(|subject| !subject.is_empty());
                    errors.push_if(
                        subject.is_none(),
                        &principal.path,
                        "/subject",
                        "device and service principals require a subject",
                    );
                    subject.map(|subject| format!("{:?}:{subject}", principal.value.kind))
                }
            };
            if let Some(identity) = identity
                && !principal_identities.insert(identity.clone())
            {
                errors.push(ConfigError::new(
                    &principal.path,
                    "/subject",
                    format!("duplicate principal identity `{identity}`"),
                ));
            }
            if !principal.value.permissions.starts_with("global:") {
                errors.push(ConfigError::new(
                    &principal.path,
                    "/permissions",
                    "principal permissions must name a qualified global set",
                ));
            } else if !self.permissions.contains_key(&principal.value.permissions) {
                errors.push(ConfigError::new(
                    &principal.path,
                    "/permissions",
                    format!("unknown permission set `{}`", principal.value.permissions),
                ));
            }
        }

        for agent in self.agents.values() {
            require_schema(
                agent.value.definition.schema,
                &agent.path,
                "/schema",
                &mut errors,
            );
            let definition = &agent.value.definition;
            if let Some(level) = definition.effort_level.as_deref()
                && let Some(engine) = &self.engine
                && let Err(message) = engine.value.validate_effort_level(level)
            {
                errors.push(ConfigError::new(&agent.path, "/effort_level", message));
            }
            errors.push_if(
                definition
                    .parent
                    .as_deref()
                    .is_some_and(|parent| parent.trim().is_empty()),
                &agent.path,
                "/parent",
                "parent must not be empty",
            );
            errors.push_if(
                definition.presentation.label.trim().is_empty(),
                &agent.path,
                "/presentation/label",
                "presentation label must not be empty",
            );
            let selectors = usize::from(definition.runner.is_some())
                + usize::from(!definition.runners.is_empty())
                + usize::from(definition.group.is_some());
            errors.push_if(
                (selectors == 0) == definition.who.is_empty()
                || (definition.runner.is_some() && !definition.runners.is_empty()),
                &agent.path,
                    "/",
                    "agent must declare who, runner, runners, or group; who replaces the other selectors",
            );
            let permission_id =
                resolve_definition_ref(&definition.permissions, agent.scope, &self.permissions);
            match permission_id {
                Some(permission_id) => {
                    errors.push_if(
                        agent.authority_scope() == ConfigScope::Project
                            && permission_id.starts_with("global:")
                            && self
                                .permissions
                                .get(&permission_id)
                                .is_some_and(|permission| {
                                    !permission.value.delegable_to_repository
                                }),
                        &agent.path,
                        "/permissions",
                        format!(
                            "permission set `{permission_id}` is not delegable to repositories"
                        ),
                    );
                }
                None => errors.push(ConfigError::new(
                    &agent.path,
                    "/permissions",
                    format!("unknown permission set `{}`", definition.permissions),
                )),
            }
            errors.push_if(
                agent.authority_scope() == ConfigScope::Project
                    && (definition.account.is_some()
                        || definition.account_strategy.is_some()
                        || !definition.account_pool.is_empty()),
                &agent.path,
                "/account",
                "repository agents cannot select machine-local account routing",
            );
            match (&definition.workspace.kind, &definition.workspace.path) {
                (AgentWorkspaceKind::Path, Some(path))
                    if path.is_absolute() || path.starts_with("~") =>
                {
                    errors.push_if(
                        match &agent.value.repository {
                            Some(checkout) => !path.starts_with(checkout),
                            None => agent.scope == ConfigScope::Project,
                        },
                        &agent.path,
                        "/workspace/path",
                        "repository agents cannot name an absolute workspace",
                    );
                }
                (AgentWorkspaceKind::Path, Some(_)) => {}
                (AgentWorkspaceKind::Path, None) => errors.push(ConfigError::new(
                    &agent.path,
                    "/workspace/path",
                    "path workspace requires a path",
                )),
                (_, Some(_)) => errors.push(ConfigError::new(
                    &agent.path,
                    "/workspace/path",
                    "only a path workspace may declare path",
                )),
                (_, None) => {}
            }
            if let Some(duration) = definition.lifecycle.idle_restart.as_deref()
                && !valid_duration(duration)
            {
                errors.push(ConfigError::new(
                    &agent.path,
                    "/lifecycle/idle-restart",
                    "duration must be a positive integer followed by ms, s, m, h, or d",
                ));
            }
            let runner_ids = runner_ids_for_agent(definition, self.engine.as_ref());
            match runner_ids {
                Ok(runner_ids) => {
                    let mut seen = BTreeSet::new();
                    for runner_id in &runner_ids {
                        errors.push_if(
                            !seen.insert(runner_id),
                            &agent.path,
                            "/runners",
                            format!("runner `{runner_id}` appears more than once"),
                        );
                        let (runner_record, spec_options) = if let Some(runner) =
                            self.runners.get(runner_id)
                        {
                            (&runner.value, BTreeMap::new())
                        } else if let Ok(spec) = crate::launch_shorthand::resolve_runner_spec_lookup(
                            runner_id,
                            |r| self.runners.contains_key(r),
                            |g| {
                                self.engine
                                    .as_ref()
                                    .is_some_and(|e| e.value.runner_groups.contains_key(g))
                            },
                            &model_catalog,
                        ) {
                            if spec.group.is_some() {
                                errors.push(ConfigError::new(
                                    &agent.path,
                                    "/runner",
                                    format!("agent runner `{runner_id}` cannot be a runner group"),
                                ));
                                continue;
                            }
                            let Some(base_runner) =
                                spec.runner.as_deref().and_then(|r| self.runners.get(r))
                            else {
                                let target_id = spec.runner.as_deref().unwrap_or(runner_id);
                                let unmanaged_info = self.failed_unmanaged_runners.get(target_id);
                                let msg = if let Some((path, variant)) = unmanaged_info {
                                    format!(
                                        "unknown runner `{runner_id}` (failed to load from unmanaged file {} shadowing {variant})",
                                        path.display()
                                    )
                                } else {
                                    format!("unknown runner `{runner_id}`")
                                };
                                errors.push(ConfigError::new(&agent.path, "/runner", msg));
                                continue;
                            };
                            (&base_runner.value, spec.options)
                        } else {
                            let unmanaged_info = self.failed_unmanaged_runners.get(runner_id);
                            let msg = if let Some((path, variant)) = unmanaged_info {
                                format!(
                                    "unknown runner `{runner_id}` (failed to load from unmanaged file {} shadowing {variant})",
                                    path.display()
                                )
                            } else {
                                format!("unknown runner `{runner_id}`")
                            };
                            errors.push(ConfigError::new(&agent.path, "/runner", msg));
                            continue;
                        };
                        let shadow = self.shadowed_runners.get(runner_id);
                        let runner_note = shadow
                            .map(|s| {
                                format!(
                                    " (from unmanaged file {} shadowing {})",
                                    s.unmanaged_path.display(),
                                    s.managed_variant
                                )
                            })
                            .unwrap_or_default();
                        if runner_record.account_provider.is_some() {
                            // accounts live in machine-local engine overlays, so a
                            // fleet-synced agent may pin an account this host omits;
                            // launch checks still refuse it here.
                            errors.push_if(
                                definition
                                    .account
                                    .as_deref()
                                    .is_some_and(|account| account.trim().is_empty()),
                                &agent.path,
                                "/account",
                                "account must not be empty",
                            );
                            let mut seen_accounts = BTreeSet::new();
                            for account in &definition.account_pool {
                                if account.trim().is_empty() {
                                    errors.push(ConfigError::new(
                                        &agent.path,
                                        "/account_pool",
                                        "account_pool entries must not be empty",
                                    ));
                                } else if !seen_accounts.insert(account) {
                                    errors.push(ConfigError::new(
                                        &agent.path,
                                        "/account_pool",
                                        format!("account `{account}` appears more than once"),
                                    ));
                                }
                            }
                        } else if definition.account.is_some()
                            || definition.account_strategy.is_some()
                            || !definition.account_pool.is_empty()
                        {
                            errors.push(ConfigError::new(
                                &agent.path,
                                "/account",
                                format!("runner `{runner_id}`{runner_note} does not support account routing"),
                            ));
                        }
                        // agent files may name a unique enum short (`model: sonnet`) that launches resolve to the pinned catalogue value; validate the same resolution so the file check agrees with the launch path.
                        let resolve_options = |options: &BTreeMap<String, OptionValue>| {
                            options
                                .iter()
                                .map(|(option_id, value)| {
                                    let resolved = match runner_record.options.get(option_id) {
                                        Some(option) => match value {
                                            OptionValue::String(raw) => {
                                                resolve_enum_value(option, raw)
                                                    .unwrap_or_else(|| value.clone())
                                            }
                                            _ => value.clone(),
                                        },
                                        None => value.clone(),
                                    };
                                    (option_id.clone(), resolved)
                                })
                                .collect::<BTreeMap<String, OptionValue>>()
                        };
                        let spec_options = resolve_options(&spec_options);
                        let definition_options = resolve_options(&definition.runner_options());
                        for (option_id, value) in &spec_options {
                            match runner_record.options.get(option_id) {
                                Some(option) if option_accepts(option, value) => {}
                                Some(_) => {
                                    errors.push(ConfigError::new(
                                        &agent.path,
                                        "/runner",
                                        format!(
                                            "runner `{runner_id}`{runner_note} option `{option_id}` does not accept `{value}`"
                                        ),
                                    ));
                                }
                                None => {
                                    errors.push(ConfigError::new(
                                        &agent.path,
                                        "/runner",
                                        format!(
                                            "runner `{runner_id}`{runner_note} does not expose option `{option_id}`"
                                        ),
                                    ));
                                }
                            }
                        }
                        for (option_id, value) in &definition_options {
                            match runner_record.options.get(option_id) {
                                Some(option) if option_accepts(option, value) => {}
                                Some(_) => {
                                    errors.push(ConfigError::new(
                                        &agent.path,
                                        format!("/options/{option_id}"),
                                        format!(
                                            "runner `{runner_id}`{runner_note} option `{option_id}` does not accept `{value}`"
                                        ),
                                    ));
                                }
                                None => {
                                    errors.push(ConfigError::new(
                                        &agent.path,
                                        format!("/options/{option_id}"),
                                        format!(
                                            "runner `{runner_id}`{runner_note} does not expose option `{option_id}`"
                                        ),
                                    ));
                                }
                            }
                        }
                        let mut selected = runner_record.defaults.clone();
                        selected.extend(spec_options);
                        selected.extend(definition_options);
                        for message in
                            option_compatibility_errors(&runner_record.options, &selected)
                        {
                            errors.push(ConfigError::new(
                                &agent.path,
                                "/options",
                                format!("runner `{runner_id}`{runner_note}: {message}"),
                            ));
                        }
                    }
                }
                Err(message) => errors.push(ConfigError::new(&agent.path, "/group", message)),
            }
        }

        for workflow in self.workflows.values() {
            let definition = &workflow.value.definition;
            require_schema(definition.schema, &workflow.path, "/schema", &mut errors);
            errors.push_if(
                definition.title.trim().is_empty(),
                &workflow.path,
                "/title",
                "workflow title must not be empty",
            );
            let is_session_workflow = definition.context.session != "none";
            let has_trigger = definition.trigger.is_some();
            errors.push_if(
                definition.menu.surfaces.is_empty() && !has_trigger && is_session_workflow,
                &workflow.path,
                "/menu/surfaces",
                "session workflow must name at least one menu surface",
            );
            let mut surfaces = BTreeSet::new();
            for surface in &definition.menu.surfaces {
                if !matches!(surface.as_str(), "session" | "none") {
                    errors.push(ConfigError::new(
                        &workflow.path,
                        "/menu/surfaces",
                        format!("unknown workflow menu surface `{surface}`"),
                    ));
                } else if !surfaces.insert(surface) {
                    errors.push(ConfigError::new(
                        &workflow.path,
                        "/menu/surfaces",
                        format!("workflow menu surface `{surface}` appears more than once"),
                    ));
                }
            }
            errors.push_if(
                !matches!(
                    definition.context.session.as_str(),
                    "required" | "optional" | "none"
                ),
                &workflow.path,
                "/context/session",
                "value must be `required`, `optional`, or `none`",
            );
            if definition.context.session == "required" && definition.context.summary != "latest" {
                errors.push(ConfigError::new(
                    &workflow.path,
                    "/context/summary",
                    "value must be `latest`",
                ));
            } else if !matches!(definition.context.summary.as_str(), "latest" | "none") {
                errors.push(ConfigError::new(
                    &workflow.path,
                    "/context/summary",
                    "value must be `latest` or `none`",
                ));
            }
            errors.push_if(
                !matches!(
                    definition.context.composer_text.as_str(),
                    "optional" | "none"
                ),
                &workflow.path,
                "/context/composer_text",
                "value must be `optional` or `none`",
            );
            errors.push_if(
                definition.context.recent_output_lines > 200,
                &workflow.path,
                "/context/recent_output_lines",
                "recent output line count must be at most 200",
            );
            if !definition.allowed_worker_selectors.is_empty() {
                errors.push_if(
                    definition.limits.max_concurrent_agents == 0,
                    &workflow.path,
                    "/limits/max_concurrent_agents",
                    "workflow concurrency must be positive",
                );
                errors.push_if(
                    definition.limits.max_total_agents == 0
                        || definition.limits.max_total_agents
                            < definition.limits.max_concurrent_agents,
                    &workflow.path,
                    "/limits/max_total_agents",
                    "total workers must be positive and at least the concurrency limit",
                );
            } else if definition.limits.max_total_agents < definition.limits.max_concurrent_agents {
                errors.push(ConfigError::new(
                    &workflow.path,
                    "/limits/max_total_agents",
                    "total workers must be at least the concurrency limit",
                ));
            }
            errors.push_if(
                definition.limits.timeout_seconds == 0
                    || definition.limits.timeout_seconds > 24 * 60 * 60,
                &workflow.path,
                "/limits/timeout_seconds",
                "timeout must be between 1 and 86400 seconds",
            );
            errors.push_if(
                !matches!(definition.limits.exclusive.as_str(), "worktree" | "none"),
                &workflow.path,
                "/limits/exclusive",
                "exclusive must be `worktree` or `none`",
            );
            if let Some(trigger) = &definition.trigger {
                errors.push_if(
                    trigger.interval_seconds.is_none() && trigger.schedule.is_none(),
                    &workflow.path,
                    "/trigger",
                    "workflow trigger must specify `interval_seconds` or `schedule`",
                );
                errors.push_if(
                    trigger.interval_seconds == Some(0),
                    &workflow.path,
                    "/trigger/interval_seconds",
                    "trigger interval must be positive",
                );
                errors.push_if(
                    !matches!(trigger.scope.as_str(), "machine" | "global" | "project"),
                    &workflow.path,
                    "/trigger/scope",
                    "trigger scope must be `machine`, `global`, or `project`",
                );
            }
            let mut selectors = BTreeSet::new();
            for (index, selector) in definition.allowed_worker_selectors.iter().enumerate() {
                let selected = match (&selector.group, &selector.agent, &selector.permissions) {
                    (None, None, permissions) if !selector.who.is_empty() => {
                        if let Some(permissions) = permissions
                            && resolve_definition_ref(
                                permissions,
                                workflow.scope,
                                &self.permissions,
                            )
                            .is_none()
                        {
                            errors.push(ConfigError::new(
                                &workflow.path,
                                format!("/allowed_worker_selectors/{index}/permissions"),
                                format!("unknown permission set `{permissions}`"),
                            ));
                        }
                        format!("who:{:?}:permissions:{permissions:?}", selector.who)
                    }
                    _ if !selector.who.is_empty() => {
                        errors.push(ConfigError::new(
                            &workflow.path,
                            format!("/allowed_worker_selectors/{index}"),
                            "who replaces the group and agent fields",
                        ));
                        continue;
                    }
                    (Some(group), None, Some(permissions)) => {
                        if let Err(message) = validate_id(group) {
                            errors.push(ConfigError::new(
                                &workflow.path,
                                format!("/allowed_worker_selectors/{index}/group"),
                                message,
                            ));
                        }
                        errors.push_if(
                            resolve_definition_ref(permissions, workflow.scope, &self.permissions)
                                .is_none(),
                            &workflow.path,
                            format!("/allowed_worker_selectors/{index}/permissions"),
                            format!("unknown permission set `{permissions}`"),
                        );
                        format!("group:{group}:permissions:{permissions}")
                    }
                    (None, Some(agent), None) => {
                        errors.push_if(
                            resolve_agent_ref(
                                agent,
                                workflow.scope,
                                &self.agents,
                                &self.effective_agents,
                                &self.invalid_agents,
                            )
                            .is_none(),
                            &workflow.path,
                            format!("/allowed_worker_selectors/{index}/agent"),
                            format!("unknown profile `{agent}`"),
                        );
                        format!("profile:{agent}")
                    }
                    _ => {
                        errors.push(ConfigError::new(
                            &workflow.path,
                            format!("/allowed_worker_selectors/{index}"),
                            "worker selector must name who, one agent, or one group with permissions",
                        ));
                        continue;
                    }
                };
                errors.push_if(
                    !selectors.insert(selected.clone()),
                    &workflow.path,
                    format!("/allowed_worker_selectors/{index}"),
                    format!("worker selector `{selected}` appears more than once"),
                );
            }
            let mut host_calls = BTreeSet::<String>::new();
            for host_call in &definition.host_calls {
                if !matches!(
                    host_call.as_str(),
                    "session.context.read"
                        | "agent.spawn"
                        | "git.commit"
                        | "shell"
                        | "file.read"
                        | "file.write"
                ) {
                    errors.push(ConfigError::new(
                        &workflow.path,
                        "/host_calls",
                        format!("unknown workflow host call `{host_call}`"),
                    ));
                } else if !host_calls.insert(host_call.clone()) {
                    errors.push(ConfigError::new(
                        &workflow.path,
                        "/host_calls",
                        format!("workflow host call `{host_call}` appears more than once"),
                    ));
                }
            }
            errors.push_if(
                !definition.allowed_worker_selectors.is_empty()
                    && !host_calls.contains("agent.spawn"),
                &workflow.path,
                "/host_calls",
                "worker selectors require the `agent.spawn` host call",
            );
            errors.push_if(
                is_session_workflow && !host_calls.contains("session.context.read"),
                &workflow.path,
                "/host_calls",
                "session workflows require the `session.context.read` host call",
            );
            if let Some(arguments) = &definition.arguments {
                for (pointer, message) in workflow_argument_schema_errors(arguments) {
                    errors.push(ConfigError::new(&workflow.path, pointer, message));
                }
            }
        }

        // one unresolvable group member must not fail every load: drop it and warn.
        if let Some(engine) = self.engine.as_mut() {
            for (group, runner, error) in unresolved_members {
                if let Some(definition) = engine.value.runner_groups.get_mut(&group) {
                    definition.runners.retain(|member| member != &runner);
                    errors.push_if(
                        definition.runners.is_empty(),
                        &error.path,
                        error.pointer.clone(),
                        "runner group has no resolvable runner",
                    );
                }
                self.runner_warnings.push(error);
            }
        }
        // keep semantic errors local too. retain records so workflow references
        // still resolve, but refuse a launch that selects the broken definition.
        let agent_ids: BTreeMap<PathBuf, (ConfigScope, String)> = self
            .agents
            .values()
            .map(|agent| (agent.path.clone(), (agent.scope, agent.id.clone())))
            .collect();
        let mut remaining = Vec::with_capacity(errors.len());
        for error in errors {
            if let Some((scope, id)) = agent_ids.get(&error.path) {
                self.push_agent_warning(*scope, Some(id), error);
            } else {
                remaining.push(error);
            }
        }
        self.errors.extend(remaining);
    }

    fn finish(mut self) -> ConfigLoadReport {
        self.errors.sort_by(|left, right| {
            (&left.path, &left.pointer, &left.message).cmp(&(
                &right.path,
                &right.pointer,
                &right.message,
            ))
        });
        self.agent_warnings.sort_by(|left, right| {
            (&left.path, &left.pointer, &left.message).cmp(&(
                &right.path,
                &right.pointer,
                &right.message,
            ))
        });
        self.runner_warnings.sort_by(|left, right| {
            (&left.path, &left.pointer, &left.message).cmp(&(
                &right.path,
                &right.pointer,
                &right.message,
            ))
        });
        let mut all_warnings = self.agent_warnings;
        all_warnings.extend(self.runner_warnings);
        all_warnings.extend(
            tm_machine::config_file::warnings()
                .into_iter()
                .filter(|warning| self.source_bytes.contains_key(&warning.path))
                .map(|warning| ConfigError::new(warning.path, warning.pointer, warning.message)),
        );

        for warnings in self.invalid_agents.values_mut() {
            warnings.sort_by(|left, right| {
                (&left.path, &left.pointer, &left.message).cmp(&(
                    &right.path,
                    &right.pointer,
                    &right.message,
                ))
            });
        }
        if !self.errors.is_empty() {
            return ConfigLoadReport {
                snapshot: None,
                errors: self.errors,
                warnings: all_warnings,
                sources: self.sources,
            };
        }
        let mut digest = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
        for (path, bytes) in &self.source_bytes {
            digest.update(path.to_string_lossy().as_bytes());
            digest.update(&[0]);
            digest.update(bytes);
            digest.update(&[0xff]);
        }
        // warnings cover invalid agents and shadowed runners, so include them in the digest:
        // fixing the file must change the revision launches pin.
        for warning in &all_warnings {
            digest.update(warning.path.to_string_lossy().as_bytes());
            digest.update(&[0]);
            digest.update(warning.pointer.as_bytes());
            digest.update(&[0]);
            digest.update(warning.message.as_bytes());
            digest.update(&[0xff]);
        }
        let shadowed_runner_variants = self
            .shadowed_runners
            .into_iter()
            .map(|(id, info)| (id, info.managed_variant))
            .collect();
        let snapshot = EffectiveConfigSnapshot {
            revision: crate::crypto::hex(digest.finish().as_ref()),
            loaded_at_ms: crate::session::now_ms(),
            global_root: self.global_root,
            project_root: self.project_root,
            engine: self.engine,
            providers: self.providers,
            runners: self.runners,
            permissions: self.permissions,
            principals: self.principals,
            agents: self.agents,
            effective_agents: self.effective_agents,
            workflows: self.workflows,
            effective_workflows: self.effective_workflows,
            plugins: self.plugins,
            hooks: self.hooks,
            engine_explain: self.engine_explain,
            shadowed_runner_variants,
            explain_index: Arc::new(OnceLock::new()),
            warnings: all_warnings.clone(),
            invalid_agents: self.invalid_agents.clone(),
        };
        ConfigLoadReport {
            snapshot: Some(Arc::new(snapshot)),
            errors: Vec::new(),
            warnings: all_warnings,
            sources: self.sources,
        }
    }
}

impl ExplainIndex {
    fn from_snapshot(snapshot: &EffectiveConfigSnapshot) -> Self {
        let mut index = Self::default();
        if let Some(sources) = &snapshot.engine_explain {
            index.record_value(
                "engine:base",
                &sources.base_path,
                ConfigScope::Global,
                &sources.base,
            );
            if let Some(engine) = &snapshot.engine {
                index.record_value("engine", &engine.path, ConfigScope::Global, &engine.value);
                for (key, origin) in index
                    .origins
                    .range_mut("engine".to_string().."engine0".to_string())
                {
                    if let Some(source) = engine_overlay_source(&sources.overlays, key) {
                        origin.path.clone_from(&source.path);
                        origin.operation = OriginOperation::Replace;
                    }
                }
            }
        }
        for provider in snapshot.providers.values() {
            index.record_value(
                &format!("providers/{}", provider.id),
                &provider.path,
                provider.scope,
                &provider.value,
            );
        }
        for runner in snapshot.runners.values() {
            index.record_value(
                &format!("runners/{}", runner.id),
                &runner.path,
                runner.scope,
                &runner.value,
            );
        }
        for (id, variant) in &snapshot.shadowed_runner_variants {
            if let Some(runner) = snapshot.runners.get(id) {
                index.origins.insert(
                    format!("runners/{id}/shadowed"),
                    ConfigOrigin {
                        scope: runner.scope.into(),
                        path: PathBuf::from(variant),
                        pointer: String::new(),
                        operation: OriginOperation::Replace,
                    },
                );
            }
        }
        for permission in snapshot.permissions.values() {
            index.record_value(
                &format!("permissions/{}", permission.qualified_id),
                &permission.path,
                permission.scope,
                &permission.value,
            );
        }
        for principal in snapshot.principals.values() {
            index.record_value(
                &format!("principals/{}", principal.id),
                &principal.path,
                principal.scope,
                &principal.value,
            );
        }
        for agent in snapshot.agents.values() {
            index.record_value(
                &format!("agents/{}", agent.qualified_id),
                &agent.path,
                agent.scope,
                &agent.value.definition,
            );
        }
        for workflow in snapshot.workflows.values() {
            index.record_value(
                &format!("workflows/{}", workflow.qualified_id),
                &workflow.path,
                workflow.scope,
                &workflow.value.definition,
            );
        }
        for (id, permission) in &snapshot.permissions {
            if permission.scope == ConfigScope::Project {
                index.set_origin_operation(&format!("permissions/{id}"), OriginOperation::Narrow);
            }
        }
        for (id, qualified) in &snapshot.effective_agents {
            let Some(agent) = snapshot.agents.get(qualified) else {
                continue;
            };
            let prefix = format!("agents/{id}");
            index.record_value(&prefix, &agent.path, agent.scope, &agent.value.definition);
            let operation = if qualified.starts_with("project:")
                && snapshot.agents.contains_key(&format!("global:{id}"))
            {
                OriginOperation::Replace
            } else {
                OriginOperation::Define
            };
            index.set_origin_operation(&prefix, operation);
            for selected in ["permissions", "runner", "runners", "group", "account"] {
                if let Some(origin) = index.origins.get_mut(&format!("{prefix}/{selected}")) {
                    origin.operation = OriginOperation::Select;
                }
            }
        }
        for (id, qualified) in &snapshot.effective_workflows {
            let Some(workflow) = snapshot.workflows.get(qualified) else {
                continue;
            };
            let prefix = format!("workflows/{id}");
            index.record_value(
                &prefix,
                &workflow.path,
                workflow.scope,
                &workflow.value.definition,
            );
            let operation = if qualified.starts_with("project:")
                && snapshot.workflows.contains_key(&format!("global:{id}"))
            {
                OriginOperation::Replace
            } else {
                OriginOperation::Define
            };
            index.set_origin_operation(&prefix, operation);
        }
        index
    }

    fn record_value<T: Serialize>(
        &mut self,
        prefix: &str,
        path: &Path,
        scope: ConfigScope,
        value: &T,
    ) {
        let Ok(value) = serde_json::to_value(value) else {
            return;
        };
        record_json_origins(
            prefix,
            &value,
            path,
            scope,
            &mut self.origins,
            &mut self.values,
        );
    }

    fn set_origin_operation(&mut self, prefix: &str, operation: OriginOperation) {
        if let Some(origin) = self.origins.get_mut(prefix) {
            origin.operation = operation;
        }
        let child_start = format!("{prefix}/");
        let child_end = format!("{prefix}0");
        for (_, origin) in self.origins.range_mut(child_start..child_end) {
            origin.operation = operation;
        }
    }
}

trait IntoLoadedDefinition: Sized {
    fn insert(loader: &mut Loader, value: Sourced<Self>);
}

impl IntoLoadedDefinition for RunnerDefinition {
    fn insert(loader: &mut Loader, value: Sourced<Self>) {
        loader.runners.insert(value.id.clone(), value);
    }
}

impl IntoLoadedDefinition for ProviderDefinition {
    fn insert(loader: &mut Loader, value: Sourced<Self>) {
        loader.providers.insert(value.id.clone(), value);
    }
}

impl IntoLoadedDefinition for PermissionSetDefinition {
    fn insert(loader: &mut Loader, value: Sourced<Self>) {
        loader.permissions.insert(value.qualified_id.clone(), value);
    }
}

impl IntoLoadedDefinition for PrincipalDefinition {
    fn insert(loader: &mut Loader, value: Sourced<Self>) {
        loader.principals.insert(value.id.clone(), value);
    }
}

fn validate_id(value: &str) -> std::result::Result<(), String> {
    if value.is_empty() || value.len() > 80 {
        return Err("definition id must contain 1 through 80 bytes".to_string());
    }
    if matches!(value, "." | "..") {
        return Err("definition id cannot be . or ..".to_string());
    }
    if value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        Ok(())
    } else {
        Err(format!(
            "definition id `{value}` may contain only ASCII letters, digits, -, _, and ."
        ))
    }
}

fn valid_duration(value: &str) -> bool {
    let value = value.trim();
    let split = value
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(value.len());
    let (number, unit) = value.split_at(split);
    number.parse::<u64>().is_ok_and(|number| number > 0)
        && matches!(unit, "ms" | "s" | "m" | "h" | "d")
}

fn normalize_effective_path(path: &str) -> String {
    path.trim().trim_matches('/').to_string()
}

fn record_json_origins(
    prefix: &str,
    value: &serde_json::Value,
    path: &Path,
    scope: ConfigScope,
    origins: &mut BTreeMap<String, ConfigOrigin>,
    values: &mut BTreeMap<String, serde_json::Value>,
) {
    let mut segments = prefix.split('/');
    let first = segments.next();
    let pointer = if first == Some("engine") || first == Some("engine:base") {
        format!("/{}", segments.collect::<Vec<_>>().join("/"))
    } else {
        let _definition_id = segments.next();
        format!("/{}", segments.collect::<Vec<_>>().join("/"))
    };
    origins.insert(
        prefix.to_string(),
        ConfigOrigin {
            scope: scope.into(),
            path: path.to_path_buf(),
            pointer,
            operation: OriginOperation::Define,
        },
    );
    values.insert(prefix.to_string(), value.clone());
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                record_json_origins(
                    &format!("{prefix}/{key}"),
                    child,
                    path,
                    scope,
                    origins,
                    values,
                );
            }
        }
        serde_json::Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                record_json_origins(
                    &format!("{prefix}/{index}"),
                    child,
                    path,
                    scope,
                    origins,
                    values,
                );
            }
        }
        _ => {}
    }
}

fn require_schema(actual: u16, path: &Path, pointer: &str, errors: &mut Vec<ConfigError>) {
    errors.push_if(
        actual == 0,
        path,
        pointer,
        "schema must be positive; run `tm context check` to locate the file to repair",
    );
}

fn valid_environment_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(crate) fn option_accepts(schema: &RunnerOptionSchema, value: &OptionValue) -> bool {
    match (schema.kind, value) {
        (RunnerOptionKind::Enum, _) => schema.values.iter().any(|choice| &choice.value == value),
        (RunnerOptionKind::String, OptionValue::String(_)) => true,
        (RunnerOptionKind::Boolean, OptionValue::Boolean(_)) => true,
        _ => false,
    }
}

pub(crate) fn inherited_model_successor<'a>(
    schema: &'a RunnerOptionSchema,
    retired: &str,
) -> Option<&'a str> {
    static VERSION: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"[0-9]+(?:[.-][0-9]+)*").unwrap());

    if schema.kind != RunnerOptionKind::Enum || resolve_enum_value(schema, retired).is_some() {
        return None;
    }
    let (provider, retired) = retired.rsplit_once('/').unwrap_or(("", retired));
    let family: Vec<_> = VERSION.split(retired).collect();
    if family.len() == 1 || family.iter().all(|part| part.is_empty()) {
        return None;
    }
    schema
        .values
        .iter()
        .filter_map(|choice| {
            let OptionValue::String(value) = &choice.value else {
                return None;
            };
            let (route, model) = value.rsplit_once('/').unwrap_or(("", value));
            if route != provider || !VERSION.split(model).eq(family.iter().copied()) {
                return None;
            }
            let version = VERSION
                .find_iter(model)
                .flat_map(|part| part.as_str().split(['.', '-']))
                .map(str::parse::<u64>)
                .collect::<Result<Vec<_>, _>>()
                .ok()?;
            Some((version, value.as_str()))
        })
        .max()
        .map(|(_, model)| model)
}

/// resolve a caller-supplied enum value to its catalogue choice: exact value, then label, then a unique trailing segment, then a unique interior segment (`sonnet` for `claude-sonnet-5-5`). an ambiguous short name resolves to nothing so the caller reports the accepted values.
pub(crate) fn resolve_enum_value(schema: &RunnerOptionSchema, raw: &str) -> Option<OptionValue> {
    if schema.kind != RunnerOptionKind::Enum {
        return None;
    }
    if let Some(choice) = schema
        .values
        .iter()
        .find(|choice| matches!(&choice.value, OptionValue::String(v) if v == raw))
    {
        return Some(choice.value.clone());
    }
    if let Some(choice) = schema
        .values
        .iter()
        .find(|choice| choice.label.eq_ignore_ascii_case(raw))
    {
        return Some(choice.value.clone());
    }
    let rawl = raw.to_ascii_lowercase();
    if rawl.is_empty() {
        return None;
    }
    let string_values = schema
        .values
        .iter()
        .filter_map(|choice| match &choice.value {
            OptionValue::String(v) => Some((v.to_ascii_lowercase(), &choice.value)),
            _ => None,
        });
    let mut suffix_matches = string_values
        .clone()
        .filter(|(lower, _)| {
            *lower == rawl
                || lower.ends_with(&format!("-{rawl}"))
                || lower.ends_with(&format!(".{rawl}"))
        })
        .map(|(_, value)| value);
    match (suffix_matches.next(), suffix_matches.next()) {
        (Some(value), None) => return Some(value.clone()),
        (Some(_), Some(_)) => return None,
        (None, _) => {}
    }
    let mut segment_matches = string_values
        .filter(|(lower, _)| lower.split(['-', '.', '/']).any(|segment| segment == rawl))
        .map(|(_, value)| value);
    match (segment_matches.next(), segment_matches.next()) {
        (Some(value), None) => Some(value.clone()),
        _ => None,
    }
}

/// a selected value that allows none of another option's values has no such setting.
pub(crate) fn drop_unavailable_options(
    schemas: &BTreeMap<String, RunnerOptionSchema>,
    selected: &mut BTreeMap<String, OptionValue>,
) {
    let unavailable: Vec<&String> = selected
        .iter()
        .filter_map(|(id, value)| {
            let choices = &schemas.get(id)?.values;
            choices.iter().find(|choice| &choice.value == value)
        })
        .flat_map(|choice| &choice.compatible_with)
        .filter_map(|(other_id, allowed)| allowed.is_empty().then_some(other_id))
        .collect();
    for id in unavailable {
        selected.remove(id);
    }
}

pub(crate) fn option_compatibility_errors(
    schemas: &BTreeMap<String, RunnerOptionSchema>,
    selected: &BTreeMap<String, OptionValue>,
) -> Vec<String> {
    let mut errors = Vec::new();
    for (option_id, value) in selected {
        let Some(schema) = schemas.get(option_id) else {
            continue;
        };
        let Some(choice) = schema.values.iter().find(|choice| &choice.value == value) else {
            continue;
        };
        for (other_id, allowed) in &choice.compatible_with {
            if let Some(other_value) = selected.get(other_id)
                && !allowed.contains(other_value)
            {
                errors.push(format!(
                    "option `{option_id}` value `{value}` is incompatible with `{other_id}` value `{other_value}`"
                ));
            }
        }
    }
    errors
}

fn scope_compatible(action: crate::authorization::Action, scope: &PermissionScope) -> bool {
    use crate::authorization::Action;
    match action {
        Action::LandingCheck => matches!(
            scope,
            PermissionScope::Resource {
                kind: ExplicitResourceKind::Project,
                ..
            }
        ),
        Action::FleetObserve => matches!(
            scope,
            PermissionScope::Relationship(
                RelationshipScope::Project
                    | RelationshipScope::Machine
                    | RelationshipScope::Network
            ) | PermissionScope::Resource { .. }
        ),
        Action::AccountRead
        | Action::AccountWrite
        | Action::CloudRead
        | Action::CloudAdmin
        | Action::InboxRead
        | Action::InboxWrite
        | Action::MachineAdmin
        | Action::MachineRemoteAccess
        | Action::AutomationWrite
        | Action::ComputerUse
        | Action::ComputerForeground
        | Action::SpeechTranscribe => matches!(
            scope,
            PermissionScope::Relationship(RelationshipScope::Machine | RelationshipScope::Network)
                | PermissionScope::Resource { .. }
        ),
        Action::NetworkAdmin => matches!(
            scope,
            PermissionScope::Relationship(RelationshipScope::Network)
                | PermissionScope::Resource { .. }
        ),
        Action::TaskRead | Action::TaskWrite | Action::WorkspaceRead | Action::WorkspaceWrite => {
            matches!(
                scope,
                PermissionScope::Relationship(
                    RelationshipScope::Project
                        | RelationshipScope::Machine
                        | RelationshipScope::Network
                ) | PermissionScope::Resource { .. }
            )
        }
        Action::PolicyWrite => matches!(
            scope,
            PermissionScope::Relationship(
                RelationshipScope::Project
                    | RelationshipScope::Machine
                    | RelationshipScope::Network
            ) | PermissionScope::Resource { .. }
        ),
        Action::NotificationSend | Action::ServiceRegister => true,
        Action::SessionContentRead
        | Action::SessionSummaryRead
        | Action::SessionSend
        | Action::SessionSendUrgent
        | Action::SessionHumanInputBypass
        | Action::SessionControl
        | Action::SessionInterrupt
        | Action::SessionSpawn
        | Action::SessionStop
        | Action::SessionPermissionWrite => true,
    }
}

fn grant_is_subset(candidate: &PermissionGrant, base: &PermissionGrant) -> bool {
    candidate.action == base.action && permission_scope_is_subset(&candidate.scope, &base.scope)
}

pub fn permission_grants_are_subset(
    candidate: &[PermissionGrant],
    base: &[PermissionGrant],
) -> bool {
    candidate
        .iter()
        .all(|grant| base.iter().any(|allowed| grant_is_subset(grant, allowed)))
}

pub fn permission_scope_is_subset(candidate: &PermissionScope, base: &PermissionScope) -> bool {
    use PermissionScope::{Relationship, Resource};
    use RelationshipScope::Network;
    if candidate == base {
        return true;
    }
    match (candidate, base) {
        (_, Relationship(Network)) => true,
        (
            Resource {
                kind: candidate_kind,
                resource: candidate,
            },
            Resource {
                kind: base_kind,
                resource: base,
            },
        ) => candidate_kind == base_kind && candidate == base,
        _ => false,
    }
}

fn resolve_definition_ref<T>(
    reference: &str,
    scope: ConfigScope,
    definitions: &BTreeMap<String, Sourced<T>>,
) -> Option<String> {
    let reference = reference.trim();
    if reference.starts_with("global:") || reference.starts_with("project:") {
        return definitions
            .contains_key(reference)
            .then(|| reference.to_string());
    }
    if scope == ConfigScope::Project {
        let project = format!("project:{reference}");
        if definitions.contains_key(&project) {
            return Some(project);
        }
    }
    let global = format!("global:{reference}");
    definitions.contains_key(&global).then_some(global)
}

fn runner_ids_for_agent(
    agent: &AgentDefinition,
    engine: Option<&Sourced<EngineFile>>,
) -> std::result::Result<Vec<String>, String> {
    let mut runners = agent
        .runner
        .iter()
        .cloned()
        .chain(agent.runners.iter().cloned())
        .collect::<Vec<_>>();
    if let Some(group) = &agent.group {
        let fallback = engine
            .and_then(|engine| engine.value.runner_groups.get(group))
            .ok_or_else(|| format!("unknown runner group `{group}`"))?;
        for runner in &fallback.runners {
            if !runners.contains(runner) {
                runners.push(runner.clone());
            }
        }
    }
    Ok(runners)
}

fn resolve_agent_ref(
    reference: &str,
    scope: ConfigScope,
    definitions: &BTreeMap<String, Sourced<AgentRecord>>,
    effective: &BTreeMap<String, String>,
    invalid: &BTreeMap<String, Vec<ConfigError>>,
) -> Option<String> {
    let reference = reference.trim();
    if reference.starts_with("global:") || reference.starts_with("project:") {
        return (definitions.contains_key(reference) || invalid.contains_key(reference))
            .then(|| reference.to_string());
    }
    if scope == ConfigScope::Project {
        let project = format!("project:{reference}");
        if invalid.contains_key(&project) {
            return Some(project);
        }
        return effective.get(reference).cloned().or_else(|| {
            let global = format!("global:{reference}");
            invalid.contains_key(&global).then_some(global)
        });
    }
    let global = format!("global:{reference}");
    (definitions.contains_key(&global) || invalid.contains_key(&global)).then_some(global)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, relative: &str, body: &str) {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().expect("fixture parent"))
            .expect("create fixture dir");
        std::fs::write(path, body).expect("write fixture");
    }

    fn runner() -> &'static str {
        r#"schema: 1
adapter: codex
command: [codex]
mode: control
capture_provider_raw: true
options:
  model:
    type: enum
    label: Model
    values:
      - value: sol
        label: Sol
  approval:
    type: enum
    label: Approval
    values:
      - value: ask
        label: Ask
      - value: bypass
        label: Bypass
defaults:
  model: sol
  approval: ask
presentation:
  label: Codex
"#
    }

    fn owner_permissions() -> &'static str {
        r#"schema: 1
delegable_to_repository: true
grants:
  - action: fleet.observe
    scope: network
  - action: session.send
    scope: network
  - action: session.spawn
    scope: network
"#
    }

    fn project_agent(permission: &str) -> String {
        format!(
            "import {{ defineAgent }} from 'team-machine'\nexport default defineAgent({{ model: 'codex', permissions: '{}', options: {{ approval: 'ask' }}, workspace: 'project' }})\n",
            permission.trim_start_matches("global:")
        )
    }

    #[test]
    fn configuration_projects_only_current_valid_identity_and_public_fields() {
        {
            let (_guard, global) = crate::test_env::EnvGuard::temp_state_home();
            write(global.path(), "config/runners/codex.yaml", runner());
            write(
                global.path(),
                "config/permissions/a.yaml",
                owner_permissions(),
            );
            write(
                global.path(),
                "config/permissions/b.yaml",
                owner_permissions(),
            );
            let fixture = tempfile::tempdir().expect("fixture");
            let root = fixture.path().canonicalize().expect("fixture root");
            let primary = root.join("primary");
            let linked = root.join("linked");
            std::fs::create_dir_all(&primary).expect("primary directory");
            let git = |args: &[&str]| {
                let output = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&primary)
                    .args(args)
                    .output()
                    .expect("git");
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
            };
            git(&["init"]);
            write(
                &primary,
                ".team-machine/agents/x/agent.ts",
                &project_agent("global:b"),
            );
            write(
                &primary,
                ".team-machine/config.yaml",
                r#"{"worktree":{"setup":["old"]}}"#,
            );
            git(&["add", ".team-machine"]);
            git(&[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "old permissions",
            ]);
            git(&[
                "worktree",
                "add",
                "--detach",
                linked.to_str().expect("linked path"),
                "HEAD",
            ]);
            write(
                &primary,
                ".team-machine/agents/x/agent.ts",
                &project_agent("global:a"),
            );
            write(
                &primary,
                ".team-machine/config.yaml",
                r#"{"worktree":{"setup":["primary"]}}"#,
            );
            git(&["add", ".team-machine"]);
            git(&[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "current permissions",
            ]);
            trust_repository_for_tests(&primary);
            let cwd = linked.join("src");
            std::fs::create_dir_all(&cwd).expect("nested cwd");
            write(
                global.path(),
                "config/engine.yaml",
                &format!(
                    "schema: 1\nprojects:\n  roots: [{}]\n",
                    serde_json::to_string(&primary).unwrap()
                ),
            );
            assert_eq!(
                crate::config::config_resolution_cwd(&cwd).expect("config cwd"),
                primary
            );
            assert_eq!(
                crate::agents::project_dir(&cwd).expect("agent directory"),
                Some(primary.join(".team-machine/agents"))
            );
            let snapshot = runtime_snapshot(&cwd).expect("snapshot");
            assert_eq!(
                snapshot
                    .resolve_agent("x")
                    .expect("agent x")
                    .value
                    .definition
                    .permissions,
                "global:a"
            );
            assert_eq!(snapshot.project_root, Some(primary.join(".team-machine")));
            assert_eq!(
                load(&cwd)
                    .expect("uncached load")
                    .snapshot
                    .expect("snapshot")
                    .resolve_agent("x")
                    .expect("agent x")
                    .value
                    .definition
                    .permissions,
                "global:a"
            );
            assert_eq!(
                crate::config::Config::load_for_cwd(&cwd)
                    .expect("config")
                    .worktree
                    .setup,
                vec!["primary"]
            );
        }

        {
            let schema = serde_json::json!({
                "type": "object",
                "properties": {
                    "mode": {
                        "type": "string",
                        "enum": ["safe", "fast"]
                    }
                },
                "required": ["mode"],
                "additionalProperties": false
            });
            let valid = BTreeMap::from([("mode".to_string(), "safe".to_string())]);
            validate_workflow_argument_values(Some(&schema), &valid).expect("declared value");

            let missing = validate_workflow_argument_values(Some(&schema), &BTreeMap::new())
                .expect_err("required value is enforced");
            assert_eq!(
                missing.to_string(),
                "missing required workflow argument `mode`"
            );

            let unknown = BTreeMap::from([("target".to_string(), "all".to_string())]);
            assert_eq!(
                validate_workflow_argument_values(Some(&schema), &unknown)
                    .expect_err("closed schema rejects unknown values")
                    .to_string(),
                "unknown workflow argument `target`"
            );

            let invalid = BTreeMap::from([("mode".to_string(), "reckless".to_string())]);
            assert_eq!(
                validate_workflow_argument_values(Some(&schema), &invalid)
                    .expect_err("enum rejects unknown values")
                    .to_string(),
                "invalid value `reckless` for workflow argument `mode`"
            );
        }

        {
            let (_env, _home) = crate::test_env::EnvGuard::isolated_home();
            let global = tempfile::tempdir().expect("global");
            let project = tempfile::tempdir().expect("project");
            write(global.path(), "runners/codex.yaml", runner());
            write(
                global.path(),
                "permissions/owner.yaml",
                &owner_permissions().replace("delegable_to_repository: true\n", ""),
            );
            write(
                project.path(),
                "agents/operator/agent.ts",
                &project_agent("owner")
                    .replace("model: 'codex'", "model: 'codex', account: 'work'")
                    .replace(
                        "workspace: 'project'",
                        "workspace: { path: '/tmp/project' }",
                    ),
            );
            let report = load_from_roots(global.path(), Some(project.path()));
            assert!(report.errors.is_empty(), "{:?}", report.errors);
            let snapshot = report.snapshot.expect("snapshot warns past invalid agent");
            assert_eq!(snapshot.warnings.len(), 3, "{:?}", snapshot.warnings);
            assert!(snapshot.warnings.iter().any(|error| {
                error.pointer == "/permissions"
                    && error.message
                        == "permission set `global:owner` is not delegable to repositories"
            }));
            assert!(snapshot.warnings.iter().any(|error| {
                error.pointer == "/account"
                    && error.message
                        == "repository agents cannot select machine-local account routing"
            }));
            assert!(snapshot.warnings.iter().any(|error| {
                error.pointer == "/workspace/path"
                    && error.message == "repository agents cannot name an absolute workspace"
            }));
            assert!(snapshot.resolve_agent("operator").is_some());
            assert!(
                snapshot.ensure_agent_usable("operator").is_err(),
                "selecting the invalid project agent must still fail"
            );
        }
    }

    #[test]
    fn enum_resolution_checks_exact_short_and_ambiguous_names() {
        {
            let schema = RunnerOptionSchema {
                kind: RunnerOptionKind::Enum,
                label: "Model".to_string(),
                values: vec![
                    RunnerOptionChoice {
                        contributor: false,
                        tags: Vec::new(),
                        prefer: None,
                        good_for: Vec::new(),
                        compact_at: None,
                        value: OptionValue::String("claude-sonnet-5-5".to_string()),
                        label: "Sonnet 5.5".to_string(),
                        description: None,
                        starts_at: None,
                        new_chat: false,
                        compatible_with: BTreeMap::new(),
                    },
                    RunnerOptionChoice {
                        contributor: false,
                        tags: Vec::new(),
                        prefer: None,
                        good_for: Vec::new(),
                        compact_at: None,
                        value: OptionValue::String("opus".to_string()),
                        label: "Opus".to_string(),
                        description: None,
                        starts_at: None,
                        new_chat: false,
                        compatible_with: BTreeMap::new(),
                    },
                ],
            };
            let pinned = || OptionValue::String("claude-sonnet-5-5".to_string());
            assert_eq!(
                resolve_enum_value(&schema, "claude-sonnet-5-5"),
                Some(pinned())
            );
            assert_eq!(resolve_enum_value(&schema, "Sonnet 5.5"), Some(pinned()));
            assert_eq!(resolve_enum_value(&schema, "sonnet"), Some(pinned()));
            assert_eq!(
                resolve_enum_value(&schema, "opus"),
                Some(OptionValue::String("opus".to_string()))
            );
            assert_eq!(resolve_enum_value(&schema, "claude"), Some(pinned()));
            assert_eq!(resolve_enum_value(&schema, "banana"), None);
            assert_eq!(resolve_enum_value(&schema, ""), None);
        }

        {
            let choice = |value: &str| RunnerOptionChoice {
                contributor: false,
                tags: Vec::new(),
                prefer: None,
                good_for: Vec::new(),
                compact_at: None,
                value: OptionValue::String(value.to_string()),
                label: value.to_string(),
                description: None,
                starts_at: None,
                new_chat: false,
                compatible_with: BTreeMap::new(),
            };
            let schema = RunnerOptionSchema {
                kind: RunnerOptionKind::Enum,
                label: "Model".to_string(),
                values: vec![choice("team-flash-alpha"), choice("team-flash-beta")],
            };
            assert_eq!(resolve_enum_value(&schema, "flash"), None);
            assert_eq!(resolve_enum_value(&schema, "team"), None);
            assert_eq!(
                resolve_enum_value(&schema, "alpha"),
                Some(OptionValue::String("team-flash-alpha".to_string()))
            );
            let sol_choice = |value: &str, label: &str| RunnerOptionChoice {
                contributor: false,
                tags: Vec::new(),
                prefer: None,
                good_for: Vec::new(),
                compact_at: None,
                value: OptionValue::String(value.to_string()),
                label: label.to_string(),
                description: None,
                starts_at: None,
                new_chat: false,
                compatible_with: BTreeMap::new(),
            };
            let sols = RunnerOptionSchema {
                kind: RunnerOptionKind::Enum,
                label: "Model".to_string(),
                values: vec![
                    sol_choice("team-alpha-sol", "Alpha Sol"),
                    sol_choice("team-beta-sol", "Beta Sol"),
                ],
            };
            assert_eq!(resolve_enum_value(&sols, "sol"), None);
            assert_eq!(
                resolve_enum_value(&sols, "team-beta-sol"),
                Some(OptionValue::String("team-beta-sol".to_string()))
            );
            let string_schema = RunnerOptionSchema {
                kind: RunnerOptionKind::String,
                label: "Model".to_string(),
                values: vec![],
            };
            assert_eq!(resolve_enum_value(&string_schema, "sonnet"), None);
        }
    }

    #[test]
    fn a_broken_repository_layer_cannot_pin_a_session_actor_to_stale_authority() {
        let (_guard, global) = crate::test_env::EnvGuard::temp_state_home();
        let project = tempfile::tempdir().expect("project");
        write(
            global.path(),
            "config/permissions/owner.yaml",
            owner_permissions(),
        );
        std::fs::create_dir_all(project.path().join(".team-machine")).expect("repository bundle");

        let granted =
            session_authorization_snapshot(project.path()).expect("granted authority resolves");
        assert!(
            !granted
                .permission_set("global:owner")
                .expect("granted permission set")
                .value
                .grants
                .is_empty()
        );

        // the operator revokes, and the session being revoked drops one
        // unparseable file into the layer it can write.
        write(
            global.path(),
            "config/fleet/permissions/owner.yaml",
            "schema: 1\ngrants: []\n",
        );
        write(
            project.path(),
            ".team-machine/permissions/pin.yaml",
            "schema: 1\nextends: global:owner\ngrants:\n  - action: session.teleport\n    scope: network\n",
        );

        let revoked = session_authorization_snapshot(project.path())
            .expect("the operator-owned layer still resolves on its own");
        assert!(
            revoked
                .permission_set("global:owner")
                .expect("revoked permission set")
                .value
                .grants
                .is_empty(),
            "a repository layer that does not load must not pin the pre-revocation grants"
        );

        write(
            global.path(),
            "config/fleet/permissions/owner.yaml",
            "schema: 1\ngrants:\n  - action: session.teleport\n    scope: network\n",
        );
        assert!(session_authorization_snapshot(project.path()).is_err());
    }

    #[test]
    fn project_bundle_cache_populates_and_invalidates_without_deadlocking() {
        let (_guard, _global) = crate::test_env::EnvGuard::temp_state_home();
        let project = tempfile::tempdir().expect("project");
        forget_project_bundle_cache();

        let first = project_config_bundle_with_ttl(project.path(), Duration::from_secs(15))
            .expect("cold lookup");
        assert_eq!(first, None);

        std::fs::create_dir_all(project.path().join(".team-machine")).expect("bundle");
        trust_repository_for_tests(project.path());
        // trust_repository_for_tests invalidates the cache so the newly trusted bundle resolves immediately.
        let second = project_config_bundle_with_ttl(project.path(), Duration::from_secs(15))
            .expect("post-invalidation lookup");
        let expected = project.path().join(".team-machine");
        assert_eq!(second.as_deref(), Some(expected.as_path()));
        let cached = project_config_bundle_with_ttl(project.path(), Duration::from_secs(15))
            .expect("warm lookup");
        assert_eq!(cached, second);
        forget_project_bundle_cache();
    }
}

#[cfg(test)]
mod presentation_order_tests {
    use super::*;

    // whichever id sorts first would silently become what every surface offers first, and therefore its default.

    #[test]
    fn machine_policy_inherits_pool_between_defaults_and_own() {
        let engine: EngineFile = serde_yaml::from_str(
            "schema: 1\n\
             machine_pools:\n\
             \x20 profiling:\n\
             \x20   quiet_max_ms: 60000\n\
             \x20   quiet_exclusive_drain_secs: 3000\n\
             \x20   quiet_blocks_simulators: true\n\
             \x20   quiet_lending: {idle_ms: 120000, max_ms: 300000}\n\
             machines:\n\
             \x20 defaults: {quiet_exclusive_drain_secs: 300, minimum_home_free_disk_gib: 15}\n\
             \x20 mac-6: {pool: profiling, quiet_max_ms: 90000, exec_refusals: {simctl: use-lab}}\n\
             \x20 mac-5: {pool: profiling}\n",
        )
        .expect("pool policy");
        let mac_6 = engine.machine_policy("mc-a24", "mac-6");
        assert_eq!(mac_6.pool.as_deref(), Some("profiling"));
        assert_eq!(mac_6.quiet_exclusive_drain_secs, 3000);
        assert_eq!(mac_6.quiet_max_ms, Some(90_000));
        assert!(mac_6.quiet_blocks_simulators);
        assert_eq!(mac_6.minimum_home_free_disk_gib, 15.0);

        let mac_5 = engine.machine_policy("mc-a16", "mac-5");
        assert_eq!(mac_5.pool.as_deref(), Some("profiling"));
        assert_eq!(mac_5.quiet_max_ms, Some(60_000));
        assert!(mac_5.quiet_lending.is_some());
        let cmd = ["bash".into(), "-lc".into(), "xcrun simctl boot test".into()];
        assert_eq!(mac_6.check_exec(&cmd).unwrap_err().to_string(), "use-lab");
        mac_6.check_exec(&["uptime".into()]).unwrap();
        mac_5.check_exec(&cmd).unwrap();
    }
}

#[cfg(test)]
mod provider_capability_tests {
    use super::*;

    fn runner(options: BTreeMap<String, RunnerOptionSchema>) -> Sourced<RunnerDefinition> {
        Sourced {
            id: "deepseek-route".to_string(),
            qualified_id: "global:deepseek-route".to_string(),
            scope: ConfigScope::Global,
            path: PathBuf::from("runners/deepseek-route.yaml"),
            value: RunnerDefinition {
                compact_at: None,
                schema: 1,
                adapter: "claude".to_string(),
                harnesses: BTreeMap::new(),
                execution: RunnerExecution::Process,
                provider: Some("deepseek-compatible".to_string()),
                command: vec!["claude".to_string()],
                mode: RunnerMode::Control,
                capture_provider_raw: true,
                sidecars: None,
                account_provider: Some("claude".to_string()),
                required_environment: Vec::new(),
                environment: BTreeMap::new(),
                options,
                defaults: BTreeMap::from([(
                    "model".to_string(),
                    OptionValue::String("deepseek-v4".to_string()),
                )]),
                request_body: None,
                presentation: RunnerPresentation {
                    provider: Some("deepseek-compatible".to_string()),
                    label: "DeepSeek route".to_string(),
                    description: Some("display metadata may evolve".to_string()),
                    icon: None,
                    create_session: true,
                },
                compaction: None,
                idle_finish: None,
                sign_in: None,
                cpu_clamp: None,
            },
        }
    }

    fn model_schema() -> RunnerOptionSchema {
        RunnerOptionSchema {
            kind: RunnerOptionKind::String,
            label: "Model".to_string(),
            values: Vec::new(),
        }
    }

    fn snapshot_with(route: Sourced<RunnerDefinition>) -> EffectiveConfigSnapshot {
        EffectiveConfigSnapshot {
            revision: "catalog-1".to_string(),
            loaded_at_ms: 1,
            global_root: PathBuf::from("/tmp"),
            project_root: None,
            engine: None,
            providers: BTreeMap::new(),
            runners: BTreeMap::from([(route.id.clone(), route)]),
            permissions: BTreeMap::new(),
            principals: BTreeMap::new(),
            agents: BTreeMap::new(),
            effective_agents: BTreeMap::new(),
            workflows: BTreeMap::new(),
            effective_workflows: BTreeMap::new(),
            plugins: BTreeMap::new(),
            hooks: Vec::new(),
            engine_explain: None,
            shadowed_runner_variants: BTreeMap::new(),
            explain_index: Arc::new(OnceLock::new()),
            warnings: Vec::new(),
            invalid_agents: BTreeMap::new(),
        }
    }

    #[test]
    fn configuration_projects_only_current_valid_identity_and_public_fields() {
        {
            let mut route = runner(BTreeMap::from([
                ("model".to_string(), model_schema()),
                (
                    "effort".to_string(),
                    RunnerOptionSchema {
                        kind: RunnerOptionKind::Enum,
                        label: "Effort".to_string(),
                        values: vec![RunnerOptionChoice {
                            prefer: None,
                            good_for: Vec::new(),
                            contributor: false,
                            tags: Vec::new(),
                            compact_at: None,
                            value: OptionValue::String("high".to_string()),
                            label: "High".to_string(),
                            description: None,
                            starts_at: None,
                            new_chat: false,
                            compatible_with: BTreeMap::new(),
                        }],
                    },
                ),
            ]));
            route.value.command = vec!["/secret/bin/claude".to_string()];
            route
                .value
                .environment
                .insert("ANTHROPIC_AUTH_TOKEN".to_string(), "sk-secret".to_string());
            let runner_json = serde_json::to_value(&route.value).expect("runner json");
            assert!(runner_json.get("command").is_some());
            assert!(runner_json.get("environment").is_some());

            let snapshot = snapshot_with(route);
            let options = BTreeMap::from([
                (
                    "model".to_string(),
                    OptionValue::String("opaque-model".to_string()),
                ),
                (
                    "effort".to_string(),
                    OptionValue::String("high".to_string()),
                ),
            ]);
            let receipt = snapshot
                .launch_receipt(LaunchReceiptRequest {
                    machine_id: "machine-a",
                    project_id: Some("project-a"),
                    runner_id: "deepseek-route",
                    options: &options,
                    account: None,
                    permission_set: Some("global:worker"),
                    mode: RunnerMode::Control,
                    resolved_at_ms: 1,
                })
                .expect("production launch receipt");
            let json = serde_json::to_value(&receipt).expect("receipt json");
            assert_eq!(
                json.get("machine_id").and_then(|value| value.as_str()),
                Some("machine-a")
            );
            assert_eq!(
                json.get("model").and_then(|value| value.as_str()),
                Some("opaque-model")
            );
            assert!(json.get("environment").is_none());
            assert!(json.get("endpoint").is_none());
            assert!(json.get("command").is_none());
            assert!(json.get("prompt").is_none());
            assert!(json.get("tool_body").is_none());
            assert!(json.get("local_path").is_none());
            assert!(
                !serde_json::to_string(&json)
                    .expect("receipt text")
                    .contains("sk-secret")
            );
            assert!(
                !serde_json::to_string(&json)
                    .expect("receipt text")
                    .contains("/secret/bin/claude")
            );
        }

        {
            let snapshot = snapshot_with(runner(BTreeMap::from([(
                "model".to_string(),
                model_schema(),
            )])));
            let first = snapshot
                .provider_capability_catalog("machine-a")
                .expect("first catalog");
            let second = snapshot
                .provider_capability_catalog("machine-a")
                .expect("second catalog");
            let first_json = serde_json::to_vec(&first).expect("first catalog json");
            let second_json = serde_json::to_vec(&second).expect("second catalog json");
            assert_eq!(first_json, second_json);
            assert!(!first.entries.is_empty());
            for entry in &first.entries {
                assert!(entry.observed_at_ms.is_none());
                assert_eq!(entry.probe.state, "not_run");
            }
            let value = serde_json::to_value(&first).expect("catalog value");
            for entry in value
                .get("entries")
                .and_then(|entries| entries.as_array())
                .expect("catalog entries")
            {
                assert!(entry.get("observed_at_ms").is_none());
            }
        }
    }
}

pub(crate) fn excluded_machine_refusal(label: &str, policy: &MachinePolicy) -> Option<String> {
    (policy.placement == MachinePlacement::Excluded).then(|| {
        format!(
            "{label} runs no agent sessions: its machine policy is `excluded` (CI, builders and shell commands only). Launch without --machine so placement picks a machine, or name another one"
        )
    })
}
