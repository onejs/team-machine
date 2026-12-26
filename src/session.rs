use std::collections::{BTreeMap, HashMap, HashSet};

pub(crate) mod history;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::activity::{Activity, FileChangeKind, QuestionOption, ToolStatus};
use crate::chunks::SummaryPreview;
use crate::events::{self, Event};
use crate::harness::Harness;
use crate::launch_plan::model_from_command;
use crate::paths;
use crate::state::State;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum SessionKind {
    #[default]
    Worker,
    /// retired: the former Rust summarizer's own sessions. archives still
    /// hold them, so they decode, and the archive walk skips them.
    Summarizer,
}

/// presentation-only ownership for short-lived workers created by a workflow. separate from [`SessionRecord::parent_id`]: parentage controls lifecycle cascades and routing, this only tells roster UIs which run contains the worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SessionWorkflow {
    pub run_id: String,
    pub workflow_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_session_id: Option<String>,
}

pub const WORKFLOW_ENV: &str = "TM_SESSION_WORKFLOW";

pub const ROSTER_HIDDEN_ENV: &str = "TM_ROSTER_HIDDEN";

fn roster_visible() -> Option<bool> {
    Some(false)
}

fn roster_flag_unstated(hidden: &Option<bool>) -> bool {
    *hidden != Some(true)
}

/// protocol 1 wrappers may reply with the legacy `inserted` and question forms; protocol 2 uses explicit pending/delivered replies. in both the wrapper owns the Enter decision because it alone sees unsubmitted local-human input.
pub const WRAPPER_PROTOCOL_LEGACY: u32 = 1;
/// protocol 3 wrappers honour `urgent`: they interrupt under the same PTY writer lock as the paste and Enter. a protocol-2 wrapper silently ignores the field, so the daemon must keep its busy hold for one (see `wrapper_honors_urgent`).
pub const WRAPPER_PROTOCOL_URGENT_AWARE: u32 = 3;
pub const WRAPPER_PROTOCOL_TERM_ATTACH: u32 = 4;
pub const WRAPPER_PROTOCOL_LIVE_SETTINGS: u32 = 5;
pub const WRAPPER_PROTOCOL_ADOPTED_OWNERS: u32 = 6;
pub const WRAPPER_PROTOCOL_IDLE_MAINTENANCE: u32 = 7;
pub const WRAPPER_PROTOCOL_CURRENT: u32 = 10;
pub const WRAPPER_PROTOCOL_MIN_SUPPORTED: u32 = WRAPPER_PROTOCOL_LEGACY;

/// a wrapper keeps the binary it started with, so a freshly deployed daemon talks to older wrappers. an unstamped or pre-3 wrapper ignores `urgent`, so the daemon keeps its own busy hold rather than pasting into a running turn.
pub fn wrapper_honors_urgent(record: &SessionRecord) -> bool {
    record
        .wrapper_protocol_version
        .is_some_and(|version| version >= WRAPPER_PROTOCOL_URGENT_AWARE)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WrapperProtocolCompatibility {
    Current,
    LegacyCompatible,
    Unversioned,
    Incompatible,
}

impl WrapperProtocolCompatibility {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::LegacyCompatible => "legacy_compatible",
            Self::Unversioned => "unversioned",
            Self::Incompatible => "incompatible",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WrapperProtocolFleet {
    pub current: usize,
    pub legacy_compatible: usize,
    pub unversioned: usize,
    pub incompatible: usize,
}

impl SessionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SessionKind::Worker => "worker",
            SessionKind::Summarizer => "summarizer",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PendingQuestion {
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<QuestionOption>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub approval: bool,
    /// a typed message answers it too, as what to change.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub accepts_text: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ProviderLimitWedge {
    #[serde(default)]
    pub provider_event: bool,
    pub detected_at_ms: u64,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionActivityStatus {
    Thinking,
    Coding,
    Searching,
    Reading,
    Building,
    Testing,
    Running,
    Writing,
    Waiting,
    Idle,
    Done,
}

impl SessionActivityStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Thinking => "thinking",
            Self::Coding => "coding",
            Self::Searching => "searching",
            Self::Reading => "reading",
            Self::Building => "building",
            Self::Testing => "testing",
            Self::Running => "running",
            Self::Writing => "writing",
            Self::Waiting => "waiting",
            Self::Idle => "idle",
            Self::Done => "done",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct FinishRefusal {
    pub at_ms: u64,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AgentCommand {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SessionRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_target: Option<crate::execution_target::Binding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier_authority: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_at_override: Option<u64>,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapper_pid: Option<u32>,
    pub pid: u32,
    pub command: Vec<String>,
    pub cwd: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub harness: Harness,
    #[serde(default)]
    pub kind: SessionKind,
    /// true when `tm _session` owns the PTY with no controlling terminal; only these are reaped after sitting idle, while interactive terminal sessions stay visible until closed.
    #[serde(default)]
    pub headless: bool,
    /// control protocol of this long-lived wrapper. `None` means the record predates stamping; not inferred as v1 because unstamped live wrappers can show either rollout behavior.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapper_protocol_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_sha_short: Option<String>,
    #[serde(default)]
    pub build_dirty: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_token_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_mode: Option<crate::config_engine::RunnerMode>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub runner_options: std::collections::BTreeMap<String, crate::config_engine::OptionValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_schema: Option<crate::config_engine::ResolvedRunnerSchema>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent_commands: Vec<AgentCommand>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_revision: Option<String>,
    /// immutable, privacy-filtered meaning of the configured launch. legacy records omit it and stay unknown; the first write freezes even `None`. never reconstructed from the raw launch command or environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_receipt: Option<crate::config_engine::LaunchReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_context: Option<String>,
    #[serde(default)]
    pub lifecycle_managed: bool,
    /// a fleet utility session (a `tm exec` remote shell, a deploy canary): its row publishes so exec routing reaches it, but it gets no `session_roster` row (`specs/mobile-overview-rows.md`). `None` means unknown: a cloud row its owner published before the column existed.
    #[serde(
        default = "roster_visible",
        skip_serializing_if = "roster_flag_unstated"
    )]
    pub roster_hidden: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawner_id: Option<String>,
    /// true once this session launched a worker on any machine: a lead whose workers all run elsewhere leaves no local child record, so the descendant census reads the fleet when this is set. monotonic, never cleared.
    #[serde(default)]
    pub has_launched_worker: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<SessionWorkflow>,
    #[serde(default, alias = "summarizer_disabled")]
    pub sidecars_off: bool,
    /// coalescing window for inbound agent messages, in ms; `None` delivers each as it arrives. a session many agents report to pays one model turn per message, so the daemon stamps each agent send with the close of the current window and the idle nudge submits the whole window as one prompt. human and service messages ignore it ([`crate::delivery::SendOrigin`]). every planned launch defaults to fifteen minutes; `tm session inbox throttle` sets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub throttle_interval_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "ChatControls::is_default")]
    pub chat_controls: ChatControls,
    #[serde(default = "default_state")]
    pub state: State,
    /// first time this session reached an idle composer that can accept injected input. the control socket is live earlier, while a booting TUI can still discard PTY writes. once set, later running turns stay input-ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_ready_at_ms: Option<u64>,
    #[serde(default)]
    pub awaiting_answer: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_question: Option<PendingQuestion>,
    /// a provider hard limit ended the latest model invocation without work. the harness may sit at an idle composer, but the durable state stays `limit_wedged` since another turn cannot succeed until the provider resets; sends remain durable mail while set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_limit_wedge: Option<ProviderLimitWedge>,
    /// when the current unanswered question started, from the event log: a stale value is "stuck", a fresh one a live back-and-forth. only set while `awaiting_answer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub awaiting_since_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_summary: Option<SummaryPreview>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_status: Option<SessionActivityStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_action_ts_ms: Option<u64>,
    /// latest completed assistant prose row. unlike `last_action_ts_ms`, tool calls and file edits never advance it, so clients can use it as an honest unread cursor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_agent_message_ts_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// compact slug for dense rows and human refs, fixed for the session's life by the first substantive prompt. rolling summaries never own it; the canonical id is still `id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub slug_pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub claude_session_uuids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// daemon-attested privilege facts about the session that caused this one, stamped at creation from [`crate::policy::PRIVILEGE_ORIGIN_ENV`]. a remote exec shell borrows a large origin's size for the privilege gate; agent sessions carry their own model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privilege_origin: Option<crate::policy::PrivilegeOrigin>,
    /// verified kind of the actor whose start or resume produced this record, stamped by the wrapper at every launch. a human-launched session refuses agent stops (see `authorization::authorize`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_actor_kind: Option<crate::authorization::ActorKind>,
    pub started_at_ms: u64,
    #[serde(default)]
    pub last_state_change_ms: u64,
    #[serde(default)]
    #[schema(value_type = String)]
    pub socket_path: PathBuf,
    #[serde(default)]
    #[schema(value_type = String)]
    pub pty_log_path: PathBuf,
    /// logical PTY offset where this attempt's output begins. a relaunch reusing a session id appends to the same pty log, so startup-failure classification must not read earlier bytes: a previous attempt's `Not logged in` tail would stop the fresh session.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub pty_attempt_start_offset: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub pty_retained_start_offset: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pty_history_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pty_history_reaped: Option<crate::retention::PtyReapedMarker>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause: Option<crate::pause::PauseState>,
    /// the pty captured output verbatim (post-processing off), so waited readers print it as-is. older records read as cooked captures, which undo ONLCR on the way out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pty_raw_output: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub command_streams: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_exit_observed_at_ms: Option<u64>,
    #[serde(default)]
    #[schema(value_type = String)]
    pub events_path: PathBuf,
    #[serde(default)]
    #[schema(value_type = String)]
    pub summary_path: PathBuf,
    #[serde(default)]
    pub exited_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_detached_at_ms: Option<u64>,
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// why a worker died fast or without doing work (a codex startup gate, or a generic early exit), classified from the pty-log tail at exit (`classify_silent_exit` in `pty.rs`) so a silent exit-0 names its cause. `None` for a normal exit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_reason: Option<String>,
    /// the authoritative startup outcome: true only when the session never got going. `exit_reason` also carries ordinary post-start notes (daemon restart, closed window), so receipts read this flag, never the reason text.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub startup_failed: bool,
    #[serde(default)]
    pub claude_config_dir: Option<String>,
    /// provider/endpoint env captured from the worker's launch environment beyond the OAuth account: a custom `ANTHROPIC_BASE_URL`, token and model aliases. empty for a plain Claude-account worker; captured live so renamed harnesses never go stale. worker sessions only.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub provider_env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_account: Option<crate::accounts::LaunchAccountMetadata>,
    /// when `tm finish` (or the finish backstop) marked the session done. the daemon closes it after `finish_grace_ms` unless a human attaches or a message lands first, either of which clears this. `None` means never finished, or resumed after a finish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_grace_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub finish_backstop: bool,
    /// the once-guard: a finish notifies the parent exactly once even if the daemon re-scans every sweep. cleared with `finished_at_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_notified_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub finish_notice_muted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_result: Option<String>,
    /// the last refusal of this session's own `tm finish`. a Codex exec yield shorter than the finish backgrounds it, so the agent can end its turn believing it finished; idle maintenance tells it once. cleared by a successful finish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_refusal: Option<FinishRefusal>,
    /// unique launch token minted by the spawn requester: a federated spawn whose reply is lost is resolved by looking the token up on the target, so a transport failure never tempts a duplicate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_token: Option<String>,
    /// exact id of the run this one handed off to, written once by the respawn receipt executor after custody settles. operational addressing follows the chain to the newest incarnation, while logs, attribution, cleanup and custody read this exact record; a finished or stopped successor never makes this run current again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub successor_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub successor_request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub successor_committed_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub provider_threads:
        std::collections::BTreeMap<String, crate::provider_threads::ProviderThread>,
}

pub const STARTUP_ABORTED_PREFIX: &str = "startup aborted:";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ChatControls {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub throttle_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) next_wake: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_policy: Option<RestartPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_updates: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_settled_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_snooze_until_ms: Option<u64>,
}

impl ChatControls {
    pub(crate) const ENV: &str = "TM_INHERITED_CHAT_CONTROLS";

    fn path(id: &str) -> Result<PathBuf> {
        paths::validate_session_id(id)?;
        Ok(paths::state_dir()?
            .join("chat-controls")
            .join(format!("{id}.json")))
    }

    fn read(id: &str) -> Result<Option<Self>> {
        let path = Self::path(id)?;
        crate::paths::read_json_opt(&path)
    }

    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub(crate) fn inherit(mut self, env: &mut BTreeMap<String, String>) -> Result<()> {
        self.attention_settled_ms = None;
        self.attention_snooze_until_ms = None;
        if !self.is_default() {
            env.insert(Self::ENV.into(), serde_json::to_string(&self)?);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RestartPolicy {
    Off,
    SameGroup,
    SameModel,
}

impl RestartPolicy {
    pub(crate) fn preserves_model(self) -> bool {
        self == Self::SameModel
    }
}

impl SessionRecord {
    pub(crate) fn set_chat_controls(&mut self, controls: ChatControls) -> Result<()> {
        let path = ChatControls::path(&self.id)?;
        paths::atomic_write_private(&path, &serde_json::to_vec(&controls)?)?;
        self.chat_controls = controls;
        Ok(())
    }

    pub(crate) fn sends_final_messages(&self) -> Result<bool> {
        if let Some(choice) = self.chat_controls.final_updates {
            return Ok(choice);
        }
        let Some(launcher) = self.launch_actor_kind else {
            return Ok(false);
        };
        let cwd = Path::new(self.config_context.as_deref().unwrap_or(&self.cwd));
        Ok(crate::policy::load_owner_updates_policy_for(cwd)?
            .final_messages_for
            .iter()
            .any(|kind| kind == launcher.as_str()))
    }

    pub fn failed_to_start(&self) -> bool {
        self.startup_failed
            || self
                .exit_reason
                .as_deref()
                .is_some_and(|reason| reason.starts_with(STARTUP_ABORTED_PREFIX))
    }

    /// workflow metadata for roster projections. older records without the field are recognized as Model API conversations from the private cwd contract, so an upgrade condenses the backlog immediately.
    pub fn workflow_for_display(&self) -> Option<SessionWorkflow> {
        self.workflow.clone().or_else(|| {
            let components = Path::new(&self.cwd)
                .components()
                .filter_map(|component| match component {
                    std::path::Component::Normal(component) => {
                        Some(component.to_string_lossy().into_owned())
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            for window in components.windows(3) {
                if window[0] == "model-api"
                    && window[1].starts_with("server-")
                    && window[2].starts_with("tmconv_")
                {
                    return Some(SessionWorkflow {
                        run_id: window[1].clone(),
                        workflow_id: "internal:model-api".to_string(),
                        title: "Model API".to_string(),
                        owner_session_id: None,
                    });
                }
            }
            None
        })
    }

    pub fn relaunch_permission_override(&self) -> Option<String> {
        self.permission_override.clone().or_else(|| {
            self.agent
                .is_none()
                .then(|| self.permissions.clone())
                .flatten()
        })
    }
}

pub fn config_resolution_cwd(record: &SessionRecord) -> &Path {
    record
        .config_context
        .as_deref()
        .map(Path::new)
        .unwrap_or_else(|| Path::new(&record.cwd))
}

/// the directory a relaunch must run in: the record's own `cwd`, not [`config_resolution_cwd`]. scope, working tree, uncommitted work and the worktree lock are keyed to it, and `_session` derives scope from where the harness runs; resuming in the config context lands in the project scope and the adopt is refused.
pub fn relaunch_cwd(record: &SessionRecord) -> &Path {
    Path::new(&record.cwd)
}

pub(crate) fn uses_acp_input(record: &SessionRecord) -> bool {
    record
        .launch_receipt
        .as_ref()
        .is_some_and(|receipt| receipt.transport_kind == crate::config_engine::ACP_TRANSPORT)
}

pub fn runner_accepts_commands(record: &SessionRecord) -> bool {
    record.runner_mode == Some(crate::config_engine::RunnerMode::Control)
}

/// daemon-attested privilege facts for a spawn this session issues: its own size when it carries a model signal, else the origin it borrowed (transitive across exec hops). only daemons call this, on records they own or mirror.
pub fn privilege_origin_from_record(
    record: &SessionRecord,
) -> Option<crate::policy::PrivilegeOrigin> {
    let owned = |field: Option<&str>, option: &str| {
        field
            .filter(|value| !value.trim().is_empty())
            .map(str::to_string)
            .or_else(|| {
                record
                    .runner_options
                    .get(option)
                    .map(ToString::to_string)
                    .filter(|value| !value.trim().is_empty())
            })
    };
    let model = owned(record.model.as_deref(), "model");
    let effort = owned(record.effort.as_deref(), "effort");
    if model.is_none() && effort.is_none() {
        return record.privilege_origin.clone();
    }
    Some(crate::policy::PrivilegeOrigin {
        session: record.id.clone(),
        model,
        effort,
        runner: record.runner.clone(),
    })
}

/// remove durable authorization state before a record leaves the daemon or CLI: the per-session bearer hash is the only durable credential; actor claims are derived at use time.
pub(crate) fn clear_authorization_fields_for_output(record: &mut SessionRecord) {
    record.authorization_token_hash = None;
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

pub fn enrich_pty_retention(record: &mut SessionRecord) {
    record.pty_retained_start_offset = 0;
    record.pty_history_truncated = false;
    record.pty_history_reaped = crate::retention::read_reaped_marker(&record.pty_log_path);
    if let Ok(retained_start) = crate::transcript::retained_start(&record.pty_log_path) {
        record.pty_retained_start_offset = retained_start;
        record.pty_history_truncated = retained_start > 0;
    }
}

/// provider and runner env captured across the wrapper boundary. provider env is reused on resume, compaction is recompiled from the session override and defaults, and the oauth account is captured separately as `claude_config_dir`.
pub(crate) const PROVIDER_ENV_KEYS: &[&str] = &[
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "META_API_KEY",
    "OPENCODE_CONFIG_CONTENT",
    CLAUDE_MAX_CONTEXT_ENV,
    CLAUDE_AUTO_COMPACT_WINDOW_ENV,
    CLAUDE_AUTOCOMPACT_PERCENT_ENV,
];

pub(crate) const CLAUDE_MAX_CONTEXT_ENV: &str = "CLAUDE_CODE_MAX_CONTEXT_TOKENS";
pub(crate) const CLAUDE_AUTO_COMPACT_WINDOW_ENV: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";
pub(crate) const CLAUDE_AUTOCOMPACT_PERCENT_ENV: &str = "CLAUDE_AUTOCOMPACT_PCT_OVERRIDE";
pub(crate) const RUNNER_COMPACTION_ENV_KEYS: &[&str] = &[
    CLAUDE_MAX_CONTEXT_ENV,
    CLAUDE_AUTO_COMPACT_WINDOW_ENV,
    CLAUDE_AUTOCOMPACT_PERCENT_ENV,
];

fn capture_provider_env() -> BTreeMap<String, String> {
    PROVIDER_ENV_KEYS
        .iter()
        .filter_map(|&k| {
            std::env::var(k)
                .ok()
                .filter(|v| !v.is_empty())
                .map(|v| (k.to_string(), v))
        })
        .collect()
}

pub(crate) fn is_anthropic_base_url(raw: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(raw.trim()) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    host == "api.anthropic.com" || host.ends_with(".api.anthropic.com")
}

fn default_state() -> State {
    State::Running
}

/// what the agent definition says about being reaped, or `None` with no agent key. a key that no longer resolves reads as opted out: a role we cannot read is not one we may assume consented.
pub(crate) fn agent_auto_reap_optin(record: &SessionRecord) -> Option<bool> {
    let agent = record.agent.as_deref()?;
    Some(
        crate::config_engine::runtime_snapshot(config_resolution_cwd(record))
            .ok()
            .and_then(|snapshot| {
                snapshot
                    .resolve_agent(agent)
                    .map(|agent| agent.value.definition.lifecycle.auto_reap)
            })
            .unwrap_or(false),
    )
}

pub fn agent_contributes_project_activity(record: &SessionRecord) -> bool {
    let Some(agent) = record.agent.as_deref() else {
        return false;
    };
    crate::config_engine::runtime_snapshot(config_resolution_cwd(record))
        .ok()
        .and_then(|snapshot| snapshot.resolve_agent(agent).cloned())
        .is_some_and(|agent| agent.value.definition.lifecycle.project_activity)
}

/// eligible for the daemon's unattended reaper: no human is in the loop, so the agent definition's opt-in is the consent and a session without an agent key never gave one. internal service workflows are automated runners, always eligible.
pub fn is_auto_reap_eligible(record: &SessionRecord) -> bool {
    matches!(record.kind, SessionKind::Worker)
        && (agent_auto_reap_optin(record) == Some(true)
            || record
                .workflow_for_display()
                .is_some_and(|w| w.workflow_id.starts_with("internal:")))
}

pub fn is_idle_headless_auto_reap_eligible(record: &SessionRecord) -> bool {
    is_auto_reap_eligible(record) && record.headless && !crate::idle_sessions::eligible(record)
}

/// how long a still-starting session keeps its startup reap exemption: the spawn path budgets ~20s for first-prompt delivery, so five minutes is headroom; past it an armed gate means the spawner died mid-handshake.
pub const STARTUP_REAP_EXEMPT_MS: u64 = 5 * 60_000;

/// whether an idle reap may proceed now; pure, the caller reads the startup-prompt gate. a session whose first prompt has not started a turn is still starting, never idle.
pub fn startup_reap_exempt(startup_gate_armed: bool, session_age_ms: u64) -> bool {
    startup_gate_armed && session_age_ms < STARTUP_REAP_EXEMPT_MS
}

pub(crate) fn idle_cleanup_held(record: &SessionRecord) -> bool {
    crate::pause::is_paused(record).unwrap_or(true)
        || crate::paths::pending_context_path(&record.id)
            .and_then(|path| path.try_exists().map_err(Into::into))
            .unwrap_or(true)
}

/// eligible for `tm stop --idle-headless`, which dry-runs unless `--yes`. the operator is the consent, so an agent definition's opt-in is not required (it made the sweep blind to sessions launched by `--group`/`--runner`, which carry no agent key). a role that opted out is still honored, which keeps coordinators out.
pub fn is_idle_headless_cleanup_eligible(record: &SessionRecord) -> bool {
    matches!(record.kind, SessionKind::Worker)
        && record.headless
        && agent_auto_reap_optin(record) != Some(false)
}

pub struct SessionGuard {
    pub record: SessionRecord,
    pub finalized: bool,
}

impl SessionGuard {
    pub fn finalize(self, exit_code: i32) -> Result<()> {
        // archival is a read-modify-write, so it takes the record lock or a concurrent slug rename or detach would be overwritten. safe here because finalize's only enrichment, `enrich_derived_from_events_in_memory`, never reacquires the lock.
        let id = self.record.id.clone();
        with_record_lock(&id, move || self.finalize_locked(exit_code))?
    }

    fn finalize_locked(mut self, exit_code: i32) -> Result<()> {
        let now = now_ms();
        // finalize from the latest record so exit archival cannot restore the wrapper's stale startup copy over a daemon update. a record a newer build wrote that this one cannot read stays live for that build to archive.
        let mut record = match load_record_readonly(&self.record.id) {
            Ok(record) => record,
            Err(error) if paths::record_path(&self.record.id)?.exists() => {
                return Err(error).context("leave the unreadable live record for a newer build");
            }
            Err(_) => self.record.clone(),
        };
        self.finalized = true;
        if record.exit_reason.is_none() {
            record.exit_reason = self.record.exit_reason.clone();
        }
        record.startup_failed |= self.record.startup_failed;
        let exited_at_ms = exit_time_or(&record, now);
        record.exited_at_ms = Some(exited_at_ms);
        record.command_exit_observed_at_ms = None;

        let mut effective_exit_code = match (record.exit_code, self.record.exit_code) {
            (Some(c), _) if c != 0 => c,
            (_, Some(c)) if c != 0 => c,
            _ => exit_code,
        };

        if record.harness.has_conversation_turns() && effective_exit_code == 0 {
            let events = crate::events::read_all(&record.events_path).unwrap_or_default();
            let turns = crate::turns::build_turns(&events);
            let has_agent_work = turns.iter().any(|t| t.has_agent_work());
            if !has_agent_work {
                effective_exit_code = 1;
                if record.exit_reason.is_none() {
                    record.startup_failed = true;
                    let classified = crate::pty::classify_silent_exit(
                        record.harness,
                        &record.pty_log_path,
                        &record.events_path,
                        effective_exit_code,
                        record.started_at_ms,
                        record.pty_attempt_start_offset,
                    );
                    record.exit_reason = classified.or_else(|| {
                        Some(format!(
                            "{} session exited with zero conversation turns completed",
                            record.harness.as_str()
                        ))
                    });
                }
            }
        }
        record.exit_code = Some(effective_exit_code);
        record.state = State::Exited;
        record.awaiting_answer = false;
        record.pending_question = None;
        record.agent_commands.clear();
        record.last_state_change_ms = exited_at_ms;
        // a coalescing window only protects a live session's turn budget, so drop the deadlines rather than leave mail scheduled against a gone session: `tm show mail` then reports the backlog as stranded and a resumed session gets it at once. the messages stay in the mailbox as evidence, and the interval stays on the record so a resume keeps the throttle the session chose.
        if let Err(error) = crate::mailbox::release_pending(&record.scope, &record.id) {
            crate::note!("failed to release queued mail for {}: {error:#}", record.id);
        }
        // persist the harness-native session id so `resume` can relaunch via `<harness> --resume <id>`; it is otherwise read-time enrichment from the event log, which may be gone.
        if record.harness_session_id.is_none() {
            record.harness_session_id = durable_harness_session_id(&record);
        }
        record.claude_session_uuids = collect_claude_session_uuids(&record, true)
            .into_iter()
            .collect();
        record.claude_session_uuids.sort();
        enrich_derived_from_events_in_memory(&mut record);
        // a death finalized while the daemon is down would archive unattributed: name the restart coincidence while the shutdown snapshot still proves it.
        if record.exit_reason.is_none()
            && let Some(note) = restart_window_note(&record)
        {
            record.exit_reason = Some(note);
        }

        // archive the scope snapshot before removing the live record and fail loudly if it cannot be written: the live record is the only other copy of the metadata, so a failure between the two must leave it for `archive_unreachable_live_record` to pick up on the next `list`.
        let archived_path = paths::archived_record_path(&self.record.scope, &self.record.id)
            .context("resolve archived record path")?;
        write_record_at(&archived_path, &record)
            .with_context(|| format!("write archived record {}", archived_path.display()))?;

        let _ = fs::remove_file(&self.record.socket_path);
        if let Ok(path) = paths::record_path(&self.record.id) {
            let _ = fs::remove_file(path);
        }
        crate::owner_status::remove_delivered_digest(&self.record.id);
        crate::artifacts::finalize_record_artifacts(&record)
    }
}

/// publish a reaped child's exit code to the live record before any exit publication, so readers see completion with its code. a wrapper dying between reap and archive still leaves the code for the unreachable-archive repair. only fills a missing code (a delivery-marked result keeps precedence, matching [`SessionGuard::finalize`]); `state` is untouched so readers keep waiting on the wrapper's own verdict.
pub fn publish_exit_code(session_id: &str, exit_code: i32) -> Result<()> {
    publish_session_exit_code(session_id, exit_code, false)
}

pub(crate) fn publish_command_wait_status(session_id: &str, exit_code: i32) -> Result<()> {
    publish_session_exit_code(session_id, exit_code, true)
}

fn publish_session_exit_code(session_id: &str, exit_code: i32, output_pending: bool) -> Result<()> {
    with_record_lock(session_id, || {
        let mut live = match load_live_record(session_id) {
            Ok(record) => record,
            Err(_) => return Ok(()),
        };
        if live.exit_code.is_some() && live.command_exit_observed_at_ms.is_some() == output_pending
        {
            return Ok(());
        }
        live.exit_code.get_or_insert(exit_code);
        if output_pending {
            live.command_exit_observed_at_ms = Some(now_ms());
        } else {
            live.exited_at_ms = Some(
                live.command_exit_observed_at_ms
                    .take()
                    .unwrap_or_else(now_ms),
            );
        }
        write_record(&live)
    })?
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        if self.finalized {
            return;
        }
        // crash path: leave the live record but drop the socket, so the session reads as unreachable and the next `tm list` archives it via `archive_unreachable_live_record`. removing the record here destroyed the metadata, since this path never archives.
        let _ = fs::remove_file(&self.record.socket_path);
    }
}

/// allocate a fresh session id, so a caller that must set up session-keyed resources before spawning the child (native activity transports binding sockets) can reserve it.
pub fn new_session_id() -> Result<String> {
    generate_id()
}

pub fn new_session_id_with_progress(progress: &dyn Fn(&str)) -> Result<String> {
    generate_id_with_progress(progress)
}

#[derive(Debug, Clone, Default)]
pub struct SessionBinding {
    pub agent: Option<String>,
    pub permissions: Option<String>,
    pub permission_override: Option<String>,
    pub model_permission_floor: Option<String>,
    pub authorization_token_hash: Option<String>,
    pub config_context: Option<String>,
}

impl SessionBinding {
    pub fn validate_for_kind(&self, kind: SessionKind) -> Result<()> {
        match kind {
            SessionKind::Worker if self.permissions.is_none() => {
                bail!("a worker session must bind an effective permission set")
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn create_record_full(
    id: String,
    pid: u32,
    command: &[OsString],
    cwd: PathBuf,
    scope: String,
    harness: Harness,
    kind: SessionKind,
    binding: SessionBinding,
    parent_id: Option<String>,
) -> Result<(SessionRecord, SessionGuard)> {
    create_record_full_with_artifact_overrides_headless_and_launch_account(
        id,
        pid,
        command,
        cwd,
        scope,
        harness,
        kind,
        binding,
        parent_id,
        None,
        &crate::config::ArtifactConfigOverrides::default(),
        false,
        crate::accounts::metadata_from_env(),
        false,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn create_record_full_with_artifact_overrides_headless_and_launch_account(
    id: String,
    pid: u32,
    command: &[OsString],
    cwd: PathBuf,
    scope: String,
    harness: Harness,
    kind: SessionKind,
    binding: SessionBinding,
    parent_id: Option<String>,
    spawner_id: Option<String>,
    artifact_overrides: &crate::config::ArtifactConfigOverrides,
    headless: bool,
    launch_account: Option<crate::accounts::LaunchAccountMetadata>,
    sidecars_off: bool,
    throttle_interval_ms: Option<u64>,
    launch_actor_kind: Option<crate::authorization::ActorKind>,
) -> Result<(SessionRecord, SessionGuard)> {
    binding.validate_for_kind(kind)?;
    let config_cwd = binding
        .config_context
        .as_deref()
        .map(Path::new)
        .unwrap_or(&cwd);
    let artifact_config =
        crate::config::Config::load_for_cwd_with_artifact_overrides(config_cwd, artifact_overrides)
            .with_context(|| {
                format!(
                    "failed to load artifact config for {}",
                    config_cwd.display()
                )
            })?
            .artifacts;
    let socket_path = paths::socket_path(&id)?;
    let pty_log_path = paths::pty_log_path(&scope, &id)?;
    let events_path = paths::events_path(&scope, &id)?;
    let summary_path = paths::summary_path(&scope, &id)?;
    let now = now_ms();
    let machine_id = crate::machine::this_machine_id();
    let project = crate::projects::ProjectRecord::derive(config_cwd, machine_id.as_deref());
    let worktree_id = crate::diag::startup_operation("record_worktree", &cwd, || {
        crate::worktrees::worktree_id_for_cwd(&project, &cwd)
    });
    let build = crate::build_info::current();

    let runner_options = match std::env::var("TM_RUNNER_OPTIONS") {
        Ok(raw) => serde_json::from_str(&raw).context("parse TM_RUNNER_OPTIONS")?,
        Err(std::env::VarError::NotPresent) => std::collections::BTreeMap::new(),
        Err(std::env::VarError::NotUnicode(_)) => {
            bail!("TM_RUNNER_OPTIONS is not valid Unicode")
        }
    };
    let runner_mode = match std::env::var("TM_RUNNER_MODE") {
        Ok(value) => Some(value.parse().map_err(anyhow::Error::msg)?),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            bail!("TM_RUNNER_MODE is not valid Unicode")
        }
    };
    let runner_schema = match std::env::var("TM_RUNNER_SCHEMA") {
        Ok(raw) => Some(serde_json::from_str(&raw).context("parse TM_RUNNER_SCHEMA")?),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            bail!("TM_RUNNER_SCHEMA is not valid Unicode")
        }
    };
    let mut launch_receipt = match std::env::var("TM_LAUNCH_RECEIPT") {
        Ok(raw) => Some(
            serde_json::from_str::<crate::config_engine::LaunchReceipt>(&raw)
                .context("parse TM_LAUNCH_RECEIPT")?,
        ),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            bail!("TM_LAUNCH_RECEIPT is not valid Unicode")
        }
    };
    if let Some(receipt) = &mut launch_receipt {
        receipt.model_permission_floor = binding.model_permission_floor;
    } else if binding.model_permission_floor.is_some() {
        bail!("model permission floor requires a launch receipt");
    }
    let workflow = match std::env::var(WORKFLOW_ENV) {
        Ok(raw) => Some(serde_json::from_str(&raw).context("parse TM_SESSION_WORKFLOW")?),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            bail!("TM_SESSION_WORKFLOW is not valid Unicode")
        }
    };
    let privilege_origin = match std::env::var(crate::policy::PRIVILEGE_ORIGIN_ENV) {
        Ok(raw) => serde_json::from_str(&raw).ok(),
        Err(_) => None,
    };
    if let Some(receipt) = launch_receipt.as_ref()
        && machine_id.as_deref() != Some(receipt.machine_id.as_str())
    {
        bail!(
            "launch receipt belongs to machine `{}` but this session is owned by `{}`",
            receipt.machine_id,
            machine_id.as_deref().unwrap_or("unknown")
        );
    }
    let mut record = SessionRecord {
        execution_target: std::env::var(crate::execution_target::ENV)
            .ok()
            .map(|value| serde_json::from_str(&value))
            .transpose()
            .context("decode execution target binding")?,
        tier_authority: None,
        successor_id: None,
        successor_request_id: None,
        successor_committed_at_ms: None,
        provider_threads: Default::default(),
        id: id.clone(),
        machine_id,
        project_id: Some(project.project_id),
        worktree_id: Some(worktree_id),
        wrapper_pid: Some(std::process::id()),
        pid,
        command: command
            .iter()
            .map(|arg| arg.to_string_lossy().to_string())
            .collect(),
        cwd: cwd.to_string_lossy().to_string(),
        scope,
        harness,
        kind,
        headless,
        wrapper_protocol_version: Some(WRAPPER_PROTOCOL_CURRENT),
        build_sha_short: Some(build.git_sha_short),
        build_dirty: build.git_dirty,
        agent: binding.agent,
        permissions: binding.permissions,
        permission_override: binding.permission_override,
        authorization_token_hash: binding.authorization_token_hash,
        runner: std::env::var("TM_RUNNER")
            .ok()
            .filter(|value| !value.trim().is_empty()),
        runner_mode,
        runner_options,
        runner_schema,
        agent_commands: Vec::new(),
        config_revision: std::env::var("TM_CONFIG_REVISION")
            .ok()
            .filter(|value| !value.trim().is_empty()),
        compact_at: launch_receipt.as_ref().and_then(|r| r.compact_at),
        compact_at_override: std::env::var("TM_COMPACT_AT_OVERRIDE")
            .ok()
            .and_then(|s| s.parse().ok()),
        launch_receipt,
        config_context: binding.config_context,
        lifecycle_managed: std::env::var_os("TM_LIFECYCLE_MANAGED").is_some(),
        roster_hidden: Some(std::env::var_os(ROSTER_HIDDEN_ENV).is_some()),
        team_run_id: std::env::var("TM_TEAM_RUN")
            .ok()
            .filter(|value| !value.trim().is_empty()),
        parent_id,
        spawner_id,
        has_launched_worker: false,
        workflow,
        sidecars_off,
        throttle_interval_ms: throttle_interval_ms.filter(|interval| *interval > 0),
        chat_controls: std::env::var(ChatControls::ENV)
            .ok()
            .map(|raw| serde_json::from_str(&raw))
            .transpose()
            .context("decode inherited chat controls")?
            .unwrap_or_default(),
        state: State::Running,
        input_ready_at_ms: None,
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
        harness_session_id: harness.native_resume_id(command),
        claude_session_uuids: Vec::new(),
        model: None,
        effort: None,
        privilege_origin,
        launch_actor_kind,
        started_at_ms: now,
        last_state_change_ms: now,
        socket_path,
        pty_log_path,
        pty_attempt_start_offset: 0,
        pty_retained_start_offset: 0,
        pty_history_truncated: false,
        pty_history_reaped: None,
        pause: None,
        pty_raw_output: std::env::var_os("TM_PTY_RAW_OUTPUT").is_some(),
        command_streams: std::env::var_os(crate::child_startup::SPLIT_OUTPUT_ENV).is_some(),
        command_exit_observed_at_ms: None,
        events_path,
        summary_path,
        exited_at_ms: None,
        terminal_detached_at_ms: None,
        exit_code: None,
        exit_reason: None,
        startup_failed: false,
        claude_config_dir: matches!(kind, SessionKind::Worker)
            .then(|| {
                std::env::var("CLAUDE_CONFIG_DIR")
                    .ok()
                    .filter(|s| !s.is_empty())
            })
            .flatten(),
        provider_env: if matches!(kind, SessionKind::Worker) {
            capture_provider_env()
        } else {
            BTreeMap::new()
        },
        launch_account,
        finished_at_ms: None,
        finish_grace_ms: None,
        finish_backstop: false,
        finish_notified_at_ms: None,
        finish_notice_muted: false,
        finish_result: None,
        finish_refusal: None,
        launch_token: None,
    };
    record.model = record
        .runner_options
        .get("model")
        .and_then(|value| match value {
            crate::config_engine::OptionValue::String(value) => Some(value.clone()),
            crate::config_engine::OptionValue::Boolean(_) => None,
        })
        .or_else(|| model_from_command(&record.command))
        .or_else(|| model_from_harness_config(&record))
        .and_then(|model| reported_model(&record, &model));
    let events_path = record.events_path.clone();
    crate::diag::startup_operation("record_initialize", &events_path, || {
        initialize_record(&mut record)
    })?;
    crate::diag::startup_operation("record_manifest", &record.events_path, || {
        crate::artifacts::write_manifest_for_record(&record, artifact_config)
    })?;
    if matches!(record.kind, SessionKind::Worker) {
        crate::diag::startup_operation("record_latest", &record.events_path, || {
            paths::write_latest_pointer(&record.id)
        })?;
    }

    let guard = SessionGuard {
        record: record.clone(),
        finalized: false,
    };
    Ok((record, guard))
}

/// keep the previous handle when an id comes back to life: resume writes a fresh live record, and wiping identity would let the next prompt mint a different slug than `list` already showed.
fn adopt_existing_identity(record: &mut SessionRecord) {
    let Ok(prior) = load_record_readonly(&record.id) else {
        return;
    };
    record.chat_controls = prior.chat_controls;
    record.claude_session_uuids = prior.claude_session_uuids.clone();
    if record.spawner_id.is_none() {
        record.spawner_id = prior.spawner_id.clone();
    }
    if let Some(slug) = prior.slug.filter(|slug| !slug.trim().is_empty()) {
        record.slug = Some(slug);
        record.slug_pinned = true;
        if record.title.as_deref().is_none_or(str::is_empty) {
            record.title = prior
                .title
                .filter(|title| !title.trim().is_empty())
                .or_else(|| record.slug.clone());
        }
        return;
    }
    if record.title.as_deref().is_none_or(str::is_empty) {
        record.title = prior.title.filter(|title| !title.trim().is_empty());
    }
}

pub fn write_record(record: &SessionRecord) -> Result<()> {
    let path = paths::record_path(&record.id)?;
    write_record_at(&path, record)
}

/// process-lifetime guard for a spawn-owned first prompt. the marker exists before the record and control socket are visible; external sends and the idle nudge stay queued until the spawner proves its first prompt started a real turn, and dropping the wrapper removes a marker left by an early startup failure.
pub struct StartupPromptGuard {
    path: PathBuf,
}

impl StartupPromptGuard {
    pub fn configure(session_id: &str, pending: bool) -> Result<Self> {
        let path = paths::startup_prompt_marker_path(session_id)?;
        if pending {
            fs::write(&path, b"pending")
                .with_context(|| format!("arm startup prompt gate {}", path.display()))?;
        } else if let Err(error) = fs::remove_file(&path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error)
                .with_context(|| format!("clear startup prompt gate {}", path.display()));
        }
        Ok(Self { path })
    }
}

impl Drop for StartupPromptGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub fn startup_prompt_pending(session_id: &str) -> Result<bool> {
    let path = paths::startup_prompt_marker_path(session_id)?;
    path.try_exists()
        .with_context(|| format!("read startup prompt gate {}", path.display()))
}

pub fn spawn_delivery_pending(session_id: &str) -> Result<bool> {
    let marker = paths::startup_prompt_marker_path(session_id)?;
    let Some(dir) = marker.parent() else {
        return Ok(false);
    };
    let prefix = format!("{session_id}.spawn-delivery-");
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).with_context(|| format!("read {}", dir.display())),
    };
    Ok(entries.flatten().any(|entry| {
        entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(&prefix))
    }))
}

pub fn has_prior_launch(session_id: &str) -> Result<bool> {
    let history = paths::state_dir()?
        .join("session-launch-history")
        .join(session_id);
    match fs::read_dir(&history) {
        Ok(mut entries) => Ok(entries.next().is_some()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).context("read prior launch history"),
    }
}

pub fn clear_startup_prompt(session_id: &str) -> Result<()> {
    let path = paths::startup_prompt_marker_path(session_id)?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("clear startup prompt gate {}", path.display()))
        }
    }
}

fn write_loaded_record(record: &SessionRecord) -> Result<()> {
    let live_path = paths::record_path(&record.id)?;
    if live_path.exists() {
        return write_record_at(&live_path, record);
    }
    let archived_path = paths::archived_record_path(&record.scope, &record.id)?;
    write_record_at(&archived_path, record)
}

pub(crate) fn initialize_record(record: &mut SessionRecord) -> Result<()> {
    let id = record.id.clone();
    with_record_lock(&id, || -> Result<()> {
        adopt_existing_identity(record);
        let path = paths::record_path(&record.id)?;
        let archived = paths::archived_record_path(&record.scope, &record.id)?;
        for prior_path in [&path, &archived] {
            let bytes = match fs::read(prior_path) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error).context("read prior launch record"),
            };
            let prior: SessionRecord =
                serde_json::from_slice(&bytes).context("parse prior launch record")?;
            if prior.id != record.id {
                bail!("prior launch record has a different session identity");
            }
            // a prior launch that published its terminal exit is over: a still-live wrapper or leader pid is teardown residue, and vetoing on it would reject a same-id resume until the old wrapper exits. a live control socket still vetoes, since it proves a controller that can write this id's record.
            let prior_exited = matches!(prior.state, State::Exited) && prior.exited_at_ms.is_some();
            if prior.launch_receipt != record.launch_receipt
                && (is_record_live_fresh(&prior)
                    || (!prior_exited
                        && (session_wrapper_is_live(&prior)
                            || record_session_leader_is_live(&prior))))
            {
                bail!(
                    "cannot replace launch receipt while session `{}` may still be running",
                    record.id
                );
            }
            if prior_path == &path && prior.launch_receipt == record.launch_receipt {
                continue;
            }
            let history = paths::state_dir()?
                .join("session-launch-history")
                .join(&record.id);
            fs::create_dir_all(&history).context("create prior launch history")?;
            let retained = history.join(format!("{}.json", crate::federation::sha256_hex(&bytes)));
            let mut staged = tempfile::NamedTempFile::new_in(&history)?;
            staged.write_all(&bytes)?;
            staged.as_file().sync_all()?;
            match staged.persist_noclobber(&retained) {
                Ok(_) => {}
                Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if fs::read(&retained)? != bytes {
                        bail!("prior launch history differs from its immutable identity");
                    }
                }
                Err(error) => return Err(error.error).context("retain prior launch record"),
            }
            fs::File::open(&history)?.sync_all()?;
        }
        persist_record_at(&path, record)
    })?
}

