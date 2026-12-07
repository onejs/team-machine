use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::paths;

#[derive(Debug, Clone, Serialize, Deserialize, Default, schemars::JsonSchema)]
pub struct Config {
    #[serde(default)]
    pub daemon: DaemonConfig,
    #[serde(default)]
    pub artifacts: ArtifactsConfig,
    #[serde(default)]
    pub resume: ResumeConfig,
    #[serde(default)]
    pub speech: SpeechConfig,
    #[serde(default)]
    pub session: SessionConfig,
    #[serde(default)]
    pub worktree: WorktreeConfig,
    #[serde(default)]
    pub inbox: InboxConfig,
    #[serde(default)]
    pub sites: SitesConfig,
    #[serde(default)]
    pub terminal: TerminalConfig,
    #[serde(default)]
    pub tasks: TasksConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel: Option<TunnelConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_shell: Option<RemoteShellConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci_runners: Option<CiRunnersConfig>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RemoteShellPrepareStep {
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    pub run: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RemoteShellRepoConfig {
    #[serde(default)]
    pub route: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub local: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub return_skip: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prepare: Vec<RemoteShellPrepareStep>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mac: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sync_include: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sync_exclude: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RemoteShellConfig {
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_load_per_core: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_free_gib: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_idle_hours: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nice: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_max_mib: Option<f64>,
    #[serde(default)]
    pub return_skip: Vec<String>,
    #[serde(default)]
    pub local: Vec<String>,
    #[serde(default)]
    pub repos: BTreeMap<String, RemoteShellRepoConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_load_per_core: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CiRunnerMachineConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_dir: Option<String>,
    #[serde(default)]
    pub runners: BTreeMap<String, String>,
    #[serde(default)]
    pub watchdog_ssh: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CiRunnersConfig {
    #[serde(default)]
    pub machines: BTreeMap<String, CiRunnerMachineConfig>,
}

pub(crate) fn command_runs_claude(command: &[String]) -> bool {
    command
        .first()
        .and_then(|program| Path::new(program).file_name())
        .and_then(|name| name.to_str())
        == Some("claude")
}

pub(crate) fn command_runs_codex(command: &[String]) -> bool {
    command
        .first()
        .and_then(|program| Path::new(program).file_name())
        .and_then(|name| name.to_str())
        == Some("codex")
}

pub(crate) fn resolve_claude_config_dir_path(raw: &str) -> Result<String> {
    let expanded = paths::expand_home(raw.trim());
    let path = PathBuf::from(&expanded);
    let absolute = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .context("resolve current directory for relative Claude config path")?
            .join(path)
    };
    let resolved = fs::canonicalize(&absolute)
        .with_context(|| format!("resolve Claude config dir {}", absolute.display()))?;
    Ok(resolved.to_string_lossy().into_owned())
}

pub(crate) fn resolve_codex_home_path(raw: &str) -> Result<String> {
    let expanded = paths::expand_home(raw.trim());
    let path = PathBuf::from(&expanded);
    let absolute = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .context("resolve current directory for relative Codex home path")?
            .join(path)
    };
    let resolved = fs::canonicalize(&absolute)
        .with_context(|| format!("resolve Codex home {}", absolute.display()))?;
    Ok(resolved.to_string_lossy().into_owned())
}

/// Configuration for the `resume` session-matcher. `resume` asks a small,
/// fast model which existing session matches a free-text query; this picks
/// that model. It intentionally has its *own* knob so you can point it at a
/// cheap/fast model (e.g. deepseek-v4 via pi).
#[derive(Debug, Clone, Serialize, Deserialize, Default, schemars::JsonSchema)]
pub struct ResumeConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_after_secs: Option<u64>,
    /// Model URI for the matcher:
    ///   "sidecar:<cli>[/<model>]" | "api://<provider>/<model>".
    /// `sidecar:pi/deepseek/deepseek-v4` runs `pi -p` headless against
    /// deepseek-v4. Unset turns the matcher off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Executable and arguments before the model-specific matcher flags.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// Extra environment handed to the spawned matcher CLI. The common case is
    /// selecting a specific account: a custom `claude` setup uses
    /// `CLAUDE_CONFIG_DIR` (work vs personal); codex uses `CODEX_HOME`; an
    /// `api://` model reads `ANTHROPIC_API_KEY` / `OPENAI_API_KEY` / etc.
    /// Without this, resume runs the bare CLI under whatever config is the
    /// default, which may have stale/absent credentials. Values expand a
    /// leading `~` and `$HOME`. Merged over the inherited environment.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

fn default_true() -> bool {
    true
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, schemars::JsonSchema)]
pub struct DaemonConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_feedback_notify: Option<String>,
    #[serde(default)]
    pub enabled: bool,
    /// an operator-owned launchd job, independent of the GUI login domain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_launchd: Option<ExternalLaunchdConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ExternalLaunchdConfig {
    pub target: String,
    pub definition: PathBuf,
    /// explicit wrapper argv before the installed `tm daemon serve` command.
    #[serde(default)]
    pub program_prefix: Vec<String>,
}