/// the one way a session record reaches disk, live or archived. an archive enters its directory only by rename and leaves by remove, both stamping the directory mtime, so the directory is a one-stat index that [`read_recent_archived_records`] relies on; an archive write also lands in [`journal_archived_id`], which lets [`load_record`] cache misses.
pub(crate) fn write_record_at(path: &Path, record: &SessionRecord) -> Result<()> {
    if let Ok(existing) = fs::read(path)
        && let Ok(existing) = serde_json::from_slice::<SessionRecord>(&existing)
        && existing.launch_receipt != record.launch_receipt
    {
        bail!(
            "launch receipt for session `{}` is immutable after first write",
            record.id
        );
    }
    persist_record_at(path, record)
}

fn persist_record_at(path: &Path, record: &SessionRecord) -> Result<()> {
    let json = serde_json::to_vec_pretty(record).context("failed to serialize session record")?;
    paths::atomic_write_private(path, &json)?;
    forget_load_record_resolution(&record.id);
    if paths::record_path(&record.id).ok().as_deref() != Some(path) {
        let scope = path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .filter(|scope| {
                paths::archived_record_path(scope, &record.id)
                    .ok()
                    .as_deref()
                    == Some(path)
            });
        journal_archived_id(&record.id, scope)?;
        if scope.is_some() {
            crate::retention::register_session_log(&record.events_path)?;
        }
    } else if matches!(record.state, State::Exited) {
        crate::retention::register_session_log(&record.events_path)?;
    }
    Ok(())
}

/// the session a reply to mail from `session_id` should reach: a `tm exec` command runs in a headless shell that exits with it, so its mail names the durable parent.
pub fn reply_target(session_id: &str) -> String {
    load_record(session_id)
        .ok()
        .and_then(|record| exec_reply_target(&record).map(str::to_string))
        .unwrap_or_else(|| session_id.to_string())
}

pub(crate) fn exec_reply_target(record: &SessionRecord) -> Option<&str> {
    (record.harness == Harness::Shell && record.headless && record.agent.is_none())
        .then_some(record.parent_id.as_deref())
        .flatten()
}

pub fn rename_slug(session_id: &str, raw_name: &str) -> Result<SessionRecord> {
    let normalized = crate::title::slugify_explicit(raw_name).with_context(|| {
        format!("`{raw_name}` has no usable slug characters (need letters or digits)")
    })?;
    crate::names::validate_explicit_slug(&normalized)?;
    let id = load_record(session_id)?.id;
    let canonical = crate::names::register_explicit_slug(&normalized, &id)?;
    mutate_record(&id, |record| {
        record.slug = Some(canonical.clone());
        record.title = Some(canonical);
        record.slug_pinned = true;
        record.clone()
    })
}

struct RecordFileLock {
    /// `None` when this thread already held the lock. the third file is the shared prune guard, held from before the token lock opens until after it closes, so [`prune_dead_session_locks`] unlinks a lock only when no holder or waiter exists.
    held: Option<(fs::File, PathBuf, fs::File)>,
}

thread_local! {
    static HELD_RECORD_LOCKS: std::cell::RefCell<HashSet<PathBuf>> =
        std::cell::RefCell::new(HashSet::new());
}

impl Drop for RecordFileLock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        let Some((file, path, _prune_guard)) = self.held.take() else {
            return;
        };
        HELD_RECORD_LOCKS.with(|held| held.borrow_mut().remove(&path));
        unsafe {
            libc::flock(file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn lock_record_file(session_id: &str) -> Result<RecordFileLock> {
    use std::os::unix::io::AsRawFd;
    let record_path = paths::record_path(session_id)?;
    let sessions_dir = record_path
        .parent()
        .context("session record path has no parent directory")?;
    // locks live in their own directory so they do not pile up where listings walk. unlinking one while another process holds it would let a third create a fresh inode under the same name, so cleanup goes through the prune guard: every holder and waiter holds it shared from before opening its lock, and the pruner unlinks only under it exclusive.
    let dir = sessions_dir.join("locks");
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    // a rendezvous file, never the record itself: the record write is an atomic rename, so locking that inode would guard a file the next writer replaces.
    let path = dir.join(format!("{session_id}.lock"));
    if HELD_RECORD_LOCKS.with(|held| held.borrow().contains(&path)) {
        return Ok(RecordFileLock { held: None });
    }
    let prune_guard = record_prune_guard(&dir, libc::LOCK_SH)?
        .context("shared record prune guard unavailable")?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("open session lock {}", path.display()))?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("lock session {}", path.display()));
    }
    HELD_RECORD_LOCKS.with(|held| held.borrow_mut().insert(path.clone()));
    Ok(RecordFileLock {
        held: Some((file, path, prune_guard)),
    })
}

fn record_prune_guard(dir: &Path, operation: libc::c_int) -> Result<Option<fs::File>> {
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let path = dir.join(".record-prune-guard");
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    if !crate::launch_attempt::flock(&file, operation)
        .with_context(|| format!("lock {}", path.display()))?
    {
        return Ok(None);
    }
    Ok(Some(file))
}

/// remove lock files of sessions with no live record: record locks (`.lock`, under the prune guard) and hook bridge locks (`.hk.lock`, kept while their socket or record exists). a lock younger than a day stays whatever its record state, since bridges start before their record and a finalizer may still be writing; a held lock is never unlinked.
pub(crate) fn prune_dead_session_locks(sessions_dir: &Path) -> usize {
    const GRACE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
    let dir = sessions_dir.join("locks");
    let Ok(Some(_guard)) = record_prune_guard(&dir, libc::LOCK_EX | libc::LOCK_NB) else {
        return 0;
    };
    let Ok(entries) = fs::read_dir(sessions_dir) else {
        return 0;
    };
    let live: HashSet<String> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| {
            entry
                .path()
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::to_owned)
        })
        .collect();
    let Ok(entries) = fs::read_dir(&dir) else {
        return 0;
    };
    let now = std::time::SystemTime::now();
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let (id, hook) = if let Some(id) = name.strip_suffix(".hk.lock") {
            (id, true)
        } else if let Some(id) = name.strip_suffix(".lock") {
            (id, false)
        } else {
            continue;
        };
        if live.contains(id)
            || (hook && sessions_dir.join(paths::hook_socket_file_name(id)).exists())
        {
            continue;
        }
        let aged = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= GRACE);
        if !aged {
            continue;
        }
        if let Ok(Some(_held)) = crate::session_id::FileLock::try_acquire(&path)
            && fs::remove_file(&path).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

/// serialize a read-modify-write of one session record. a record is written whole-file, so a writer holding a snapshot overwrites every field; reloading first only narrows the window (the state ticker loads at the top of `persist_state_to_record` and writes at the bottom). a reverted field is never cosmetic: a lost `parent_id` detach re-links a session to the parent it was cut from, and a lost permission update restores the old authorization. a nested take on the holding thread reuses the outer guard; another thread blocks like another process. `derive_identity` and `enrich_derived_from_events_in_memory` only compute in memory and are safe under the lock; the public enrichment wrappers persist identity and must stay outside it.
pub fn mutate_record<T>(
    session_id: &str,
    apply: impl FnOnce(&mut SessionRecord) -> T,
) -> Result<T> {
    let _guard = lock_record_file(session_id)?;
    let mut record = load_record(session_id)?;
    let outcome = apply(&mut record);
    write_loaded_record(&record)?;
    Ok(outcome)
}

/// write the one committed successor link for `predecessor`, after the successor is ready and custody settled. the first committed transition wins: the same pair replays cleanly and a different successor refuses rather than branching one agent identity into two live runs.
pub(crate) fn commit_successor(predecessor: &str, successor: &str, request_id: &str) -> Result<()> {
    let _guard = lock_record_file(predecessor)?;
    let mut record = load_record(predecessor)?;
    let committed = record
        .successor_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    match committed {
        Some(existing) if existing == successor => {
            drop(_guard);
            return carry_provider_threads(&record, successor);
        }
        Some(existing) => bail!(
            "session `{predecessor}` already handed off to successor `{existing}`; refusing to also commit `{successor}`"
        ),
        None => {}
    }
    record.successor_id = Some(successor.to_string());
    record.successor_request_id = Some(request_id.to_string());
    record.successor_committed_at_ms = Some(now_ms());
    write_loaded_record(&record)?;
    drop(_guard);
    carry_provider_threads(&record, successor)
}

fn carry_provider_threads(predecessor: &SessionRecord, successor: &str) -> Result<()> {
    let threads = crate::provider_threads::carried(predecessor);
    if threads.is_empty() || load_record_readonly(successor).is_err() {
        return Ok(());
    }
    mutate_record(successor, |record| record.provider_threads = threads)
}

/// for the few writers that must keep their own load-failure behavior (the state ticker recreates a record it cannot read); everything else uses [`mutate_record`].
pub fn with_record_lock<T>(session_id: &str, apply: impl FnOnce() -> T) -> Result<T> {
    let _guard = lock_record_file(session_id)?;
    Ok(apply())
}

/// drop a session's `parent_id` so it becomes a root. the one durable mutation path for that field: `tm session parent --root` and the preserve-children stop both route through it. returns the dropped parent, or `None` for a root.
pub fn detach_parent(session_id: &str) -> Result<Option<String>> {
    mutate_record(session_id, |record| record.parent_id.take())
}

pub fn set_parent(session_id: &str, parent_id: &str) -> Result<Option<String>> {
    let _tree_guard = lock_record_file("parent-tree")?;
    if session_id == parent_id {
        anyhow::bail!("cannot reparent {session_id} under itself");
    }

    // the parent is a descendant exactly when this session sits on the parent's ancestor chain, so walk up from the parent: a few record reads instead of the whole archive. the chain ends at a root or an ancestor this machine lacks, whose fleet chain the coordinator validated.
    let mut seen = HashSet::new();
    let mut ancestor = Some(parent_id.to_string());
    while let Some(id) = ancestor {
        if id == session_id {
            anyhow::bail!(
                "cannot reparent {session_id} under {parent_id}: {parent_id} is already a descendant of {session_id} (would create a cycle)"
            );
        }
        if !seen.insert(id.clone()) {
            break;
        }
        ancestor = load_record(&id).ok().and_then(|record| record.parent_id);
    }

    mutate_record(session_id, |record| {
        record.parent_id.replace(parent_id.to_string())
    })
}

pub fn enrich_pending_question_from_events(record: &mut SessionRecord) {
    let Ok(events) = events::read_all(&record.events_path) else {
        return;
    };
    enrich_pending_question_from_rows(record, &events);
    enrich_provider_limit_from_rows(record, &events);
}

pub fn enrich_delivery_state_from_events(record: &mut SessionRecord) {
    record.input_ready_at_ms = record
        .input_ready_at_ms
        .filter(|ready_at| *ready_at >= record.started_at_ms);
    let Ok(events) = events::read_all_shared(&record.events_path) else {
        return;
    };
    enrich_delivery_state_from_rows(record, &events);
}

pub(crate) fn enrich_delivery_state_from_rows(record: &mut SessionRecord, events: &[Event]) {
    record.input_ready_at_ms = record
        .input_ready_at_ms
        .filter(|ready_at| *ready_at >= record.started_at_ms);
    enrich_pending_question_from_rows(record, events);
    enrich_provider_limit_from_rows(record, events);
    if record.input_ready_at_ms.is_none() {
        record.input_ready_at_ms = events.iter().find_map(|event| match event {
            Event::State {
                ts_ms,
                state: State::Idle,
                ..
            }
            | Event::TurnStart { ts_ms, .. }
            | Event::TurnEnd { ts_ms, .. }
                if *ts_ms >= record.started_at_ms =>
            {
                Some(*ts_ms)
            }
            _ => None,
        });
    }
}

pub fn enrich_session_list_from_events(record: &mut SessionRecord) {
    if matches!(record.state, State::Exited) {
        enrich_exited_list(record);
        return;
    }
    let had_identity = record.title.is_some();
    enrich_session_list(record, SlugClaim::Register);
    persist_first_derived_identity(record, had_identity);
}

pub fn enrich_session_list_from_events_read_only(record: &mut SessionRecord) {
    if matches!(record.state, State::Exited) {
        enrich_exited_list(record);
        return;
    }
    enrich_session_list(record, SlugClaim::ReadOnly);
}

/// read only the windows needed to fill gaps in an exited record. a list request never rewrites the file: a one-time archive write added startup latency and could discard fields a newer binary wrote.
fn enrich_exited_list(record: &mut SessionRecord) {
    // every fleet snapshot enriches each recently exited session again and the derivation decodes up to 320 KB of its log; caching the decoded windows held ~300 MB.
    static CACHE: LazyLock<EnrichmentCache> = LazyLock::new(Default::default);
    memoized_enrichment(&CACHE, record, derive_exited_list);
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct EnrichmentKey {
    input: u64,
    events: Option<(u64, u128)>,
}

const ENRICHMENT_CACHE_MAX: usize = 4096;

type EnrichmentCache = Mutex<HashMap<String, (EnrichmentKey, SessionRecord)>>;

fn memoized_enrichment(
    cache: &EnrichmentCache,
    record: &mut SessionRecord,
    derive: impl FnOnce(&mut SessionRecord),
) -> bool {
    let Ok(input) = serde_json::to_vec(record) else {
        derive(record);
        return false;
    };
    let key = EnrichmentKey {
        input: {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            input.hash(&mut hasher);
            hasher.finish()
        },
        events: file_fingerprint(&record.events_path),
    };
    if let Some(cached) = cache.lock().ok().and_then(|cache| {
        cache
            .get(&record.id)
            .filter(|(at, _)| *at == key)
            .map(|(_, out)| out.clone())
    }) {
        *record = cached;
        return true;
    }
    derive(record);
    if let Ok(mut cache) = cache.lock() {
        if cache.len() >= ENRICHMENT_CACHE_MAX {
            cache.clear();
        }
        cache.insert(record.id.clone(), (key, record.clone()));
    }
    false
}

fn derive_exited_list(record: &mut SessionRecord) {
    if !has_real_text(record.title.as_deref()) {
        record.title = None;
    }
    if !has_real_text(record.slug.as_deref()) {
        record.slug = None;
    }
    if record.title.is_none()
        && let Ok(head) = read_head_events(&record.events_path, false)
    {
        derive_identity(record, &head, SlugClaim::ReadOnly);
    }

    let need_tail = record.pending_question.is_some()
        || record.provider_limit_wedge.is_some()
        || !has_real_text(record.last_action.as_deref())
        || record.last_action_ts_ms.unwrap_or(0) == 0
        || record.last_agent_message_ts_ms.unwrap_or(0) == 0
        || record.activity_status.is_none()
        || !has_real_text(record.harness_session_id.as_deref())
        || !has_real_text(record.effort.as_deref())
        || !is_resolved_runtime_model(record.model.as_deref());
    if need_tail && let Ok(recent) = read_recent_events(&record.events_path, false) {
        if record.pending_question.is_some() || record.provider_limit_wedge.is_some() {
            enrich_pending_question_from_rows(record, &recent);
            enrich_provider_limit_from_rows(record, &recent);
        }
        let mut derived = record.clone();
        if !has_real_text(derived.harness_session_id.as_deref()) {
            derived.harness_session_id = None;
        }
        if !has_real_text(derived.effort.as_deref()) {
            derived.effort = None;
        }
        enrich_runtime_identity(&mut derived, &recent);
        enrich_live_activity(&mut derived, &recent);
        if !is_resolved_runtime_model(record.model.as_deref()) {
            record.model = derived.model;
        }
        if !has_real_text(record.effort.as_deref()) {
            record.effort = derived.effort;
        }
        if !has_real_text(record.harness_session_id.as_deref()) {
            record.harness_session_id = derived.harness_session_id;
        }
        if !has_real_text(record.last_action.as_deref()) {
            record.last_action = derived.last_action;
        }
        if record.last_action_ts_ms.unwrap_or(0) == 0 {
            record.last_action_ts_ms = derived.last_action_ts_ms;
        }
        if record.last_agent_message_ts_ms.unwrap_or(0) == 0 {
            record.last_agent_message_ts_ms = derived.last_agent_message_ts_ms;
        }
        if record.activity_status.is_none() {
            record.activity_status = derived.activity_status;
        }
    }
}

fn has_real_text(value: Option<&str>) -> bool {
    value.is_some_and(|value| !value.trim().is_empty() && value != "unknown")
}

fn enrich_session_list(record: &mut SessionRecord, claim: SlugClaim) {
    // live state (pending question, current model) comes from the tail; identity (title/slug) from the head, so it is the first prompt. exited sessions skip the window cache: their logs never change, and the post-boot backfill of ~1.4k of them would fill all 1024 slots with dead sessions that live traffic never evicts.
    let use_cache = !matches!(record.state, State::Exited);
    let recent = read_recent_events(&record.events_path, use_cache).unwrap_or_default();
    enrich_pending_question_from_rows(record, &recent);
    enrich_live_sign_in_gate(record, &recent);
    enrich_provider_limit_from_rows(record, &recent);
    derive_identity(
        record,
        &read_head_events(&record.events_path, use_cache).unwrap_or_default(),
        claim,
    );
    enrich_runtime_identity(record, &recent);
    enrich_live_activity(record, &recent);
}

fn enrich_live_sign_in_gate(record: &mut SessionRecord, events: &[Event]) {
    if record.pending_question.is_some()
        || !matches!(record.state, State::Idle | State::Errored)
        || !record.harness.has_conversation_turns()
        || !record.pty_log_path.is_file()
    {
        return;
    }
    let attempt = events
        .rsplit(|event| matches!(event, Event::SessionStart { .. }))
        .next()
        .unwrap_or_default();
    let has_assistant = attempt.iter().any(|event| {
        matches!(
            event,
            Event::Activity {
                activity: crate::activity::Activity::AssistantMessage { .. },
                ..
            }
        )
    });
    if has_assistant {
        return;
    }
    let tail = crate::pty::read_attempt_pty_tail_stripped(
        &record.pty_log_path,
        record.pty_attempt_start_offset,
        8 * 1024,
    );
    if tail.is_empty() {
        return;
    }
    let Some(reason) = crate::pty::detect_auth_or_startup_failure(
        record.harness,
        &tail,
        &crate::pty::typed_segments_from_events(attempt),
    ) else {
        return;
    };
    if crate::harness_filter::is_usage_limit_banner(&reason) {
        return;
    }
    record.awaiting_answer = true;
    record.pending_question = Some(PendingQuestion {
        prompt: crate::redaction::redact(&reason),
        options: None,
        request_id: Some("sign-in".to_string()),
        ..Default::default()
    });
}

pub(crate) fn enrich_live_activity(record: &mut SessionRecord, events: &[Event]) {
    record.activity_status = Some(
        if record.provider_limit_wedge.is_some() || record.awaiting_answer {
            SessionActivityStatus::Waiting
        } else {
            match record.state {
                State::Idle | State::Errored => SessionActivityStatus::Idle,
                State::LimitWedged => SessionActivityStatus::Waiting,
                State::Exited => SessionActivityStatus::Done,
                State::Thinking => SessionActivityStatus::Thinking,
                State::Running | State::ToolCall => events
                    .iter()
                    .rev()
                    .find_map(|event| match event {
                        Event::Activity { activity, .. } => match activity {
                            Activity::ToolCall {
                                tool,
                                args_preview,
                                status,
                                ..
                            } => {
                                if *status == ToolStatus::Done && record.state != State::ToolCall {
                                    Some(SessionActivityStatus::Thinking)
                                } else {
                                    Some(tool_activity_status(tool, args_preview))
                                }
                            }
                            Activity::AssistantMessage { .. } => {
                                Some(SessionActivityStatus::Writing)
                            }
                            Activity::ModelUsage { .. } => None,
                            Activity::Question { .. } => Some(SessionActivityStatus::Waiting),
                            Activity::UserMessage { .. } => Some(SessionActivityStatus::Thinking),
                            Activity::FileChange { .. } | Activity::SessionDiff { .. } => {
                                Some(SessionActivityStatus::Coding)
                            }
                            Activity::Plan { .. } | Activity::AccountQuotaRefusal { .. } => None,
                        },
                        Event::TurnStart { .. } => Some(SessionActivityStatus::Thinking),
                        _ => None,
                    })
                    .unwrap_or(SessionActivityStatus::Running),
            }
        },
    );

    let mut latest_action = None;
    let mut latest_agent_message_ts_ms = None;
    for event in events.iter().rev() {
        let Event::Activity {
            ts_ms, activity, ..
        } = event
        else {
            continue;
        };
        if latest_agent_message_ts_ms.is_none()
            && matches!(activity, Activity::AssistantMessage { .. })
        {
            latest_agent_message_ts_ms = Some(*ts_ms);
        }
        if latest_action.is_none() {
            let action = match activity {
                Activity::ToolCall {
                    tool, args_preview, ..
                } => Some(tool_action(tool, args_preview)),
                Activity::FileChange { path, change, .. } => {
                    let verb = match change {
                        FileChangeKind::Added => "Created",
                        FileChangeKind::Modified | FileChangeKind::Unknown => "Edited",
                        FileChangeKind::Deleted => "Deleted",
                    };
                    let path = path
                        .strip_prefix(&record.cwd)
                        .and_then(|relative| relative.strip_prefix('/'))
                        .filter(|relative| !relative.is_empty())
                        .unwrap_or(path);
                    Some(format!("{verb} {path}"))
                }
                Activity::SessionDiff { files, .. } if !files.is_empty() => Some(format!(
                    "Updated {} {}",
                    files.len(),
                    if files.len() == 1 { "file" } else { "files" }
                )),
                _ => None,
            };
            latest_action = action.map(|action| {
                let action = if action.chars().count() <= 120 {
                    action
                } else {
                    format!("{}…", action.chars().take(119).collect::<String>())
                };
                (*ts_ms, action)
            });
        }
        if latest_action.is_some() && latest_agent_message_ts_ms.is_some() {
            break;
        }
    }
    record.last_agent_message_ts_ms = latest_agent_message_ts_ms;
    if let Some((ts_ms, action)) = latest_action {
        record.last_action = Some(action);
        record.last_action_ts_ms = Some(ts_ms);
    } else {
        record.last_action = None;
        record.last_action_ts_ms = None;
    }
}

fn tool_activity_status(tool: &str, args_preview: &str) -> SessionActivityStatus {
    let tool = tool.to_ascii_lowercase();
    let parsed_command = tool_argument(args_preview, "cmd");
    let args = parsed_command.as_deref().unwrap_or(args_preview);
    let command = args.trim().to_ascii_lowercase();
    if matches!(
        tool.as_str(),
        "edit" | "multiedit" | "write" | "apply_patch" | "notebookedit"
    ) {
        return SessionActivityStatus::Coding;
    }
    if matches!(tool.as_str(), "read" | "view_image" | "read_mcp_resource") {
        return SessionActivityStatus::Reading;
    }
    if tool.contains("search")
        || tool == "glob"
        || tool == "find"
        || tool == "grep"
        || command_starts_with(&command, &["rg ", "grep ", "git grep ", "find "])
    {
        return SessionActivityStatus::Searching;
    }
    if command_starts_with(
        &command,
        &[
            "cargo test ",
            "cargo clippy ",
            "bun test ",
            "bun check",
            "bun run test ",
            "npm test ",
            "pnpm test ",
            "yarn test ",
            "tsc ",
            "eslint ",
        ],
    ) || command.contains(" test:")
    {
        return SessionActivityStatus::Testing;
    }
    if command_starts_with(
        &command,
        &[
            "cargo build ",
            "bun run build",
            "npm run build",
            "pnpm build",
            "yarn build",
            "xcodebuild",
            "xcodebuildmcp build",
            "xcodebuildmcp build-for-testing",
            "scripts/build/xcodebuild-throttled.ts",
        ],
    ) || command.contains("xcodebuild-throttled.ts")
    {
        return SessionActivityStatus::Building;
    }
    if command_starts_with(
        &command,
        &[
            "cat ",
            "sed ",
            "head ",
            "tail ",
            "less ",
            "ls ",
            "git diff",
            "git log",
            "git show ",
            "git status",
        ],
    ) {
        return SessionActivityStatus::Reading;
    }
    if matches!(
        tool.as_str(),
        "request_user_input" | "askuserquestion" | "wait" | "wait_agent" | "taskoutput"
    ) {
        return SessionActivityStatus::Waiting;
    }
    SessionActivityStatus::Running
}

fn single_line_preview(s: &str, max_chars: usize) -> String {
    let one_line: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max_chars {
        return one_line;
    }
    let truncated: String = one_line.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{truncated}…")
}

fn tool_action(tool: &str, args_preview: &str) -> String {
    let normalized = tool.to_ascii_lowercase();
    if normalized == "view_image" {
        return format!(
            "Viewed {}",
            tool_argument(args_preview, "path")
                .and_then(|path| {
                    Path::new(&path)
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "an image".to_string())
        );
    }
    if matches!(normalized.as_str(), "edit" | "multiedit" | "write") {
        return match tool_argument(args_preview, "file_path")
            .or_else(|| tool_argument(args_preview, "path"))
        {
            Some(path) => format!("Edited {path}"),
            None => "Edited a file".to_string(),
        };
    }
    if normalized == "apply_patch" {
        return "Applied a patch".to_string();
    }
    if normalized == "read" {
        return match tool_argument(args_preview, "file_path")
            .or_else(|| tool_argument(args_preview, "path"))
        {
            Some(path) => format!("Read {path}"),
            None => "Read a file".to_string(),
        };
    }
    if normalized.contains("search") || matches!(normalized.as_str(), "glob" | "find" | "grep") {
        return match tool_argument(args_preview, "query")
            .or_else(|| tool_argument(args_preview, "q"))
            .or_else(|| tool_argument(args_preview, "pattern"))
        {
            Some(query) => format!("Searched for {}", single_line_preview(&query, 100)),
            None => "Searched".to_string(),
        };
    }
    if normalized == "update_plan" {
        return "Updated the plan".to_string();
    }
    if normalized == "request_user_input" || normalized == "askuserquestion" {
        return "Asked for input".to_string();
    }
    if matches!(normalized.as_str(), "wait" | "wait_agent" | "taskoutput") {
        return "Waited for a running task".to_string();
    }
    if normalized == "write_stdin" {
        return if tool_argument(args_preview, "chars").is_some_and(|chars| !chars.is_empty()) {
            "Interacted with a running command".to_string()
        } else {
            "Checked a running command".to_string()
        };
    }
    if normalized == "taskstop" {
        return "Stopped a background task".to_string();
    }
    if normalized == "task" {
        return "Started a background task".to_string();
    }
    if normalized == "exec" {
        return match tool_argument(args_preview, "cmd") {
            Some(command) => format!("Ran {}", single_line_preview(&command, 120)),
            None => "Ran a tool batch".to_string(),
        };
    }
    if matches!(normalized.as_str(), "bash" | "exec_command") {
        return match tool_argument(args_preview, "cmd") {
            Some(command) => format!("Ran {}", single_line_preview(&command, 120)),
            None if !args_preview.trim().is_empty() => {
                format!("Ran {}", single_line_preview(args_preview, 120))
            }
            None => "Ran a command".to_string(),
        };
    }
    format!("Used {tool}")
}

fn tool_argument(args_preview: &str, key: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(args_preview)
        .ok()
        .and_then(|value| {
            value
                .get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .or_else(|| json_string_field_preview(args_preview, key))
        .or_else(|| js_string_field_preview(args_preview, key))
}

fn js_string_field_preview(input: &str, key: &str) -> Option<String> {
    let mut from = 0;
    while let Some(at) = input[from..].find(key) {
        let start = from + at;
        from = start + key.len();
        let boundary = input[..start]
            .chars()
            .next_back()
            .is_none_or(|ch| !(ch.is_alphanumeric() || ch == '_'));
        let rest = input[from..].trim_start();
        if boundary
            && let Some(rest) = rest.strip_prefix(':')
            && let Some(rest) = rest.trim_start().strip_prefix('"')
        {
            return json_string_field_preview(&format!("\"{key}\":\"{rest}"), key);
        }
    }
    None
}

fn command_starts_with(command: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|prefix| command.starts_with(prefix))
}

fn enrich_runtime_identity(record: &mut SessionRecord, events: &[Event]) {
    // a reused id (`coordinator`) appends every incarnation to one log, so a previous run's model or effort is not this one's; messages before a live settings change reflect the old setting, and launch argv never updates.
    let events = current_attempt_events(events);
    let runtime_events = events_since_settings_change(events);
    if let Some(model) = model_from_events(runtime_events) {
        record.model = Some(model);
    } else if !is_resolved_runtime_model(record.model.as_deref())
        && let Some(model) = model_from_command(&record.command)
    {
        record.model = Some(model);
    }
    if let Some(effort) = effort_from_events(runtime_events) {
        record.effort = Some(effort);
    } else if !has_real_text(record.effort.as_deref())
        && let Some(effort) = effort_from_command(&record.command)
    {
        record.effort = Some(effort);
    }
    // sessions predating native event capture can lack both a model event and a launch flag while the live Codex footer carries the runtime model: recover it from the bounded terminal grid so peer sync backfills old mirrors.
    if !is_resolved_runtime_model(record.model.as_deref())
        && let Some((model, effort)) = model_and_effort_from_terminal(record)
    {
        record.model = Some(model);
        if record.effort.is_none() {
            record.effort = effort;
        }
    }
    if let Some(model) = record.model.clone() {
        record.model = reported_model(record, &model);
    }
    if !is_resolved_runtime_model(record.model.as_deref())
        && harness_has_runtime_model(record.harness)
    {
        // an absent model on a model-bearing harness is unsafe: callers must see an explicit unknown, never a blank chip that can hide a capacity downgrade.
        record.model = Some("unknown".to_string());
    }
    if record.harness_session_id.is_none() {
        record.harness_session_id = harness_session_id_from_events(events);
    }
}

pub(crate) fn current_backend_model(mut record: SessionRecord) -> Option<String> {
    let recent = read_recent_events(&record.events_path, false).unwrap_or_default();
    enrich_runtime_identity(&mut record, &recent);
    backend_model(&record)
}

fn reported_model(record: &SessionRecord, harness_model: &str) -> Option<String> {
    if !matches!(record.harness, Harness::Claude) {
        return Some(harness_model.to_string());
    }
    crate::launch_plan::effective_claude_model(&record.provider_env, harness_model)
}

/// true backend provider, resolved from runner metadata rather than harness branding: a Claude-compatible third-party runner runs the `claude` binary, so the harness name would mislead. the launch receipt's `provider_id` is authoritative, `runner_schema` carries the same for live records, and records predating both fall back to the harness. only configured presentation data is used, never credentials, URLs or name matching.
pub fn backend_provider(record: &SessionRecord) -> String {
    if let Some(receipt) = record.launch_receipt.as_ref() {
        let provider = receipt.provider_id.trim();
        if !provider.is_empty() {
            return provider.to_ascii_lowercase();
        }
    }
    if let Some(schema) = record.runner_schema.as_ref()
        && let Some(provider) = schema.presentation.provider.as_deref()
    {
        let provider = provider.trim();
        if !provider.is_empty() {
            return provider.to_ascii_lowercase();
        }
    }
    record.harness.as_str().to_ascii_lowercase()
}

/// true backend model: `record.model` is already the effective serving model (Claude redirects resolve through `effective_claude_model`), preferred over the launch receipt's frozen option. returns `None` rather than `"unknown"` so callers decide how to render it.
pub fn backend_model(record: &SessionRecord) -> Option<String> {
    if is_resolved_runtime_model(record.model.as_deref()) {
        return record.model.clone();
    }
    if let Some(receipt) = record.launch_receipt.as_ref()
        && let Some(model) = receipt.model.as_deref()
    {
        let model = model.trim();
        if !model.is_empty() {
            return Some(model.to_string());
        }
    }
    None
}

fn harness_has_runtime_model(harness: Harness) -> bool {
    matches!(
        harness,
        Harness::Claude
            | Harness::Codex
            | Harness::OpenCode
            | Harness::Pi
            | Harness::Grok
            | Harness::Muse
    )
}

pub fn is_resolved_runtime_model(model: Option<&str>) -> bool {
    model
        .map(str::trim)
        .is_some_and(|model| !model.is_empty() && model != "unknown")
}

fn enrich_pending_question_from_rows(record: &mut SessionRecord, events: &[Event]) {
    let Some(backfilled) = pending_question_from_rows(events) else {
        // the state-window detector can miss a blocked session: a `question` sharing its millisecond with a racing PTY `State{awaiting:false}` written after it, or the latest State flipping while the question is still on screen. fold in the position signal: awaiting iff the list flag is set or the last answer-relevant activity is an open question. purely additive; it only flips a missed session to awaiting.
        if record.awaiting_answer {
            return;
        }
        if let Some((since, question)) = open_question_from_activity_stream(events) {
            record.awaiting_answer = true;
            record.pending_question = Some(question);
            record.awaiting_since_ms = Some(since);
        }
        return;
    };
    if !record.awaiting_answer {
        record.awaiting_answer = true;
        record.pending_question = Some(backfilled);
        record.awaiting_since_ms = awaiting_since_from_rows(events);
        return;
    }
    record.awaiting_since_ms = awaiting_since_from_rows(events);
    match &mut record.pending_question {
        Some(existing) => {
            if existing.options.is_none()
                && prompts_match(&existing.prompt, &backfilled.prompt)
                && backfilled.options.is_some()
            {
                existing.options = backfilled.options;
            }
        }
        None => {
            record.pending_question = Some(backfilled);
        }
    }
}

/// position-based "is the session still awaiting a structured answer": scan activity newest-first and ignore `State` rows, since the PTY state machine flips every chunk and can land in the same millisecond as, and after, a real `question`. an open question (a `question` row or a Running question-tool whose preview parses) with no answer signal after it means blocked; an assistant or user message, manual answer/send/command, a Done question-tool or other running work closes the window. questions from one `AskUserQuestion` call are collected in call order and combined into one [`PendingQuestion`].
fn open_question_from_activity_stream(events: &[Event]) -> Option<(u64, PendingQuestion)> {
    let mut collected: Vec<(u64, PendingQuestion)> = Vec::new();
    for event in events.iter().rev() {
        match event {
            Event::Activity {
                ts_ms,
                activity:
                    Activity::Question {
                        prompt, options, ..
                    },
                ..
            } => {
                let prompt = prompt.trim();
                if !prompt.is_empty() {
                    collected.push((
                        *ts_ms,
                        PendingQuestion {
                            prompt: prompt.to_string(),
                            options: options.clone(),
                            ..Default::default()
                        },
                    ));
                }
            }
            Event::Activity {
                ts_ms,
                activity:
                    Activity::ToolCall {
                        tool,
                        args_preview,
                        status,
                        ..
                    },
                ..
            } => {
                if crate::activity::is_question_tool(tool) {
                    match status {
                        crate::activity::ToolStatus::Running => {
                            if let Some(question) =
                                pending_question_from_question_tool_preview(args_preview)
                            {
                                collected.push((*ts_ms, question));
                            }
                        }
                        crate::activity::ToolStatus::Done => break,
                    }
                } else if matches!(status, crate::activity::ToolStatus::Running) {
                    break;
                }
            }
            Event::Activity {
                activity: Activity::AssistantMessage { .. } | Activity::UserMessage { .. },
                ..
            }
            | Event::Send { .. }
            | Event::Command { .. }
            | Event::Answer { .. } => break,
            _ => {}
        }
    }
    if collected.is_empty() {
        return None;
    }
    collected.reverse();
    let since = collected
        .iter()
        .map(|(ts_ms, _)| *ts_ms)
        .min()
        .unwrap_or_default();
    let question = combine_pending_questions(collected.into_iter().map(|(_, q)| q));
    Some((since, question))
}

fn combine_pending_questions(
    questions: impl IntoIterator<Item = PendingQuestion>,
) -> PendingQuestion {
    let mut questions = questions.into_iter();
    let first = questions.next().expect("at least one question");
    let mut prompt = first.prompt;
    let mut options: Vec<QuestionOption> = first.options.unwrap_or_default();
    for question in questions {
        prompt.push('\n');
        prompt.push_str(&question.prompt);
        if let Some(more) = question.options {
            options.extend(more);
        }
    }
    PendingQuestion {
        prompt,
        options: (!options.is_empty()).then_some(options),
        ..Default::default()
    }
}

/// when the current unanswered-question window opened: the first awaiting `State` after the latest non-awaiting one. it advances when a worker re-asks after an answer and stays put when stuck, so `now - awaiting_since_ms` is the real blocked duration.
fn awaiting_since_from_rows(events: &[Event]) -> Option<u64> {
    let Some(latest_state_pos) = events
        .iter()
        .rposition(|event| matches!(event, Event::State { .. }))
    else {
        return latest_current_activity_question(events).map(|(ts_ms, _)| ts_ms);
    };
    let Event::State {
        awaiting_answer, ..
    } = &events[latest_state_pos]
    else {
        return None;
    };
    if !awaiting_answer {
        return latest_current_activity_question(&events[latest_state_pos + 1..])
            .map(|(ts_ms, _)| ts_ms);
    }
    let window_start = events[..latest_state_pos]
        .iter()
        .rposition(|event| {
            matches!(
                event,
                Event::State {
                    awaiting_answer: false,
                    ..
                }
            )
        })
        .map(|idx| idx + 1)
        .unwrap_or(0);
    events[window_start..]
        .iter()
        .find_map(|event| match event {
            Event::State {
                ts_ms,
                awaiting_answer: true,
                ..
            } => Some(*ts_ms),
            _ => None,
        })
        .or_else(|| {
            latest_current_activity_question(&events[window_start..]).map(|(ts_ms, _)| ts_ms)
        })
}

/// whether a read-time enrichment may claim durable identity: deriving a title also decides the slug, which becomes an addressable handle only once registered in `slugs.json`. live paths claim; a rebuild of a derived read model must not, but still needs title, slug, model and summary, so it resolves the alias the registry already holds and writes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlugClaim {
    Register,
    ReadOnly,
}

pub fn enrich_latest_summary(record: &mut SessionRecord) {
    enrich_summary(record, SlugClaim::Register);
}

pub fn enrich_latest_summary_read_only(record: &mut SessionRecord) {
    enrich_summary(record, SlugClaim::ReadOnly);
}

fn enrich_summary(record: &mut SessionRecord, claim: SlugClaim) {
    if record.harness == Harness::Shell {
        let settled = matches!(record.state, State::Exited)
            && record
                .exited_at_ms
                .is_some_and(|exited| exited.saturating_add(60_000) < now_ms());
        record.latest_summary =
            crate::transcript::shell_output_preview(&record.pty_log_path, settled)
                .ok()
                .flatten()
                .map(|body| SummaryPreview {
                    seq: 0,
                    ts_ms: record.last_state_change_ms,
                    headline: String::new(),
                    slug: String::new(),
                    delta_title: String::new(),
                    body,
                    suggested_replies: Vec::new(),
                    status: String::new(),
                    status_confidence: 0.0,
                    tags: Vec::new(),
                    waiting_on: String::new(),
                });
        return;
    }
    record.latest_summary = match claim {
        SlugClaim::Register => crate::chunks::latest_preview(&record.scope, &record.id),
        SlugClaim::ReadOnly => crate::chunks::latest_preview_read_only(&record.scope, &record.id),
    }
    .ok()
    .flatten();
}

pub fn enrich_derived_from_events(record: &mut SessionRecord) {
    // a peer census enriches every session each poll and this decodes the whole log; budget and prices come from config, so a replay applies them again.
    static CACHE: LazyLock<EnrichmentCache> = LazyLock::new(Default::default);
    let replayed = memoized_enrichment(&CACHE, record, |record| {
        let had_identity = record.title.is_some();
        enrich_derived_from_events_in_memory(record);
        persist_first_derived_identity(record, had_identity);
    });
    if replayed {
        let usage = record
            .launch_receipt
            .as_ref()
            .and_then(|receipt| receipt.usage);
        if let Err(error) = apply_usage(record, usage) {
            tracing::warn!(session_id = record.id, "resolve session usage: {error:#}");
        }
    }
}

/// everything a single-session detail read derives from one events read the caller already holds; separate `enrich_*_from_events` calls each re-decoded the whole log.
pub fn enrich_session_detail(record: &mut SessionRecord, events: &[Event]) {
    enrich_pending_question_from_rows(record, events);
    enrich_provider_limit_from_rows(record, events);
    enrich_latest_summary(record);
    let had_identity = record.title.is_some();
    enrich_derived_from_rows(record, events);
    persist_first_derived_identity(record, had_identity);
}

fn enrich_derived_from_events_in_memory(record: &mut SessionRecord) {
    let Ok(events) = events::read_all(&record.events_path) else {
        return;
    };
    enrich_derived_from_rows(record, &events);
}

fn enrich_derived_from_rows(record: &mut SessionRecord, events: &[Event]) {
    derive_identity(record, events, SlugClaim::Register);
    enrich_provider_limit_from_rows(record, events);
    enrich_runtime_identity(record, events);
    enrich_live_activity(record, events);
    enrich_usage_and_cost(record, events);
    record.terminal_detached_at_ms = terminal_detached_at_from_events(events);
}

fn enrich_usage_and_cost(record: &mut SessionRecord, events: &[Event]) {
    if let Err(error) = apply_usage(record, crate::activity::usage_totals(events)) {
        tracing::warn!(session_id = record.id, "resolve session usage: {error:#}");
    }
}

pub(crate) fn enrich_usage(record: &mut SessionRecord) -> Result<()> {
    if record.launch_receipt.is_none() {
        return Ok(());
    }
    let usage = crate::activity::usage::for_path(&record.events_path)?;
    apply_usage(record, usage)
}

fn apply_usage(
    record: &mut SessionRecord,
    usage: Option<crate::activity::ModelUsage>,
) -> Result<()> {
    let budget = crate::budget::policy(record)?;
    let model = record
        .runner
        .as_deref()
        .or_else(|| record.launch_receipt.as_ref().map(|r| r.runner_id.as_str()))
        .or(record.model.as_deref())
        .unwrap_or("");
    let cost = usage.and_then(|usage| usage.cost_usd(model, Path::new(&record.cwd)));
    if let Some(receipt) = record.launch_receipt.as_mut() {
        receipt.budget = budget;
        receipt.usage = usage;
        receipt.cost_usd = cost;
    }
    Ok(())
}

fn enrich_provider_limit_from_rows(record: &mut SessionRecord, events: &[Event]) {
    let mut latest_success_ms = 0;
    let mut candidate_success: Option<(u64, Option<&str>)> = None;
    let mut latest_limit: Option<(u64, String, bool)> = None;
    for event in events.iter().rev() {
        let event_turn_id = match event {
            Event::Activity { turn_id, .. } => turn_id.as_deref(),
            Event::TurnStart { turn_id, .. } | Event::TurnEnd { turn_id, .. } => {
                Some(turn_id.as_str())
            }
            _ => None,
        };
        if let Some((succ_ts, Some(succ_turn))) = candidate_success
            && event_turn_id.is_some_and(|tid| tid != succ_turn)
        {
            latest_success_ms = succ_ts;
            break;
        }
        let Event::Activity {
            ts_ms,
            turn_id,
            activity,
            ..
        } = event
        else {
            continue;
        };
        match activity {
            // a resume adopts the id with a fresh record and keeps the event log, so an earlier refusal may belong to the predecessor's account; a named launch account is judged by its own refusal facts below.
            Activity::AccountQuotaRefusal { .. }
                if *ts_ms < record.started_at_ms
                    && record
                        .launch_account
                        .as_ref()
                        .is_some_and(|launch| launch.name.is_some()) =>
            {
                break;
            }
            Activity::AccountQuotaRefusal { message } => {
                latest_limit = Some((*ts_ms, message.clone(), true));
                candidate_success = None;
                break;
            }
            Activity::ModelUsage { usage, .. }
                if usage.total_tokens() > 0 && candidate_success.is_none() =>
            {
                if turn_id.is_none() {
                    latest_success_ms = *ts_ms;
                    break;
                }
                candidate_success = Some((*ts_ms, turn_id.as_deref()));
            }
            Activity::ToolCall {
                status: crate::activity::ToolStatus::Running,
                ..
            } if candidate_success.is_none() => {
                if turn_id.is_none() {
                    latest_success_ms = *ts_ms;
                    break;
                }
                candidate_success = Some((*ts_ms, turn_id.as_deref()));
            }
            Activity::AssistantMessage { text, .. }
                if !text.trim().is_empty()
                    && !crate::harness_filter::is_hard_provider_limit(text)
                    && candidate_success.is_none() =>
            {
                if turn_id.is_none() {
                    latest_success_ms = *ts_ms;
                    break;
                }
                candidate_success = Some((*ts_ms, turn_id.as_deref()));
            }
            _ => {}
        }
    }
    if latest_limit.is_none()
        && let Some((succ_ts, _)) = candidate_success
    {
        latest_success_ms = succ_ts;
    }

    let model = model_from_command(&record.command);
    let wedge = latest_limit
        .map(|(detected_at_ms, reason, provider_event)| {
            let reset_at_ms = crate::accounts::parse_claude_reset_line(&reason, detected_at_ms)
                .or_else(|| {
                    record.launch_account.as_ref().and_then(|launch| {
                        crate::accounts::launch_account_reset_at_ms(launch, model.as_deref())
                    })
                });
            ProviderLimitWedge {
                provider_event,
                detected_at_ms,
                reason,
                reset_at_ms,
            }
        })
        .or_else(|| {
            // another session's refusal says nothing about a claude session: its model can still have
            // quota, and a held one works on while its mail waits and others take over its job.
            if record.harness == Harness::Claude {
                return None;
            }
            let (reason, reset_at_ms, checked_at_ms) =
                record.launch_account.as_ref().and_then(|launch| {
                    crate::accounts::launch_account_provider_limit(launch, model.as_deref())
                })?;
            (checked_at_ms >= latest_success_ms).then_some(ProviderLimitWedge {
                provider_event: false,
                detected_at_ms: checked_at_ms,
                reason,
                reset_at_ms,
            })
        });
    if let Some(wedge) = wedge {
        record.provider_limit_wedge = Some(wedge);
        if record.state != State::Exited {
            record.state = State::LimitWedged;
        }
        return;
    }

    let account_usage_wedge = record.launch_account.as_ref().is_some_and(|account| {
        account.name.as_ref().is_some_and(|name| {
            record.provider_limit_wedge.as_ref().is_some_and(|wedge| {
                !wedge.provider_event
                    && (wedge.reason
                        == format!("{} account `{name}` is out of quota", account.provider)
                        || wedge.reason
                            == format!("{} account `{name}` is rate limited", account.provider))
            })
        })
    });
    let unproved_codex_wedge = record.harness == Harness::Codex
        && record.provider_limit_wedge.as_ref().is_some_and(|wedge| {
            !wedge.provider_event && !crate::harness_filter::is_hard_provider_limit(&wedge.reason)
        });
    let unproved_claude_wedge = record.harness == Harness::Claude
        && record
            .provider_limit_wedge
            .as_ref()
            .is_some_and(|wedge| !wedge.provider_event);
    if account_usage_wedge
        || unproved_codex_wedge
        || unproved_claude_wedge
        || record
            .provider_limit_wedge
            .as_ref()
            .is_some_and(|wedge| latest_success_ms > wedge.detected_at_ms)
    {
        record.provider_limit_wedge = None;
        if record.state == State::LimitWedged {
            let restored = events.iter().rev().find_map(|e| match e {
                Event::State { state, .. } if *state != State::LimitWedged => Some(*state),
                _ => None,
            });
            record.state = restored.unwrap_or(State::Running);
        }
    }
}

pub(crate) fn record_quota_refusal_for_session(
    session_id: &str,
    message: &str,
    provider_event: bool,
) -> Result<()> {
    record_quota_refusal_for_session_with_reset(session_id, message, provider_event, None)
}

pub(crate) fn record_quota_refusal_for_session_with_reset(
    session_id: &str,
    message: &str,
    provider_event: bool,
    reset_at_ms: Option<u64>,
) -> Result<()> {
    if let Ok(record) = load_record(session_id) {
        let model = model_from_command(&record.command);
        if let Some(ref launch_account) = record.launch_account {
            crate::accounts::record_quota_refusal_with_reset(
                launch_account,
                message,
                provider_event,
                model.as_deref(),
                reset_at_ms,
            )?;
        } else {
            let cfg = crate::config_engine::runtime_snapshot(Path::new(&record.cwd)).ok();
            let runner_receipt = record.launch_receipt.as_ref().filter(|receipt| {
                cfg.as_ref()
                    .is_some_and(|cfg| cfg.runner_brings_credential(&receipt.runner_id))
            });
            if let Some(receipt) = runner_receipt {
                if provider_event {
                    crate::accounts::record_runner_quota_refusal(&receipt.runner_id, message)?;
                }
            } else if let Some((provider, name)) =
                crate::accounts::unrouted_login(cfg.as_deref(), record.harness.as_str())
            {
                let metadata = crate::accounts::LaunchAccountMetadata {
                    provider: provider.as_str().to_string(),
                    requested: "active".to_string(),
                    strategy: crate::accounts::AccountRoutingStrategy::RoundRobin,
                    pool: Vec::new(),
                    name: Some(name),
                    home: None,
                    service_tier: None,
                    fallback_reason: None,
                    status_at_start: crate::accounts::AccountStatus::Active,
                    project_id: None,
                };
                crate::accounts::record_quota_refusal(
                    &metadata,
                    message,
                    provider_event,
                    model.as_deref(),
                )?;
            } else if provider_event && let Some(receipt) = record.launch_receipt.as_ref() {
                crate::accounts::record_runner_quota_refusal(&receipt.runner_id, message)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn clear_runner_quota_refusal_for_session(session_id: &str) -> Result<()> {
    if let Ok(record) = load_record(session_id)
        && let Some(receipt) = record.launch_receipt.as_ref()
        && crate::accounts::runner_quota_refusal(&receipt.runner_id).is_some()
    {
        crate::accounts::clear_runner_quota_refusal(&receipt.runner_id)?;
    }
    Ok(())
}

fn persist_first_derived_identity(record: &SessionRecord, had_identity: bool) {
    if had_identity || record.title.is_none() {
        return;
    }
    let title = record.title.clone();
    let slug = record.slug.clone();
    let id = record.id.clone();
    let _ = with_record_lock(&id, || {
        let Ok(path) = paths::record_path(&id) else {
            return;
        };
        let Ok(mut durable) = read_record_file(&path, Some(&id)) else {
            return;
        };
        if durable.title.is_some() || durable.slug_pinned {
            return;
        }
        durable.title = title;
        durable.slug = slug;
        durable.slug_pinned = durable.slug.is_some();
        let _ = write_record(&durable);
    });
}

fn terminal_detached_at_from_events(events: &[Event]) -> Option<u64> {
    events.iter().rev().find_map(|event| match event {
        Event::TerminalReattached { .. } => Some(None),
        Event::TerminalDetached { ts_ms, .. } => Some(Some(*ts_ms)),
        _ => None,
    })?
}

/// derive the stable identity (tab title + compact slug) from the first substantive prompt at the head of the event log. it is pinned by the first real instruction and never chases redirects or the rolling summary. deterministic because an append-only log's head does not change. an already-set title/slug is untouched, so a federation-mirrored record keeps the identity its owner pinned. registering callers persist the first derived value immediately so later changes cannot recalculate a slug a user has seen.
fn derive_identity(record: &mut SessionRecord, head_events: &[Event], claim: SlugClaim) {
    if record.title.is_some() {
        return;
    }
    let Some(title) = crate::title::session_title_from_events(head_events) else {
        return; // no substantive prompt yet — caller uses the fallback label
    };
    set_prompt_identity(record, title, claim);
}

pub(crate) fn replace_prompt_title(
    record: &SessionRecord,
    title: String,
) -> Result<Option<String>> {
    let placeholder = read_head_events(&record.events_path, true)
        .ok()
        .and_then(|head| crate::title::session_title_from_events(&head));
    mutate_record(&record.id, |record| {
        (record.title.is_none() || record.title == placeholder).then(|| {
            record.title = Some(title.clone());
            title
        })
    })
}

fn set_prompt_identity(record: &mut SessionRecord, title: String, claim: SlugClaim) {
    if record.slug.is_none() {
        record.slug = crate::title::session_slug_from_prompt_title(&title)
            .map(|slug| claim_session_slug_alias(&record.id, &slug, claim));
    }
    record.slug_pinned = record.slug.is_some();
    record.title = Some(title);
}

fn claim_session_slug_alias(session_id: &str, base_slug: &str, claim: SlugClaim) -> String {
    match claim {
        SlugClaim::Register => {
            crate::names::register_slug(base_slug, session_id).unwrap_or_else(|_| base_slug.into())
        }
        SlugClaim::ReadOnly => crate::names::claimed_alias_for(session_id, base_slug)
            .unwrap_or_else(|| base_slug.to_string()),
    }
}

fn current_attempt_events(events: &[Event]) -> &[Event] {
    let start = events
        .iter()
        .rposition(|event| matches!(event, Event::SessionStart { .. }))
        .map_or(0, |index| index + 1);
    &events[start..]
}

fn events_since_settings_change(events: &[Event]) -> &[Event] {
    let start = events
        .iter()
        .rposition(|event| {
            matches!(
                event,
                Event::Action {
                    action: crate::events::SessionActionKind::Command,
                    cause: crate::events::ActionCause::Direct {
                        reason: Some(reason),
                    },
                    ..
                } if reason.starts_with("settings changed:")
            )
        })
        .map_or(0, |index| index + 1);
    &events[start..]
}

fn model_from_events(events: &[Event]) -> Option<String> {
    events.iter().rev().find_map(|event| {
        let Event::Activity {
            activity: Activity::AssistantMessage { model, .. },
            ..
        } = event
        else {
            return None;
        };
        model
            .as_deref()
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(str::to_string)
    })
}

fn effort_from_events(events: &[Event]) -> Option<String> {
    events.iter().rev().find_map(|event| {
        let Event::Activity {
            activity: Activity::AssistantMessage { effort, .. },
            ..
        } = event
        else {
            return None;
        };
        effort
            .as_deref()
            .map(str::trim)
            .filter(|effort| !effort.is_empty())
            .map(str::to_string)
    })
}

fn effort_from_command(command: &[String]) -> Option<String> {
    efforts_from_command(command).next().map(str::to_string)
}

pub(crate) fn efforts_from_command(command: &[String]) -> impl Iterator<Item = &str> {
    command
        .iter()
        .enumerate()
        .take_while(|(_, part)| part.trim() != "--")
        .filter_map(move |(index, part)| {
            let part = part.trim();
            if matches!(part, "--effort" | "--reasoning-effort") {
                return command.get(index + 1).map(|value| value.trim());
            }
            if let Some(effort) = part
                .strip_prefix("--effort=")
                .or_else(|| part.strip_prefix("--reasoning-effort="))
            {
                return Some(effort.trim());
            }
            let assignment = if matches!(part, "-c" | "--config") {
                command.get(index + 1).map(String::as_str)
            } else {
                part.strip_prefix("--config=")
                    .or_else(|| part.strip_prefix("-c"))
            }?;
            let (key, value) = assignment.split_once('=')?;
            (key.trim() == "model_reasoning_effort")
                .then(|| value.trim().trim_matches(['\"', '\'']))
        })
        .filter(|effort| !effort.is_empty())
}

/// the model requested on the launch command line (`--model X`, `-m X`, `--model=X`): fallback when no assistant message reported a runtime model yet (the coordinator's isolated harness home, or a fresh session), so the chip stays honest.
fn model_from_harness_config(record: &SessionRecord) -> Option<String> {
    let mut env = record.provider_env.clone();
    if let Some(home) = record.claude_config_dir.as_ref() {
        env.entry("CLAUDE_CONFIG_DIR".to_string())
            .or_insert_with(|| home.clone());
    }
    crate::launch_plan::configured_harness_model(
        record.harness,
        &env,
        record.launch_account.as_ref(),
    )
}

pub fn durable_harness_session_id(record: &SessionRecord) -> Option<String> {
    let events = events::read_all(&record.events_path).ok()?;
    harness_session_id_from_events(&events)
}

#[derive(serde::Deserialize)]
struct EventRowKind {
    #[allow(dead_code)]
    kind: String,
}

fn event_row_is_well_formed(row: &str) -> bool {
    row.starts_with('{') && serde_json::from_str::<EventRowKind>(row).is_ok()
}

/// the native id the events of the latest launch carry, found without building the whole log: every row is checked to be a JSON object with a `kind`, as `events::read_all` requires, but only rows naming a session id or starting a launch are decoded. a malformed row yields no id, so a torn later launch never leaves an older attempt's id.
fn current_attempt_native_id(events_path: &Path) -> Option<String> {
    use std::io::BufRead;
    let mut reader = std::io::BufReader::new(fs::File::open(events_path).ok()?);
    let mut line = Vec::new();
    let mut found = None;
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).ok()? == 0 {
            return found;
        }
        let text = String::from_utf8_lossy(&line);
        let row = text.trim();
        if row.is_empty() {
            continue;
        }
        if !event_row_is_well_formed(row) {
            return None;
        }
        if !row.contains("session_start") && (found.is_some() || !row.contains("session_id")) {
            continue;
        }
        match serde_json::from_str::<Event>(row) {
            Ok(Event::SessionStart { .. }) => found = None,
            Ok(event) if found.is_none() => {
                found = harness_session_id_from_events(std::slice::from_ref(&event));
            }
            _ => {}
        }
    }
}

#[derive(Clone)]
struct CachedNativeId {
    version: FileVersion,
    native_id: Option<String>,
}

fn live_native_id_cache() -> &'static Mutex<HashMap<PathBuf, CachedNativeId>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedNativeId>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn suffix_starts_new_attempt(path: &Path, old_len: u64) -> Option<bool> {
    use std::io::BufRead;
    let mut file = fs::File::open(path).ok()?;
    if old_len > 0 {
        file.seek(SeekFrom::Start(old_len - 1)).ok()?;
        let mut prev = [0u8; 1];
        file.read_exact(&mut prev).ok()?;
        if prev[0] != b'\n' {
            return Some(true);
        }
    }
    let mut reader = std::io::BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).ok()? == 0 {
            return Some(false);
        }
        let text = String::from_utf8_lossy(&line);
        let row = text.trim();
        if row.is_empty() {
            continue;
        }
        if !event_row_is_well_formed(row) || row.contains("session_start") {
            return Some(true);
        }
    }
}

fn current_attempt_native_id_memo(events_path: &Path) -> Option<String> {
    let version = file_version(events_path).ok().flatten()?;
    let cached = live_native_id_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(events_path)
        .cloned();
    if let Some(cached) = cached {
        if cached.version == version {
            return cached.native_id;
        }
        let same_file = cached.version.0 == version.0 && cached.version.1 == version.1;
        if cached.native_id.is_some()
            && same_file
            && version.2 > cached.version.2
            && suffix_starts_new_attempt(events_path, cached.version.2) == Some(false)
        {
            live_native_id_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    events_path.to_path_buf(),
                    CachedNativeId {
                        version,
                        native_id: cached.native_id.clone(),
                    },
                );
            return cached.native_id;
        }
    }
    let native_id = current_attempt_native_id(events_path);
    let mut memo = live_native_id_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if memo.len() >= 8192 {
        memo.clear();
    }
    memo.insert(
        events_path.to_path_buf(),
        CachedNativeId {
            version,
            native_id: native_id.clone(),
        },
    );
    native_id
}

fn harness_session_id_from_events(events: &[Event]) -> Option<String> {
    current_attempt_events(events).iter().find_map(|event| {
        let Event::Activity { activity, .. } = event else {
            return None;
        };
        let id = match activity {
            Activity::UserMessage { session_id, .. } | Activity::FileChange { session_id, .. } => {
                session_id.clone()
            }
            Activity::SessionDiff { session_id, .. } => Some(session_id.clone()),
            _ => None,
        }?;
        let id = id.trim();
        (!id.is_empty()).then(|| id.to_string())
    })
}