/// Session-lifecycle knobs. Today: when a *headless* agent (spawned with no
/// controlling TTY, e.g. via `tm _session`) finishes its one-shot prompt it
/// sits at an idle agent prompt forever — nothing reaps it, so `list`/the GUI
/// keep reporting it "active" for days. `idle_reap_minutes` ends such an agent
/// once it has been continuously idle (not awaiting an answer) for that long.
/// Unread mail gets the same grace window so the idle nudge can wake the agent,
/// but stale unread mail does not keep the agent alive forever. `0` disables
/// the reaper. Only headless, non-admin **agent** sessions are affected —
/// interactive sessions and parked admin/coordinator sessions are never reaped.
///
/// `terminal_close_grace` controls interactive terminal-window recovery.
/// closing the launching terminal detaches the agent. active work and prompts
/// awaiting an answer stay alive; the configured duration begins only after
/// the agent becomes idle, and new activity resets it. It accepts a compact
/// duration (`"30s"`, `"2m"`, `"4h"`, `"1d"`) or `"indefinite"`. Ctrl-C, a
/// normal harness exit, and explicit stop/SIGTERM do not enter this grace.
///
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct WorktreeConfig {
    /// Shell commands run in a new worktree after hydration.
    #[serde(default)]
    pub setup: Vec<String>,
    /// grace after the last session exits before automatic removal.
    /// absent leaves exit cleanup immediate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_idle: Option<String>,
    /// Idle grace before a clean published managed tree is removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean_idle: Option<String>,
    /// Idle grace before a dirty or unpublished managed tree is snapshotted and removed.
    /// The sweep also expires session and task claims on managed trees after this interval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dirty_idle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_expire_days: Option<u64>,
    /// Hours a released tree's edits, untracked work and ignored evidence stay
    /// in `~/.worktrees/.archive` before the sweep purges them. Regenerable
    /// ignored output is staged at retirement for background deletion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_expire_hours: Option<u64>,
    /// Hours retired source stays in `~/.worktrees/.trash` before the sweep
    /// drains it. Regenerable ignored output is staged for background deletion.
    /// `0` drains at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_expire_hours: Option<u64>,
    /// Maximum background deletion commands per sweep, including strip batches.
    #[serde(default = "default_worktree_cleanup_batch_size")]
    pub cleanup_batch_size: usize,
    /// When true, `tm run` creates a worktree unless `--in-place` is set.
    #[serde(default)]
    pub default_for_run: bool,
    /// Branch a new tree starts from, freshly fetched, when no base is given;
    /// absent uses main. A repository whose work lands on a queue branch ahead
    /// of main names that branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    /// Path patterns of ignored files (e.g. proof files) that force retention
    /// under `.archive` rather than being treated as purgeable caches in `.trash`.
    #[serde(default)]
    pub evidence_globs: Vec<String>,
    /// Most live managed trees one lane (the spawn tree under a root session)
    /// may hold in a project on this machine. A launch past it is refused and
    /// told which lane trees to join. Detached review trees do not count.
    /// Absent imposes no cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_per_lane: Option<usize>,
    /// explicit lane boundaries, matched by session id or slug while walking parents.
    /// without parent boundaries, absent or empty retains the complete spawn-tree root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_roots: Option<Vec<String>>,
    /// parents whose direct children start independent lanes, matched by id or slug.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_root_parents: Option<Vec<String>>,
}

impl Default for WorktreeConfig {
    fn default() -> Self {
        Self {
            setup: Vec::new(),
            exit_idle: None,
            clean_idle: None,
            dirty_idle: None,
            recovery_expire_days: None,
            archive_expire_hours: None,
            trash_expire_hours: None,
            cleanup_batch_size: default_worktree_cleanup_batch_size(),
            default_for_run: false,
            base_branch: None,
            evidence_globs: Vec::new(),
            max_per_lane: None,
            lane_roots: None,
            lane_root_parents: None,
        }
    }
}

impl WorktreeConfig {
    pub fn archive_expire_ms(&self) -> u64 {
        self.archive_expire_hours
            .map_or(u64::MAX, |hours| hours.saturating_mul(3_600_000))
    }

    pub fn trash_expire_ms(&self) -> u64 {
        self.trash_expire_hours
            .map_or(u64::MAX, |hours| hours.saturating_mul(3_600_000))
    }

    pub fn validate(&self) -> Result<()> {
        for (name, value) in [
            ("exit_idle", self.exit_idle.as_deref()),
            ("clean_idle", self.clean_idle.as_deref()),
            ("dirty_idle", self.dirty_idle.as_deref()),
        ] {
            if let Some(value) = value {
                crate::timeutil::parse_duration_ms(value)
                    .with_context(|| format!("invalid worktree.{name}"))?;
            }
        }
        Ok(())
    }
}

fn default_worktree_cleanup_batch_size() -> usize {
    32
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SessionConfig {
    /// All three idle knobs default to `0` (disabled): a fresh machine
    /// never reaps, compacts, or nudges idle sessions unless its operator
    /// opts in explicitly (a fleet sets them in `~/.team-machine/config/defaults.yaml`).
    /// Every consumer treats `0` as off.
    #[serde(default)]
    pub idle_reap_minutes: u64,
    #[serde(default)]
    pub idle_compact_minutes: u64,
    #[serde(default)]
    pub idle_nudge_minutes: u64,
    /// Idle time before telling a session that its finish was refused. Omit to skip the reminder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_refused_idle_ms: Option<u64>,
    /// Refused attempts allowed per idle action and activity epoch. Omit for a single attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_refusal_limit: Option<std::num::NonZeroUsize>,
    #[serde(default = "default_terminal_close_grace")]
    pub terminal_close_grace: String,
    /// Nice value every session on this machine starts at (0 leaves it
    /// alone). Set on a hub whose daemon serves the phone and the fleet
    /// links, so agent builds there lose the CPU to the daemon instead of
    /// stalling it. Unprivileged, so it can only lower priority.
    #[serde(default)]
    pub agent_nice: i32,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            idle_reap_minutes: 0,
            idle_compact_minutes: 0,
            idle_nudge_minutes: 0,
            finish_refused_idle_ms: None,
            idle_refusal_limit: None,
            terminal_close_grace: default_terminal_close_grace(),
            agent_nice: 0,
        }
    }
}

fn default_terminal_close_grace() -> String {
    "indefinite".to_string()
}

impl SessionConfig {
    /// `None` means no expiry. A zero duration is allowed as the explicit
    /// opt-out for people who want terminal close to end the worker at once.
    pub fn terminal_close_grace_duration(&self) -> Result<Option<Duration>> {
        let raw = self.terminal_close_grace.trim();
        if matches!(
            raw.to_ascii_lowercase().as_str(),
            "indefinite" | "forever" | "infinite"
        ) {
            return Ok(None);
        }
        let millis = crate::timeutil::parse_duration_ms(raw).with_context(|| {
            format!(
                "invalid session.terminal_close_grace `{raw}` (use a duration like `1h` or `indefinite`)"
            )
        })?;
        Ok(Some(Duration::from_millis(millis)))
    }
}