fn pending_question_from_rows(events: &[Event]) -> Option<PendingQuestion> {
    let latest_state_pos = events
        .iter()
        .rposition(|event| matches!(event, Event::State { .. }));
    let Some(latest_state_pos) = latest_state_pos else {
        return latest_current_activity_question(events).map(|(_, question)| question);
    };
    let Event::State {
        awaiting_answer,
        question,
        pending_question,
        ..
    } = &events[latest_state_pos]
    else {
        unreachable!("latest_state_pos points at a state event");
    };
    if !awaiting_answer {
        return latest_current_activity_question(&events[latest_state_pos + 1..])
            .map(|(_, question)| question);
    }
    if let Some(question) = pending_question {
        return Some(question.clone());
    }

    let current_window_start = events[..latest_state_pos]
        .iter()
        .rposition(|event| {
            matches!(
                event,
                Event::State {
                    awaiting_answer: false,
                    ..
                }
            )
        })
        .map(|idx| idx + 1)
        .unwrap_or(0);
    let activity_question = latest_current_activity_question(&events[current_window_start..])
        .map(|(_, question)| question);
    let state_prompt = question
        .as_deref()
        .map(str::trim)
        .filter(|prompt| !prompt.is_empty())
        .map(str::to_string);

    match (state_prompt, activity_question) {
        (Some(prompt), Some(activity)) if prompts_match(&prompt, &activity.prompt) => {
            Some(PendingQuestion {
                prompt,
                options: activity.options,
                ..Default::default()
            })
        }
        (Some(prompt), _) => Some(PendingQuestion {
            prompt,
            options: None,
            ..Default::default()
        }),
        (None, activity) => activity,
    }
}

fn latest_current_activity_question(events: &[Event]) -> Option<(u64, PendingQuestion)> {
    for event in events.iter().rev() {
        match event {
            Event::Activity {
                ts_ms,
                activity:
                    Activity::Question {
                        prompt, options, ..
                    },
                ..
            } => {
                let prompt = prompt.trim();
                if prompt.is_empty() {
                    continue;
                }
                return Some((
                    *ts_ms,
                    PendingQuestion {
                        prompt: prompt.to_string(),
                        options: options.clone(),
                        ..Default::default()
                    },
                ));
            }
            Event::State {
                awaiting_answer: false,
                ..
            }
            | Event::Send { .. }
            | Event::Command { .. }
            | Event::Answer { .. } => return None,
            Event::Activity {
                activity: Activity::UserMessage { .. },
                ..
            } => return None,
            Event::Activity {
                ts_ms,
                activity:
                    Activity::ToolCall {
                        tool,
                        args_preview,
                        status,
                        ..
                    },
                ..
            } => {
                if crate::activity::is_question_tool(tool) {
                    if matches!(status, crate::activity::ToolStatus::Running)
                        && let Some(question) =
                            pending_question_from_question_tool_preview(args_preview)
                    {
                        return Some((*ts_ms, question));
                    }
                    if matches!(status, crate::activity::ToolStatus::Done) {
                        return None;
                    }
                } else if matches!(status, crate::activity::ToolStatus::Running) {
                    return None;
                }
            }
            _ => {}
        }
    }
    None
}

pub(crate) fn pending_question_from_question_tool_preview(
    args_preview: &str,
) -> Option<PendingQuestion> {
    let parsed = serde_json::from_str::<serde_json::Value>(args_preview).ok();
    if let Some(input) = parsed.as_ref()
        && let Some(question) = pending_question_from_question_tool_json(input)
    {
        return Some(question);
    }
    let prompt = json_string_field_preview(args_preview, "question")
        .or_else(|| json_string_field_preview(args_preview, "header"))?;
    Some(PendingQuestion {
        prompt,
        options: None,
        ..Default::default()
    })
}

fn pending_question_from_question_tool_json(input: &serde_json::Value) -> Option<PendingQuestion> {
    let question = input
        .get("questions")
        .and_then(serde_json::Value::as_array)
        .and_then(|questions| questions.first())?;
    let prompt = question
        .get("question")
        .or_else(|| question.get("header"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|prompt| !prompt.is_empty())?
        .to_string();
    Some(PendingQuestion {
        prompt,
        options: crate::activity::question_options_from_json(question.get("options")),
        ..Default::default()
    })
}

fn json_string_field_preview(input: &str, field: &str) -> Option<String> {
    let needle = format!("\"{field}\":\"");
    let start = input.find(&needle)? + needle.len();
    let mut out = String::new();
    let mut chars = input[start..].chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => break,
            '\\' => {
                let escaped = chars.next()?;
                out.push(match escaped {
                    '"' => '"',
                    '\\' => '\\',
                    '/' => '/',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    other => other,
                });
            }
            _ => out.push(ch),
        }
    }
    let prompt = out.trim();
    (!prompt.is_empty()).then(|| prompt.to_string())
}

fn prompts_match(left: &str, right: &str) -> bool {
    left.trim() == right.trim()
}

const SESSION_LIST_EVENT_TAIL_BYTES: u64 = 256 * 1024;
const SESSION_MODEL_PTY_TAIL_BYTES: u64 = 1024 * 1024;

/// identity (the first substantive prompt) lives at the start of the log, so a small head window suffices and keeps the title stable as the log grows; big enough to clear a multi-KB persona first turn.
const IDENTITY_EVENT_HEAD_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum EventWindow {
    Head,
    Tail,
}

struct CachedWindow {
    len: u64,
    modified_ns: u128,
    events: Arc<Vec<Event>>,
}

/// fingerprint cache for the two `events.jsonl` windows every listing decodes (up to 320 KB per record), since the daemon lists from many loops (400 ms participant tailer, `/api/sessions`, Zero mirrors, drift scan) and an idle session's log is byte-identical between them. the key is `(len, mtime_ns)`: an append, truncation or rotation moves the length and a same-length rewrite moves the mtime, so a hit equals the read that would have happened and a miss decodes as before.
fn event_window_cache() -> &'static Mutex<HashMap<(PathBuf, EventWindow), CachedWindow>> {
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, EventWindow), CachedWindow>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

const EVENT_WINDOW_CACHE_MAX: usize = 1024;

pub(crate) type FileVersion = (u64, u64, u64, i128);

pub(crate) fn file_version(path: &Path) -> std::io::Result<Option<FileVersion>> {
    match fs::metadata(path) {
        Ok(meta) => Ok(Some(metadata_version(&meta))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn metadata_version(meta: &fs::Metadata) -> FileVersion {
    use std::os::unix::fs::MetadataExt as _;
    (
        meta.dev(),
        meta.ino(),
        meta.len(),
        i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()),
    )
}

pub(crate) struct StampedMemo<S, T>(LazyLock<Mutex<HashMap<PathBuf, (S, T)>>>);

impl<S: PartialEq, T: Clone> StampedMemo<S, T> {
    pub(crate) const fn new() -> Self {
        Self(LazyLock::new(Default::default))
    }

    pub(crate) fn get_or_read<E>(
        &self,
        path: &Path,
        stamp: S,
        read: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        if let Some(value) = self.0.lock().ok().and_then(|memo| {
            memo.get(path)
                .filter(|(seen, _)| *seen == stamp)
                .map(|(_, value)| value.clone())
        }) {
            return Ok(value);
        }
        let value = read()?;
        if let Ok(mut memo) = self.0.lock() {
            if memo.len() >= 8192 {
                memo.clear();
            }
            memo.insert(path.to_path_buf(), (stamp, value.clone()));
        }
        Ok(value)
    }
}

pub(crate) fn file_fingerprint(path: &Path) -> Option<(u64, u128)> {
    let meta = fs::metadata(path).ok()?;
    let modified_ns = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    Some((meta.len(), modified_ns))
}

fn cached_window(path: &Path, window: EventWindow) -> Option<Arc<Vec<Event>>> {
    let (len, modified_ns) = file_fingerprint(path)?;
    let cache = event_window_cache().lock().ok()?;
    let entry = cache.get(&(path.to_path_buf(), window))?;
    (entry.len == len && entry.modified_ns == modified_ns).then(|| Arc::clone(&entry.events))
}

fn store_window(
    path: &Path,
    window: EventWindow,
    fingerprint: Option<(u64, u128)>,
    events: Vec<Event>,
) -> Arc<Vec<Event>> {
    let events = Arc::new(events);
    let Some((len, modified_ns)) = fingerprint else {
        return events;
    };
    if let Ok(mut cache) = event_window_cache().lock() {
        if cache.len() >= EVENT_WINDOW_CACHE_MAX {
            cache.clear();
        }
        cache.insert(
            (path.to_path_buf(), window),
            CachedWindow {
                len,
                modified_ns,
                events: Arc::clone(&events),
            },
        );
    }
    events
}

fn read_head_events(path: &Path, use_cache: bool) -> Result<Arc<Vec<Event>>> {
    if use_cache && let Some(events) = cached_window(path, EventWindow::Head) {
        return Ok(events);
    }
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Arc::new(Vec::new())),
        Err(err) => return Err(err.into()),
    };
    let meta = file.metadata()?;
    let len = meta.len();
    let fingerprint = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| (len, duration.as_nanos()));
    let cap = len.min(IDENTITY_EVENT_HEAD_BYTES);
    let mut bytes = vec![0u8; cap as usize];
    file.read_exact(&mut bytes)?;
    let slice = if cap == len {
        bytes.as_slice()
    } else if let Some(pos) = bytes.iter().rposition(|byte| *byte == b'\n') {
        &bytes[..pos]
    } else {
        &[]
    };
    let text = String::from_utf8_lossy(slice);
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(event) = serde_json::from_str::<Event>(line) {
            out.push(event);
        }
    }
    if use_cache {
        Ok(store_window(path, EventWindow::Head, fingerprint, out))
    } else {
        Ok(Arc::new(out))
    }
}

fn read_recent_events(path: &Path, use_cache: bool) -> Result<Arc<Vec<Event>>> {
    if use_cache && let Some(events) = cached_window(path, EventWindow::Tail) {
        return Ok(events);
    }
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Arc::new(Vec::new())),
        Err(err) => return Err(err.into()),
    };
    let meta = file.metadata()?;
    let len = meta.len();
    let fingerprint = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| (len, duration.as_nanos()));
    let start = len.saturating_sub(SESSION_LIST_EVENT_TAIL_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity((len - start) as usize);
    file.read_to_end(&mut bytes)?;
    let slice = if start == 0 {
        bytes.as_slice()
    } else if let Some(pos) = bytes.iter().position(|byte| *byte == b'\n') {
        &bytes[pos + 1..]
    } else {
        &[]
    };
    let text = String::from_utf8_lossy(slice);
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(event) = serde_json::from_str::<Event>(line) {
            out.push(event);
        }
    }
    if use_cache {
        Ok(store_window(path, EventWindow::Tail, fingerprint, out))
    } else {
        Ok(Arc::new(out))
    }
}

/// the Codex footer model, recovered from the PTY log and memoized per log fingerprint. this is the expensive fallback for a session with no resolved model: it runs the terminal emulator over up to [`SESSION_MODEL_PTY_TAIL_BYTES`] to read one footer row, and because the stored record keeps no model every listing tick would repeat it. keyed on `(len, mtime_ns)` like the event windows, so a quiet log hits the cache.
fn model_and_effort_from_terminal(record: &SessionRecord) -> Option<(String, Option<String>)> {
    if record.harness != Harness::Codex {
        return None;
    }
    let use_cache = !matches!(record.state, State::Exited);
    let fingerprint = file_fingerprint(&record.pty_log_path);
    if use_cache && let Some(cached) = cached_terminal_model(&record.pty_log_path, fingerprint) {
        return cached;
    }
    let resolved = terminal_model_probe(&record.pty_log_path);
    if use_cache {
        store_terminal_model(&record.pty_log_path, fingerprint, resolved.clone());
    }
    resolved
}

fn terminal_model_probe(path: &Path) -> Option<(String, Option<String>)> {
    let layout = crate::transcript::layout(path).ok()?;
    let (retained_start, head) = layout.bounds();
    let start = head
        .saturating_sub(SESSION_MODEL_PTY_TAIL_BYTES)
        .max(retained_start);
    let range = layout.read_range(path, start, head).ok()?;
    model_and_effort_from_codex_rows(&crate::terminal_engine::render_inferred(&range.bytes).screen)
}

struct CachedTerminalModel {
    len: u64,
    modified_ns: u128,
    model: Option<(String, Option<String>)>,
}

fn terminal_model_cache() -> &'static Mutex<HashMap<PathBuf, CachedTerminalModel>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedTerminalModel>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

const TERMINAL_MODEL_CACHE_MAX: usize = 512;

fn cached_terminal_model(
    path: &Path,
    fingerprint: Option<(u64, u128)>,
) -> Option<Option<(String, Option<String>)>> {
    let (len, modified_ns) = fingerprint?;
    let cache = terminal_model_cache().lock().ok()?;
    let entry = cache.get(path)?;
    (entry.len == len && entry.modified_ns == modified_ns).then(|| entry.model.clone())
}

fn store_terminal_model(
    path: &Path,
    fingerprint: Option<(u64, u128)>,
    model: Option<(String, Option<String>)>,
) {
    let Some((len, modified_ns)) = fingerprint else {
        return;
    };
    if let Ok(mut cache) = terminal_model_cache().lock() {
        if cache.len() >= TERMINAL_MODEL_CACHE_MAX {
            cache.clear();
        }
        cache.insert(
            path.to_path_buf(),
            CachedTerminalModel {
                len,
                modified_ns,
                model,
            },
        );
    }
}

fn model_and_effort_from_codex_rows(rows: &[String]) -> Option<(String, Option<String>)> {
    for row in rows.iter().rev() {
        let tokens: Vec<&str> = row
            .trim_matches(|ch: char| ch.is_whitespace() || "│╭╮╰╯".contains(ch))
            .split_whitespace()
            .collect();
        if row.contains('·') {
            let separator = tokens
                .iter()
                .position(|token| token.contains('·'))
                .unwrap_or(tokens.len());
            for (index, token) in tokens[..separator].iter().enumerate().rev() {
                let effort = token.trim_matches(|ch: char| !ch.is_ascii_alphabetic());
                if !crate::reasoning_effort::is_known(effort) || index == 0 {
                    continue;
                }
                let model = tokens[index - 1]
                    .trim_matches(|ch: char| !(ch.is_ascii_alphanumeric() || ".-_".contains(ch)));
                if !model.is_empty() && model != "model" {
                    return Some((model.to_string(), Some(effort.to_string())));
                }
            }
        }
        if let Some((_, suffix)) = row.split_once("model:")
            && let mut fields = suffix.split_whitespace()
            && let Some(model) = fields.next()
        {
            let model =
                model.trim_matches(|ch: char| !(ch.is_ascii_alphanumeric() || ".-_".contains(ch)));
            if !model.is_empty() {
                let effort = fields
                    .next()
                    .map(|value| value.trim_matches(|ch: char| !ch.is_ascii_alphabetic()))
                    .filter(|value| crate::reasoning_effort::is_known(value))
                    .map(str::to_string);
                return Some((model.to_string(), effort));
            }
        }
    }
    None
}

pub fn resolve_id(id_or_alias: &str) -> Result<String> {
    let resolved = resolve_local_id(id_or_alias)?;
    if resolved != id_or_alias && crate::names::resolve_slug(id_or_alias)?.is_some() {
        let client = crate::commands::federated::DaemonClient::load_fleet()?;
        let view: serde_json::Value =
            client.get_json(&crate::commands::federated::session_path(id_or_alias, ""))?;
        return view
            .get("id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .context("daemon returned no session id");
    }
    Ok(resolved)
}

pub(crate) fn resolve_local_id(id_or_alias: &str) -> Result<String> {
    if id_or_alias.contains('@') {
        Ok(id_or_alias.to_string())
    } else if id_or_alias == "latest" {
        match paths::read_latest_pointer()? {
            Some(id) => Ok(id),
            None => bail!("no recent Team Machine session recorded"),
        }
    } else if crate::session_id::is_canonical(id_or_alias) || id_or_alias.starts_with("cx-") {
        // full Team Machine ids and explicit native-Codex ids need no alias discovery; scanning every record and rollout before the direct owner lookup burned 10s+ of CPU on large coordinators.
        Ok(id_or_alias.to_string())
    } else if id_or_alias.starts_with("ab-") {
        if paths::record_path(id_or_alias)
            .map(|p| p.exists())
            .unwrap_or(false)
        {
            Ok(id_or_alias.to_string())
        } else if let Some(id) = resolve_id_prefix(id_or_alias)? {
            Ok(id)
        } else {
            Ok(id_or_alias.to_string())
        }
    } else if !id_or_alias.is_empty() && id_or_alias.bytes().all(|byte| byte.is_ascii_digit()) {
        resolve_legacy_numeric_tail(id_or_alias)?.ok_or_else(|| {
            anyhow::anyhow!(
                "`{id_or_alias}` does not match a live legacy session; pass its full `ab-…-{id_or_alias}` id, a compact id such as `p042`, a slug, or `latest`"
            )
        })
    } else if let Some(id) = resolve_generated_slug(id_or_alias)? {
        Ok(id)
    } else if let Some(id) = resolve_friendly_name(id_or_alias)? {
        Ok(id)
    } else if looks_like_native_session_id(id_or_alias)
        && let Some(id) = resolve_harness_session_id(id_or_alias)?
    {
        Ok(id)
    } else if let Some(id) = crate::external_codex::claimed_team_machine_id_for(id_or_alias)? {
        Ok(id)
    } else {
        Ok(id_or_alias.to_string())
    }
}

pub fn resolve_attach_id(reference: &str) -> Result<String> {
    resolve_attach_id_with(reference, resolve_fleet_exact_slug)
}

fn resolve_attach_id_with(
    reference: &str,
    fleet_exact: impl FnOnce(&str) -> Result<Option<String>>,
) -> Result<String> {
    let resolved = resolve_id(reference)?;
    if resolved != reference
        || reference == "latest"
        || crate::session_id::is_canonical(reference)
        || reference.starts_with("ab-")
        || reference.starts_with("cx-")
        || reference.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Ok(resolved);
    }
    if let Some(id) = fleet_exact(reference)? {
        return Ok(id);
    }
    Ok(resolve_generated_slug_prefix(reference)?.unwrap_or(resolved))
}

fn resolve_fleet_exact_slug(slug: &str) -> Result<Option<String>> {
    if crate::names::validate_explicit_slug(slug).is_err() {
        return Ok(None);
    }
    let Ok(client) = crate::commands::federated::DaemonClient::load() else {
        return Ok(None);
    };
    let Some(view) = client.get_json_if_found::<serde_json::Value>(
        &crate::commands::federated::session_path(slug, ""),
    )?
    else {
        return Ok(None);
    };
    if view.get("slug").and_then(serde_json::Value::as_str) != Some(slug) {
        return Ok(None);
    }
    let id = view
        .get("id")
        .and_then(serde_json::Value::as_str)
        .context("daemon returned no session id for the slug")?;
    Ok(Some(id.to_string()))
}

fn resolve_generated_slug_prefix(prefix: &str) -> Result<Option<String>> {
    if prefix.len() < 2
        || !prefix
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Ok(None);
    }
    let mut matches = crate::names::resolve_slug_prefix(prefix)?;
    match matches.len() {
        0 => Ok(None),
        1 => Ok(Some(matches.remove(0).1)),
        _ => {
            let live = matches
                .iter()
                .filter(|(_, session_id)| {
                    load_record(session_id).is_ok_and(|record| is_record_live(&record))
                })
                .collect::<Vec<_>>();
            if let [(_, session_id)] = live.as_slice() {
                return Ok(Some(session_id.clone()));
            }
            let slugs = matches
                .iter()
                .take(5)
                .map(|(slug, _)| slug.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            bail!("slug prefix `{prefix}` is ambiguous; matched {slugs}")
        }
    }
}

pub fn resolve_root_id(source_session: &str, live_records: &[SessionRecord]) -> Result<String> {
    let records = live_records
        .iter()
        .map(|record| (record.id.as_str(), record))
        .collect::<std::collections::HashMap<_, _>>();
    let mut current = source_session;
    let mut seen = std::collections::HashSet::from([source_session]);
    if !records.contains_key(current) {
        anyhow::bail!("source session `{source_session}` is not live");
    }
    loop {
        let record = records[current];
        let Some(parent) = record.parent_id.as_deref() else {
            if current == source_session {
                anyhow::bail!(
                    "session `{source_session}` has no recorded parent; send to an explicit session id instead"
                );
            }
            return Ok(current.to_string());
        };
        if !seen.insert(parent) {
            anyhow::bail!(
                "parent cycle detected while resolving root for session `{source_session}`"
            );
        }
        if !records.contains_key(parent) {
            if current == source_session {
                anyhow::bail!(
                    "session `{source_session}` has no live recorded parent; send to an explicit session id instead"
                );
            }
            return Ok(current.to_string());
        }
        current = parent;
    }
}

/// resolve the numeric pid tail people use for legacy ids. only live records participate because pid tails repeat in history, and only matching live records are probed.
fn resolve_legacy_numeric_tail(tail: &str) -> Result<Option<String>> {
    let live_dir = paths::sessions_dir()?;
    if !live_dir.exists() {
        return Ok(None);
    }
    let mut matches = Vec::new();
    for entry in fs::read_dir(live_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if !stem.starts_with("ab-") || stem.rsplit_once('-').map(|(_, pid)| pid) != Some(tail) {
            continue;
        }
        let Ok(record) = read_record_file(&path, Some(stem)) else {
            continue;
        };
        if is_record_live(&record) || is_record_young(&record) {
            matches.push(record.id);
        }
    }
    matches.sort();
    match matches.as_slice() {
        [] => Ok(None),
        [id] => Ok(Some(id.clone())),
        ids => bail!(
            "legacy session tail `{tail}` is ambiguous; pass one full id: {}",
            ids.iter()
                .take(5)
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// resolve a truncated `ab-…` id prefix by scanning live and archived records: the sole match, the unique live match when several share it, an error only when truly ambiguous, `None` when nothing matches.
fn resolve_id_prefix(prefix: &str) -> Result<Option<String>> {
    let mut matches: Vec<SessionRecord> = lookup_records()?
        .into_iter()
        .filter(|record| record.id.starts_with(prefix))
        .collect();
    match matches.len() {
        0 => Ok(None),
        1 => Ok(Some(matches.remove(0).id)),
        _ => {
            let live: Vec<&SessionRecord> = matches
                .iter()
                .filter(|record| is_record_live(record))
                .collect();
            if let [only] = live.as_slice() {
                return Ok(Some(only.id.clone()));
            }
            matches.sort_by_key(|record| {
                std::cmp::Reverse(record.last_state_change_ms.max(record.started_at_ms))
            });
            let ids = matches
                .iter()
                .take(5)
                .map(|record| record.id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            bail!("session prefix `{prefix}` is ambiguous; matched {ids}")
        }
    }
}

fn resolve_generated_slug(slug: &str) -> Result<Option<String>> {
    if let Some(resolved) = crate::names::resolve_slug(slug)?
        && let Ok(record) = load_record(&resolved.session_id)
    {
        let current = record.slug.as_deref().or(resolved.current_slug.as_deref());
        if current.is_some_and(|current| current != slug) {
            crate::tm_eprintln!(
                "slug `{slug}` was renamed to `{}`; the historical name still resolves",
                current.expect("checked above")
            );
        }
        return Ok(Some(resolved.session_id));
    }
    Ok(None)
}

fn resolve_friendly_name(name: &str) -> Result<Option<String>> {
    let mut records: Vec<SessionRecord> = list_records_where(
        ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        },
        |record| {
            record.agent.as_deref().is_some_and(|agent| {
                agent == name || agent.rsplit_once(':').is_some_and(|(_, id)| id == name)
            }) && !crate::agent_holder::is_helper(&record.id)
        },
    )?;
    match records.len() {
        0 => Ok(None),
        1 => Ok(Some(records.remove(0).id)),
        n => {
            records.sort_by_key(|r| std::cmp::Reverse(r.last_state_change_ms));
            let picked = &records[0];
            let ids: Vec<&str> = records.iter().map(|r| r.id.as_str()).collect();
            crate::tm_eprintln!(
                "{n} live agent `{name}` sessions; picking most-recently-active {} ({})",
                picked.id,
                ids.join(", ")
            );
            Ok(Some(picked.id.clone()))
        }
    }
}

pub(crate) fn resolve_harness_session_id(native_id: &str) -> Result<Option<String>> {
    let mut candidates: Vec<(u64, String)> = Vec::new();
    let mut live_ids = HashSet::new();
    for mut record in live_dir_records()? {
        live_ids.insert(record.id.clone());
        if record.harness_session_id.is_none() && !matches!(record.state, State::Exited) {
            record.harness_session_id = current_attempt_native_id_memo(&record.events_path);
        }
        if record.harness_session_id.as_deref().map(str::trim) == Some(native_id)
            || record.claude_session_uuids.iter().any(|id| id == native_id)
        {
            candidates.push((
                record.last_state_change_ms.max(record.started_at_ms),
                record.id,
            ));
        }
    }
    for record in history::native_matches(native_id)? {
        if !live_ids.contains(&record.id) {
            candidates.push((
                record.last_state_change_ms.max(record.started_at_ms),
                record.id,
            ));
        }
    }
    Ok(candidates
        .into_iter()
        .max_by_key(|(recency, _)| *recency)
        .map(|(_, id)| id))
}

pub fn is_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

fn looks_like_native_session_id(value: &str) -> bool {
    is_uuid(value) || value.starts_with("ses_") || value.starts_with("pi-")
}

pub fn session_claude_uuids(record: &SessionRecord) -> std::collections::HashSet<String> {
    collect_claude_session_uuids(
        record,
        !matches!(record.state, State::Exited) || record.claude_session_uuids.is_empty(),
    )
}

fn collect_claude_session_uuids(
    record: &SessionRecord,
    scan_events: bool,
) -> std::collections::HashSet<String> {
    use std::io::BufRead;

    let mut ids = std::collections::HashSet::new();
    if !matches!(record.harness, Harness::Claude) {
        return ids;
    }
    ids.extend(
        record
            .claude_session_uuids
            .iter()
            .filter(|id| is_uuid(id))
            .cloned(),
    );
    if let Some(id) = &record.harness_session_id {
        let trimmed = id.trim();
        if is_uuid(trimmed) {
            ids.insert(trimmed.to_string());
        }
    }
    if scan_events && let Ok(file) = fs::File::open(&record.events_path) {
        for line in std::io::BufReader::new(file).lines().map_while(Result::ok) {
            let Ok(Event::Activity { activity, .. }) = serde_json::from_str::<Event>(&line) else {
                continue;
            };
            let id = match activity {
                Activity::UserMessage { session_id, .. }
                | Activity::FileChange { session_id, .. } => session_id,
                Activity::SessionDiff { session_id, .. } => Some(session_id),
                _ => None,
            };
            if let Some(id) = id
                && is_uuid(&id)
            {
                ids.insert(id.trim().to_string());
            }
        }
    }
    for window in record.command.windows(2) {
        if (window[0] == "--resume" || window[0] == "--session-id") && is_uuid(&window[1]) {
            ids.insert(window[1].trim().to_string());
        }
    }
    if let Ok(manifest_path) = crate::paths::artifact_manifest_path(&record.scope, &record.id)
        && let Ok(Some(manifest)) =
            crate::artifacts::ArtifactManifest::read_if_exists(&manifest_path)
    {
        for file in &manifest.files {
            if file.kind == crate::artifacts::ArtifactKind::ProviderRaw
                && let Some(stem) = file.path.file_stem().and_then(|s| s.to_str())
                && is_uuid(stem)
            {
                ids.insert(stem.trim().to_string());
            }
        }
    }
    ids
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionNotFound(pub String);

impl std::fmt::Display for SessionNotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "session `{}` was not found", self.0)
    }
}

impl std::error::Error for SessionNotFound {}

/// true when the session's live record file is present. side-effect free, unlike `load_record` (which can archive an unreachable record): the wrapper orphan watchdog calls this, and archiving its own record on a socket flake would be suicide by false positive.
pub(crate) fn live_record_file_present(session_id: &str) -> bool {
    match paths::record_path(session_id) {
        Ok(path) => path.exists(),
        Err(_) => true,
    }
}

/// consecutive-miss grace shared by the PTY wrapper watchdog and the embedded runners: a single missed record check never ends a session.
pub(crate) const ORPHAN_CHECK_INTERVAL_SECS: u64 = 30;
pub(crate) const ORPHAN_MISSES_TO_EXIT: u32 = 2;

/// an orphaned wrapper (record archived out from under it) exits instead of lingering under init. present checks reset the miss count, so one slow read never ends a live session.
#[derive(Debug)]
pub(crate) struct OrphanMonitor {
    last_check: Instant,
    misses: u32,
}

impl OrphanMonitor {
    pub(crate) fn new() -> Self {
        Self {
            last_check: Instant::now(),
            misses: 0,
        }
    }

    pub(crate) fn poll(&mut self, session_id: &str) -> bool {
        if self.last_check.elapsed() < Duration::from_secs(ORPHAN_CHECK_INTERVAL_SECS) {
            return false;
        }
        self.last_check = Instant::now();
        if live_record_file_present(session_id) {
            self.misses = 0;
            false
        } else {
            self.misses += 1;
            self.misses >= ORPHAN_MISSES_TO_EXIT
        }
    }
}

pub fn load_record(session_id: &str) -> Result<SessionRecord> {
    load_record_inner(session_id, true)
}

pub(crate) fn load_record_readonly(session_id: &str) -> Result<SessionRecord> {
    load_record_inner(session_id, false)
}

fn load_record_inner(session_id: &str, repair_unreachable: bool) -> Result<SessionRecord> {
    let session_id = if let Some((id, machine_ref)) = session_id.split_once('@') {
        let machine = crate::machine::Machine::load_or_init()?;
        if machine_ref != machine.id() && machine_ref != machine.label() {
            bail!("qualified session history is not on this machine: {machine_ref}");
        }
        id
    } else {
        session_id
    };
    let live = paths::record_path(session_id)?;
    if live.exists() {
        match read_record_file_memo(&live, Some(session_id), None) {
            Ok(record) => {
                if repair_unreachable
                    && !matches!(record.state, State::Exited)
                    && should_archive_unreachable_live_record(&record, is_record_live(&record))
                    && !is_record_live_fresh(&record)
                {
                    return Ok(archive_unreachable_live_record(&live, &record));
                }
                return Ok(record);
            }
            Err(error)
                if error.chain().any(|cause| {
                    cause
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
                }) => {}
            Err(error) => return Err(error),
        }
    }
    if let Some(scope) = load_record_resolution_cached(session_id) {
        let archived = paths::scopes_dir()?
            .join(&scope)
            .join("sessions")
            .join(format!("{session_id}.json"));
        if let Ok(record) = read_record_file_memo(&archived, Some(session_id), None) {
            return Ok(record);
        }
        forget_load_record_resolution(session_id);
    }
    let cursor = match archive_probe(session_id) {
        ArchiveProbe::Missing => return Err(SessionNotFound(session_id.to_string()).into()),
        ArchiveProbe::Indexed { scope, cursor } => {
            let archived = paths::scopes_dir()?
                .join(&*scope)
                .join("sessions")
                .join(format!("{session_id}.json"));
            match read_record_file(&archived, Some(session_id)) {
                Ok(record) => return Ok(record),
                Err(error) => error
                    .downcast_ref::<std::io::Error>()
                    .filter(|io| io.kind() == std::io::ErrorKind::NotFound)
                    .map(|_| cursor),
            }
        }
        ArchiveProbe::Walk(cursor) => cursor,
    };
    let scopes_root = paths::scopes_dir()?;
    if scopes_root.exists() {
        for entry in fs::read_dir(&scopes_root)? {
            let entry = entry?;
            let archived = entry
                .path()
                .join("sessions")
                .join(format!("{session_id}.json"));
            if archived.exists()
                && let Ok(record) = read_record_file(&archived, Some(session_id))
            {
                if let Some(scope) = entry.path().file_name().and_then(|s| s.to_str()) {
                    remember_load_record_resolution(session_id, scope.to_string());
                    if let Err(error) = append_archive_journal(&format!("{session_id}\t{scope}\n"))
                    {
                        tracing::debug!(session_id, %error, "archive scope hint not journaled");
                    }
                }
                return Ok(record);
            }
        }
    }
    remember_archive_miss(session_id, cursor);
    Err(SessionNotFound(session_id.to_string()).into())
}

/// the live record file only, no archive fallback or repair: remote-state reads use this so a stale local copy never shadows the owning machine's record.
pub(crate) fn load_live_record(session_id: &str) -> Result<SessionRecord> {
    let live = crate::paths::record_path(session_id)?;
    if !live.exists() {
        anyhow::bail!(SessionNotFound(session_id.to_string()));
    }
    read_record_file(&live, Some(session_id))
}

/// how long a [`load_record`] archive resolution stays cached. the live directory is always checked first, so a created or resumed session is visible immediately; the cache only skips the archive walk (thousands of scope directories). absence is invalidated per id by [`journal_archived_id`] and local writes forget the id, so the TTL is a backstop that must dwarf the slowest periodic resolver (the share reconcile loop, tens of seconds per pass): a TTL near the loop period expires the whole set just in time for the next pass.
const LOAD_RESOLUTION_CACHE_TTL: Duration = Duration::from_secs(3600);
const LOAD_RESOLUTION_CACHE_MAX: usize = 4096;

type LoadResolutionCache = Mutex<HashMap<String, (String, Instant)>>;

fn load_record_resolution_cache() -> &'static LoadResolutionCache {
    static CACHE: OnceLock<LoadResolutionCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn load_resolution_fresh(cached_at: Instant, now: Instant) -> bool {
    now.duration_since(cached_at) < LOAD_RESOLUTION_CACHE_TTL
}

fn load_record_resolution_cached(session_id: &str) -> Option<String> {
    load_record_resolution_cache()
        .lock()
        .ok()
        .and_then(|cache| cache.get(session_id).cloned())
        .filter(|(_, cached_at)| load_resolution_fresh(*cached_at, Instant::now()))
        .map(|(resolution, _)| resolution)
}

fn remember_load_record_resolution(session_id: &str, scope: String) {
    if let Ok(mut cache) = load_record_resolution_cache().lock() {
        if cache.len() >= LOAD_RESOLUTION_CACHE_MAX {
            cache.clear();
        }
        cache.insert(session_id.to_string(), (scope, Instant::now()));
    }
}

pub(crate) fn forget_load_record_resolution(session_id: &str) {
    if let Ok(mut cache) = load_record_resolution_cache().lock() {
        cache.remove(session_id);
    }
}

const ARCHIVE_JOURNAL_MAX_BYTES: u64 = 1 << 20;

fn archive_journal_path() -> Result<PathBuf> {
    crate::home_layout::ARCHIVE_JOURNAL.path()
}

/// every archive writer appends the id after its file is in place, so a reader that cached a miss for that id walks again. only that id: the daemon resolves peer-owned ids through [`load_record`] on every proxied request, and dropping every miss on each put would bring the whole walk back. the scope follows on its own `id\tscope` line in the same write, so a reader resolves a fresh archive without walking (an older reader takes it for an id no session has), and a walk that finds an older archive appends the same hint. one `O_APPEND` write per entry keeps writers from interleaving; a writer whose file rotated appends again to the new file, and readers treat any inode change as a reset.
fn journal_archived_id(session_id: &str, scope: Option<&str>) -> Result<()> {
    append_archive_journal(&match scope {
        Some(scope) => format!("{session_id}\n{session_id}\t{scope}\n"),
        None => format!("{session_id}\n"),
    })
}

pub(crate) fn remove_archived_record(scope: &str, session_id: &str) -> Result<()> {
    let path = paths::archived_record_path(scope, session_id)?;
    match fs::remove_file(&path) {
        Ok(()) => journal_archived_id(session_id, Some(scope)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("remove archive {}", path.display())),
    }
}

fn append_archive_journal(line: &str) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let _lock = tm_machine::session_id::FileLock::acquire(
        &crate::home_layout::ARCHIVE_JOURNAL_LOCK.prepare()?,
    )?;
    let path = crate::home_layout::ARCHIVE_JOURNAL.prepare()?;
    loop {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("failed to open {}", path.display()))?;
        file.write_all(line.as_bytes())
            .with_context(|| format!("failed to append {}", path.display()))?;
        let written = file.metadata()?;
        if written.len() > ARCHIVE_JOURNAL_MAX_BYTES {
            match fs::remove_file(&path) {
                Ok(()) => continue,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            }
        }
        if fs::metadata(&path).is_ok_and(|named| named.ino() == written.ino()) {
            return Ok(());
        }
    }
}

type JournalCursor = (u64, u64);

/// walks a process makes before it indexes every archive instead: a walk stats one path per scope directory (26 to 47ms across 7,700 scopes), the index reads each directory once (~220ms), and a restarted daemon resolves hundreds of ids, while a one-shot CLI lookup keeps the cheaper walk.
const ARCHIVE_INDEX_AFTER_WALKS: u32 = 8;

/// ids whose archive walk missed, valid until the journal names them or rotates. `journaled` maps each id read from the current file to the offset past its line, so a walk that raced an archive write knows not to cache its miss; `misses` is dropped whole past [`LOAD_RESOLUTION_CACHE_MAX`]; `index` maps every archived id to its scope as of its build offset, and an id journaled past it walks again.
#[derive(Default)]
struct ArchiveMisses {
    inode: Option<u64>,
    offset: u64,
    resets: u64,
    misses: HashSet<String>,
    journaled: HashMap<String, u64>,
    journaled_scopes: HashMap<String, Arc<str>>,
    walks: u32,
    index: Option<(u64, HashMap<String, Arc<str>>)>,
    persisted_loaded: bool,
}

impl ArchiveMisses {
    fn sync(&mut self) {
        use std::os::unix::fs::MetadataExt;
        let Ok(path) = archive_journal_path() else {
            return self.reset(None);
        };
        let Ok(named) = fs::metadata(&path) else {
            return self.reset(None);
        };
        if self.inode == Some(named.ino()) && named.len() == self.offset {
            return;
        }
        let Ok(mut file) = fs::File::open(&path) else {
            return self.reset(None);
        };
        let Ok(opened) = file.metadata() else {
            return self.reset(None);
        };
        if self.inode != Some(opened.ino()) || opened.len() < self.offset {
            self.reset(Some(opened.ino()));
        }
        let mut tail = Vec::new();
        if file.seek(SeekFrom::Start(self.offset)).is_err() || file.read_to_end(&mut tail).is_err()
        {
            return self.reset(None);
        }
        let complete = tail
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |at| at + 1);
        let mut end = self.offset;
        for line in tail[..complete].split_inclusive(|byte| *byte == b'\n') {
            end += line.len() as u64;
            let line = String::from_utf8_lossy(&line[..line.len() - 1]);
            if let Some((id, scope)) = line.split_once('\t') {
                self.journaled_scopes.insert(id.to_string(), scope.into());
                continue;
            }
            let id = line.into_owned();
            self.misses.remove(&id);
            self.journaled.insert(id, end);
        }
        self.offset = end;
    }

    fn reset(&mut self, inode: Option<u64>) {
        if self.inode.is_none() && inode.is_none() {
            return;
        }
        *self = ArchiveMisses {
            inode,
            resets: self.resets + 1,
            walks: self.walks,
            ..ArchiveMisses::default()
        };
    }

    fn cursor(&self) -> Option<JournalCursor> {
        self.inode.map(|_| (self.resets, self.offset))
    }
}

/// walk misses shared across processes, one `<journal inode> <offset> <id>` line each: a one-shot cli resolving a peer's session id otherwise stats every scope directory again (~0.4s across 13,800 scopes). a line holds under the in-process rule: same journal file, id not journaled past its offset.
const ARCHIVE_MISSES_MAX_BYTES: u64 = 256 * 1024;

fn load_persisted_misses(cache: &mut ArchiveMisses) {
    cache.persisted_loaded = true;
    let Some(inode) = cache.inode else {
        return;
    };
    let Ok(text) = crate::home_layout::ARCHIVE_MISSES
        .prepare()
        .and_then(|path| Ok(fs::read_to_string(path)?))
    else {
        return;
    };
    for line in text.lines() {
        let mut fields = line.splitn(3, ' ');
        let (Some(Ok(line_inode)), Some(Ok(offset)), Some(id)) = (
            fields.next().map(str::parse::<u64>),
            fields.next().map(str::parse::<u64>),
            fields.next(),
        ) else {
            continue;
        };
        if line_inode != inode
            || offset > cache.offset
            || cache.journaled.get(id).is_some_and(|end| *end > offset)
            || cache.misses.len() >= LOAD_RESOLUTION_CACHE_MAX
        {
            continue;
        }
        cache.misses.insert(id.to_string());
    }
}

fn persist_archive_miss(inode: u64, offset: u64, session_id: &str) {
    let Ok(path) = crate::home_layout::ARCHIVE_MISSES.prepare() else {
        return;
    };
    if fs::metadata(&path).is_ok_and(|meta| meta.len() > ARCHIVE_MISSES_MAX_BYTES) {
        let _ = fs::remove_file(&path);
    }
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = file.write_all(format!("{inode} {offset} {session_id}\n").as_bytes());
    }
}

fn archive_misses() -> &'static Mutex<ArchiveMisses> {
    static CACHE: OnceLock<Mutex<ArchiveMisses>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(ArchiveMisses::default()))
}

enum ArchiveProbe {
    Missing,
    Indexed {
        scope: Arc<str>,
        cursor: JournalCursor,
    },
    Walk(Option<JournalCursor>),
}

fn archive_probe(session_id: &str) -> ArchiveProbe {
    let Ok(mut cache) = archive_misses().lock() else {
        return ArchiveProbe::Walk(None);
    };
    cache.sync();
    let Some(cursor) = cache.cursor() else {
        return ArchiveProbe::Walk(None);
    };
    if !cache.persisted_loaded {
        load_persisted_misses(&mut cache);
    }
    if cache.misses.contains(session_id) {
        return ArchiveProbe::Missing;
    }
    if let Some(scope) = cache.journaled_scopes.get(session_id) {
        return ArchiveProbe::Indexed {
            scope: scope.clone(),
            cursor,
        };
    }
    if cache.index.is_none() && cache.walks >= ARCHIVE_INDEX_AFTER_WALKS {
        cache.index = Some((cache.offset, archive_index()));
    }
    if let Some((built_at, index)) = &cache.index
        && !cache
            .journaled
            .get(session_id)
            .is_some_and(|end| end > built_at)
    {
        return index
            .get(session_id)
            .map_or(ArchiveProbe::Missing, |scope| ArchiveProbe::Indexed {
                scope: scope.clone(),
                cursor,
            });
    }
    cache.walks += 1;
    ArchiveProbe::Walk(Some(cursor))
}

fn archive_index() -> HashMap<String, Arc<str>> {
    let mut index = HashMap::new();
    let Ok(scopes) = paths::scopes_dir().and_then(|root| Ok(fs::read_dir(root)?)) else {
        return index;
    };
    for scope in scopes.flatten() {
        let Ok(sessions) = fs::read_dir(scope.path().join("sessions")) else {
            continue;
        };
        let Ok(name) = scope.file_name().into_string() else {
            continue;
        };
        let name: Arc<str> = name.into();
        for file in sessions.flatten() {
            if let Some(id) = file
                .file_name()
                .to_str()
                .and_then(|f| f.strip_suffix(".json"))
            {
                index.entry(id.to_string()).or_insert_with(|| name.clone());
            }
        }
    }
    index
}

fn remember_archive_miss(session_id: &str, before: Option<JournalCursor>) {
    let Some((resets, offset)) = before else {
        return;
    };
    let Ok(mut cache) = archive_misses().lock() else {
        return;
    };
    cache.sync();
    if cache.resets != resets
        || cache
            .journaled
            .get(session_id)
            .is_some_and(|end| *end > offset)
    {
        return;
    }
    if cache.misses.len() >= LOAD_RESOLUTION_CACHE_MAX {
        cache.misses.clear();
    }
    if cache.misses.insert(session_id.to_string())
        && let Some(inode) = cache.inode
    {
        persist_archive_miss(inode, offset, session_id);
    }
}

pub fn owner_machine_for_session_id(session_id: &str) -> Option<String> {
    let prefix = crate::session_id::parse(session_id)?.machine_prefix;
    if let Ok(local) = crate::machine::Machine::load_or_init()
        && local.session_prefix() == prefix
    {
        return Some(local.id().to_string());
    }
    crate::federation::PeerRecord::load_all()
        .ok()?
        .into_iter()
        .find(|peer| peer.session_prefix == prefix)
        .map(|peer| peer.machine_id)
}

pub fn is_session_owned_by_machine(session_id: &str, machine_id: &str) -> bool {
    // a local record outranks the id prefix: `tm session respawn --resume --machine` carries a session to another machine under the id its first owner minted.
    if let Ok(record) = load_record(session_id)
        && let Some(owner) = record.machine_id.as_deref()
    {
        return owner == machine_id;
    }
    if let Some(owner) = owner_machine_for_session_id(session_id) {
        return owner == machine_id;
    }
    if let Some(compact) = crate::session_id::parse(session_id) {
        if let Ok(local) = crate::machine::Machine::load_or_init()
            && local.id() == machine_id
        {
            return local.session_prefix() == compact.machine_prefix;
        }
        return false;
    }
    true
}

/// read the live record exactly as stored, with no archiving side effect: `load_record` finalizes unreachable records (including recovery-claimed ones it cannot see), so a caller that must judge finish/stop markers as they stand reads raw.
pub(crate) fn read_live_record_raw(session_id: &str) -> Result<SessionRecord> {
    let path = crate::paths::record_path(session_id)?;
    read_record_file(&path, Some(session_id))
}

#[cfg(test)]
thread_local! {
    static RECORD_FILE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn record_file_reads_on_this_thread() -> usize {
    RECORD_FILE_READS.with(|reads| reads.get())
}

fn read_record_file_with_token(path: &Path, token: &str) -> Result<Option<SessionRecord>> {
    let record = read_record_file(path, None)?;
    Ok((record.launch_token.as_deref() == Some(token)).then_some(record))
}

fn read_record_file(path: &Path, expected_id: Option<&str>) -> Result<SessionRecord> {
    read_record_file_at_inode(path, expected_id, None)
}

fn read_record_file_memo(
    path: &Path,
    expected_id: Option<&str>,
    archive_version: Option<(u64, u64)>,
) -> Result<SessionRecord> {
    type Records = Mutex<HashMap<PathBuf, (FileVersion, SessionRecord)>>;
    static RECORDS: LazyLock<Records> = LazyLock::new(Default::default);
    const MAX: usize = 16_384;
    let stamp = if archive_version.is_none() {
        file_version(path).ok().flatten()
    } else {
        None
    };
    if let Some((seen, record)) = RECORDS.lock().unwrap_or_else(|e| e.into_inner()).get(path)
        && (stamp == Some(*seen)
            || archive_version.is_some_and(|(ino, modified_ms)| {
                seen.1 == ino && seen.3 / 1_000_000 == i128::from(modified_ms)
            }))
        && expected_id.is_none_or(|id| record.id == id)
    {
        return Ok(record.clone());
    }
    let mut file = fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
    let metadata = file.metadata()?;
    let stamp = metadata_version(&metadata);
    let mut bytes = Vec::with_capacity(
        metadata
            .len()
            .try_into()
            .unwrap_or(0usize)
            .saturating_add(1),
    );
    file.read_to_end(&mut bytes)?;
    let record = decode_record_file(path, expected_id, &bytes)?;
    let mut records = RECORDS.lock().unwrap_or_else(|e| e.into_inner());
    if records.len() >= MAX {
        let mut modified: Vec<i128> = records.values().map(|((_, _, _, at), _)| *at).collect();
        let (_, median, _) = modified.select_nth_unstable(MAX / 2);
        let median = *median;
        records.retain(|_, ((_, _, _, at), _)| *at > median);
    }
    records.insert(path.to_path_buf(), (stamp, record.clone()));
    Ok(record)
}

fn read_record_file_at_inode(
    path: &Path,
    expected_id: Option<&str>,
    expected_inode: Option<u64>,
) -> Result<SessionRecord> {
    let bytes = if let Some(expected_inode) = expected_inode {
        use std::os::unix::fs::MetadataExt;
        let mut file =
            fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
        if file.metadata()?.ino() != expected_inode {
            anyhow::bail!(
                "history archive {} changed after the snapshot",
                path.display()
            );
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        bytes
    } else {
        fs::read(path).with_context(|| format!("reading {}", path.display()))?
    };
    decode_record_file(path, expected_id, &bytes)
}

fn decode_record_file(
    path: &Path,
    expected_id: Option<&str>,
    bytes: &[u8],
) -> Result<SessionRecord> {
    #[cfg(test)]
    RECORD_FILE_READS.with(|reads| reads.set(reads.get() + 1));
    let mut record: SessionRecord =
        serde_json::from_slice(bytes).with_context(|| format!("parsing {}", path.display()))?;
    normalize_record_identity(&mut record)?;
    // the controls file is the one store every build writes in full; a live
    // record from an older wrapper drops the fields that build does not know.
    if let Some(controls) = ChatControls::read(&record.id)? {
        record.chat_controls = controls;
    }
    if matches!(record.state, State::Exited) && record.exited_at_ms.is_none() {
        record.exited_at_ms = path
            .metadata()
            .ok()
            .and_then(|meta| meta.modified().ok().and_then(system_time_ms));
    }
    if let Some(expected_id) = expected_id
        && record.id != expected_id
    {
        bail!(
            "session record id `{}` does not match requested id `{}`",
            record.id,
            expected_id
        );
    }
    Ok(record)
}

fn normalize_record_identity(record: &mut SessionRecord) -> Result<()> {
    paths::validate_session_id(&record.id)?;
    if record.scope.is_empty() {
        record.scope = crate::scope::resolve(Path::new(&record.cwd));
    }
    if record.harness == Harness::Other {
        record.harness = Harness::detect(&record.command);
    }
    let paths = paths::session_record_paths(&record.scope, &record.id)?;
    record.socket_path = paths.socket;
    record.pty_log_path = paths.pty_log;
    record.events_path = paths.events;
    record.summary_path = paths.summary;
    Ok(())
}

pub(crate) fn restart_death_window_ms() -> Option<u64> {
    crate::config_engine::runtime_global_snapshot()
        .ok()?
        .engine
        .as_ref()?
        .value
        .session
        .restart_death_window_ms
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShutdownSnapshot {
    pub shutdown_ts_ms: u64,
    pub alive_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alive_sessions: Vec<ShutdownSession>,
    /// set only once the daemon has begun stopping: a periodic ledger refresh shares this file but proves nothing about a shutdown. absent in older snapshots, which never attribute a death.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shutdown_began: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShutdownSession {
    pub id: String,
    pub state: State,
    pub last_state_change_ms: u64,
    pub awaiting_answer: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RebootShutdownSnapshot {
    pub os_boot_ms: u64,
    pub shutdown: ShutdownSnapshot,
}

pub fn retain_reboot_shutdown_snapshot(os_boot_ms: u64) -> Result<()> {
    let Some(shutdown) = load_shutdown_snapshot() else {
        return Ok(());
    };
    if shutdown.shutdown_ts_ms >= os_boot_ms {
        return Ok(());
    }
    let snapshot = RebootShutdownSnapshot {
        os_boot_ms,
        shutdown,
    };
    let path = paths::reboot_shutdown_path()?;
    paths::atomic_write_private(&path, &serde_json::to_vec(&snapshot)?)
}

pub fn write_shutdown_snapshot(alive_sessions: Vec<ShutdownSession>, shutdown_began: bool) {
    let snapshot = ShutdownSnapshot {
        shutdown_began,
        shutdown_ts_ms: now_ms(),
        alive_ids: alive_sessions
            .iter()
            .map(|record| record.id.clone())
            .collect(),
        alive_sessions,
    };
    let Ok(path) = paths::shutdown_snapshot_path() else {
        return;
    };
    let Ok(body) = serde_json::to_vec(&snapshot) else {
        return;
    };
    let _ = paths::atomic_write_private(&path, &body);
}

/// the live-session ledger a daemon keeps in the shutdown snapshot file. an OS shutdown TERMs every wrapper at once and they archive as exit 143 within milliseconds, while the daemon probes liveness only after its drain, so the graceful snapshot alone never names those victims; the ledger, at most one repair interval old, does. shutdown freezes it first so a repair pass during the drain cannot overwrite it with the survivors. a snapshot left by an earlier daemon is unconsumed evidence and is never overwritten.
pub struct LiveLedger {
    boot_started_at_ms: u64,
    frozen: Mutex<bool>,
}

impl LiveLedger {
    pub fn new(boot_started_at_ms: u64) -> Self {
        Self {
            boot_started_at_ms,
            frozen: Mutex::new(false),
        }
    }

    pub fn refresh(&self, alive: Vec<ShutdownSession>) {
        let frozen = self.frozen.lock().unwrap_or_else(|e| e.into_inner());
        if *frozen
            || load_shutdown_snapshot()
                .is_some_and(|prior| prior.shutdown_ts_ms < self.boot_started_at_ms)
        {
            return;
        }
        write_shutdown_snapshot(alive, false);
    }

    pub fn freeze(&self) {
        let mut frozen = self.frozen.lock().unwrap_or_else(|e| e.into_inner());
        *frozen = true;
        if let Some(ledger) = load_shutdown_snapshot()
            .filter(|ledger| ledger.shutdown_ts_ms >= self.boot_started_at_ms)
        {
            write_shutdown_snapshot(ledger.alive_sessions, true);
        }
    }
}

pub fn write_shutdown_snapshot_with_ledger(
    boot_started_at_ms: u64,
    mut alive: Vec<ShutdownSession>,
) {
    if let Some(ledger) =
        load_shutdown_snapshot().filter(|ledger| ledger.shutdown_ts_ms >= boot_started_at_ms)
    {
        for entry in ledger.alive_sessions {
            if !alive.iter().any(|seen| seen.id == entry.id) {
                alive.push(entry);
            }
        }
    }
    write_shutdown_snapshot(alive, true);
}

/// the shutdown snapshot is evidence only until the next daemon's first full liveness repair: a session that survives that pass and later exits died under the new daemon. the cutoff keeps this daemon from deleting the snapshot it writes for its own shutdown.
pub fn consume_shutdown_snapshot_before(boot_started_at_ms: u64) {
    let Some(snapshot) = load_shutdown_snapshot() else {
        return;
    };
    if let Some(os_boot_ms) = crate::startup_recovery::os_boot_time_ms()
        && snapshot.shutdown_ts_ms < os_boot_ms
        && let Err(error) = retain_reboot_shutdown_snapshot(os_boot_ms)
    {
        tracing::warn!("cannot retain reboot shutdown snapshot: {error:#}");
        return;
    }
    if snapshot.shutdown_ts_ms < boot_started_at_ms
        && let Ok(path) = paths::shutdown_snapshot_path()
    {
        let _ = fs::remove_file(path);
    }
}

pub fn shutdown_live_sessions() -> Result<Vec<ShutdownSession>> {
    let entries = read_stored_live_record_entries(
        &ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        },
        &|_| true,
        false,
        |_, _| {},
    )?;
    let alive = probe_record_liveness(&entries, true);
    Ok(entries
        .into_iter()
        .zip(alive)
        .filter_map(|((_, record), alive)| {
            alive.then_some(ShutdownSession {
                id: record.id,
                state: record.state,
                last_state_change_ms: record.last_state_change_ms,
                awaiting_answer: record.awaiting_answer,
            })
        })
        .collect())
}

fn load_shutdown_snapshot() -> Option<ShutdownSnapshot> {
    let path = paths::shutdown_snapshot_path().ok()?;
    let body = fs::read(&path).ok()?;
    serde_json::from_slice(&body).ok()
}

fn pending_reboot_recovery(record: &SessionRecord) -> bool {
    let Some(snapshot) = load_shutdown_snapshot() else {
        return false;
    };
    let Some(boot_ms) = crate::startup_recovery::os_boot_time_ms() else {
        return false;
    };
    snapshot.shutdown_ts_ms < boot_ms
        && record.started_at_ms < snapshot.shutdown_ts_ms
        && snapshot.alive_ids.iter().any(|id| id == &record.id)
}

/// prose naming the restart coincidence, only when the evidence proves it: the session was listed live at a graceful shutdown and first seen dead inside the window after it. a `started_at_ms` before the shutdown keeps a post-boot adopt/respawn of the same id from matching.
pub(crate) fn restart_window_note(record: &SessionRecord) -> Option<String> {
    let snapshot = load_shutdown_snapshot().filter(|snapshot| snapshot.shutdown_began)?;
    if !snapshot.alive_ids.iter().any(|id| id == &record.id) {
        return None;
    }
    if record.started_at_ms >= snapshot.shutdown_ts_ms {
        return None;
    }
    let now = now_ms();
    if now.saturating_sub(snapshot.shutdown_ts_ms) > restart_death_window_ms()? {
        return None;
    }
    Some(format!(
        "live at daemon shutdown {}; first seen dead at {}, inside the restart window: it died while the daemon was down or before the new daemon's first repair pass",
        crate::timeutil::format_timestamp_utc(snapshot.shutdown_ts_ms),
        crate::timeutil::format_timestamp_utc(now),
    ))
}

/// ids the boot-time reboot recovery owns. a claimed record is selected for a same-id native resume that has not finished: no reconcile, read or socket path may archive it meanwhile. claims are taken at boot selection (before the first reconcile) and released when the resume pass ends. a claim is a file naming the claiming daemon, not process memory, because every other tm process lists sessions too; a claim whose daemon is gone protects nothing. only records the selector proved dead (no live socket or leader) are claimed, so a running session is never shielded from the reconciler.
pub(crate) fn claim_sessions_for_recovery(ids: &[String]) -> HashSet<String> {
    let mut claimed = HashSet::new();
    let pid = std::process::id();
    let owner = format!(
        "{pid} {}",
        crate::windows::process_started_ms(pid).unwrap_or(0)
    );
    let written = crate::home_layout::RECOVERY_CLAIMS
        .prepare()
        .and_then(|dir| {
            let _lock = crate::session_id::FileLock::acquire(&dir.with_extension("lock"))?;
            fs::create_dir_all(&dir)?;
            for id in ids {
                match fs::read_to_string(dir.join(id)) {
                    Ok(previous) => match recovery_claim_owner_live(&previous) {
                        Some(true) | None => continue,
                        Some(false) => {}
                    },
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        tracing::warn!(
                            session_id = id,
                            "startup recovery: cannot read claim: {error}"
                        );
                        continue;
                    }
                }
                paths::atomic_write_private(&dir.join(id), owner.as_bytes())?;
                claimed.insert(id.clone());
            }
            Ok(())
        });
    if let Err(error) = written {
        tracing::warn!("startup recovery: cannot record recovery claims: {error:#}");
    }
    claimed
}

pub(crate) fn release_sessions_from_recovery(ids: &[String]) {
    let Ok(dir) = crate::home_layout::RECOVERY_CLAIMS.prepare() else {
        return;
    };
    let Ok(_lock) = crate::session_id::FileLock::acquire(&dir.with_extension("lock")) else {
        return;
    };
    let pid = std::process::id();
    let owner = format!(
        "{pid} {}",
        crate::windows::process_started_ms(pid).unwrap_or(0)
    );
    for id in ids {
        let path = dir.join(id);
        if fs::read_to_string(&path).is_ok_and(|current| current == owner) {
            let _ = fs::remove_file(path);
        }
    }
}

fn is_claimed_for_recovery(id: &str) -> bool {
    let Ok(dir) = crate::home_layout::RECOVERY_CLAIMS.prepare() else {
        return false;
    };
    let Ok(owner) = fs::read_to_string(dir.join(id)) else {
        return false;
    };
    recovery_claim_owner_live(&owner).unwrap_or(false)
}

fn recovery_claim_owner_live(owner: &str) -> Option<bool> {
    let mut fields = owner.split_whitespace().map(str::parse::<u64>);
    let (Some(Ok(pid)), Some(Ok(started_ms))) = (fields.next(), fields.next()) else {
        return None;
    };
    Some(u32::try_from(pid).is_ok_and(|pid| {
        pid_is_live(pid) && crate::windows::process_started_ms(pid).unwrap_or(0) == started_ms
    }))
}

/// a record stays live only while its control socket answers. if its launcher and wrapper are also gone or defunct after startup, nothing can restore the socket or file the exit, so archive it at the same point for every reader, keeping `show` and `attach` consistent with `list`/`history`.
fn should_archive_unreachable_live_record(record: &SessionRecord, socket_is_live: bool) -> bool {
    !matches!(record.state, State::Exited)
        && !socket_is_live
        && !is_record_young(record)
        && !record_session_leader_is_live(record)
        && !session_wrapper_is_live(record)
        && !is_claimed_for_recovery(&record.id)
        && !pending_reboot_recovery(record)
}

/// the proven wrapper still running owns the exit: it publishes the reaped code and archives the record. a short command's child is reaped before that teardown finishes, and archiving on the unanswered socket in that gap published an exit without its code.
pub(crate) fn session_wrapper_is_live(record: &SessionRecord) -> bool {
    crate::process_env::proven_session_wrapper(record).is_some_and(pid_is_live)
}

pub(crate) fn session_has_ended(record: &SessionRecord) -> bool {
    matches!(record.state, State::Exited)
        || (!is_record_young(record)
            && !record_session_leader_is_live(record)
            && !session_wrapper_is_live(record))
}

pub(crate) fn exit_time_or(record: &SessionRecord, now: u64) -> u64 {
    match (
        record.exit_code,
        record.exited_at_ms.or(record.command_exit_observed_at_ms),
    ) {
        (Some(_), Some(exited_at_ms)) => exited_at_ms,
        _ => now,
    }
}

pub(crate) fn archive_unreachable_live_record(
    live_path: &Path,
    record: &SessionRecord,
) -> SessionRecord {
    with_record_lock(&record.id, || {
        archive_unreachable_live_record_locked(live_path, record)
    })
    .unwrap_or_else(|_| archive_unreachable_live_record_locked(live_path, record))
}

fn archive_unreachable_live_record_locked(
    live_path: &Path,
    record: &SessionRecord,
) -> SessionRecord {
    let archived_path = paths::archived_record_path(&record.scope, &record.id).ok();
    if let Some(path) = archived_path.as_ref()
        && path.exists()
    {
        let existing = read_record_file(path, Some(&record.id)).unwrap_or_else(|_| {
            let mut fallback = record.clone();
            fallback.state = State::Exited;
            fallback
        });
        if journal_archived_id(&record.id, Some(&record.scope)).is_ok() {
            let _ = fs::remove_file(live_path);
            let _ = fs::remove_file(&record.socket_path);
        }
        return existing;
    }
    let freshest = if live_path.exists() {
        read_record_file(live_path, Some(&record.id)).unwrap_or_else(|_| record.clone())
    } else {
        record.clone()
    };
    let exited_at_ms = exit_time_or(&freshest, now_ms());
    let mut archived = freshest;
    archived.state = State::Exited;
    archived.exited_at_ms = Some(exited_at_ms);
    archived.last_state_change_ms = exited_at_ms;
    archived.awaiting_answer = false;
    archived.pending_question = None;
    archived.awaiting_since_ms = None;
    if archived.harness_session_id.is_none() {
        archived.harness_session_id = durable_harness_session_id(&archived);
    }
    archived.claude_session_uuids = collect_claude_session_uuids(&archived, true)
        .into_iter()
        .collect();
    archived.claude_session_uuids.sort();
    // every early return below keeps the live record: it is the only copy of the session's metadata until the archive snapshot is durable, so remove it only after the write succeeds. a failed sweep leaves it live and retries on the next `list`.
    let Some(path) = archived_path else {
        return archived;
    };
    if archived.exit_reason.is_none()
        && let Some(note) = restart_window_note(&archived)
    {
        archived.exit_reason = Some(note);
    }
    if write_record_at(&path, &archived).is_err() {
        return archived;
    }
    let _ = fs::remove_file(live_path);
    let _ = fs::remove_file(&record.socket_path);
    archived
}

pub struct LiveSocketPath {
    path: PathBuf,
    _liveness: Arc<()>,
}

impl Deref for LiveSocketPath {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        &self.path
    }
}

impl AsRef<Path> for LiveSocketPath {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

pub fn live_socket_path(session_id: &str) -> Result<LiveSocketPath> {
    let live = paths::record_path(session_id)?;
    if !live.exists() {
        bail!("session `{session_id}` is not live");
    }
    let record = read_record_file(&live, Some(session_id))?;
    let (socket_is_live, liveness) = acquire_control_socket_liveness(&record.socket_path);
    if should_archive_unreachable_live_record(&record, socket_is_live) {
        archive_unreachable_live_record(&live, &record);
    }
    if !socket_is_live {
        bail!("session `{}` is not live", record.id);
    }
    Ok(LiveSocketPath {
        path: record.socket_path,
        _liveness: liveness,
    })
}

pub struct ScopeFilter<'a> {
    pub scope: Option<&'a str>,
    pub all_scopes: bool,
    pub include_exited: bool,
}

pub fn descendant_depths(root: &str, edges: &[(&str, Option<&str>)]) -> Vec<(String, usize)> {
    let mut children = std::collections::BTreeMap::<&str, Vec<&str>>::new();
    for (id, parent_id) in edges {
        if *id != root
            && let Some(parent_id) = parent_id
        {
            children.entry(parent_id).or_default().push(id);
        }
    }

    let mut descendants = Vec::new();
    let mut seen = std::collections::HashSet::<&str>::new();
    let mut queue = std::collections::VecDeque::from([(root.to_string(), 0_usize)]);
    while let Some((parent_id, depth)) = queue.pop_front() {
        for child_id in children
            .get(parent_id.as_str())
            .into_iter()
            .flatten()
            .copied()
        {
            if seen.insert(child_id) {
                descendants.push((child_id.to_string(), depth + 1));
                queue.push_back((child_id.to_string(), depth + 1));
            }
        }
    }
    descendants
}

/// classify a live wrapper against the supported protocol range. a range check, not exact matches: naming each version would reclassify every running wrapper of the previous generation as `Incompatible` on a `WRAPPER_PROTOCOL_CURRENT` bump, and `require_compatible_wrapper_protocols` would refuse the daemon deploy. superseded-but-supported versions are `LegacyCompatible`; only versions outside `MIN_SUPPORTED..=CURRENT` (a record from a newer binary) are `Incompatible`.
pub fn wrapper_protocol_compatibility(record: &SessionRecord) -> WrapperProtocolCompatibility {
    match record.wrapper_protocol_version {
        None => WrapperProtocolCompatibility::Unversioned,
        Some(WRAPPER_PROTOCOL_CURRENT) => WrapperProtocolCompatibility::Current,
        Some(version)
            if (WRAPPER_PROTOCOL_MIN_SUPPORTED..WRAPPER_PROTOCOL_CURRENT).contains(&version) =>
        {
            WrapperProtocolCompatibility::LegacyCompatible
        }
        Some(_) => WrapperProtocolCompatibility::Incompatible,
    }
}

pub fn wrapper_protocol_fleet() -> Result<WrapperProtocolFleet> {
    let mut fleet = WrapperProtocolFleet::default();
    for record in list_records(ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })?
    .into_iter()
    .filter(|record| record.kind == SessionKind::Worker)
    {
        match wrapper_protocol_compatibility(&record) {
            WrapperProtocolCompatibility::Current => fleet.current += 1,
            WrapperProtocolCompatibility::LegacyCompatible => fleet.legacy_compatible += 1,
            WrapperProtocolCompatibility::Unversioned => fleet.unversioned += 1,
            WrapperProtocolCompatibility::Incompatible => fleet.incompatible += 1,
        }
    }
    Ok(fleet)
}

pub fn require_compatible_wrapper_protocols() -> Result<WrapperProtocolFleet> {
    let fleet = wrapper_protocol_fleet()?;
    if fleet.incompatible > 0 {
        bail!(
            "refusing daemon deployment: {} live wrapper(s) are outside supported protocol range {}..={}",
            fleet.incompatible,
            WRAPPER_PROTOCOL_MIN_SUPPORTED,
            WRAPPER_PROTOCOL_CURRENT
        );
    }
    Ok(fleet)
}

/// find the session a launch token names in this machine's own records. only the machine that ran a spawn can answer for its token: a mirrored record arrives redacted, so a lost spawn reply asks the target.
pub fn find_by_launch_token(launch_token: &str) -> Result<Option<SessionRecord>> {
    find_published_launch(launch_token, true)
}

pub(crate) fn find_published_live_launch(launch_token: &str) -> Result<Option<SessionRecord>> {
    find_published_launch(launch_token, false)
}