/// Configured repository paths are the authoritative project inventory.
/// Session history, running dev servers, temporary clones, and linked
/// worktrees do not create project rows. They remain addressable through their
/// own session, server, and worktree APIs.
///
/// Every entry in `paths` names one exact repository. `~` and `$HOME` expand.
/// Nothing walks above or below those paths. A background daemon must never
/// infer that the whole user home is a workspace root: even a shallow
/// enumeration is expensive on a development machine and can trigger macOS
/// privacy prompts.
/// How the inbox behaves for THIS user. The sender of an inbox item states
/// what it is (kind, thread, a severity hint); everything about how loudly it
/// arrives is decided here, by the person who has to read it.
///
/// That split is the fix for alert noise. An agent asking for `strong` is a
/// description of what it saw, never a claim on the user's attention, so a lane
/// that is known to be chatty can be turned down without touching the agent
/// that reports it.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct InboxConfig {
    /// How many items the inbox keeps before evicting the oldest. This is what
    /// makes it affordable to replicate item bodies for offline reading, so it
    /// is a real bound rather than a hint: at the 8 KB body cap the worst case
    /// is `max_items * 8 KB` of text. `0` disables eviction.
    #[serde(default = "default_inbox_max_items")]
    pub max_items: usize,
    /// First match wins. An item matching no rule is delivered silently, which
    /// makes silence the default and a push something a rule has to ask for.
    ///
    #[serde(default)]
    pub rules: Vec<InboxRule>,
    #[serde(default)]
    pub auto_open_max_age_ms: Option<u64>,
    #[serde(default)]
    pub share_read_grace_ms: Option<u64>,
    /// Unread age for alerting about mail to a standing agent with no live session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standing_mail_alert_after_ms: Option<u64>,
    /// Retention for completed file shares and abandoned attachment drafts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_share_retention_ms: Option<u64>,
}

impl Default for InboxConfig {
    fn default() -> Self {
        Self {
            max_items: default_inbox_max_items(),
            rules: Vec::new(),
            auto_open_max_age_ms: None,
            share_read_grace_ms: None,
            standing_mail_alert_after_ms: None,
            completed_share_retention_ms: None,
        }
    }
}

fn default_inbox_max_items() -> usize {
    500
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct InboxRule {
    #[serde(default, rename = "match")]
    pub match_on: InboxMatch,
    #[serde(default)]
    pub notify: InboxNotify,
    /// When set, this rule may hand the item to an agent. This is the ONLY way
    /// an inbox item reaches an agent automatically, and it is what the old
    /// always-on `tm app alert` delivery to the lane manager became.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalate: Option<InboxEscalate>,
}

/// An empty match matches everything, so a bare rule is a catch-all.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct InboxMatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
}

impl InboxMatch {
    pub fn matches(
        &self,
        kind: &str,
        project: Option<&str>,
        severity: Option<&str>,
        thread: &str,
    ) -> bool {
        let field = |want: &Option<String>, have: Option<&str>| match want {
            Some(want) => have == Some(want.as_str()),
            None => true,
        };
        field(&self.kind, Some(kind))
            && field(&self.project, project)
            && field(&self.severity, severity)
            && field(&self.thread, Some(thread))
    }
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum InboxNotify {
    /// Lands in the inbox and raises the badge. Nothing sounds.
    #[default]
    Silent,
    /// Sounds a notification on the user's devices.
    Push,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct InboxEscalate {
    /// Hand off once an item has collapsed this many identical repeats. This
    /// reads the same `repeat_count` the app shows as `×14`, so the user can
    /// see a rule approaching before it fires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_repeats: Option<u32>,
    /// Hand off once the item has gone this long unread. "Nobody has looked at
    /// this in twenty minutes" is the other honest reason to wake an agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub or_unresolved_minutes: Option<u64>,
    /// Who gets it. `lane_manager` resolves through the same routing an alert
    /// already used, so there is one implementation of "who owns this lane".
    pub to: String,
}

/// Auto-dev-server-discovery site settings. When a process on the machine
/// starts listening on a port in `auto_expose_ports`, the daemon
/// automatically publishes it as a browsable Team Machine site — no manual
/// `tm share <port>` needed. Empty by default (no auto-expose); a fleet
/// sets its dev-server ports in `~/.team-machine/config/defaults.yaml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SitesConfig {
    /// Ports to watch for auto-expose. Empty disables the scan.
    #[serde(default)]
    pub auto_expose_ports: Vec<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, schemars::JsonSchema)]
pub struct TasksConfig {
    /// days a closed task stays in the daemon's Zero and cloud task rows after
    /// its last update. `0` mirrors every task.
    #[serde(default)]
    pub mirror_closed_days: u64,
}

/// Transitional ended-session retention values. Live terminal bounds are
/// canonical `engine.yaml` settings; Phase 4 moves these remaining lifecycle
/// values into the session-retention service.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TerminalConfig {
    /// ended-session event and run log age; zero keeps local logs indefinitely.
    #[serde(default)]
    pub session_log_retention_days: u64,
    /// Ended-session delivery log retention. Zero keeps these logs.
    #[serde(default)]
    pub ended_delivery_log_retention_days: u64,
    /// Local raw PTY logs older than this many days are deleted for non-live
    /// sessions. `0` disables age-based retention.
    #[serde(default)]
    pub retention_days: u64,
    /// Reapable (ended) pty.log budget, in MiB. Live-session logs are excluded
    /// because they cannot be reaped while in use. A zero budget retains every
    /// log that passes the configured age limit.
    #[serde(default)]
    pub disk_budget_mb: u64,
    #[serde(default)]
    pub unused_log_grace_ms: u64,
    /// Arm the background reaper directly from config, with no reviewed
    /// `retention apply` handshake. When true the daemon's 5-minute sweep
    /// enforces the age/budget policy automatically. Deletion only ever touches
    /// ended, non-fresh logs and is re-validated per victim before removal.
    #[serde(default)]
    pub auto_reap: bool,
}