fn find_published_launch(
    launch_token: &str,
    include_archived: bool,
) -> Result<Option<SessionRecord>> {
    // a fenced launch cannot begin and a started receipt names the only possible session, so neither needs an archive-wide absence proof, which can outlast the remote lookup deadline.
    let attempt = crate::launch_attempt::peek(launch_token)?;
    match attempt {
        Some(crate::launch_attempt::Attempt::Abandoned)
        | Some(crate::launch_attempt::Attempt::Failed {
            session_absent: true,
            ..
        }) => return Ok(None),
        Some(crate::launch_attempt::Attempt::Started { session_id }) => {
            // the receipt is keyed by this token and written by the executor that launched the session, so it is authoritative; a resumed session keeps its id but carries only its latest token, so an older receipt may name a record with another one.
            let record = if include_archived {
                load_record_readonly(&session_id)
            } else {
                load_live_record(&session_id)
            };
            return match record {
                Ok(record) => Ok(Some(record)),
                Err(error) if error.downcast_ref::<SessionNotFound>().is_some() => Ok(None),
                Err(error) => Err(error),
            };
        }
        _ => {}
    }
    let mut unreadable = Vec::new();
    if let Some(record) = find_live_launch_record(launch_token, &mut unreadable)? {
        return Ok(Some(record));
    }
    if !include_archived {
        return Ok(None);
    }
    let cutoff = attempt
        .is_none()
        .then(|| SystemTime::now() - crate::launch_attempt::RECEIPT_RETENTION)
        .and_then(system_time_ms);
    if let Some(record) = history::launch_match(launch_token, cutoff)? {
        return Ok(Some(record));
    }
    if let Some((path, reason)) = unreadable.first() {
        bail!(
            "cannot confirm launch token absence: {} unreadable session record(s); {}: {reason}",
            unreadable.len(),
            path.display()
        );
    }
    Ok(None)
}

pub(crate) fn find_live_by_launch_token(launch_token: &str) -> Result<Option<SessionRecord>> {
    find_live_launch_record(launch_token, &mut Vec::new())
}

fn find_live_launch_record(
    launch_token: &str,
    unreadable: &mut Vec<(PathBuf, String)>,
) -> Result<Option<SessionRecord>> {
    let live_dir = paths::sessions_dir()?;
    if live_dir.exists() {
        for entry in fs::read_dir(&live_dir)? {
            let entry = entry?;
            if entry.path().extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            match read_record_file_with_token(&entry.path(), launch_token) {
                Ok(Some(record)) if record.launch_token.as_deref() == Some(launch_token) => {
                    return Ok(Some(record));
                }
                Ok(_) => {}
                Err(error) => unreadable.push((entry.path(), format!("{error:#}"))),
            }
        }
    }
    Ok(None)
}

/// mint the launch token a spawn carries to its target ([`SessionRecord::launch_token`]). unique per spawn request, never per attempt, so a resend keeps the token and the target's record answers "did this land?" after a lost reply.
pub fn mint_launch_token() -> String {
    format!("lt-{}", crate::federation::random_hex(16))
}

pub fn list_records(filter: ScopeFilter) -> Result<Vec<SessionRecord>> {
    list_records_matching(filter, |_| true)
}

/// [`list_records`] for a destructive gate that needs a complete census: a stored live record that cannot be read or parsed is an error, not an omission. only a record proven absent (archived between the directory read and its own read) is skipped.
pub fn list_records_complete(filter: ScopeFilter) -> Result<Vec<SessionRecord>> {
    list_records_matching_with(filter, |_| true, true)
}

pub fn list_records_where(
    filter: ScopeFilter,
    keep: impl Fn(&SessionRecord) -> bool,
) -> Result<Vec<SessionRecord>> {
    list_records_matching(filter, keep)
}

/// whether `id` has launched a worker child on any machine, from the durable marker on `id`'s own record: remote children leave no local child record. an unreadable record answers `false`; the complete census stays fail-closed.
pub(crate) fn has_launched_worker(id: &str) -> bool {
    load_record_readonly(id).is_ok_and(|record| record.has_launched_worker)
}

/// stamp the durable lead mark on the session that just launched a worker child, wherever it runs. monotonic and idempotent; a parent this machine does not hold or cannot read is skipped. best-effort so it never fails a launch.
pub fn mark_worker_launched(parent_id: &str) {
    if has_launched_worker(parent_id) {
        return;
    }
    let _ = mutate_record(parent_id, |record| {
        record.has_launched_worker = true;
    });
    crate::owner_status::sync_session_best_effort(parent_id);
}

/// [`list_records`] with exited sessions limited to those that ended at or after `since_ms`. the archive side uses the mtime index in [`read_recent_archived_records`] rather than parsing every archive ever written; an archive is written at or after its exit, so the index never hides a record in the window.
pub fn list_records_since(filter: ScopeFilter, since_ms: u64) -> Result<Vec<SessionRecord>> {
    let mut out = list_records(ScopeFilter {
        scope: filter.scope,
        all_scopes: filter.all_scopes,
        include_exited: false,
    })?;
    out.extend(list_recent_exited_records(
        ScopeFilter {
            scope: filter.scope,
            all_scopes: filter.all_scopes,
            include_exited: true,
        },
        usize::MAX,
        Some(since_ms),
    )?);
    dedupe_claude_shim_wrappers(&mut out);
    out.sort_by_key(|record| record.started_at_ms);
    Ok(out)
}

/// every session record on disk (live directory and every scope's archive), read and nothing else, plus the paths that could not be read. [`list_records`] probes each live record's socket and archives unreachable ones, which moves a durable file; that is right for the daemon's reconcile but wrong for a cold rebuild of the derived store (`sync::bootstrap`), which must not run session lifecycle as a side effect. each record's `state` is whatever the file says; the next reconcile tick flags non-live sessions exited. unreadable paths come back rather than being swallowed, so a caller can tell "this class is empty" from "I could not read it", and one bad file never aborts the whole enumeration.
pub struct DurableRecords {
    pub records: Vec<SessionRecord>,
    /// sessions retired by `tm session respawn --resume --machine`, readable only from their relocated `moved/<id>/` tree. kept apart from `records` because the record still names the source as owner while the target publishes the same id, which would wedge the cloud writer on an ownership refusal. only the local search repair reads them.
    pub moved: Vec<SessionRecord>,
    pub unreadable: Vec<(PathBuf, String)>,
}

pub fn list_records_durable() -> Result<DurableRecords> {
    let mut out = Vec::new();
    let mut unreadable = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let live_dir = paths::sessions_dir()?;
    if live_dir.exists() {
        for entry in fs::read_dir(&live_dir)? {
            let entry = entry?;
            if entry.path().extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            match read_record_file(&entry.path(), None) {
                Ok(record) => {
                    seen.insert(record.id.clone());
                    out.push(record);
                }
                Err(error) => unreadable.push((entry.path(), format!("{error:#}"))),
            }
        }
    }
    out.extend(
        read_archived_records_complete(None, &mut unreadable)?
            .into_iter()
            .filter(|record| !seen.contains(&record.id)),
    );
    for record in &out {
        seen.insert(record.id.clone());
    }
    let mut moved = read_moved_records(&mut seen, &mut unreadable);
    dedupe_claude_shim_wrappers(&mut out);
    dedupe_claude_shim_wrappers(&mut moved);
    out.sort_by_key(|record| record.started_at_ms);
    moved.sort_by_key(|record| record.started_at_ms);
    Ok(DurableRecords {
        records: out,
        moved,
        unreadable,
    })
}

/// `finalize` relocates the record, events, terminal log, summaries and mailbox of a session retired by `respawn --resume --machine` under `moved/<id>/`; read them so the session stays searchable on its source.
fn read_moved_records(
    seen: &mut std::collections::HashSet<String>,
    unreadable: &mut Vec<(PathBuf, String)>,
) -> Vec<SessionRecord> {
    let moved_root = match paths::state_dir() {
        Ok(dir) => dir.join("moved"),
        Err(_) => return Vec::new(),
    };
    let entries = match fs::read_dir(&moved_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let session_dir = entry.path();
        if !session_dir.is_dir() {
            continue;
        }
        let session_id = session_dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if session_id.is_empty() || seen.contains(&session_id) {
            continue;
        }
        match find_moved_record(&session_dir, &session_id) {
            Ok(Some(path)) => match read_record_file(&path, Some(&session_id)) {
                Ok(mut record) => {
                    repoint_moved_corpora(&mut record, &path);
                    seen.insert(record.id.clone());
                    out.push(record);
                }
                Err(error) => unreadable.push((path, format!("{error:#}"))),
            },
            Ok(None) => {}
            Err(error) => unreadable.push((session_dir, format!("{error:#}"))),
        }
    }
    out
}

fn find_moved_record(root: &Path, session_id: &str) -> Result<Option<PathBuf>> {
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > 12 {
            continue;
        }
        let mut entries: Vec<PathBuf> = fs::read_dir(&dir)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<_>>()?;
        entries.sort();
        for path in entries {
            if path.is_dir() {
                stack.push((path, depth + 1));
                continue;
            }
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let is_record = path.file_stem().is_some_and(|stem| stem == session_id)
                && path
                    .parent()
                    .and_then(|parent| parent.file_name())
                    .is_some_and(|name| name == "sessions");
            if is_record {
                return Ok(Some(path));
            }
        }
    }
    Ok(None)
}

/// a moved record's stored event/summary/pty paths name pre-move locations and [`read_record_file`] normalizes them to live locations that no longer exist. repoint at the relocated siblings when present; anything missing reads as an empty corpus, never a quarantine.
fn repoint_moved_corpora(record: &mut SessionRecord, record_path: &Path) {
    let Some(scope_dir) = record_path.parent().and_then(|parent| parent.parent()) else {
        return;
    };
    let logs_dir = scope_dir.join("logs");
    let summaries_dir = scope_dir.join("summaries");
    let events = logs_dir.join(format!("{}.events.jsonl", record.id));
    if events.is_file() {
        record.events_path = events;
    }
    let pty = logs_dir.join(format!("{}.pty.log", record.id));
    if pty.is_file() {
        record.pty_log_path = pty;
    }
    if summaries_dir
        .join(format!("{}.summaries.jsonl", record.id))
        .is_file()
    {
        record.summary_path = summaries_dir.join(format!("{}.md", record.id));
    }
}

fn list_records_matching(
    filter: ScopeFilter,
    include_record: impl Fn(&SessionRecord) -> bool,
) -> Result<Vec<SessionRecord>> {
    list_records_matching_with(filter, include_record, false)
}

fn list_records_matching_with(
    filter: ScopeFilter,
    include_record: impl Fn(&SessionRecord) -> bool,
    complete: bool,
) -> Result<Vec<SessionRecord>> {
    let mut out = Vec::new();
    let live_records =
        read_stored_live_record_entries(&filter, &include_record, complete, |_, _| {})?;

    let liveness = probe_record_liveness(&live_records, false);
    for ((record_path, record), live) in live_records.into_iter().zip(liveness) {
        // keep the record live while any producer or recovery path owns it: archiving a live
        // producer while its state ticker runs makes the ticker recreate the live file.
        if live
            || is_record_young(&record)
            || record_session_leader_is_live(&record)
            || session_wrapper_is_live(&record)
            || is_claimed_for_recovery(&record.id)
            || pending_reboot_recovery(&record)
            || is_record_live_fresh(&record)
        {
            out.push(record);
        } else {
            archive_unreachable_live_record(&record_path, &record);
        }
    }

    if filter.include_exited {
        let selected_scopes = (!filter.all_scopes)
            .then(|| {
                filter
                    .scope
                    .map(|scope| std::collections::HashSet::from([scope.to_string()]))
            })
            .flatten();
        if complete {
            let mut unreadable = Vec::new();
            let archived =
                read_archived_records_complete(selected_scopes.as_ref(), &mut unreadable)?;
            if !unreadable.is_empty() {
                let names = unreadable
                    .iter()
                    .take(3)
                    .map(|(path, _)| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                anyhow::bail!(
                    "incomplete session census: {} unreadable archived record(s), starting with {names}",
                    unreadable.len()
                );
            }
            out.extend(
                archived
                    .into_iter()
                    .filter(|record| record_matches(record, &filter) && include_record(record)),
            );
        } else {
            out.extend(
                read_archived_records(selected_scopes.as_ref())?
                    .into_iter()
                    .filter(|record| record_matches(record, &filter) && include_record(record)),
            );
        }
    }

    // the setup-shell PATH shim runs `tm _session claude`, which registers a bare ["claude"] wrapper worker and re-execs the instrumented child; both persist as worker records, so drop the wrapper here at the source of truth so no client sees a duplicate row.
    dedupe_claude_shim_wrappers(&mut out);
    out.sort_by_key(|record| record.started_at_ms);
    Ok(out)
}

/// parsed live records keyed by path and invalidated by mtime, size and inode: the daemon rescans the live directory several times a second and nearly every record is unchanged, so a stat replaces the read and parse.
static LIVE_RECORD_CACHE: LazyLock<Mutex<HashMap<PathBuf, (FileVersion, SessionRecord)>>> =
    LazyLock::new(Default::default);

fn read_live_record_cached(path: &Path) -> Result<(FileVersion, SessionRecord)> {
    if let Some(stamp) = file_version(path)?
        && let Some((cached, record)) = LIVE_RECORD_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(path)
        && *cached == stamp
    {
        return Ok((stamp, record.clone()));
    }
    let mut file = fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
    let stamp = metadata_version(&file.metadata()?);
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let record = decode_record_file(path, None, &bytes)?;
    LIVE_RECORD_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(path.to_path_buf(), (stamp, record.clone()));
    Ok((stamp, record))
}

fn read_stored_live_record_entries(
    filter: &ScopeFilter,
    include_record: &impl Fn(&SessionRecord) -> bool,
    complete: bool,
    mut record_read: impl FnMut(usize, Option<(&SessionRecord, FileVersion)>),
) -> Result<Vec<(PathBuf, SessionRecord)>> {
    let mut live_records = Vec::new();
    let live_dir = paths::sessions_dir()?;
    if if complete {
        live_dir.try_exists()?
    } else {
        live_dir.exists()
    } {
        let mut seen = HashSet::new();
        for entry in fs::read_dir(&live_dir)? {
            let entry = entry?;
            if entry.path().extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            seen.insert(entry.path());
            let result = read_live_record_cached(&entry.path());
            record_read(
                seen.len(),
                result.as_ref().ok().map(|(stamp, record)| (record, *stamp)),
            );
            let record = match result {
                Ok((_, record)) => record,
                Err(error) if complete && !matches!(entry.path().try_exists(), Ok(false)) => {
                    return Err(error.context("incomplete session census"));
                }
                Err(_) => continue,
            };
            if record_matches(&record, filter) && include_record(&record) {
                live_records.push((entry.path(), record));
            }
        }
        LIVE_RECORD_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|path, _| seen.contains(path));
    }
    Ok(live_records)
}

pub fn list_stored_live_records(filter: ScopeFilter) -> Result<Vec<SessionRecord>> {
    list_stored_live_records_with_progress(filter, |_| {})
}

pub(crate) fn count_live_agents() -> Result<u32> {
    count_matching_agents(|_| true)
}

pub(crate) fn count_live_local_agents(exclude: Option<&str>) -> Result<u32> {
    count_matching_agents(|record| {
        record.execution_target.is_none() && exclude != Some(record.id.as_str())
    })
}

fn count_matching_agents(include: impl Fn(&SessionRecord) -> bool) -> Result<u32> {
    let records = read_stored_live_record_entries(
        &ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        },
        &|record| {
            record.kind == SessionKind::Worker
                && record.harness != Harness::Shell
                && include(record)
        },
        true,
        |_, _| {},
    )?;
    let liveness = probe_record_liveness(&records, false);
    let mut live: Vec<_> = records
        .into_iter()
        .zip(liveness)
        .filter_map(|((_, record), alive)| {
            (is_mirror_record_live(&record)
                && (alive || is_record_young(&record) || record_session_leader_is_live(&record)))
            .then_some(record)
        })
        .collect();
    dedupe_claude_shim_wrappers(&mut live);
    Ok(u32::try_from(live.len()).unwrap_or(u32::MAX))
}

pub(crate) fn list_stored_live_records_with_progress(
    filter: ScopeFilter,
    mut record_read: impl FnMut(usize),
) -> Result<Vec<SessionRecord>> {
    list_observed_live_records(filter, |count, _| record_read(count))
}

pub(crate) fn list_observed_live_records(
    filter: ScopeFilter,
    record_read: impl FnMut(usize, Option<(&SessionRecord, FileVersion)>),
) -> Result<Vec<SessionRecord>> {
    let mut out = read_stored_live_record_entries(&filter, &|_| true, false, record_read)?
        .into_iter()
        .map(|(_, record)| record)
        .collect();
    dedupe_claude_shim_wrappers(&mut out);
    out.sort_by_key(|record| record.started_at_ms);
    Ok(out)
}

pub fn list_project_records(cwd: &Path, include_exited: bool) -> Result<Vec<SessionRecord>> {
    let project_root = crate::scope::project_root(cwd);
    let fallback_scope = crate::scope::project_name(cwd);
    let mut records = list_records_matching(
        ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        },
        |record| record_belongs_to_project(record, &project_root, fallback_scope.as_str()),
    )?;
    if include_exited {
        let scope_names = crate::scope::project_scope_names(cwd);
        records.extend(
            read_archived_records(Some(&scope_names))?
                .into_iter()
                .filter(|record| {
                    record_belongs_to_project(record, &project_root, fallback_scope.as_str())
                }),
        );
        dedupe_claude_shim_wrappers(&mut records);
        records.sort_by_key(|record| record.started_at_ms);
    }
    Ok(records)
}

fn read_archived_records(
    selected_scopes: Option<&std::collections::HashSet<String>>,
) -> Result<Vec<SessionRecord>> {
    read_archived_records_with(selected_scopes, None)
}

fn read_archived_records_complete(
    selected_scopes: Option<&std::collections::HashSet<String>>,
    unreadable: &mut Vec<(PathBuf, String)>,
) -> Result<Vec<SessionRecord>> {
    read_archived_records_with(selected_scopes, Some(unreadable))
}

fn read_archived_records_with(
    selected_scopes: Option<&std::collections::HashSet<String>>,
    mut unreadable: Option<&mut Vec<(PathBuf, String)>>,
) -> Result<Vec<SessionRecord>> {
    let mut records = Vec::new();
    let scopes_root = paths::scopes_dir()?;
    if !scopes_root.exists() {
        return Ok(records);
    }
    let scope_dirs: Vec<PathBuf> = match selected_scopes {
        Some(scopes) => scopes.iter().map(|scope| scopes_root.join(scope)).collect(),
        None if unreadable.is_some() => fs::read_dir(&scopes_root)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<_>>>()?,
        None => fs::read_dir(&scopes_root)?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect(),
    };
    for scope_dir in scope_dirs {
        let sessions_dir = scope_dir.join("sessions");
        if fs::metadata(&sessions_dir).is_err() {
            continue;
        }
        for entry in fs::read_dir(&sessions_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            match read_record_file(&path, None) {
                Ok(record) if record.kind == SessionKind::Summarizer => {}
                Ok(record) => records.push(record),
                Err(error) => {
                    if let Some(unreadable) = unreadable.as_deref_mut() {
                        unreadable.push((path, format!("{error:#}")));
                    }
                }
            }
        }
    }
    Ok(records)
}

pub fn record_belongs_to_project(
    record: &SessionRecord,
    project_root: &Path,
    fallback_scope: &str,
) -> bool {
    let cwd = Path::new(&record.cwd);
    if cwd.exists() {
        return crate::scope::project_root(cwd) == project_root;
    }
    record.scope == fallback_scope
}

fn probe_record_liveness(records: &[(PathBuf, SessionRecord)], fresh: bool) -> Vec<bool> {
    const PROBE_WORKERS: usize = 8;
    if records.is_empty() {
        return Vec::new();
    }
    let records_per_worker = records.len().div_ceil(PROBE_WORKERS);
    std::thread::scope(|scope| {
        records
            .chunks(records_per_worker)
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|(_, record)| {
                            if fresh {
                                is_record_live_fresh(record)
                            } else {
                                is_record_live(record)
                            }
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .flat_map(|probe| probe.join().unwrap_or_default())
            .collect()
    })
}

pub fn list_recent_exited_records(
    filter: ScopeFilter,
    limit: usize,
    cutoff_ms: Option<u64>,
) -> Result<Vec<SessionRecord>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let session_dirs = archive_session_dirs(&filter)?;
    read_recent_archived_records(session_dirs, limit, cutoff_ms, |record| {
        record_matches(record, &filter)
    })
}

pub(crate) fn list_recent_exited_records_complete(
    filter: ScopeFilter,
    cutoff_ms: Option<u64>,
) -> Result<Vec<SessionRecord>> {
    let session_dirs = archive_session_dirs(&filter)?;
    let mut archives = Vec::new();
    visit_recent_archive_paths(session_dirs, cutoff_ms, true, |archive| {
        archives.push(archive.clone());
        Ok(true)
    })?;
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(8);
    let mut records = std::thread::scope(|scope| {
        let readers = archives
            .chunks(archives.len().div_ceil(workers).max(1))
            .map(|archives| {
                let filter = &filter;
                scope.spawn(move || {
                    let mut records = Vec::new();
                    for archive in archives {
                        let Some(record) = read_recent_archive(archive, cutoff_ms, true)? else {
                            continue;
                        };
                        if record_matches(&record, filter) {
                            records.push(record);
                        }
                    }
                    Ok::<_, anyhow::Error>(records)
                })
            })
            .collect::<Vec<_>>();
        let mut records = Vec::new();
        for reader in readers {
            records.extend(reader.join().expect("archive reader panicked")?);
        }
        Ok::<_, anyhow::Error>(records)
    })?;
    dedupe_claude_shim_wrappers(&mut records);
    Ok(records)
}

/// read the newest ended sessions for the project containing `cwd` without parsing the whole archive: the archive file is written at exit, so its mtime is the cheap ordering/cutoff index; selected records are still checked against the canonical project root.
pub fn list_recent_project_exited_records(
    cwd: &Path,
    limit: usize,
    cutoff_ms: Option<u64>,
    include_record: impl Fn(&SessionRecord) -> bool,
) -> Result<Vec<SessionRecord>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let scopes_root = paths::scopes_dir()?;
    if !scopes_root.exists() {
        return Ok(Vec::new());
    }
    let project_root = crate::scope::project_root(cwd);
    let fallback_scope = crate::scope::project_name(cwd);
    let session_dirs = crate::scope::project_scope_names(cwd)
        .into_iter()
        .map(|scope| scopes_root.join(scope).join("sessions"))
        .collect();
    read_recent_archived_records(session_dirs, limit, cutoff_ms, |record| {
        record_belongs_to_project(record, &project_root, &fallback_scope) && include_record(record)
    })
}

fn read_recent_archived_records(
    session_dirs: SessionDirs,
    limit: usize,
    cutoff_ms: Option<u64>,
    include_record: impl Fn(&SessionRecord) -> bool,
) -> Result<Vec<SessionRecord>> {
    let mut out = Vec::new();
    visit_recent_archived_records(session_dirs, cutoff_ms, false, |record| {
        if include_record(&record) {
            out.push(record);
        }
        out.len() < limit
    })?;
    dedupe_claude_shim_wrappers(&mut out);
    out.sort_by_key(|record| {
        std::cmp::Reverse(record.exited_at_ms.unwrap_or(record.last_state_change_ms))
    });
    Ok(out)
}

/// visit every ended session in `filter`, newest first by archive mtime, parsing each only when reached. `visit` returns false to stop, so a caller with a time budget (search) spends it on the newest sessions.
pub fn visit_exited_records(
    filter: ScopeFilter,
    cutoff_ms: Option<u64>,
    mut visit: impl FnMut(SessionRecord) -> bool,
) -> Result<()> {
    let session_dirs = archive_session_dirs(&filter)?;
    visit_recent_archived_records(session_dirs, cutoff_ms, false, |record| {
        !record_matches(&record, &filter) || visit(record)
    })
}

type SessionDirs = Arc<[PathBuf]>;

fn archive_session_dirs(filter: &ScopeFilter) -> Result<SessionDirs> {
    static LISTING: Mutex<Option<(PathBuf, SystemTime, SessionDirs)>> = Mutex::new(None);
    let scopes_root = paths::scopes_dir()?;
    let root = match fs::metadata(&scopes_root) {
        Ok(root) => root,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Arc::default()),
        Err(error) => return Err(error.into()),
    };
    if let (false, Some(scope)) = (filter.all_scopes, filter.scope) {
        return Ok(Arc::from([scopes_root.join(scope).join("sessions")]));
    }
    let stamp = root.modified().ok();
    if let Some(stamp) = stamp
        && let Some((_, _, dirs)) = LISTING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .filter(|(listed, seen, _)| *listed == scopes_root && *seen == stamp)
    {
        return Ok(dirs.clone());
    }
    let mut dirs = Vec::new();
    for entry in fs::read_dir(&scopes_root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            dirs.push(entry.path().join("sessions"));
        }
    }
    let dirs = SessionDirs::from(dirs);
    if let Some(stamp) = stamp {
        *LISTING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some((scopes_root, stamp, dirs.clone()));
    }
    Ok(dirs)
}

fn visit_recent_archived_records(
    session_dirs: SessionDirs,
    cutoff_ms: Option<u64>,
    complete: bool,
    mut visit: impl FnMut(SessionRecord) -> bool,
) -> Result<()> {
    visit_recent_archive_paths(session_dirs, cutoff_ms, complete, |archive| {
        Ok(match read_recent_archive(archive, cutoff_ms, complete)? {
            Some(record) => visit(record),
            None => true,
        })
    })
}

fn read_recent_archive(
    archive: &ArchiveEntry,
    cutoff_ms: Option<u64>,
    complete: bool,
) -> Result<Option<SessionRecord>> {
    let version = complete.then_some((archive.ino, archive.modified_ms));
    let record = match read_record_file_memo(&archive.path, None, version) {
        Ok(record) => record,
        Err(error)
            if complete
                && error
                    .downcast_ref::<std::io::Error>()
                    .map(std::io::Error::kind)
                    != Some(std::io::ErrorKind::NotFound) =>
        {
            return Err(error);
        }
        Err(_) => return Ok(None),
    };
    Ok((!cutoff_ms.is_some_and(|cutoff| {
        record
            .exited_at_ms
            .unwrap_or(record.last_state_change_ms.max(record.started_at_ms))
            < cutoff
    }))
    .then_some(record))
}

fn visit_recent_archive_paths(
    session_dirs: SessionDirs,
    cutoff_ms: Option<u64>,
    complete: bool,
    mut visit: impl FnMut(&ArchiveEntry) -> Result<bool>,
) -> Result<()> {
    // every archive enters by rename and leaves by remove (see `write_record_at`), both stamping the directory, so a sessions directory's mtime bounds every archive inside it. a directory older than the cutoff is never opened and the rest open newest first only while one could hold the next newest archive; otherwise `tm list` stats every archive ever written (100,000+). unknown mtimes sort first so a metadata failure cannot hide a matching record.
    let mut dirs = sessions_dir_stamps(&session_dirs, cutoff_ms, complete)?;
    dirs.sort_by_key(|(directory_ms, _, _)| std::cmp::Reverse(*directory_ms));
    let mut dirs = dirs.into_iter().peekable();
    let mut listings: Vec<ArchiveListing> = Vec::new();
    let mut cursors: std::collections::BinaryHeap<(u64, usize, usize)> =
        std::collections::BinaryHeap::new();
    loop {
        while let Some((_, stamp, sessions_dir)) = dirs.next_if(|(directory_ms, _, _)| {
            cursors
                .peek()
                .is_none_or(|(newest_ms, _, _)| directory_ms >= newest_ms)
        }) {
            let stamp = if complete {
                fs::metadata(sessions_dir)
                    .and_then(|meta| meta.modified())
                    .ok()
            } else {
                stamp
            };
            let listing = archive_listing(sessions_dir, stamp, complete)?;
            if let Some(archive) = listing.first() {
                cursors.push((archive.modified_ms, listings.len(), 0));
            }
            listings.push(listing);
        }
        let Some((modified_ms, listing, position)) = cursors.pop() else {
            break;
        };
        if cutoff_ms.is_some_and(|cutoff| modified_ms < cutoff) {
            continue;
        }
        if let Some(next) = listings[listing].get(position + 1) {
            cursors.push((next.modified_ms, listing, position + 1));
        }
        if !visit(&listings[listing][position])? {
            break;
        }
    }
    Ok(())
}

const ARCHIVE_STAMP_REUSE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy)]
struct ArchiveStamp {
    root: (u64, SystemTime),
    journal: (u64, u64),
    scanned_at: Instant,
}

impl ArchiveStamp {
    fn read(scopes_root: &Path, journal_path: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        let journal = fs::metadata(journal_path).ok()?;
        let root = fs::metadata(scopes_root).ok()?;
        Some(Self {
            root: (root.ino(), root.modified().ok()?),
            journal: (journal.ino(), journal.len()),
            scanned_at: Instant::now(),
        })
    }

    fn advance(self, next: Self, journal_path: &Path) -> Option<(Self, JournaledArchives)> {
        let (ino, offset) = self.journal;
        let (next_ino, len) = next.journal;
        if self.root != next.root
            || ino != next_ino
            || len < offset
            || self.scanned_at.elapsed() >= ARCHIVE_STAMP_REUSE
        {
            return None;
        }
        let (records, end) = if offset == len {
            (HashMap::new(), offset)
        } else {
            journaled_archives_since(journal_path, ino, offset)?
        };
        Some((
            Self {
                journal: (ino, end),
                ..self
            },
            records,
        ))
    }
}

#[derive(Default)]
struct DirStamps {
    archive: Option<ArchiveStamp>,
    epoch: u64,
    stamps: HashMap<PathBuf, Option<Option<SystemTime>>>,
}

static ARCHIVE_JOURNAL_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// each scope's sessions directory and its mtime. an archive landing in one journals its scope and a new scope moves the scopes root, so only the scopes journaled since the last pass are statted again; one stat per scope (7,000+) was most of every session-list request.
fn sessions_dir_stamps(
    session_dirs: &[PathBuf],
    cutoff_ms: Option<u64>,
    complete: bool,
) -> Result<Vec<(u64, Option<SystemTime>, &Path)>> {
    static MEMO: LazyLock<Mutex<DirStamps>> = LazyLock::new(Default::default);
    let journal_path = archive_journal_path()?;
    let scopes_root = paths::scopes_dir()?;
    let mut memo = MEMO.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let observed = ArchiveStamp::read(&scopes_root, &journal_path);
    if let Some((previous, (advanced, records))) = memo
        .archive
        .zip(observed)
        .and_then(|(previous, next)| Some((previous, previous.advance(next, &journal_path)?)))
    {
        let prev_cursor = (memo.epoch, previous.journal.0, previous.journal.1);
        let next_cursor = (memo.epoch, advanced.journal.0, advanced.journal.1);
        for (scope, ids) in records {
            let sessions_dir = scopes_root.join(scope).join("sessions");
            memo.stamps.remove(&sessions_dir);
            if complete {
                clear_archive_listing_journal_cursor(&sessions_dir);
            } else {
                patch_cached_archive_listing(
                    &sessions_dir,
                    &ids,
                    &journal_path,
                    prev_cursor,
                    next_cursor,
                );
            }
        }
        memo.archive = Some(advanced);
    } else {
        memo.stamps.clear();
        memo.archive = observed;
        memo.epoch = ARCHIVE_JOURNAL_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Release) + 1;
    }
    let mut stamps = Vec::new();
    for sessions_dir in session_dirs {
        let stamp = match memo.stamps.get(sessions_dir) {
            Some(stamp) => *stamp,
            None => match fs::metadata(sessions_dir) {
                Ok(metadata) if metadata.is_dir() => {
                    let stamp = Some(metadata.modified().ok());
                    memo.stamps.insert(sessions_dir.clone(), stamp);
                    stamp
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    memo.stamps.insert(sessions_dir.clone(), None);
                    None
                }
                Ok(_) if complete => anyhow::bail!("{} is not a directory", sessions_dir.display()),
                Err(error) if complete => return Err(error.into()),
                _ => None,
            },
        };
        if let Some(stamp) = stamp {
            let directory_ms = stamp.and_then(system_time_ms).unwrap_or(u64::MAX);
            if cutoff_ms.is_none_or(|cutoff| directory_ms >= cutoff) {
                stamps.push((directory_ms, stamp, sessions_dir.as_path()));
            }
        }
    }
    Ok(stamps)
}

type JournaledArchives = HashMap<String, HashSet<String>>;

fn journaled_archives_since(
    path: &Path,
    ino: u64,
    offset: u64,
) -> Option<(JournaledArchives, u64)> {
    use std::os::unix::fs::MetadataExt;
    let mut file = fs::File::open(path).ok()?;
    let opened = file.metadata().ok()?;
    if opened.ino() != ino || opened.len() < offset {
        return None;
    }
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    let complete = tail
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |at| at + 1);
    let mut records = JournaledArchives::new();
    let mut unscoped = HashSet::new();
    for line in tail[..complete].split(|byte| *byte == b'\n') {
        let line = String::from_utf8_lossy(line);
        match line.split_once('\t') {
            Some((id, scope)) => {
                paths::validate_scope(scope).ok()?;
                paths::validate_session_id(id).ok()?;
                unscoped.remove(id);
                records
                    .entry(scope.to_string())
                    .or_default()
                    .insert(id.to_string());
            }
            None if !line.is_empty() => {
                unscoped.insert(line.into_owned());
            }
            None => {}
        }
    }
    unscoped
        .is_empty()
        .then_some((records, offset + complete as u64))
}

#[derive(Clone)]
struct ArchiveEntry {
    path: Arc<Path>,
    modified_ms: u64,
    ino: u64,
}

type ArchiveListing = Arc<Vec<ArchiveEntry>>;
type ArchiveJournalCursor = (u64, u64, u64);

struct CachedArchiveListing {
    stamp: SystemTime,
    listing: ArchiveListing,
    by_name: HashMap<OsString, (ArchiveEntry, u64)>,
    generation: u64,
    /// `(epoch, ino, offset)` captured before the last real `read_dir` and advanced only
    /// across contiguous journal deltas; `None` once baseline certainty is lost.
    journal_cursor: Option<ArchiveJournalCursor>,
    verified_at: Instant,
    patched: bool,
}

type ArchiveDirCache = Arc<Mutex<Option<CachedArchiveListing>>>;

static ARCHIVE_LISTINGS: LazyLock<Mutex<HashMap<PathBuf, ArchiveDirCache>>> =
    LazyLock::new(Default::default);

fn read_archive_journal_cursor(journal_path: &Path) -> Option<ArchiveJournalCursor> {
    use std::os::unix::fs::MetadataExt;
    let epoch = ARCHIVE_JOURNAL_EPOCH.load(std::sync::atomic::Ordering::Acquire);
    let meta = fs::metadata(journal_path).ok()?;
    Some((epoch, meta.ino(), meta.len()))
}

fn clear_archive_listing_journal_cursor(sessions_dir: &Path) {
    let dir = {
        let listings = ARCHIVE_LISTINGS
            .lock()
            .expect("archive listing cache poisoned");
        listings.get(sessions_dir).cloned()
    };
    if let Some(dir) = dir
        && let Some(entry) = dir
            .lock()
            .expect("archive directory cache poisoned")
            .as_mut()
    {
        entry.journal_cursor = None;
    }
}

fn merge_sorted_archive_entries(
    existing: &[ArchiveEntry],
    mut additions: Vec<ArchiveEntry>,
    keep: impl Fn(&ArchiveEntry) -> bool,
) -> Vec<ArchiveEntry> {
    additions.sort_by(|a, b| (b.modified_ms, &b.path).cmp(&(a.modified_ms, &a.path)));
    let mut updated = Vec::with_capacity(existing.len() + additions.len());
    let mut add_iter = additions.into_iter().peekable();
    for entry in existing {
        if !keep(entry) {
            continue;
        }
        while let Some(next_add) = add_iter.peek() {
            if (next_add.modified_ms, next_add.path.as_ref())
                > (entry.modified_ms, entry.path.as_ref())
            {
                updated.push(add_iter.next().expect("peeked addition"));
            } else {
                break;
            }
        }
        updated.push(entry.clone());
    }
    updated.extend(add_iter);
    updated
}

/// applies contiguous journaled archive additions and removals onto a verified non-complete
/// listing so high-churn scopes avoid repeated full directory reads. refuses to patch when
/// the cached listing's journal baseline is uncertain or past `ARCHIVE_STAMP_REUSE`; complete
/// reads never trust patched listings and reconcile via a real `read_dir`.
fn patch_cached_archive_listing(
    sessions_dir: &Path,
    ids: &HashSet<String>,
    journal_path: &Path,
    prev_cursor: ArchiveJournalCursor,
    next_cursor: ArchiveJournalCursor,
) {
    use std::os::unix::fs::MetadataExt;
    if ids.is_empty() {
        return;
    }
    let dir = {
        let listings = ARCHIVE_LISTINGS
            .lock()
            .expect("archive listing cache poisoned");
        listings.get(sessions_dir).cloned()
    };
    let Some(dir) = dir else {
        return;
    };
    let mut cached = dir.lock().expect("archive directory cache poisoned");
    let Some(entry) = cached.as_mut() else {
        return;
    };
    if entry.journal_cursor != Some(prev_cursor)
        || entry.verified_at.elapsed() >= ARCHIVE_STAMP_REUSE
    {
        entry.journal_cursor = None;
        return;
    }
    let Some(dir_stamp) = fs::metadata(sessions_dir)
        .ok()
        .filter(|meta| meta.is_dir())
        .and_then(|meta| meta.modified().ok())
    else {
        entry.journal_cursor = None;
        return;
    };
    let touched_names: HashSet<OsString> = ids
        .iter()
        .map(|id| OsString::from(format!("{id}.json")))
        .collect();
    let mut additions = Vec::with_capacity(touched_names.len());
    for name in &touched_names {
        let path = sessions_dir.join(name);
        match fs::metadata(&path) {
            Ok(meta) => {
                let Some(modified_ms) = meta.modified().ok().and_then(system_time_ms) else {
                    entry.journal_cursor = None;
                    return;
                };
                additions.push(ArchiveEntry {
                    path: path.into(),
                    modified_ms,
                    ino: meta.ino(),
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                entry.journal_cursor = None;
                return;
            }
        }
    }
    let dir_still_matches = fs::metadata(sessions_dir)
        .ok()
        .filter(|meta| meta.is_dir())
        .and_then(|meta| meta.modified().ok())
        == Some(dir_stamp);
    let journal_still_matches = fs::metadata(journal_path)
        .ok()
        .is_some_and(|meta| (meta.ino(), meta.len()) == (next_cursor.1, next_cursor.2));
    if !dir_still_matches || !journal_still_matches {
        entry.journal_cursor = None;
        return;
    }
    for name in &touched_names {
        entry.by_name.remove(name);
    }
    let generation = entry.generation;
    for added in &additions {
        if let Some(name) = added.path.file_name() {
            entry
                .by_name
                .insert(name.to_os_string(), (added.clone(), generation));
        }
    }
    let updated = merge_sorted_archive_entries(&entry.listing, additions, |item| {
        !item
            .path
            .file_name()
            .is_some_and(|name| touched_names.contains(name))
    });
    entry.stamp = dir_stamp;
    entry.listing = Arc::new(updated);
    entry.journal_cursor = Some(next_cursor);
    entry.patched = true;
}

fn archive_listing(
    sessions_dir: &Path,
    stamp: Option<SystemTime>,
    complete: bool,
) -> Result<ArchiveListing> {
    let dir = {
        let mut listings = ARCHIVE_LISTINGS
            .lock()
            .expect("archive listing cache poisoned");
        if let Some(dir) = listings.get(sessions_dir) {
            dir.clone()
        } else {
            let dir = ArchiveDirCache::default();
            listings.insert(sessions_dir.to_path_buf(), dir.clone());
            dir
        }
    };
    let mut cached = dir.lock().expect("archive directory cache poisoned");
    let current_epoch = ARCHIVE_JOURNAL_EPOCH.load(std::sync::atomic::Ordering::Acquire);
    if let Some(stamp) = stamp
        && let Some(entry) = cached.as_ref()
        && entry.stamp == stamp
        && (!entry.patched
            || (!complete
                && entry.verified_at.elapsed() < ARCHIVE_STAMP_REUSE
                && entry
                    .journal_cursor
                    .is_some_and(|(epoch, _, _)| epoch == current_epoch)))
    {
        return Ok(entry.listing.clone());
    }
    let journal_before = archive_journal_path()
        .ok()
        .and_then(|path| read_archive_journal_cursor(&path));
    use std::os::unix::fs::{DirEntryExt, MetadataExt};
    let mut statted = 0usize;
    let mut additions = Vec::new();
    let prev_cached = cached.take();
    let (mut by_name, prev_listing, next_gen) = if let Some(entry) = prev_cached {
        let next_gen = entry.generation.wrapping_add(1);
        (entry.by_name, entry.listing, next_gen)
    } else {
        let mut saved = read_saved_archive_listing(sessions_dir);
        saved.sort_by(|a, b| (b.modified_ms, &b.path).cmp(&(a.modified_ms, &a.path)));
        let mut map = HashMap::with_capacity(saved.len());
        for archive in &saved {
            if let Some(name) = archive.path.file_name() {
                map.insert(name.to_os_string(), (archive.clone(), 0u64));
            }
        }
        (map, Arc::new(saved), 1u64)
    };
    let mut unchanged = 0usize;
    for entry in fs::read_dir(sessions_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if Path::new(&name).extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let ino = entry.ino();
        if let Some((archive, seen_gen)) = by_name.get_mut(&name)
            && archive.ino == ino
        {
            *seen_gen = next_gen;
            unchanged += 1;
            continue;
        }
        let path = sessions_dir.join(name);
        statted += 1;
        let (modified_ms, ino) = fs::metadata(&path)
            .ok()
            .and_then(|meta| Some((system_time_ms(meta.modified().ok()?)?, meta.ino())))
            .unwrap_or((u64::MAX, ino));
        additions.push(ArchiveEntry {
            path: path.into(),
            modified_ms,
            ino,
        });
    }
    let removed_any = unchanged != prev_listing.len() || by_name.len() != prev_listing.len();
    if removed_any {
        by_name.retain(|_, (_, seen_gen)| *seen_gen == next_gen);
    }
    for added in &additions {
        if let Some(name) = added.path.file_name() {
            by_name.insert(name.to_os_string(), (added.clone(), next_gen));
        }
    }
    let listing = if !removed_any && additions.is_empty() {
        prev_listing
    } else {
        let merged = merge_sorted_archive_entries(&prev_listing, additions, |item| {
            !removed_any
                || item.path.file_name().is_some_and(|name| {
                    by_name.get(name).is_some_and(|(kept, seen_gen)| {
                        *seen_gen == next_gen && kept.ino == item.ino
                    })
                })
        });
        if statted >= SAVED_LISTING_RESTATS
            && let Err(error) = save_archive_listing(sessions_dir, &merged)
        {
            tracing::debug!(dir = %sessions_dir.display(), "archive listing not saved: {error:#}");
        }
        Arc::new(merged)
    };
    if let Some(stamp) = stamp {
        *cached = Some(CachedArchiveListing {
            stamp,
            listing: listing.clone(),
            by_name,
            generation: next_gen,
            journal_cursor: journal_before,
            verified_at: Instant::now(),
            patched: false,
        });
    }
    Ok(listing)
}

/// a cold process has no listing in memory, so `tm list` statted every archive in each recent sessions directory (100,000+, twenty to fifty seconds under load). a listing that cost this many stats is saved for the next process, which re-stats only archives whose inode it has not seen.
const SAVED_LISTING_RESTATS: usize = 512;

fn saved_archive_listing_path(sessions_dir: &Path) -> Result<PathBuf> {
    let scope = sessions_dir
        .parent()
        .and_then(Path::file_name)
        .context("sessions directory has no scope")?;
    let mut name = scope.to_os_string();
    name.push(".tsv");
    Ok(paths::state_dir()?
        .join("cache")
        .join("archive-listings")
        .join(name))
}

fn read_saved_archive_listing(sessions_dir: &Path) -> Vec<ArchiveEntry> {
    let Ok(text) =
        saved_archive_listing_path(sessions_dir).and_then(|path| Ok(fs::read_to_string(path)?))
    else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            let ino = fields.next()?.parse().ok()?;
            let modified_ms = fields.next()?.parse().ok()?;
            let name = Path::new(fields.next()?);
            if name.file_name()? != name.as_os_str() {
                return None;
            }
            Some(ArchiveEntry {
                path: sessions_dir.join(name).into(),
                modified_ms,
                ino,
            })
        })
        .collect()
}

fn save_archive_listing(sessions_dir: &Path, listing: &[ArchiveEntry]) -> Result<()> {
    let path = saved_archive_listing_path(sessions_dir)?;
    let parent = path
        .parent()
        .context("archive listing path has no parent")?;
    fs::create_dir_all(parent)?;
    let mut text = String::with_capacity(listing.len() * 40);
    for ArchiveEntry {
        path,
        modified_ms,
        ino,
    } in listing
    {
        if *modified_ms == u64::MAX {
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        text.push_str(&format!("{ino}\t{modified_ms}\t{name}\n"));
    }
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    staged.write_all(text.as_bytes())?;
    staged.persist(&path)?;
    Ok(())
}

fn system_time_ms(time: SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_millis() as u64)
}

fn hook_settings_parent_id(command: &[String]) -> Option<String> {
    let idx = command.iter().position(|arg| arg == "--settings")?;
    let path = command.get(idx + 1)?;
    let file = std::path::Path::new(path).file_name()?.to_str()?;
    file.strip_suffix(".claude-hooks.json").map(str::to_string)
}

fn shadowed_wrapper_ids(records: &[SessionRecord]) -> std::collections::HashSet<String> {
    records
        .iter()
        .filter_map(|record| hook_settings_parent_id(&record.command))
        .collect()
}

/// true when another live record's hooks `--settings` names this record's id: it is the PATH-shim wrapper row duplicating its instrumented child and stays out of live WS feeds as it does out of `list`.
pub fn is_shadowed_claude_shim_wrapper(record: &SessionRecord) -> bool {
    let Ok(records) = list_records(ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    }) else {
        return false;
    };
    shadowed_wrapper_ids(&records).contains(&record.id)
}

/// drop the bare PATH-shim wrapper records that duplicate their instrumented child, only when that child exists. deliberately no heuristic for "orphan" wrappers: a real claude session awaiting its first prompt looks exactly like one, and hiding it made the daemon reap newborn sessions.
fn dedupe_claude_shim_wrappers(records: &mut Vec<SessionRecord>) {
    let shadowed = shadowed_wrapper_ids(records);
    records.retain(|record| !shadowed.contains(&record.id));
}

/// did this session do work, not just receive a prompt: the agent responded, called a tool, changed a file or completed a turn. stricter than [`record_has_substantive_activity`] (which gates shim-wrapper dedup); keep them separate so tightening the `resume` bar cannot shift that behavior.
pub fn record_did_meaningful_work(record: &SessionRecord) -> bool {
    use std::io::BufRead;
    let Ok(file) = fs::File::open(&record.events_path) else {
        return false;
    };
    for line in std::io::BufReader::new(file).lines().map_while(Result::ok) {
        let line = line.trim();
        if !(line.contains("assistant_message")
            || line.contains("file_change")
            || line.contains("session_diff")
            || line.contains("tool_call")
            || line.contains("turn_end"))
        {
            continue;
        }
        if let Ok(event) = serde_json::from_str::<Event>(line)
            && matches!(
                event,
                Event::Activity {
                    activity: Activity::AssistantMessage { .. }
                        | Activity::FileChange { .. }
                        | Activity::SessionDiff { .. }
                        | Activity::ToolCall { .. },
                    ..
                } | Event::TurnEnd { .. }
            )
        {
            return true;
        }
    }
    false
}

fn record_matches(record: &SessionRecord, filter: &ScopeFilter) -> bool {
    if filter.all_scopes {
        return true;
    }
    if let Some(scope) = filter.scope {
        return record.scope == scope;
    }
    true
}

/// read durable records for id/slug lookup without probing every live control socket: probing the whole machine made `attach ab-<short-id>` wait behind a 500 ms timeout per unrelated session.
fn lookup_records() -> Result<Vec<SessionRecord>> {
    let mut records = live_dir_records()?;
    let live_ids: HashSet<String> = records.iter().map(|record| record.id.clone()).collect();
    let scopes_root = paths::scopes_dir()?;
    if scopes_root.exists() {
        for scope in fs::read_dir(&scopes_root)? {
            let sessions = scope?.path().join("sessions");
            if !sessions.exists() {
                continue;
            }
            for entry in fs::read_dir(sessions)? {
                let entry = entry?;
                if entry.path().extension().is_none_or(|ext| ext != "json") {
                    continue;
                }
                let Ok(record) = read_record_file(&entry.path(), None) else {
                    continue;
                };
                if !live_ids.contains(&record.id) {
                    records.push(record);
                }
            }
        }
    }
    Ok(records)
}

fn live_dir_records() -> Result<Vec<SessionRecord>> {
    let mut records = Vec::new();
    let live_dir = paths::sessions_dir()?;
    if live_dir.exists() {
        for entry in fs::read_dir(&live_dir)? {
            let entry = entry?;
            if entry.path().extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let Ok((_, record)) = read_live_record_cached(&entry.path()) else {
                continue;
            };
            records.push(record);
        }
    }
    Ok(records)
}

pub fn is_record_live(record: &SessionRecord) -> bool {
    control_socket_is_live(&record.socket_path, CONTROL_SOCKET_LIVENESS_CACHE_TTL)
}

/// liveness for a projection the 30s repair pass reconciles on its own clock. a live answer stays good for that interval so a 2s loop does not probe every control socket (and wake every wrapper) each tick; a dead answer expires as fast as any other.
pub fn is_record_live_settled(record: &SessionRecord) -> bool {
    control_socket_is_live(&record.socket_path, SETTLED_LIVE_ANSWER_MAX_AGE)
}

/// the ended session that holds `slug` because a person stopped it, when `requester` may not undo that stop. only a person brings it back: an agent or machinery relaunching the name or adopting the stopped id is refused.
pub fn person_stop_holding(
    requester: &crate::events::ActionActor,
    slug: &str,
) -> Option<SessionRecord> {
    if requester.speaks_for_a_person() {
        return None;
    }
    let resolved = crate::names::resolve_slug(slug).ok().flatten()?;
    if resolved.historical {
        return None;
    }
    let record = load_record(&resolved.session_id).ok()?;
    if is_record_live(&record) {
        return None;
    }
    let person_stop = crate::events::read_stop_attribution(&record.events_path)
        .ok()
        .flatten()
        .is_some_and(|termination| termination.is_person_stop());
    // a session that finished its own work and was then closed was cleaned up, not halted: its name stays free for the next launch.
    let finished_itself = crate::events::read_cause_history(&record.events_path)
        .ok()
        .flatten()
        .is_some_and(|history| {
            history.recent.iter().any(|entry| {
                entry.action == crate::events::SessionActionKind::Finish
                    && matches!(&entry.actor, crate::events::ActionActor::Principal { actor_kind: crate::authorization::ActorKind::AgentSession, id, .. } if *id == record.id)
            })
        });
    (person_stop && !finished_itself).then_some(record)
}

/// liveness for a federated mirror record, from owner-reported state instead of the control socket. `is_record_live` probes `record.socket_path` on this machine, which a mirror's peer path never satisfies, so every mirror would read dead. the owner reports liveness through its frames (SessionStart and State rows; SessionExit or a coordinator retire stamping `state=Exited` with `exited_at_ms`). only for mirrors: a local socket probe stays authoritative because it catches crashed wrappers with stale state.
pub fn is_mirror_record_live(record: &SessionRecord) -> bool {
    !matches!(record.state, State::Exited) && record.exited_at_ms.is_none()
}

#[cfg(unix)]
pub(crate) fn is_record_live_fresh(record: &SessionRecord) -> bool {
    probe_control_socket(&record.socket_path)
}

#[cfg(not(unix))]
pub(crate) fn is_record_live_fresh(record: &SessionRecord) -> bool {
    record.socket_path.exists()
}

const CONTROL_SOCKET_LIVENESS_CACHE_TTL: Duration = Duration::from_millis(250);
const SETTLED_LIVE_ANSWER_MAX_AGE: Duration = Duration::from_secs(30);

struct CachedControlSocketLiveness {
    live: bool,
    probed_at: Instant,
    active: Weak<()>,
}

struct ControlSocketLivenessCache {
    entries: HashMap<PathBuf, CachedControlSocketLiveness>,
    pruned_at: Instant,
}

fn control_socket_liveness_cache() -> &'static Mutex<ControlSocketLivenessCache> {
    static CACHE: OnceLock<Mutex<ControlSocketLivenessCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(ControlSocketLivenessCache {
            entries: HashMap::new(),
            pruned_at: Instant::now(),
        })
    })
}

#[cfg(unix)]
fn control_socket_liveness_locks() -> &'static Mutex<HashMap<PathBuf, Weak<Mutex<()>>>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(unix)]
fn cached_control_socket_liveness(
    path: &Path,
    acquire: bool,
    live_max_age: Duration,
) -> Option<(bool, Arc<()>)> {
    let now = Instant::now();
    let mut cache = control_socket_liveness_cache()
        .lock()
        .expect("control socket liveness cache");
    let entry = cache.entries.get_mut(path).filter(|entry| {
        let max_age = if entry.live {
            live_max_age
        } else {
            CONTROL_SOCKET_LIVENESS_CACHE_TTL
        };
        now.duration_since(entry.probed_at) < max_age || entry.active.strong_count() > 0
    })?;
    let active = if acquire && entry.live {
        entry.active.upgrade().unwrap_or_else(|| {
            let active = Arc::new(());
            entry.active = Arc::downgrade(&active);
            active
        })
    } else {
        Arc::new(())
    };
    Some((entry.live, active))
}

#[cfg(unix)]
fn control_socket_liveness(path: &Path, acquire: bool, live_max_age: Duration) -> (bool, Arc<()>) {
    if live_max_age <= CONTROL_SOCKET_LIVENESS_CACHE_TTL
        && let Some(cached) = cached_control_socket_liveness(path, acquire, live_max_age)
    {
        return cached;
    }
    let path_lock = {
        let mut locks = control_socket_liveness_locks()
            .lock()
            .expect("control socket liveness locks");
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(path).and_then(Weak::upgrade) {
            lock
        } else {
            let lock = Arc::new(Mutex::new(()));
            locks.insert(path.to_path_buf(), Arc::downgrade(&lock));
            lock
        }
    };
    let _path_guard = path_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    if let Some(cached) = cached_control_socket_liveness(path, acquire, live_max_age) {
        return cached;
    }

    let live = probe_control_socket(path);
    let active = Arc::new(());
    let mut cache = control_socket_liveness_cache()
        .lock()
        .expect("control socket liveness cache");
    let now = Instant::now();
    if now.duration_since(cache.pruned_at) >= CONTROL_SOCKET_LIVENESS_CACHE_TTL {
        cache.entries.retain(|_, entry| {
            now.duration_since(entry.probed_at) < SETTLED_LIVE_ANSWER_MAX_AGE
                || entry.active.strong_count() > 0
        });
        cache.pruned_at = now;
    }
    cache.entries.insert(
        path.to_path_buf(),
        CachedControlSocketLiveness {
            live,
            probed_at: Instant::now(),
            active: if acquire && live {
                Arc::downgrade(&active)
            } else {
                Weak::new()
            },
        },
    );
    (live, active)
}

#[cfg(unix)]
fn control_socket_is_live(path: &Path, live_max_age: Duration) -> bool {
    control_socket_liveness(path, false, live_max_age).0
}

#[cfg(unix)]
fn acquire_control_socket_liveness(path: &Path) -> (bool, Arc<()>) {
    control_socket_liveness(path, true, CONTROL_SOCKET_LIVENESS_CACHE_TTL)
}

#[cfg(unix)]
fn probe_control_socket(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    // retry a failed request once before caching a miss for 250ms. a stale socket file refuses immediately, so retry without sleeping (list probes many records); once connected, a dropped request can settle after a short delay. missing files and read timeouts already have firm answers.
    match probe_control_socket_once(path) {
        ControlProbeResult::Live => true,
        ControlProbeResult::Gone => false,
        ControlProbeResult::RetryImmediately => {
            matches!(probe_control_socket_once(path), ControlProbeResult::Live)
        }
        ControlProbeResult::RetryAfterDelay => {
            std::thread::sleep(PROBE_RETRY_DELAY);
            matches!(probe_control_socket_once(path), ControlProbeResult::Live)
        }
    }
}

#[cfg(unix)]
const PROBE_RETRY_DELAY: Duration = Duration::from_millis(50);

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
enum ControlProbeResult {
    Live,
    Gone,
    RetryImmediately,
    RetryAfterDelay,
}

#[cfg(unix)]
fn probe_control_socket_once(path: &Path) -> ControlProbeResult {
    let mut stream = match std::os::unix::net::UnixStream::connect(path) {
        Ok(stream) => stream,
        Err(error) => {
            return match error.kind() {
                std::io::ErrorKind::NotFound => ControlProbeResult::Gone,
                std::io::ErrorKind::ConnectionRefused => ControlProbeResult::RetryImmediately,
                _ => ControlProbeResult::RetryAfterDelay,
            };
        }
    };
    let timeout = Some(Duration::from_millis(500));
    let _ = stream.set_read_timeout(timeout);
    let _ = stream.set_write_timeout(timeout);
    if stream
        .write_all(b"{\"kind\":\"term_input\",\"bytes_b64\":\"\"}\n")
        .and_then(|_| stream.flush())
        .is_err()
    {
        return ControlProbeResult::RetryAfterDelay;
    }
    let mut response = String::new();
    match BufReader::new(stream).read_line(&mut response) {
        Ok(_) if response.trim() == "ok" => ControlProbeResult::Live,
        Ok(_) => ControlProbeResult::RetryAfterDelay,
        // a successful connect and write proves the listener exists; its single request lane can be busy up to two seconds while a tui paste settles, so a response timeout means busy, not dead.
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) =>
        {
            ControlProbeResult::Live
        }
        Err(_) => ControlProbeResult::RetryAfterDelay,
    }
}

#[cfg(not(unix))]
fn control_socket_is_live(path: &Path, _live_max_age: Duration) -> bool {
    path.exists()
}

#[cfg(not(unix))]
fn acquire_control_socket_liveness(path: &Path) -> (bool, Arc<()>) {
    (path.exists(), Arc::new(()))
}

const STARTUP_GRACE_MS: u64 = 5_000;

pub(crate) fn is_record_young(record: &SessionRecord) -> bool {
    if !pid_is_live(record.pid) {
        return false;
    }
    let age = now_ms().saturating_sub(record.started_at_ms);
    age < STARTUP_GRACE_MS
}

fn generate_id() -> Result<String> {
    generate_id_with_progress(&|_| {})
}

fn generate_id_with_progress(progress: &dyn Fn(&str)) -> Result<String> {
    let machine = crate::machine::Machine::load_or_init().context("load machine identity")?;
    progress("machine_loaded");
    machine.allocate_session_id_with_progress(progress)
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is before unix epoch")
        .as_millis() as u64
}

/// is `pid` a process still doing work, i.e. exists and is not defunct? `kill(pid, 0)` stays true for a zombie, and on macOS for a process in `P_WEXIT`. a wrapper whose agent died but whose `child.wait()` is wedged leaves such a pinned child, and a bare `kill(0)` would report the session live forever, so also confirm the pid is not defunct.
#[cfg(unix)]
pub(crate) fn pid_is_live(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let result = unsafe { libc::kill(pid as i32, 0) };
    if result != 0 {
        return std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    }
    !pid_is_defunct_status(pid)
}

/// whether the recorded agent pid is provably still this session's leader: live AND carrying this session's environment or vouched for by a live proven wrapper. a bare kill(0) cannot tell the agent from an unrelated process that recycled its pid number (after a reboot the pid belonged to a system daemon and the session read live for 20h). the archival and reaper paths use this, not `pid_is_live`.
pub(crate) fn record_session_leader_is_live(record: &SessionRecord) -> bool {
    if !pid_is_live(record.pid) {
        return false;
    }
    crate::process_env::process_is_session_leader(
        record.pid,
        &record.id,
        crate::process_env::proven_session_wrapper(record),
    )
}

/// the recorded agent process is defunct: its pid still exists (a zombie/exiting pid stays pinned until teardown finishes) but it is no longer a live agent. the tell for an orphaned session: the wrapper's agent died and the wrapper is wedged, so the control socket lingers and the session reads live forever. distinct from a clean pid handoff, where the launcher is gone (`ESRCH`, not defunct) while the real agent runs under another pid; reaping a gone-but-not-defunct pid would be unsafe because it may have been recycled, so that returns `false`.
#[cfg(unix)]
pub(crate) fn pid_is_defunct(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let exists = unsafe { libc::kill(pid as i32, 0) } == 0;
    exists && pid_is_defunct_status(pid)
}

#[cfg(not(unix))]
pub(crate) fn pid_is_defunct(_pid: u32) -> bool {
    false
}

/// the kernel's BSD record for a pid, or `None`. `proc_pidinfo(PROC_PIDTBSDINFO)` returns `ESRCH` for some zombies even though `kill(0)` succeeds, and right after spawn `kill(0)` sees the pid before the record is published, so a missing record is retried: a zombie keeps missing, a live child resolves.
#[cfg(target_os = "macos")]
pub(crate) fn proc_bsdinfo(pid: u32) -> Option<libc::proc_bsdinfo> {
    read_proc_bsdinfo(pid).ok().flatten()
}

#[cfg(target_os = "macos")]
pub(crate) fn read_proc_bsdinfo(pid: u32) -> std::io::Result<Option<libc::proc_bsdinfo>> {
    for attempt in 0..3 {
        if let Some(info) = read_proc_bsdinfo_once(pid)? {
            return Ok(Some(info));
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    Ok(None)
}

/// the BSD record of every listed pid that has one, in list order. a census meets every zombie on the host, each missing its record for good, so the misses are retried together; a pause per zombie held every session exit for seconds.
#[cfg(target_os = "macos")]
pub(crate) fn proc_bsdinfo_census(pids: Vec<u32>) -> Vec<(u32, libc::proc_bsdinfo)> {
    let mut infos: Vec<Option<libc::proc_bsdinfo>> = vec![None; pids.len()];
    let mut missing: Vec<usize> = (0..pids.len()).collect();
    for attempt in 0..3 {
        if attempt > 0 {
            if missing.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        missing.retain(|&i| match read_proc_bsdinfo_once(pids[i]) {
            Ok(Some(info)) => {
                infos[i] = Some(info);
                false
            }
            Ok(None) => true,
            Err(_) => false,
        });
    }
    pids.into_iter()
        .zip(infos)
        .filter_map(|(pid, info)| Some((pid, info?)))
        .collect()
}

#[cfg(target_os = "macos")]
pub(crate) fn read_proc_bsdinfo_once(pid: u32) -> std::io::Result<Option<libc::proc_bsdinfo>> {
    const PROC_PIDTBSDINFO: libc::c_int = 3;
    unsafe extern "C" {
        fn proc_pidinfo(
            pid: libc::c_int,
            flavor: libc::c_int,
            arg: u64,
            buffer: *mut libc::c_void,
            buffersize: libc::c_int,
        ) -> libc::c_int;
    }
    let info_size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let n = unsafe {
        proc_pidinfo(
            pid as libc::c_int,
            PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr() as *mut libc::c_void,
            info_size,
        )
    };
    if n == info_size {
        return Ok(Some(unsafe { info.assume_init() }));
    }
    if n <= 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ESRCH) {
            return Err(error);
        }
    }
    Ok(None)
}

/// macOS: a missing BSD record is one defunct tell (see `proc_bsdinfo`). when it exists, `SZOMB` is the zombie state and `PROC_FLAG_INEXIT` (`0x4`) marks a process working on exiting; both mean the pid is pinned but the agent is gone.
#[cfg(target_os = "macos")]
pub(crate) fn bsdinfo_is_defunct(info: &libc::proc_bsdinfo) -> bool {
    const PROC_FLAG_INEXIT: u32 = 0x4;
    info.pbi_status == libc::SZOMB || (info.pbi_flags & PROC_FLAG_INEXIT) != 0
}

#[cfg(target_os = "macos")]
fn pid_is_defunct_status(pid: u32) -> bool {
    match read_proc_bsdinfo(pid) {
        Ok(Some(info)) => bsdinfo_is_defunct(&info),
        Ok(None) => true,
        Err(_) => false,
    }
}

/// the parent of a live process from the kernel's process table: the ownership fact that survives when the environment does not (XNU withholds a code-signing-restricted target's environment, see `process_env::process_environment`, but never its parent link).
#[cfg(target_os = "macos")]
pub(crate) fn pid_parent(pid: u32) -> Option<u32> {
    proc_bsdinfo(pid).map(|info| info.pbi_ppid)
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) fn pid_parent(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, rest) = stat.rsplit_once(')')?;
    rest.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(not(unix))]
pub(crate) fn pid_parent(_pid: u32) -> Option<u32> {
    None
}

#[cfg(all(unix, not(target_os = "macos")))]
fn pid_is_defunct_status(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    match stat.rsplit_once(')') {
        Some((_, rest)) => rest.trim_start().starts_with('Z'),
        None => false,
    }
}