/// Cloudflare tunnel integration (`tm daemon tunnel`). When configured
/// with a PIN, the daemon can be reached from a phone via a
/// `*.trycloudflare.com` URL without Tailscale.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TunnelConfig {
    /// PIN (6-128 alphanumeric chars) required from clients via the
    /// the tunnel PIN header.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    #[schemars(skip)]
    pub pin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin_file: Option<String>,
    /// Auto-start the tunnel when the daemon starts. Defaults to true: a user
    /// who set a pin opted in to "make this reachable from my phone"; the
    /// supervisor handles cloudflared crashes via backoff, so leaving
    /// auto_start off just produces silent away-from-home outages — exactly
    /// what hit us when a stale config wrote `auto_start: false`.
    #[serde(default = "default_true")]
    pub auto_start: bool,
    /// Cloudflare-specific settings.
    #[serde(default)]
    pub cloudflare: CloudflareConfig,
    /// A stable public HTTPS endpoint for this daemon, advertised by
    /// `tm app connect` in preference to whatever ephemeral tunnel is running.
    /// Set this when the tunnel is managed outside Team Machine (a named Cloudflare
    /// tunnel under launchd, say): Team Machine has no `tunnel.info` for those, so
    /// without it `connect` emits only LAN/tailnet candidates and the QR is
    /// useless away from home.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
    /// Fixed port for the direct carrier, the auth proxy that serves the
    /// LAN/tailnet route. It is deliberately stable: the port is published to
    /// the fleet as a route candidate, and a random port silently invalidates
    /// every peer's cached candidate each time it is rebound.
    #[serde(default = "default_direct_carrier_port")]
    pub direct_carrier_port: u16,
}

fn default_direct_carrier_port() -> u16 {
    57_798
}

impl Default for TunnelConfig {
    fn default() -> Self {
        Self {
            pin: String::new(),
            pin_file: None,
            auto_start: true,
            cloudflare: CloudflareConfig::default(),
            public_url: None,
            direct_carrier_port: default_direct_carrier_port(),
        }
    }
}

/// Cloudflare-specific tunnel configuration. Two modes:
/// - "quick" (default): no account, ephemeral `*.trycloudflare.com` URL.
/// - "named": requires API provisioning, then runs by tunnel UUID + credentials.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CloudflareConfig {
    /// "quick" = no-account ephemeral; "named" = stable tunnel.
    #[serde(rename = "type")]
    pub cf_type: String,
    /// User-friendly Cloudflare tunnel name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_name: Option<String>,
    /// Cloudflare tunnel UUID. Named tunnels run by UUID so cert.pem is not required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_id: Option<String>,
    /// Locally written cloudflared credentials JSON path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials_file: Option<String>,
    /// Hostname for the named tunnel (optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
}

impl Default for CloudflareConfig {
    fn default() -> Self {
        Self {
            cf_type: "quick".to_string(),
            tunnel_name: None,
            tunnel_id: None,
            credentials_file: None,
            hostname: None,
        }
    }
}

#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
    schemars::JsonSchema,
)]
pub struct SpeechConfig {
    #[serde(default)]
    pub stt_engine: String,
    #[serde(default)]
    pub parakeet_api_url: String,
    #[serde(default)]
    pub whisper_model_size: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcription_model: Option<String>,
    /// HTTP(S) directory for uncached whisper.cpp model files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whisper_model_base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_dictionary: Vec<String>,
}

impl SpeechConfig {
    pub(crate) fn validate(&self) -> Result<()> {
        if !matches!(
            self.stt_engine.as_str(),
            "" | "system-speech" | "parakeet-ultra" | "phonon-2"
        ) {
            bail!("unknown speech engine `{}`", self.stt_engine);
        }
        if !matches!(
            self.whisper_model_size.as_str(),
            "" | "mini" | "small" | "medium"
        ) {
            bail!("unknown Whisper model size `{}`", self.whisper_model_size);
        }
        if self.stt_engine == "parakeet-ultra" && self.parakeet_api_url.trim().is_empty() {
            bail!("Parakeet API URL must not be empty");
        }
        if let Some(base) = &self.whisper_model_base_url {
            let url = reqwest::Url::parse(base).context("invalid speech.whisper_model_base_url")?;
            anyhow::ensure!(
                matches!(url.scheme(), "http" | "https")
                    && url.host().is_some()
                    && url.query().is_none()
                    && url.fragment().is_none(),
                "speech.whisper_model_base_url must be an HTTP(S) directory URL"
            );
        }
        Ok(())
    }
}

#[derive(
    Debug,
    Clone,
    Default,
    Serialize,
    Deserialize,
    PartialEq,
    Eq,
    utoipa::ToSchema,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactSyncMode {
    #[default]
    Off,
    Final,
    Debounced,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ArtifactsConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default)]
    pub capture: ArtifactCaptureConfig,
    #[serde(default)]
    pub sync: ArtifactSyncConfig,
    /// Profile bodies are intentionally left as JSON patches so profiles can
    /// stay partial: `{ "sync": { "default_destination": "client-r2" } }`.
    #[serde(default)]
    pub profiles: BTreeMap<String, Json>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ArtifactCaptureConfig {
    /// Register and optionally sync the raw PTY terminal lens.
    #[serde(default = "default_true")]
    pub terminal: bool,
    /// Register and optionally sync provider-native raw session files.
    #[serde(default)]
    pub provider_raw: bool,
    /// Register and optionally sync summary chunks/markdown.
    #[serde(default = "default_true")]
    pub summaries: bool,
}