#[cfg(not(unix))]
pub(crate) fn pid_is_live(_pid: u32) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_env::with_temp_team_machine_home;
    use std::ffi::OsString;
    use std::io::Write;
    use std::path::Path;

    fn test_binding() -> SessionBinding {
        SessionBinding {
            permissions: Some("global:test".to_string()),
            ..SessionBinding::default()
        }
    }

    fn protocol_record() -> SessionRecord {
        serde_json::from_str(
            r#"{
                "id":"ab-protocol","pid":1,"command":["codex"],
                "cwd":"/tmp/project","scope":"project","harness":"codex",
                "started_at_ms":1,"socket_path":"/tmp/protocol.sock",
                "pty_log_path":"/tmp/protocol.pty","events_path":"/tmp/protocol.events",
                "summary_path":"/tmp/protocol.md"
            }"#,
        )
        .expect("deserialize protocol record")
    }

    #[test]
    fn dead_session_locks_prune_but_live_and_young_and_held_stay() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sessions = dir.path();
        let locks = sessions.join("locks");
        fs::create_dir_all(&locks).unwrap();
        fs::write(sessions.join("live1.json"), "{}").unwrap();
        let old = |path: &Path| {
            fs::write(path, b"").unwrap();
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(
                    std::time::SystemTime::now() - std::time::Duration::from_secs(48 * 3600),
                )
                .unwrap();
        };
        old(&locks.join("dead1.lock"));
        old(&locks.join("live1.lock"));
        old(&locks.join("held1.lock"));
        old(&locks.join("gone1.hk.lock"));
        fs::write(locks.join("young1.lock"), b"").unwrap();
        let held = crate::session_id::FileLock::acquire(&locks.join("held1.lock")).unwrap();
        let removed = prune_dead_session_locks(sessions);
        assert_eq!(removed, 2);
        assert!(!locks.join("dead1.lock").exists());
        assert!(!locks.join("gone1.hk.lock").exists());
        assert!(locks.join("live1.lock").exists());
        assert!(locks.join("young1.lock").exists());
        assert!(locks.join("held1.lock").exists());
        drop(held);
        assert_eq!(prune_dead_session_locks(sessions), 1);
    }

    #[cfg(unix)]
    #[test]
    fn published_exit_code_survives_ticks_and_repairs_with_its_code() {
        with_temp_team_machine_home(|_home| {
            let mut record = protocol_record();
            record.id = "ab-published-code".into();
            record.harness = Harness::Shell;
            record.pty_log_path = paths::pty_log_path(&record.scope, &record.id).unwrap();
            fs::create_dir_all(record.pty_log_path.parent().unwrap()).unwrap();
            fs::write(&record.pty_log_path, b"retained bytes").unwrap();
            record.pid = 0;
            record.socket_path = paths::socket_path(&record.id).unwrap();
            let wrapper = spawn_ok_control_socket(&record.socket_path);
            let live = paths::record_path(&record.id).unwrap();
            write_record_at(&live, &record).unwrap();

            publish_command_wait_status(&record.id, 3).unwrap();
            let marked = load_live_record(&record.id).unwrap();
            assert_eq!(marked.state, State::Running);
            assert_eq!(marked.exit_code, Some(3));
            assert!(marked.exited_at_ms.is_none());
            let observed = marked.command_exit_observed_at_ms.unwrap();

            publish_command_wait_status(&record.id, 5).unwrap();

            crate::state::persist_state_to_record(
                &marked,
                &crate::state::StateSnapshot {
                    state: State::Running,
                    awaiting_answer: false,
                    pending_question: None,
                    provider_limit_wedge: None,
                    downgrade_dialog: None,
                    last_change_ms: now_ms(),
                },
            );
            assert_eq!(load_live_record(&record.id).unwrap().exit_code, Some(3));
            assert_eq!(load_record(&record.id).unwrap().state, State::Running);

            wrapper.join().unwrap();
            fs::remove_file(&record.socket_path).unwrap();
            control_socket_liveness_cache()
                .lock()
                .unwrap()
                .entries
                .remove(&record.socket_path);

            let repaired = load_record(&record.id).unwrap();
            assert_eq!(repaired.state, State::Exited);
            assert_eq!(repaired.exit_code, Some(3));
            assert_eq!(repaired.exited_at_ms, Some(observed));
            let output = crate::transcript::command_output(&record.id, 0).unwrap();
            assert_eq!(output.exit_code, Some(3));
            assert!(output.capture_incomplete);
            assert_eq!(output.text, "retained bytes");
            assert!(!live.exists());
        });
    }

    #[test]
    fn archived_and_live_session_reads_keep_durable_record_identity() {
        {
            with_temp_team_machine_home(|home| {
                let mut record = protocol_record();
                record.launch_token = Some("lt-archive-control".into());
                let live = paths::record_path(&record.id).unwrap();
                record.chat_controls.final_updates = Some(true);
                write_record_at(&live, &record).unwrap();
                let mut controls = record.chat_controls;
                controls.attention_settled_ms = Some(42);
                record.set_chat_controls(controls).unwrap();
                let found = find_by_launch_token("lt-archive-control").unwrap().unwrap();
                assert_eq!(found.id, record.id);
                assert_eq!(found.chat_controls, controls);

                record.state = State::Exited;
                record.exit_code = Some(7);
                record.exited_at_ms = Some(now_ms());
                let archive = paths::archived_record_path(&record.scope, &record.id).unwrap();
                write_record_at(&archive, &record).unwrap();
                fs::remove_file(live).unwrap();
                fs::remove_dir(home.join("sessions")).unwrap();
                let found = find_by_launch_token("lt-archive-control").unwrap().unwrap();
                assert_eq!(found.id, record.id);
                assert_eq!(found.state, State::Exited);
                assert_eq!(found.exit_code, Some(7));
                assert!(
                    find_published_live_launch("lt-archive-control")
                        .unwrap()
                        .is_none()
                );
                assert!(find_by_launch_token("lt-not-created").unwrap().is_none());
            });
        }

        {
            let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("ab-receipt.json");
            let mut record = protocol_record();
            record.launch_receipt = Some(test_launch_receipt(1));
            write_record_at(&path, &record).unwrap();
            assert_eq!(
                fs::read_to_string(archive_journal_path().unwrap()).unwrap(),
                format!("{}\n", record.id)
            );

            let mut replacement = record.clone();
            replacement.launch_receipt = Some(test_launch_receipt(2));
            let error = write_record_at(&path, &replacement).expect_err("receipt replacement");
            assert!(error.to_string().contains("launch receipt"));
            let persisted: SessionRecord =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(persisted.launch_receipt, record.launch_receipt);

            let same = record.clone();
            write_record_at(&path, &same).unwrap();

            let mut with_cost = record.clone();
            if let Some(receipt) = with_cost.launch_receipt.as_mut() {
                receipt.usage = Some(crate::activity::ModelUsage {
                    input_tokens: 1_000_000,
                    cached_input_tokens: 500_000,
                    output_tokens: 100_000,
                    reasoning_output_tokens: 0,
                });
                receipt.cost_usd = Some(0.071);
            }
            write_record_at(&path, &with_cost).unwrap();
            let persisted: SessionRecord =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(
                persisted.launch_receipt.as_ref().unwrap().cost_usd,
                Some(0.071)
            );

            record.socket_path = directory.path().join("control.sock");
            record.pid = 0;
            record.wrapper_pid = Some(std::process::id());
            replacement.socket_path = record.socket_path.clone();
            replacement.pid = 0;
            replacement.wrapper_pid = None;
            write_record(&record).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::net::UnixListener;
                let listener = UnixListener::bind(&record.socket_path).unwrap();
                let responder = std::thread::spawn(move || {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut request = String::new();
                    BufReader::new(stream.try_clone().unwrap())
                        .read_line(&mut request)
                        .unwrap();
                    stream.write_all(b"ok\n").unwrap();
                });
                assert!(initialize_record(&mut replacement).is_err());
                responder.join().unwrap();
                fs::remove_file(&record.socket_path).unwrap();
                assert_eq!(
                    load_record_readonly(&record.id).unwrap().launch_receipt,
                    record.launch_receipt
                );
            }

            let live_path = paths::record_path(&record.id).unwrap();
            let prior = fs::read(&live_path).unwrap();
            let history_root = paths::state_dir().unwrap().join("session-launch-history");
            fs::write(&history_root, b"blocked history").unwrap();
            assert!(initialize_record(&mut replacement).is_err());
            assert_eq!(fs::read(&live_path).unwrap(), prior);
            fs::remove_file(&history_root).unwrap();
            initialize_record(&mut replacement).unwrap();
            let retained = history_root
                .join(&record.id)
                .join(format!("{}.json", crate::federation::sha256_hex(&prior)));
            assert_eq!(fs::read(retained).unwrap(), prior);
            assert_eq!(
                load_record_readonly(&record.id).unwrap().launch_receipt,
                replacement.launch_receipt
            );
            assert!(write_record(&record).is_err());

            let archive = paths::archived_record_path(&record.scope, &record.id).unwrap();
            write_record_at(&archive, &replacement).unwrap();
            fs::remove_file(&live_path).unwrap();
            let archived_bytes = fs::read(&archive).unwrap();
            let mut next = replacement.clone();
            next.launch_receipt = Some(test_launch_receipt(3));
            fs::remove_dir_all(&history_root).unwrap();
            fs::write(&history_root, b"blocked archived history").unwrap();
            assert!(initialize_record(&mut next).is_err());
            assert!(!live_path.exists());
            assert_eq!(fs::read(&archive).unwrap(), archived_bytes);
            fs::remove_file(&history_root).unwrap();
            initialize_record(&mut next).unwrap();
            assert_eq!(fs::read(&archive).unwrap(), archived_bytes);
            fs::remove_file(&archive).unwrap();
            let retained = history_root.join(&record.id).join(format!(
                "{}.json",
                crate::federation::sha256_hex(&archived_bytes)
            ));
            assert_eq!(fs::read(retained).unwrap(), archived_bytes);
            assert_eq!(
                load_record_readonly(&record.id).unwrap().launch_receipt,
                next.launch_receipt
            );
        }

        {
            let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
            let start = std::sync::Barrier::new(16);
            std::thread::scope(|scope| {
                for writer in 0..16 {
                    let start = &start;
                    scope.spawn(move || {
                        start.wait();
                        for line in 0..20 {
                            journal_archived_id(&format!("ab-journal-{writer}-{line}"), None)
                                .expect("concurrent journal append");
                        }
                    });
                }
            });
            let journal = fs::read_to_string(archive_journal_path().unwrap()).unwrap();
            let mut lines: Vec<&str> = journal.lines().collect();
            lines.sort_unstable();
            let mut expected: Vec<String> = (0..16)
                .flat_map(|writer| (0..20).map(move |line| format!("ab-journal-{writer}-{line}")))
                .collect();
            expected.sort_unstable();
            assert_eq!(lines, expected);
        }

        {
            let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
            let record = protocol_record();
            let path = paths::record_path(&record.id).unwrap();
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let start = std::sync::Barrier::new(16);
            std::thread::scope(|scope| {
                for _ in 0..16 {
                    let start = &start;
                    let record = &record;
                    let path = &path;
                    scope.spawn(move || {
                        start.wait();
                        for _ in 0..20 {
                            write_record_at(path, record).expect("concurrent record replacement");
                        }
                    });
                }
            });
            let persisted: SessionRecord =
                serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            assert_eq!(persisted.id, record.id);
            assert_eq!(persisted.command, record.command);
        }

        {
            with_temp_team_machine_home(|_| {
                gap_archive("ab-future-field", "soot");
                let path = paths::archived_record_path("soot", "ab-future-field").unwrap();
                let mut value: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                value["future_reader_field"] = serde_json::json!({"must_keep": "yes"});
                std::fs::write(&path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
                let before = std::fs::read(&path).unwrap();
                let mut record: SessionRecord = serde_json::from_slice(&before).unwrap();

                enrich_session_list_from_events(&mut record);
                assert_eq!(record.model.as_deref(), Some("gpt-5"));
                let stored: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                assert_eq!(std::fs::read(&path).unwrap(), before);
                assert_eq!(stored["future_reader_field"], value["future_reader_field"]);
            });
        }

        {
            with_temp_team_machine_home(|home| {
                write_record_json(home, "ab-safe", "ab-safe", "repo");

                let record = load_record("ab-safe").expect("load record");
                assert_eq!(
                    record.socket_path,
                    crate::paths::socket_path("ab-safe").expect("socket path")
                );
                assert_eq!(
                    record.pty_log_path,
                    crate::paths::pty_log_path("repo", "ab-safe").expect("pty log path")
                );
                assert_eq!(
                    record.events_path,
                    crate::paths::events_path("repo", "ab-safe").expect("events path")
                );
                assert_eq!(
                    record.summary_path,
                    crate::paths::summary_path("repo", "ab-safe").expect("summary path")
                );
            });
        }
    }

    #[test]
    fn session_exit_recovery_preserves_exit_receipts_and_parent_intent() {
        {
            let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
            let stopped_after = |id: &str, actor: crate::events::ActionActor, finished: bool| {
                let mut record = protocol_record();
                record.id = id.to_string();
                record.slug = Some("arcade-muse-reviewer".to_string());
                record.parent_id = Some("r89486".to_string());
                record.state = State::Exited;
                write_record(&record).unwrap();
                let events_path = load_record(id).unwrap().events_path;
                fs::create_dir_all(events_path.parent().unwrap()).unwrap();
                crate::names::register_explicit_slug("arcade-muse-reviewer", id).unwrap();
                if finished {
                    crate::events::record_action(
                        id,
                        "default",
                        &events_path,
                        crate::events::SessionActionKind::Finish,
                        crate::events::ActionActor::agent_session(id),
                        crate::events::ActionCause::direct_origin(
                            crate::events::ActionCause::ORIGIN_FEDERATED_STOP,
                        ),
                        None,
                    )
                    .unwrap();
                }
                crate::events::record_action(
                    id,
                    "default",
                    &events_path,
                    crate::events::SessionActionKind::Stop,
                    actor,
                    crate::events::ActionCause::direct_origin(
                        crate::events::ActionCause::ORIGIN_FEDERATED_STOP,
                    ),
                    None,
                )
                .unwrap();
            };
            let stopped =
                |id: &str, actor: crate::events::ActionActor| stopped_after(id, actor, false);
            let app = crate::events::ActionActor::Principal {
                actor_kind: crate::authorization::ActorKind::Service,
                id: "daemon-client@mc-demo00000008".to_string(),
                machine_id: None,
                label: None,
            };
            stopped("r89738", app.clone());
            let agent = crate::events::ActionActor::agent_session("r89486");
            let holder = person_stop_holding(&agent, "arcade-muse-reviewer")
                .expect("the app stop is the person's");
            assert_eq!(holder.id, "r89738");
            let other_lead = crate::events::ActionActor::agent_session("r1");
            assert!(person_stop_holding(&other_lead, "arcade-muse-reviewer").is_some());
            assert!(person_stop_holding(&agent, "other-slug").is_none());
            assert!(person_stop_holding(&app, "arcade-muse-reviewer").is_none());

            stopped("r90262", agent.clone());
            assert!(person_stop_holding(&agent, "arcade-muse-reviewer").is_none());

            // closing a session that already finished its own work leaves the name free
            stopped_after("r90300", app.clone(), true);
            assert!(person_stop_holding(&agent, "arcade-muse-reviewer").is_none());
        }

        {
            for (id, harness, did_work, prior_code, expected_code) in [
                ("ab-empty-agent", Harness::Codex, false, None, 1),
                ("ab-prior-failure", Harness::Codex, false, Some(42), 42),
                ("ab-empty-shell", Harness::Shell, false, None, 0),
                ("ab-agent-work", Harness::Codex, true, None, 0),
            ] {
                with_temp_team_machine_home(|_home| {
                    let cwd = tempfile::tempdir().expect("cwd");
                    let (mut record, guard) = create_record_full(
                        id.to_string(),
                        std::process::id(),
                        &[OsString::from(if harness == Harness::Shell {
                            "bash"
                        } else {
                            "codex"
                        })],
                        cwd.path().to_path_buf(),
                        "repo".to_string(),
                        harness,
                        SessionKind::Worker,
                        test_binding(),
                        None,
                    )
                    .expect("create record");
                    if let Some(code) = prior_code {
                        record.exit_code = Some(code);
                        record.exit_reason = Some("custom failure".to_string());
                        write_record(&record).expect("write record");
                    }
                    if did_work {
                        crate::events::append(
                            &record.events_path,
                            &Event::Activity {
                                ts_ms: 100,
                                turn_id: Some("turn-1".to_string()),
                                source: "test".to_string(),
                                confidence: crate::events::Confidence::Exact,
                                activity: Activity::AssistantMessage {
                                    text: "Done with the task".to_string(),
                                    model: None,
                                    effort: None,
                                },
                            },
                        )
                        .expect("append event");
                    }

                    guard.finalize(0).expect("finalize");

                    let archived_path = paths::archived_record_path("repo", id).expect("path");
                    let archived =
                        read_record_file(&archived_path, Some(id)).expect("read archived");
                    assert_eq!(archived.exit_code, Some(expected_code), "{id}");
                    assert_eq!(archived.exit_reason.is_some(), expected_code != 0, "{id}");
                });
            }
        }
    }

    #[test]
    fn a_live_record_only_a_newer_build_can_read_is_not_replaced_by_the_startup_copy() {
        with_temp_team_machine_home(|_home| {
            let cwd = tempfile::tempdir().expect("cwd");
            let id = "ab-newer-record";
            let (record, guard) = create_record_full(
                id.to_string(),
                std::process::id(),
                &[OsString::from("bash")],
                cwd.path().to_path_buf(),
                "repo".to_string(),
                Harness::Shell,
                SessionKind::Worker,
                test_binding(),
                None,
            )
            .expect("create record");
            let live = paths::record_path(id).expect("path");
            let mut newer = serde_json::to_value(&record).expect("record");
            newer["successor_id"] = "next".into();
            newer["harness"] = "from-a-newer-build".into();
            let newer = serde_json::to_vec(&newer).expect("json");
            fs::write(&live, &newer).expect("newer record");

            guard.finalize(0).expect_err("unreadable record");

            assert_eq!(fs::read(&live).expect("live record"), newer);
            assert!(
                !paths::archived_record_path("repo", id)
                    .expect("path")
                    .exists()
            );
        });
    }

    fn test_launch_receipt(resolved_at_ms: u64) -> crate::config_engine::LaunchReceipt {
        crate::config_engine::LaunchReceipt {
            launch_parent: None,
            holder: None,
            lane_task: None,
            task_id: None,
            compact_at: None,
            schema: 1,
            route_id: "route-test".to_string(),
            machine_id: "machine-test".to_string(),
            project_id: None,
            catalog_revision: "catalog-test".to_string(),
            capability_revision: "capability-test".to_string(),
            harness_descriptor_revision: "harness-test".to_string(),
            provider_id: "opaque-provider".to_string(),
            runner_id: "runner-test".to_string(),
            harness: "claude".to_string(),
            transport_kind: "native_stdio".to_string(),
            account_ref: Some("work".to_string()),
            permission_set: Some("global:test".to_string()),
            model_permission_floor: None,
            model: Some("opaque-model".to_string()),
            effort: Some("high".to_string()),
            reasoning: Some("high".to_string()),
            compaction: None,
            mode: "control".to_string(),
            sandbox: None,
            mcp_policy: None,
            attachment_policy: None,
            support_snapshot: BTreeMap::new(),
            descriptor_hash: "harness-test".to_string(),
            resolved_at_ms,
            usage: None,
            cost_usd: None,
            budget: None,
            runner_group: None,
            selection: None,
            contributor_repo: None,
            effort_is_explicit: None,
        }
    }

    #[cfg(unix)]
    #[test]
    fn pid_is_live_excludes_defunct_processes() {
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        assert!(pid_is_live(std::process::id()));

        let mut child = Command::new("sh")
            .arg("-c")
            .arg("exit 0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn defunct fixture");
        let pid = child.id();

        let start = Instant::now();
        loop {
            let present = unsafe { libc::kill(pid as i32, 0) } == 0;
            if present && !pid_is_live(pid) {
                break; // present-but-not-live == correctly detected defunct process
            }
            assert!(
                start.elapsed() < Duration::from_secs(3),
                "fixture never became a detectable zombie"
            );
            std::thread::sleep(Duration::from_millis(20));
        }

        child.wait().expect("reap fixture");
        assert!(!pid_is_live(pid));
    }

    fn record_with_events(events_path: &Path) -> SessionRecord {
        serde_json::from_str(&format!(
            r#"{{
                "id": "ab-derive",
                "pid": 1,
                "command": ["codex"],
                "cwd": "/tmp/proj",
                "scope": "proj",
                "harness": "codex",
                "state": "running",
                "awaiting_answer": false,
                "started_at_ms": 1,
                "socket_path": "/tmp/ab-derive.sock",
                "pty_log_path": "/tmp/ab-derive.pty.log",
                "events_path": "{}",
                "summary_path": "/tmp/ab-derive.md"
            }}"#,
            events_path.display()
        ))
        .expect("record")
    }

    #[test]
    fn claude_durable_quota_projection_requires_a_provider_error() {
        let _home = crate::machine::TempStateHome::new();
        let mut record = record_with_events(Path::new("/tmp/claude-quota-prose.events.jsonl"));
        record.harness = Harness::Claude;
        record.state = State::LimitWedged;
        record.provider_limit_wedge = Some(ProviderLimitWedge {
            provider_event: false,
            detected_at_ms: 100,
            reason: "quota exceeded in a quoted account table".into(),
            reset_at_ms: None,
        });
        let message = |ts_ms, activity| Event::Activity {
            ts_ms,
            turn_id: Some("turn-1".into()),
            source: "claude_transcript".into(),
            confidence: crate::events::Confidence::Exact,
            activity,
        };
        enrich_provider_limit_from_rows(
            &mut record,
            &[message(
                200,
                Activity::AssistantMessage {
                    text: "Apple is active; other accounts report quota exceeded".into(),
                    model: None,
                    effort: None,
                },
            )],
        );
        assert!(record.provider_limit_wedge.is_none());
        // another session on the same login was refused.
        record.launch_account = Some(crate::accounts::LaunchAccountMetadata {
            provider: "claude".into(),
            requested: "personal".into(),
            strategy: Default::default(),
            pool: Vec::new(),
            name: Some("personal".into()),
            home: None,
            service_tier: None,
            fallback_reason: None,
            status_at_start: crate::accounts::AccountStatus::Unknown,
            project_id: None,
        });
        crate::accounts::record_quota_refusal_with_reset(
            record.launch_account.as_ref().unwrap(),
            "You've hit your session limit",
            true,
            None,
            Some(now_ms() + 3_600_000),
        )
        .unwrap();
        enrich_provider_limit_from_rows(&mut record, &[]);
        assert!(record.provider_limit_wedge.is_none());
        enrich_provider_limit_from_rows(
            &mut record,
            &[
                message(
                    300,
                    Activity::AccountQuotaRefusal {
                        message: "You've hit your session limit".into(),
                    },
                ),
                message(
                    301,
                    Activity::AssistantMessage {
                        text: "You've hit your session limit".into(),
                        model: None,
                        effort: None,
                    },
                ),
            ],
        );
        assert!(
            record
                .provider_limit_wedge
                .as_ref()
                .is_some_and(|w| w.provider_event)
        );
        assert_eq!(record.state, State::LimitWedged);
    }

    #[cfg(unix)]
    fn spawn_ok_control_socket(socket_path: &Path) -> std::thread::JoinHandle<()> {
        let listener =
            std::os::unix::net::UnixListener::bind(socket_path).expect("bind control socket");
        std::thread::spawn(move || {
            if let Ok((mut stream, _addr)) = listener.accept() {
                let mut line = String::new();
                let _ = std::io::BufReader::new(stream.try_clone().expect("clone stream"))
                    .read_line(&mut line);
                let _ = stream.write_all(b"ok\n");
            }
        })
    }

    #[cfg(unix)]
    #[test]
    fn is_record_live_retries_a_single_dropped_probe() {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket_path = dir.path().join("flaky.sock");
        let listener =
            std::os::unix::net::UnixListener::bind(&socket_path).expect("bind control socket");
        let server = std::thread::spawn(move || {
            if let Ok((stream, _addr)) = listener.accept() {
                drop(stream);
            }
            if let Ok((mut stream, _addr)) = listener.accept() {
                let mut line = String::new();
                let _ = std::io::BufReader::new(stream.try_clone().expect("clone stream"))
                    .read_line(&mut line);
                let _ = stream.write_all(b"ok\n");
            }
        });
        let mut record = record_with_events(&dir.path().join("events.jsonl"));
        record.pid = 0;
        record.socket_path = socket_path;

        assert!(
            is_record_live(&record),
            "one dropped probe must not declare a live session dead"
        );
        server.join().expect("control socket server");
    }

    #[cfg(unix)]
    #[test]
    fn stale_control_socket_refuses_without_a_delayed_retry() {
        if crate::test_env::run_in_isolated_process() {
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let socket_path = dir.path().join("stale.sock");
        let listener =
            std::os::unix::net::UnixListener::bind(&socket_path).expect("bind control socket");
        drop(listener);

        assert_eq!(
            probe_control_socket_once(&socket_path),
            ControlProbeResult::RetryImmediately,
            "a stale socket gets one immediate retry, without a 50ms wait"
        );
        assert!(!probe_control_socket(&socket_path));

        std::fs::remove_file(&socket_path).expect("remove stale socket");
        assert_eq!(
            probe_control_socket_once(&socket_path),
            ControlProbeResult::Gone,
            "a missing socket is a terminal miss"
        );
        assert!(!probe_control_socket(&socket_path));
    }

    fn gap_archive(id: &str, scope: &str) -> SessionRecord {
        let mut record = protocol_record();
        record.id = id.to_string();
        record.cwd = "/tmp".to_string();
        record.scope = scope.to_string();
        record.harness = crate::harness::Harness::Codex;
        record.command = vec!["codex".to_string()];
        record.state = State::Exited;
        record.exited_at_ms = Some(2);
        record.title = None;
        record.slug = None;
        record.model = None;
        record.harness_session_id = Some("thread-1".to_string());
        record.last_action_ts_ms = None;
        record.last_agent_message_ts_ms = None;
        let events_path = paths::events_path(scope, id).unwrap();
        record.events_path = events_path.clone();
        record.summary_path = paths::summary_path(scope, id).unwrap();
        record.pty_log_path = paths::pty_log_path(scope, id).unwrap();
        std::fs::create_dir_all(events_path.parent().unwrap()).unwrap();
        let user = crate::events::Event::Activity {
            ts_ms: 1,
            turn_id: None,
            source: "test".to_string(),
            confidence: crate::events::Confidence::BestEffort,
            activity: crate::activity::Activity::UserMessage {
                text: "migrate the ledger kernel to the new transport".to_string(),
                session_id: None,
                message_id: None,
            },
        };
        let reply = crate::events::Event::Activity {
            ts_ms: 2,
            turn_id: None,
            source: "test".to_string(),
            confidence: crate::events::Confidence::BestEffort,
            activity: crate::activity::Activity::AssistantMessage {
                text: "migrated".to_string(),
                model: Some("gpt-5".to_string()),
                effort: None,
            },
        };
        let mut body = String::new();
        for event in [&user, &reply] {
            body.push_str(&serde_json::to_string(event).unwrap());
            body.push('\n');
        }
        std::fs::write(&events_path, body).unwrap();
        let archived_path = paths::archived_record_path(scope, id).unwrap();
        write_record_at(&archived_path, &record).unwrap();
        record
    }

    #[cfg(unix)]
    #[test]
    fn list_records_keeps_reachable_socket_even_with_dead_recorded_pid() {
        with_temp_team_machine_home(|home| {
            let id = "ab-live-socket";
            let socket_path = paths::socket_path(id).expect("socket path");
            let server = spawn_ok_control_socket(&socket_path);
            let mut record = record_with_events(&home.join("events.jsonl"));
            record.id = id.to_string();
            record.pid = 0;
            record.socket_path = socket_path.clone();
            write_record(&record).expect("write record");

            let records = list_records(ScopeFilter {
                scope: Some(&record.scope),
                all_scopes: false,
                include_exited: false,
            })
            .expect("list records");

            assert!(
                records.iter().any(|candidate| candidate.id == record.id),
                "list_records must not reap a controllable session because its launcher pid died"
            );
            assert!(socket_path.exists(), "live socket path should be preserved");
            server.join().expect("control socket server");
        });
    }

    fn write_record_json(home: &Path, file_id: &str, record_id: &str, scope: &str) {
        let sessions = home.join("sessions");
        std::fs::create_dir_all(&sessions).expect("sessions dir");
        let socket_path = home.join(format!("{file_id}.sock"));
        std::fs::write(&socket_path, b"socket").expect("socket placeholder");
        let record = serde_json::json!({
            "id": record_id,
            "pid": std::process::id(),
            "command": ["claude"],
            "cwd": home,
            "scope": scope,
            "harness": "claude",
            "started_at_ms": now_ms(),
            "socket_path": socket_path,
            "pty_log_path": home.join(format!("{file_id}.pty.log")),
            "events_path": home.join(format!("{file_id}.events.jsonl")),
            "summary_path": home.join(format!("{file_id}.md"))
        });
        std::fs::write(
            sessions.join(format!("{file_id}.json")),
            serde_json::to_vec_pretty(&record).expect("record json"),
        )
        .expect("write record");
    }

    #[cfg(unix)]

    /// `detach_parent` is the one durable mutation of `parent_id`; cascade paths re-read records from disk, so the detach only shields a subtree if it survives a reload.
    #[test]
    fn detach_parent_durably_roots_a_session_and_is_idempotent() {
        with_temp_team_machine_home(|_home| {
            let cwd = tempfile::tempdir().expect("cwd");
            let (record, _guard) = create_record_full(
                "ab-detach-child".to_string(),
                std::process::id(),
                &[OsString::from("codex")],
                cwd.path().to_path_buf(),
                "repo".to_string(),
                Harness::Codex,
                SessionKind::Worker,
                test_binding(),
                Some("ab-detach-parent".to_string()),
            )
            .expect("create record");
            assert_eq!(record.parent_id.as_deref(), Some("ab-detach-parent"));

            assert_eq!(
                detach_parent(&record.id).expect("detach"),
                Some("ab-detach-parent".to_string()),
                "detach reports the parent it cut"
            );
            assert_eq!(
                load_record(&record.id).expect("reload").parent_id,
                None,
                "the cut must be durable, not just in the caller's copy"
            );

            assert_eq!(
                detach_parent(&record.id).expect("re-detach"),
                None,
                "a session that is already a root reports no parent to cut"
            );
        });
    }

    #[test]
    fn enrich_live_sign_in_gate_surfaces_logged_out_pty_banner_until_assistant_replies() {
        with_temp_team_machine_home(|_home| {
            let dir = tempfile::tempdir().expect("tempdir");
            let (mut record, _guard) = create_record_full(
                "s1-sign-in".to_string(),
                std::process::id(),
                &[OsString::from("claude")],
                dir.path().to_path_buf(),
                "repo".to_string(),
                Harness::Claude,
                SessionKind::Worker,
                test_binding(),
                None,
            )
            .expect("create record");
            std::fs::write(
                &record.pty_log_path,
                "Claude Code\nNot logged in · Please run /login\n",
            )
            .unwrap();
            std::fs::write(&record.events_path, "").unwrap();
            record.state = State::Idle;

            enrich_live_sign_in_gate(&mut record, &[]);
            assert!(record.awaiting_answer);
            let q = record.pending_question.as_ref().expect("sign-in notice");
            assert_eq!(q.request_id.as_deref(), Some("sign-in"));
            assert!(q.prompt.contains("Not logged in"));

            record.awaiting_answer = false;
            record.pending_question = None;
            let mut replied = vec![Event::Activity {
                ts_ms: 1,
                turn_id: None,
                source: "test".to_string(),
                confidence: crate::events::Confidence::BestEffort,
                activity: crate::activity::Activity::AssistantMessage {
                    text: "hello".to_string(),
                    model: None,
                    effort: None,
                },
            }];
            enrich_live_sign_in_gate(&mut record, &replied);
            assert!(!record.awaiting_answer);
            assert!(record.pending_question.is_none());

            replied.push(Event::SessionStart {
                ts_ms: 2,
                id: record.id.clone(),
                pid: record.pid,
                command: record.command.clone(),
                cwd: record.cwd.clone(),
                scope: record.scope.clone(),
                harness: record.harness.as_str().to_string(),
            });
            enrich_live_sign_in_gate(&mut record, &replied);
            assert_eq!(
                record.pending_question.unwrap().request_id.as_deref(),
                Some("sign-in")
            );
        });
    }

    #[test]
    fn journal_patches_cached_archive_listing_and_preserves_unjournaled_fallback() {
        with_temp_team_machine_home(|_home| {
            let scope = "patch-scope";
            let make = |scope_name: &str, id: &str, exited_ms: u64| {
                let mut record = protocol_record();
                record.id = id.to_string();
                record.scope = scope_name.to_string();
                record.state = State::Exited;
                record.exited_at_ms = Some(exited_ms);
                record
            };
            let now = now_ms();
            let a = make(scope, "s1-a", now);
            let a_path = paths::archived_record_path(scope, &a.id).unwrap();
            write_record_at(&a_path, &a).unwrap();
            journal_archived_id(&a.id, Some(scope)).unwrap();

            let complete_ids = |scope_name: &str| {
                let mut rows: Vec<String> = list_recent_exited_records_complete(
                    ScopeFilter {
                        scope: Some(scope_name),
                        all_scopes: false,
                        include_exited: true,
                    },
                    Some(now.saturating_sub(60_000)),
                )
                .unwrap()
                .into_iter()
                .map(|record| record.id)
                .collect();
                rows.sort();
                rows
            };
            let fast_ids = |scope_name: &str| {
                let mut rows: Vec<String> = list_recent_exited_records(
                    ScopeFilter {
                        scope: Some(scope_name),
                        all_scopes: false,
                        include_exited: true,
                    },
                    64,
                    Some(now.saturating_sub(60_000)),
                )
                .unwrap()
                .into_iter()
                .map(|record| record.id)
                .collect();
                rows.sort();
                rows
            };
            let sessions_dir = a_path.parent().unwrap().to_path_buf();
            let cache_patched = || {
                let dir = ARCHIVE_LISTINGS
                    .lock()
                    .unwrap()
                    .get(&sessions_dir)
                    .cloned()
                    .expect("cached sessions dir");
                dir.lock().unwrap().as_ref().expect("cache entry").patched
            };

            // 1. warm verified baseline with A, then verify contiguous journal patch on non-complete read.
            assert_eq!(complete_ids(scope), vec!["s1-a".to_string()]);
            assert!(!cache_patched());

            let j = make(scope, "s2-j", now + 1);
            let j_path = paths::archived_record_path(scope, &j.id).unwrap();
            write_record_at(&j_path, &j).unwrap();
            journal_archived_id(&j.id, Some(scope)).unwrap();
            assert_eq!(
                fast_ids(scope),
                vec!["s1-a".to_string(), "s2-j".to_string()]
            );
            assert!(cache_patched());

            // journaled removal patches incrementally too.
            remove_archived_record(scope, &j.id).unwrap();
            assert_eq!(fast_ids(scope), vec!["s1-a".to_string()]);
            assert!(cache_patched());

            // complete read reconciles patched state back to a verified read_dir.
            assert_eq!(complete_ids(scope), vec!["s1-a".to_string()]);
            assert!(!cache_patched());

            let write_unjournaled = |path: &Path, record: &SessionRecord| {
                let json = serde_json::to_vec_pretty(record).unwrap();
                paths::atomic_write_private(path, &json).unwrap();
            };

            // 2. unjournaled B + journaled C between reads:
            //    even if non-complete read patches A+C first, complete read must see [A, B, C],
            //    and bounded expiry on patched entries must also reconcile B for non-complete reads.
            let b = make(scope, "s3-b", now + 2);
            let b_path = paths::archived_record_path(scope, &b.id).unwrap();
            write_unjournaled(&b_path, &b);
            let c = make(scope, "s4-c", now + 3);
            let c_path = paths::archived_record_path(scope, &c.id).unwrap();
            write_record_at(&c_path, &c).unwrap();

            assert_eq!(
                fast_ids(scope),
                vec!["s1-a".to_string(), "s4-c".to_string()]
            );
            assert!(cache_patched());
            // complete read rejects patched listing and discovers unjournaled B immediately.
            assert_eq!(
                complete_ids(scope),
                vec!["s1-a".to_string(), "s3-b".to_string(), "s4-c".to_string()]
            );
            assert!(!cache_patched());

            // bounded expiry reconciles patched entry against a real read_dir even on non-complete reads.
            let b2 = make(scope, "s5-b2", now + 4);
            let b2_path = paths::archived_record_path(scope, &b2.id).unwrap();
            write_unjournaled(&b2_path, &b2);
            let c2 = make(scope, "s6-c2", now + 5);
            let c2_path = paths::archived_record_path(scope, &c2.id).unwrap();
            write_record_at(&c2_path, &c2).unwrap();
            assert_eq!(
                fast_ids(scope),
                vec![
                    "s1-a".to_string(),
                    "s3-b".to_string(),
                    "s4-c".to_string(),
                    "s6-c2".to_string(),
                ]
            );
            {
                let dir = ARCHIVE_LISTINGS
                    .lock()
                    .unwrap()
                    .get(&sessions_dir)
                    .cloned()
                    .unwrap();
                let mut guard = dir.lock().unwrap();
                let entry = guard.as_mut().unwrap();
                entry.verified_at = Instant::now() - ARCHIVE_STAMP_REUSE - Duration::from_secs(1);
            }
            assert_eq!(
                fast_ids(scope),
                vec![
                    "s1-a".to_string(),
                    "s3-b".to_string(),
                    "s4-c".to_string(),
                    "s5-b2".to_string(),
                    "s6-c2".to_string(),
                ]
            );
            assert!(!cache_patched());

            // 3. 100% journaled B across a memo.archive reset while scope is skipped, then journaled C:
            //    stale baseline must not be patched with C alone.
            let b3 = make(scope, "s7-b3", now + 6);
            let b3_path = paths::archived_record_path(scope, &b3.id).unwrap();
            write_record_at(&b3_path, &b3).unwrap();
            journal_archived_id(&b3.id, Some(scope)).unwrap();

            // create a brand-new scope directory to move scopes_root mtime and force memo.archive reset,
            // then query only that other scope so `scope` is skipped across the reset.
            let other_scope = "other-reset-scope";
            let other = make(other_scope, "s8-other", now + 7);
            let other_path = paths::archived_record_path(other_scope, &other.id).unwrap();
            write_record_at(&other_path, &other).unwrap();
            journal_archived_id(&other.id, Some(other_scope)).unwrap();
            assert_eq!(fast_ids(other_scope), vec!["s8-other".to_string()]);

            // now journal C into `scope`; delta only names C, so patching stale baseline would drop B3.
            let c3 = make(scope, "s9-c3", now + 8);
            let c3_path = paths::archived_record_path(scope, &c3.id).unwrap();
            write_record_at(&c3_path, &c3).unwrap();
            journal_archived_id(&c3.id, Some(scope)).unwrap();
            assert_eq!(
                fast_ids(scope),
                vec![
                    "s1-a".to_string(),
                    "s3-b".to_string(),
                    "s4-c".to_string(),
                    "s5-b2".to_string(),
                    "s6-c2".to_string(),
                    "s7-b3".to_string(),
                    "s9-c3".to_string(),
                ]
            );
            assert!(!cache_patched());
        });
    }
}