impl Default for ArtifactCaptureConfig {
    fn default() -> Self {
        Self {
            terminal: true,
            provider_raw: false,
            summaries: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ArtifactSyncConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub default_destination: String,
    /// Sync mode for transformed Team Machine `events.jsonl`. The transformed
    /// event log is always written locally; this only controls remote sync.
    #[serde(default)]
    pub transformed: ArtifactSyncMode,
    #[serde(default)]
    pub terminal: ArtifactSyncMode,
    #[serde(default)]
    pub provider_raw: ArtifactSyncMode,
    #[serde(default)]
    pub summaries: ArtifactSyncMode,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub debounce_ms: u64,
    #[serde(default)]
    pub max_parallel: usize,
    #[serde(default)]
    pub rclone: String,
    #[serde(default)]
    pub destinations: BTreeMap<String, RcloneDestination>,
}

impl Default for ArtifactSyncConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            default_destination: String::new(),
            transformed: ArtifactSyncMode::Off,
            terminal: ArtifactSyncMode::Off,
            provider_raw: ArtifactSyncMode::Off,
            summaries: ArtifactSyncMode::Off,
            required: false,
            debounce_ms: 0,
            max_parallel: 0,
            rclone: String::new(),
            destinations: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
pub struct RcloneDestination {
    #[serde(default)]
    pub remote: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub extra_args: Vec<String>,
    /// Optional byte ceiling for this destination's remote namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ArtifactConfigOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_provider_raw: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_transformed: Option<ArtifactSyncMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_terminal: Option<ArtifactSyncMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_provider_raw: Option<ArtifactSyncMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_summaries: Option<ArtifactSyncMode>,
}

#[derive(PartialEq, Eq)]
struct GlobalConfigSources {
    tree: String,
    worktree: crate::config_engine::WorktreeSettings,
    artifact_profile: Option<String>,
}

impl Config {
    /// Load `~/.team-machine/config/config.yaml` if present, else return defaults.
    /// Env overrides applied last so callers can short-circuit.
    pub fn load() -> Result<Self> {
        Self::load_with_artifact_overrides(&ArtifactConfigOverrides::default())
    }

    /// Load global config plus a project `.team-machine/config.yaml`, if one is
    /// found by walking up from `cwd` to the repo root.
    pub fn load_for_cwd(cwd: &Path) -> Result<Self> {
        Self::load_for_cwd_with_artifact_overrides(cwd, &ArtifactConfigOverrides::default())
    }

    pub fn load_with_artifact_overrides(overrides: &ArtifactConfigOverrides) -> Result<Self> {
        Self::load_layers(None, overrides, false)
    }

    pub fn load_for_cwd_with_artifact_overrides(
        cwd: &Path,
        overrides: &ArtifactConfigOverrides,
    ) -> Result<Self> {
        Self::load_layers(Some(cwd), overrides, false)
    }

    pub(crate) fn load_for_worktree_setup(cwd: &Path) -> Result<Self> {
        Self::load_layers(Some(cwd), &ArtifactConfigOverrides::default(), true)
    }

    fn load_layers(
        cwd: Option<&Path>,
        overrides: &ArtifactConfigOverrides,
        checkout_config: bool,
    ) -> Result<Self> {
        static GLOBAL: Mutex<Option<(GlobalConfigSources, Config)>> = Mutex::new(None);
        let tree = crate::tree::global()?;
        let snapshot = crate::config_engine::runtime_global_snapshot()?;
        let worktree = snapshot
            .engine
            .as_ref()
            .map(|engine| engine.value.worktree.clone())
            .unwrap_or_default();
        // stamp before reading so an edit that races the parse invalidates it.
        let sources = cwd.is_none().then(|| GlobalConfigSources {
            tree: tree.stamp.clone(),
            worktree: worktree.clone(),
            artifact_profile: overrides.profile.clone(),
        });
        let cached = sources.as_ref().and_then(|sources| {
            GLOBAL
                .lock()
                .expect("global config cache poisoned")
                .as_ref()
                .filter(|(loaded, _)| loaded == sources)
                .map(|(_, config)| config.clone())
        });
        let mut config = if let Some(config) = cached {
            config
        } else {
            let config = Self::parse_layers(
                &tree.engine,
                cwd,
                checkout_config,
                &worktree,
                overrides.profile.as_deref(),
            )?;
            if let Some(sources) = sources {
                *GLOBAL.lock().expect("global config cache poisoned") =
                    Some((sources, config.clone()));
            }
            config
        };
        if let Some(tunnel) = config.tunnel.as_mut()
            && let Some(file) = tunnel.pin_file.as_deref()
        {
            let path = tunnel_pin_path(file)?;
            tunnel.pin = fs::read_to_string(&path)
                .with_context(|| format!("read {}", path.display()))?
                .trim()
                .to_string();
        }
        apply_artifact_overrides(&mut config.artifacts, overrides);
        Ok(config)
    }

    fn parse_layers(
        settings: &Json,
        cwd: Option<&Path>,
        checkout_config: bool,
        worktree: &crate::config_engine::WorktreeSettings,
        artifact_profile: Option<&str>,
    ) -> Result<Self> {
        let mut value = serde_json::to_value(Config::default())
            .context("serialize default config for layering")?;
        merge_json(&mut value, settings.clone());
        if let Some(cwd) = cwd
            && let Some(project_path) =
                crate::diag::startup_operation("config_project_resolution", cwd, || {
                    if checkout_config {
                        Ok(Some(cwd.join(".team-machine/config.yaml")))
                    } else {
                        project_config_path(cwd)
                    }
                })?
            && let Some(project) =
                crate::diag::startup_operation("config_project_yaml", &project_path, || {
                    read_config_file(&project_path)
                })?
        {
            merge_json(&mut value, project);
        }
        // managed values override only the fields they explicitly configure.
        merge_json(
            &mut value,
            serde_json::json!({
                "worktree": worktree,
            }),
        );
        apply_artifact_profile(&mut value, artifact_profile);
        let config: Config =
            serde_json::from_value(value).context("parse layered Team Machine config")?;
        config.worktree.validate()?;
        if config
            .resume
            .command
            .first()
            .is_some_and(|program| program.trim().is_empty())
        {
            bail!("resume.command requires an executable");
        }
        Ok(config)
    }

    /// Persist *only* the `tunnel` key back to `~/.team-machine/config/config.yaml`,
    /// preserving every other configured value. We deliberately do NOT
    /// round-trip the whole `Config`: doing so would freeze the resolved defaults.
    pub fn save_tunnel(&self) -> Result<()> {
        update_global_config(|_, object| {
            match &self.tunnel {
                Some(tunnel) => {
                    let mut stored = tunnel.clone();
                    if !stored.pin.is_empty() {
                        let name = stored
                            .pin_file
                            .get_or_insert_with(|| "tunnel-pin".to_string());
                        let path = tunnel_pin_path(name)?;
                        if fs::read(&path).ok().as_deref() != Some(stored.pin.as_bytes()) {
                            tm_machine::paths::atomic_write_private(&path, stored.pin.as_bytes())?;
                        }
                        stored.pin.clear();
                    }
                    object.insert("tunnel".to_string(), serde_json::to_value(stored)?);
                }
                None => {
                    object.remove("tunnel");
                }
            }
            Ok(())
        })
    }

    /// The model URI the `resume` matcher uses; empty turns the matcher off.
    pub fn resume_model_uri(&self) -> String {
        self.resume
            .model
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .to_string()
    }
}

pub fn load_speech_config() -> Result<SpeechConfig> {
    let speech = Config::load()?.speech;
    speech.validate()?;
    Ok(speech)
}

pub fn save_speech_config(speech: SpeechConfig) -> Result<SpeechConfig> {
    speech.validate()?;
    let speech_value = serde_json::to_value(&speech).context("serialize speech config")?;
    update_global_config(|_, object| {
        object.insert("speech".to_string(), speech_value);
        Ok(())
    })?;
    load_speech_config()
}

/// merge the mappings of a YAML preferences file into this machine's
/// `settings.json`, leaving every other key alone. the merged result must still
/// parse as a `Config`, otherwise nothing is written. returns the top-level keys applied.
pub fn apply_global_config_yaml(file: &Path) -> Result<Vec<String>> {
    let text = fs::read_to_string(file).with_context(|| format!("read {}", file.display()))?;
    let overlay: Json =
        serde_yaml::from_str(&text).with_context(|| format!("parse {}", file.display()))?;
    let keys = overlay
        .as_object()
        .context("preferences must be a YAML mapping")?
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    update_global_config(|_, object| {
        let mut merged = Json::Object(std::mem::take(object));
        merge_json(&mut merged, overlay);
        let mut layered = serde_json::to_value(Config::default())?;
        merge_json(&mut layered, merged.clone());
        serde_json::from_value::<Config>(layered).with_context(|| {
            format!("{} would not parse as Team Machine config", file.display())
        })?;
        if let Json::Object(merged) = merged {
            *object = merged;
        }
        Ok(())
    })?;
    Ok(keys)
}

fn read_config_file(path: &Path) -> Result<Option<Json>> {
    let read = if crate::diag::in_startup_progress() {
        bounded_startup_read(path, crate::config_engine::config_dir_startup_timeout())?
    } else {
        fs::read(path)
    };
    match read {
        Ok(bytes) => parse_config_bytes(path, &bytes).map(Some),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("read {}", path.display())),
    }
}

fn parse_config_bytes(path: &Path, bytes: &[u8]) -> Result<Json> {
    let value: Json =
        serde_yaml::from_slice(bytes).with_context(|| format!("parse {}", path.display()))?;
    if path
        .extension()
        .is_some_and(|extension| extension == "yaml")
    {
        anyhow::ensure!(
            value.pointer("/tunnel/pin").is_none(),
            "set tunnel.pin_file to a file in the local secrets directory"
        );
    }
    let _ = tm_machine::config_file::parse::<Config>(value.clone(), path)?;
    Ok(value)
}

/// a global or project JSON read during wrapper initialization runs off the
/// initializing thread; an external volume that stops responding fails with
/// its path instead of holding the spawn silence budget with no progress. a
/// blocked kernel call cannot be cancelled; the worker exits when it returns
/// or when the wrapper exits.
fn bounded_startup_read(path: &Path, silence: Duration) -> Result<std::io::Result<Vec<u8>>> {
    let owned = path.to_path_buf();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(fs::read(&owned));
    });
    match receiver.recv_timeout(silence) {
        Ok(read) => Ok(read),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            // derive the volume without querying the same filesystem that stalled.
            let volume = path
                .strip_prefix("/Volumes")
                .ok()
                .and_then(|relative| relative.components().next())
                .map(|name| Path::new("/Volumes").join(name))
                .unwrap_or_else(|| PathBuf::from("/"));
            bail!(
                "read {} made no progress for {silence:?}; possible slow storage on volume {} or a blocked reader",
                path.display(),
                volume.display(),
            )
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            bail!("JSON reader stopped before completing {}", path.display())
        }
    }
}

fn merge_json(base: &mut Json, overlay: Json) {
    match (base, overlay) {
        (Json::Object(base), Json::Object(overlay)) => {
            for (key, value) in overlay {
                match base.get_mut(&key) {
                    Some(existing) => merge_json(existing, value),
                    None => {
                        base.insert(key, value);
                    }
                }
            }
        }
        (base, overlay) => {
            *base = overlay;
        }
    }
}

fn apply_artifact_profile(value: &mut Json, override_profile: Option<&str>) {
    let selected = override_profile
        .map(str::to_string)
        .or_else(|| {
            value
                .get("artifacts")
                .and_then(|artifacts| artifacts.get("profile"))
                .and_then(Json::as_str)
                .map(str::to_string)
        })
        .filter(|profile| !profile.trim().is_empty());
    let Some(profile) = selected else {
        return;
    };
    let patch = value
        .get("artifacts")
        .and_then(|artifacts| artifacts.get("profiles"))
        .and_then(|profiles| profiles.get(&profile))
        .cloned();
    if let Some(patch) = patch
        && let Some(artifacts) = value.get_mut("artifacts")
    {
        merge_json(artifacts, patch);
    }
    if let Some(artifacts) = value.get_mut("artifacts").and_then(Json::as_object_mut) {
        artifacts.insert("profile".to_string(), Json::String(profile));
    }
}

fn apply_artifact_overrides(config: &mut ArtifactsConfig, overrides: &ArtifactConfigOverrides) {
    if let Some(profile) = &overrides.profile {
        config.profile = Some(profile.clone());
    }
    if let Some(destination) = &overrides.destination {
        config.sync.default_destination = destination.clone();
    }
    if let Some(capture_provider_raw) = overrides.capture_provider_raw {
        config.capture.provider_raw = capture_provider_raw;
    }
    if let Some(mode) = &overrides.sync_transformed {
        config.sync.transformed = mode.clone();
    }
    if let Some(mode) = &overrides.sync_terminal {
        config.sync.terminal = mode.clone();
    }
    if let Some(mode) = &overrides.sync_provider_raw {
        config.sync.provider_raw = mode.clone();
    }
    if let Some(mode) = &overrides.sync_summaries {
        config.sync.summaries = mode.clone();
    }
}

/// configuration belongs to the primary checkout; execution stays in its worktree.
pub(crate) fn config_resolution_cwd(cwd: &Path) -> Result<PathBuf> {
    let key = cwd.to_string_lossy();
    if let Some(resolved) = crate::diag::startup_memo_get::<PathBuf>("config_resolution", &key) {
        return Ok(resolved);
    }
    let resolved = resolve_config_cwd(cwd)?;
    crate::diag::startup_memo_insert("config_resolution", &key, resolved.clone());
    Ok(resolved)
}

fn resolve_config_cwd(cwd: &Path) -> Result<PathBuf> {
    crate::diag::startup_operation("config_resolution", cwd, || {
        let absolute = crate::diag::startup_operation("config_canonicalize", cwd, || {
            std::fs::canonicalize(cwd)
        })
        .unwrap_or_else(|_| cwd.to_path_buf());
        for dir in absolute.ancestors() {
            let marker = dir.join(".git");
            if crate::diag::startup_operation("config_git_file", &marker, || marker.is_file()) {
                let primary = crate::scope::primary_root(dir)
                    .with_context(|| format!("resolve primary checkout for {}", dir.display()))?;
                // submodules also have a .git file but are their own primary checkout.
                if !crate::bundle::is_same_dir(&primary, dir) {
                    return Ok(primary);
                }
                break;
            }
            if crate::diag::startup_operation("config_git_directory", &marker, || marker.is_dir()) {
                break;
            }
        }
        Ok(cwd.to_path_buf())
    })
}

pub(crate) fn project_config_path(cwd: &Path) -> Result<Option<PathBuf>> {
    let key = cwd.to_string_lossy();
    if let Some(found) = crate::diag::startup_memo_get::<Option<PathBuf>>("project_config", &key) {
        return Ok(found);
    }
    let found = project_config_path_uncached(cwd)?;
    crate::diag::startup_memo_insert("project_config", &key, found.clone());
    Ok(found)
}

fn project_config_path_uncached(cwd: &Path) -> Result<Option<PathBuf>> {
    let context = config_resolution_cwd(cwd)?;
    let mut current = Some(context.as_path());
    let filename = "config.yaml";
    while let Some(dir) = current {
        let candidate = dir.join(".team-machine").join(filename);
        if crate::diag::startup_operation("config_project_entry", &candidate, || {
            candidate.is_file()
        }) {
            return Ok(Some(candidate));
        }
        let marker = dir.join(".git");
        if crate::diag::startup_operation("config_git_entry", &marker, || marker.exists()) {
            break;
        }
        current = dir.parent();
    }
    Ok(None)
}

/// this machine's own settings, `~/.team-machine/settings.json`
pub fn config_path() -> Result<PathBuf> {
    crate::tree::local_settings_path()
}

fn tunnel_pin_path(file: &str) -> Result<PathBuf> {
    anyhow::ensure!(
        !file.is_empty()
            && file
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte)),
        "tunnel.pin_file must name a file in the local secrets directory"
    );
    Ok(paths::state_dir()?.join("secrets").join(file))
}

pub(crate) fn get_setting(key: Option<&str>) -> Result<i32> {
    let path = config_path()?;
    let mut settings = Json::Object(read_settings(&path)?.1);
    if let Some(tunnel) = settings.get_mut("tunnel").and_then(Json::as_object_mut) {
        tunnel.remove("pin");
    }
    let value = match key {
        Some(key) => settings
            .pointer(&setting_pointer(key)?)
            .with_context(|| format!("global setting `{key}` is unset"))?,
        None => &settings,
    };
    print!("{}", serde_yaml::to_string(value)?);
    Ok(0)
}

pub(crate) fn set_setting(key: &str, value: &str) -> Result<i32> {
    let path = config_path()?;
    let pointer = setting_pointer(key)?;
    let value: Json = serde_yaml::from_str(value).context("read YAML setting")?;
    let _lock = crate::tree::settings_lock()?;
    let mut settings = Json::Object(read_settings(&path)?.1);
    if let Some(target) = settings.pointer_mut(&pointer) {
        *target = value;
    } else {
        let (parents, key) = pointer.rsplit_once('/').expect("validated setting pointer");
        let mut target = &mut settings;
        for part in parents.split('/').skip(1) {
            let part = part.replace("~1", "/").replace("~0", "~");
            target = if let Json::Array(items) = target {
                part.parse::<usize>()
                    .ok()
                    .and_then(|index| items.get_mut(index))
            } else {
                target.as_object_mut().map(|map| {
                    map.entry(part)
                        .or_insert_with(|| Json::Object(Default::default()))
                })
            }
            .context("setting path does not refer to a mapping or list entry")?;
        }
        target
            .as_object_mut()
            .context("setting parent must be a mapping")?
            .insert(key.replace("~1", "/").replace("~0", "~"), value);
    }
    write_settings(&path, &settings)?;
    Ok(0)
}

pub(crate) fn edit_settings() -> Result<i32> {
    use std::io::Write;

    let path = config_path()?;
    let (original, object) = read_settings(&path)?;
    let mut edit = tempfile::Builder::new()
        .prefix("tm-config-")
        .suffix(".yaml")
        .tempfile()?;
    edit.write_all(serde_yaml::to_string(&object)?.as_bytes())?;
    let save = || -> Result<()> {
        crate::process_env::open_editor(edit.path())?;
        let updated: Json =
            serde_yaml::from_slice(&fs::read(edit.path())?).context("read edited YAML settings")?;
        if updated != Json::Object(object) {
            let _lock = crate::tree::settings_lock()?;
            anyhow::ensure!(
                read_settings(&path)?.0 == original,
                "settings changed while the editor was open"
            );
            write_settings(&path, &updated)?;
        }
        Ok(())
    };
    if let Err(error) = save() {
        let (_, path) = edit.keep().context("preserve the edited settings")?;
        return Err(error).context(format!("edited settings saved at {}", path.display()));
    }
    Ok(0)
}

fn setting_pointer(key: &str) -> Result<String> {
    anyhow::ensure!(!key.is_empty(), "setting key is empty");
    if key.starts_with('/') {
        return Ok(key.to_string());
    }
    let parts = key.split('.').collect::<Vec<_>>();
    anyhow::ensure!(
        parts.iter().all(|part| !part.is_empty()),
        "setting key has an empty segment"
    );
    Ok(parts
        .into_iter()
        .map(|part| format!("/{}", part.replace('~', "~0").replace('/', "~1")))
        .collect())
}

type SettingsDocument = (Option<Vec<u8>>, serde_json::Map<String, Json>);

fn read_settings(path: &Path) -> Result<SettingsDocument> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok((None, Default::default()));
        }
        Err(err) => return Err(err).with_context(|| format!("read {}", path.display())),
    };
    let object = serde_json::from_slice(&bytes)
        .with_context(|| format!("read settings in {}", path.display()))?;
    Ok((Some(bytes), object))
}

fn write_settings(path: &Path, settings: &Json) -> Result<()> {
    anyhow::ensure!(settings.is_object(), "settings must be a mapping");
    let updated = tm_machine::config_file::parse::<Config>(settings.clone(), path)?;
    updated.value.speech.validate()?;
    updated.value.worktree.validate()?;
    anyhow::ensure!(
        settings.pointer("/tunnel/pin").is_none(),
        "set tunnel.pin_file to a file in the local secrets directory"
    );
    if let Some(file) = updated.value.tunnel.and_then(|tunnel| tunnel.pin_file) {
        tunnel_pin_path(&file)?;
    }
    tm_machine::paths::atomic_write_private(path, &serde_json::to_vec_pretty(settings)?)?;
    crate::tree::forget();
    Ok(())
}

/// change this machine's `settings.json`; the result must still parse as a `Config`.
fn update_global_config<T>(
    update: impl FnOnce(&Path, &mut serde_json::Map<String, Json>) -> Result<T>,
) -> Result<T> {
    let path = crate::tree::local_settings_path()?;
    crate::tree::update_local_settings(|object| {
        let result = update(&path, object)?;
        let mut layered = serde_json::to_value(Config::default())?;
        merge_json(&mut layered, Json::Object(object.clone()));
        serde_json::from_value::<Config>(layered).with_context(|| {
            format!("{} would not parse as Team Machine config", path.display())
        })?;
        Ok(result)
    })
}

/// Resolution of a `resume.model` URI into a concrete matcher plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatcherPlan {
    /// Run a provider CLI headless.
    Sidecar {
        /// The CLI binary (e.g. "claude" or "codex").
        cli: String,
        /// Extra args (e.g. ["--model", "haiku"]).
        args: Vec<String>,
    },
    /// Call the provider API directly.
    Api { provider: String, model: String },
}

/// Parse a `resume.model` URI:
///   "sidecar:claude[/<model>]" | "sidecar:codex[/<model>]"
///   | "api://<provider>/<model>" | "<provider>/<model>" (legacy bare form)
pub fn resolve_model_uri(uri: &str) -> Result<MatcherPlan> {
    let uri = uri.trim();
    if uri.is_empty() || uri == "auto" {
        bail!("matcher model must select an explicit sidecar or API model");
    }

    if let Some(rest) = uri.strip_prefix("sidecar:") {
        let (cli, model) = match rest.split_once('/') {
            Some((c, m)) => (c.trim(), Some(m.trim())),
            None => (rest.trim(), None),
        };
        if cli.is_empty() {
            bail!("empty CLI in `sidecar:` model uri `{uri}`");
        }
        let args = model
            .filter(|model| !model.is_empty())
            .map(|model| vec!["--model".to_string(), model.to_string()])
            .unwrap_or_default();
        return Ok(MatcherPlan::Sidecar {
            cli: cli.to_string(),
            args,
        });
    }

    // Strip the canonical `api://` prefix; bare `<provider>/<model>` is also
    // accepted for backwards compatibility.
    let body = uri
        .strip_prefix("api://")
        .or_else(|| uri.strip_prefix("api:"))
        .unwrap_or(uri);

    let (provider, model) = body.split_once('/').with_context(|| {
        format!("model uri `{uri}` is not api://<provider>/<model> or sidecar:...")
    })?;
    let provider = provider.trim();
    let model = model.trim();
    if provider.is_empty() || model.is_empty() {
        bail!("malformed model uri `{uri}`");
    }
    Ok(MatcherPlan::Api {
        provider: provider.to_string(),
        model: model.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_json_read_names_a_blocked_file_instead_of_stalling() {
        // a fifo with no writer blocks the open inside fs::read the way a
        // hung external volume blocked config_project_yaml on stowe-64.
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("config.json");
        use std::os::unix::ffi::OsStrExt;
        let fifo_c = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);
        let start = std::time::Instant::now();
        let error = bounded_startup_read(&fifo, Duration::from_millis(50)).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("made no progress") && message.contains("config.json"),
            "names the blocked path: {message}"
        );
        assert!(start.elapsed() < Duration::from_secs(1));
        // release the worker blocked in open so the test leaves no thread behind.
        let _writer = std::fs::OpenOptions::new().write(true).open(&fifo).unwrap();
    }
}
