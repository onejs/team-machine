#![allow(clippy::disallowed_methods)] // see the repo-root clippy.toml
//! pure rule policy engine: nothing ships built in, everything allows without config.
//! recursive deletions fail closed unless all targets resolve strictly inside cwd.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub mod cron;
pub mod hooks;

/// canonical hook taxonomy; other harnesses map onto claude's names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
pub enum CanonicalEvent {
    PreToolUse,
    PostToolUse,
    UserPromptSubmit,
    Stop,
    Notification,
    SessionStart,
    SessionEnd,
}

impl CanonicalEvent {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "PreToolUse" | "pre_tool_use" | "pre-tool-use" => Self::PreToolUse,
            "PostToolUse" | "post_tool_use" | "post-tool-use" | "PostToolUseFailure" => {
                Self::PostToolUse
            }
            "UserPromptSubmit" | "user_prompt_submit" => Self::UserPromptSubmit,
            "Stop" | "SubagentStop" | "stop" => Self::Stop,
            "Notification" | "notification" => Self::Notification,
            "SessionStart" | "session_start" => Self::SessionStart,
            "SessionEnd" | "session_end" => Self::SessionEnd,
            // opencode plugin hooks.
            "tool.execute.before" => Self::PreToolUse,
            "tool.execute.after" => Self::PostToolUse,
            // pi extension events.
            "tool_call" => Self::PreToolUse,
            _ => return None,
        })
    }
}

/// What a matched rule decides. Ordered by severity — when several rules
/// match one input, the strongest action wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Allow,
    Log,
    Message,
    Warn,
    Interrupt,
    Block,
}

impl Action {
    fn severity(self) -> u8 {
        match self {
            Action::Allow => 0,
            Action::Log => 1,
            Action::Message => 2,
            Action::Warn => 3,
            Action::Interrupt => 4,
            Action::Block => 5,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Rule {
    #[serde(default)]
    pub on: Vec<CanonicalEvent>,
    #[serde(flatten)]
    pub fields: RuleFields,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct RuleFields {
    /// Substring, or `/regex/` (slash-delimited), matched against the tool
    /// command / input text.
    #[serde(rename = "match")]
    pub pattern: String,
    /// Optional tool/harness filter (case-insensitive). Empty = every tool.
    #[serde(default)]
    pub tools: Vec<String>,
    /// Shell-aware matching: the rule applies only to shell-command tools
    /// (unless `tools` says otherwise), and quoted spans are blanked before
    /// matching so a commit message or doc text that merely MENTIONS a
    /// guarded command doesn't trip it. executed strings handed to a shell,
    /// ssh, or another command carrier are decoded and matched recursively.
    #[serde(default)]
    pub shell_aware: bool,
    /// Optional working-directory filter (same substring-or-`/regex/` syntax
    /// as `match`), tested against the session/tool cwd. Lets a repo policy
    /// scope a rule to the primary checkout while leaving worktrees free. A
    /// rule with a `cwd` filter never matches an input whose cwd is unknown.
    #[serde(default)]
    pub cwd: Option<String>,
    /// match only when git reports this checkout uses the repository's common
    /// git directory. linked worktrees have a separate git directory.
    #[serde(default)]
    pub primary_checkout_only: bool,
    /// exempt a command after a proven `cd <outside> &&` from a cwd-scoped rule.
    #[serde(default)]
    pub allow_cd_outside_cwd: bool,
    /// Optional exception pattern (same syntax as `match`): when it also
    /// matches, the rule does not fire. This is how a rule expresses "block
    /// X except form Y" — the regex engine has no lookahead, so allowed
    /// forms are named here instead of contorted into the match pattern.
    #[serde(default)]
    pub unless: Option<String>,
    /// opt-in structural exception for exact-tip leased deletions only. the
    /// regex must match each full ref; updates and implicit leases stay guarded.
    #[serde(default)]
    pub allow_leased_ref_deletions: Option<String>,
    /// Opt-in path-aware exemption for a destructive-path shell rule (`rm
    /// -rf`): when every recursive+force `rm` in the command provably targets
    /// a path strictly inside the command's working directory, the rule does
    /// not fire. See the `rm_targets_confined` docs in this module for
    /// exactly what is walked and what still fails closed (`~`, variables,
    /// globs, `sudo`, a `cd` that widens scope, a working directory that is
    /// `/` or above the login home).
    #[serde(default)]
    pub allow_inside_cwd: bool,
    /// the rule does not fire for a session whose daemon-written record model
    /// and effort match `[privilege].allowed_models`, the one configured
    /// definition of a large model. an unknown or small model keeps the rule.
    #[serde(default)]
    pub unless_large_model: bool,
    /// the rule guards the agent's own turn (a foreground wait or loop), so it
    /// does not fire inside a script `tm wait --exec` runs detached.
    #[serde(default)]
    pub detached_ok: bool,
    /// Apply a shell-aware match and its exception to each command in a
    /// compound shell line separately.
    #[serde(default)]
    pub per_command: bool,
    /// like `allow_inside_cwd`, but a large model (see `unless_large_model`)
    /// may also delete literal paths anywhere that are not protected roots,
    /// ancestors of them, tracked primary-checkout content or the working
    /// directory's own chain. `sudo`, globs, variables and `find`/`xargs`
    /// deletions outside the working directory stay refused.
    #[serde(default)]
    pub allow_named_rm_for_large_model: bool,
    /// Additional protected roots (e.g. `["/tmp", "/var/folders"]`).
    /// Deletions targeting these roots or commands unable to prove containment outside them fail closed.
    /// Default system and login home roots are always protected.
    #[serde(default)]
    pub protected_roots: Vec<String>,
    /// with `allow_inside_cwd`, a delete whose every operand resolves strictly
    /// below one of these roots (`~/` expands to the login home) passes from
    /// any working directory. the roots themselves stay protected.
    #[serde(default)]
    pub scratch_roots: Vec<String>,
    pub action: Action,
    /// Human-readable reason, surfaced to the agent on deny / in the notice.
    #[serde(default)]
    pub say: Option<String>,
    /// For `action = "message"`: a canonical agent id or session reference
    /// that the caller resolves to a live session.
    #[serde(default)]
    pub to: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
pub struct HeavyCommandsPolicy {
    #[serde(default)]
    pub patterns: Vec<String>,
    #[serde(default)]
    pub exclude_patterns: Vec<String>,
    /// block a heavy command (other than a simulator claim or boot, which
    /// `scripts/sim-claim.sh` admits) unless it runs through
    /// `tm window run heavy`, so every agent's heavy work takes a window
    /// (plans/fleet-policy.md §3).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub require_window: bool,
}

/// commands that measure the machine they run on, judged where the `xcrun`
/// guard sends `xcrun xctrace`: a recording ingests every process on a busy
/// Mac, starving its co-tenants and spoiling its own numbers, so it runs only
/// inside a window held above it; analysis runs anywhere at a clamped priority.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
pub struct MeasurementPolicy {
    /// regexes over the shell-quoted command (`xcrun xctrace record ...`) that
    /// record a measurement. an agent runs one only inside a quiet or heavy
    /// window held by a process above it.
    #[serde(default)]
    pub record: Vec<String>,
    /// the form a refused recording should take; `{command}` is replaced by
    /// the refused command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_instead: Option<String>,
    /// regexes over the same text for trace analysis, which runs anywhere
    /// under `taskpolicy -c <analysis_clamp>`.
    #[serde(default)]
    pub analysis: Vec<String>,
    /// the `taskpolicy -c` clamp for analysis: utility, background or maintenance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis_clamp: Option<String>,
}

impl MeasurementPolicy {
    fn matches(patterns: &[String], command: &str) -> Result<bool> {
        for pattern in patterns {
            let regex = regex::Regex::new(pattern)
                .with_context(|| format!("measurement pattern `{pattern}` is not a regex"))?;
            if regex.is_match(command) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn records(&self, command: &str) -> Result<bool> {
        Self::matches(&self.record, command)
    }

    pub fn analysis_clamp_for(&self, command: &str) -> Result<Option<&str>> {
        let Some(clamp) = self.analysis_clamp.as_deref() else {
            return Ok(None);
        };
        anyhow::ensure!(
            matches!(clamp, "utility" | "background" | "maintenance"),
            "measurement analysis_clamp `{clamp}` is not utility, background or maintenance"
        );
        Ok(Self::matches(&self.analysis, command)?.then_some(clamp))
    }
}

#[derive(Debug, Clone, Deserialize, Default, schemars::JsonSchema)]
struct PolicyFile {
    #[serde(default)]
    budget: Option<BudgetPolicy>,
    #[serde(default, rename = "rule")]
    #[schemars(skip)]
    rules: Vec<Rule>,
    #[serde(skip)]
    executable_hooks: Vec<hooks::Hook>,
    #[serde(default)]
    runner: RunnerPolicy,
    #[serde(default)]
    heavy_commands: Option<HeavyCommandsPolicy>,
    #[serde(default)]
    privilege: Option<PrivilegePolicy>,
    #[serde(default)]
    measurement: Option<MeasurementPolicy>,
    #[serde(default)]
    models: Option<ModelSettings>,
    #[serde(default)]
    command_placement: Option<CommandPlacementLayer>,
    #[serde(default)]
    model_prices: Option<Vec<ModelPrice>>,
    #[serde(default)]
    mail: Option<MailPolicy>,
    #[serde(default)]
    owner_updates: Option<OwnerUpdatesPolicy>,
    #[serde(default)]
    context_notice: Option<ContextNoticePolicy>,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Serialize, Deserialize, utoipa::ToSchema, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum BudgetAction {
    Notify,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Serialize, Deserialize, utoipa::ToSchema, schemars::JsonSchema,
)]
pub struct SessionBudget {
    pub session_tokens: u64,
    pub on_limit: BudgetAction,
}

#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
struct BudgetPolicy {
    default: Option<SessionBudget>,
    #[serde(default)]
    agents: std::collections::BTreeMap<String, SessionBudget>,
    #[serde(default)]
    groups: std::collections::BTreeMap<String, SessionBudget>,
    exempt_agents: Option<Vec<String>>,
}

pub fn load_session_budget_for(
    cwd: &Path,
    agent: Option<&str>,
    group: Option<&str>,
) -> Result<Option<SessionBudget>> {
    let layers = load_policy_layers_for(cwd)?;
    let mut budgets = layers
        .iter()
        .rev()
        .filter_map(|layer| layer.budget.as_ref());
    if let Some(agent) = agent
        && let Some(exempt) = budgets
            .clone()
            .find_map(|budget| budget.exempt_agents.as_ref())
    {
        for pattern in exempt {
            if cached_regex(pattern)?.is_match(agent) {
                return Ok(None);
            }
        }
    }
    Ok(agent
        .and_then(|agent| {
            budgets
                .clone()
                .find_map(|budget| budget.agents.get(agent).copied())
        })
        .or_else(|| {
            group.and_then(|group| {
                budgets
                    .clone()
                    .find_map(|budget| budget.groups.get(group).copied())
            })
        })
        .or_else(|| budgets.find_map(|budget| budget.default)))
}

/// a note queued for live agents when a context deploy changes a managed file.
/// off unless `enabled` and not `paused`. `kinds` limits which managed kinds
/// (such as `prompts`) are reported; empty reports every kind. `max_diff_lines`
/// caps inline diffs before falling back to a summary-only pointer, and
/// `context_words` bounds surrounding words on edited lines.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ContextNoticePolicy {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub kinds: Vec<String>,
    #[serde(default)]
    pub max_diff_lines: Option<usize>,
    #[serde(default)]
    pub context_words: Option<usize>,
}

/// agent-mail delivery choices, both off unless the operator sets them.
/// `throttle_interval_ms` coalesces inbound agent mail per recipient;
/// `reply_window_ms` lets a recipient that itself sent mail to a sender hear
/// back from that sender immediately for that long.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema,
)]
pub struct MailPolicy {
    #[serde(default)]
    pub throttle_interval_ms: Option<u64>,
    #[serde(default)]
    pub reply_window_ms: Option<u64>,
}

/// which sessions send the last assistant message of each completed turn to
/// the owner when their own switch is unset, by the kind of actor that launched
/// them (`local_cli`, `human_device`, `agent_session`, `service`). empty sends
/// none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct OwnerUpdatesPolicy {
    #[serde(default)]
    pub final_messages_for: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ModelPrice {
    pub model_regex: String,
    pub input_per_million: f64,
    pub output_per_million: f64,
    pub cache_read_per_million: f64,
}

// a layer retains omission until merge, while callers receive resolved values.
#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
struct CommandPlacementLayer {
    rules: Option<Vec<CommandPlacementRule>>,
    route_mac_builds: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct CommandPlacementPolicy {
    #[serde(default)]
    pub rules: Vec<CommandPlacementRule>,
    #[serde(default)]
    pub route_mac_builds: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct CommandPlacementRule {
    pub command_regex: String,
    #[serde(default)]
    pub unless_regex: Option<String>,
    pub placement: WindowCommandPlacement,
}

#[derive(Debug, Clone, Deserialize, Default, schemars::JsonSchema)]
struct RunnerPolicy {
    #[serde(default)]
    blocked_models: Vec<BlockedModelRule>,
    #[serde(default)]
    withheld_actions: Vec<WithheldActionRule>,
    #[serde(default)]
    tier_rules: Vec<TierRule>,
    #[serde(default)]
    group_exclusions: Vec<GroupModelRule>,
}

/// model metadata chosen by the operator, reloaded for each command.
#[derive(Debug, Clone, Default, Serialize, schemars::JsonSchema)]
pub struct ModelSettings {
    pub ranks: Vec<ModelRank>,
    /// ascending size ladder: rows sharing a name form one rung and carry the
    /// model and effort patterns that run at it. a pair matching several rows
    /// takes the last match, so narrower rows follow broader ones. `None`
    /// means this layer did not specify a ladder, so layering keeps an
    /// earlier one; an explicitly empty ladder clears it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sizes: Option<Vec<ModelSize>>,
}

impl<'de> Deserialize<'de> for ModelSettings {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Input {
            // accept old installed policy files without retaining their aliases.
            #[serde(default, rename = "skill_aliases")]
            _legacy_skill_aliases: serde::de::IgnoredAny,
            #[serde(default)]
            ranks: Vec<ModelRank>,
            sizes: Option<Vec<ModelSize>>,
        }

        let input = Input::deserialize(deserializer)?;
        Ok(Self {
            ranks: input.ranks,
            sizes: input.sizes,
        })
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ModelRank {
    pub model_regex: String,
    pub rank: u8,
}

/// one rung of the configured size ladder (`[[models.sizes]]`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ModelSize {
    pub name: String,
    pub model_regex: String,
    #[serde(default)]
    pub effort_regex: Option<String>,
}

/// optional exclusions from configured groups; an empty group list means all groups.
#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct GroupModelRule {
    pub name: String,
    pub model_regex: String,
    #[serde(default)]
    pub groups: Vec<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ModelEffortRule {
    pub model_regex: String,
    #[serde(default)]
    pub effort_regex: Option<String>,
}

/// privileged-command restrictions are opt-in, with no compiled model ladder.
#[derive(Debug, Clone, Default, Deserialize, Serialize, schemars::JsonSchema)]
pub struct PrivilegePolicy {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub allowed_models: Vec<ModelEffortRule>,
    #[serde(default)]
    pub confirm_window_ms: u64,
    #[serde(default)]
    pub shim_confirm_runners: Vec<String>,
}

/// Authorization actions a session never holds while its model matches, even
/// when its permission set grants them (contributor models whose provider may
/// train on what they see, say, never get `computer.use`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct WithheldActionRule {
    pub name: String,
    pub model_regex: String,
    pub actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema, schemars::JsonSchema,
)]
pub struct BlockedModelRule {
    pub name: String,
    pub model_regex: String,
    pub use_instead: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub except_human: bool,
}

/// configurable admission for a model and optional effort pattern.
/// named-agent and documented-authority exceptions are explicit policy choices.
#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema, schemars::JsonSchema,
)]
pub struct TierRule {
    pub name: String,
    pub model_regex: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_regex: Option<String>,
    pub use_instead: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub except_human: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_named_agent: bool,
    /// allow a recorded owner quote or approved plan to authorize this tier.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_documented_authority: bool,
    /// when set, the rule binds only launches made by an agent session, and
    /// not one whose agent id matches this regex (the brains, the
    /// coordinator). people, services and daemon restarts are unaffected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_caller_except_regex: Option<String>,
    /// when true, an agent session whose own recorded model and effort match
    /// `[privilege].allowed_models` (the configured definition of large) is not
    /// bound: an agent may launch models of its own size and below.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unless_large_caller: bool,
    /// when set, documented authority bypasses this rule only for a target at
    /// most this many `[[models.sizes]]` rungs above the caller agent
    /// session's own size. absent keeps documented authority uncapped. only
    /// binds agent-session callers on their home machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority_sizes_above_caller: Option<u8>,
}

struct CompiledRule {
    rule: Rule,
    matcher: Matcher,
    cwd_matcher: Option<Matcher>,
    unless_matcher: Option<Matcher>,
    leased_ref_regex: Option<regex::Regex>,
}

enum Matcher {
    Substring(String),
    Regex(regex::Regex),
}

impl Matcher {
    /// `/.../` is a regex; anything else is a plain substring.
    fn regex(pattern: &str) -> Option<&str> {
        (pattern.len() >= 2 && pattern.starts_with('/') && pattern.ends_with('/'))
            .then(|| &pattern[1..pattern.len() - 1])
    }

    fn build(pattern: &str) -> Result<Matcher> {
        match Self::regex(pattern) {
            Some(inner) => Ok(Matcher::Regex(
                regex::Regex::new(inner)
                    .with_context(|| format!("invalid regex in policy rule: /{inner}/"))?,
            )),
            None => Ok(Matcher::Substring(pattern.to_string())),
        }
    }

    /// validate `build` syntax without compiling regex automata at config load time.
    fn check(pattern: &str) -> Result<()> {
        if let Some(inner) = Self::regex(pattern) {
            regex_syntax::parse(inner)
                .with_context(|| format!("invalid regex in policy rule: /{inner}/"))?;
        }
        Ok(())
    }

    fn is_match(&self, hay: &str) -> bool {
        match self {
            Matcher::Substring(s) => hay.contains(s.as_str()),
            Matcher::Regex(r) => r.is_match(hay),
        }
    }
}

pub struct Policy {
    rules: Vec<CompiledRule>,
    executable_hooks: Vec<hooks::Hook>,
    /// large-model list consulted by rules with `unless_large_model`.
    privilege: PrivilegePolicy,
    pub heavy_commands: HeavyCommandsPolicy,
    compiled_heavy_patterns: Vec<regex::Regex>,
    compiled_heavy_excludes: Vec<regex::Regex>,
}

#[derive(Debug, Clone)]
pub struct PolicyInput<'a> {
    pub event: CanonicalEvent,
    pub tool: Option<&'a str>,
    /// tool command, path, or stringified input matched against rules.
    pub command: Option<&'a str>,
    pub cwd: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub action: Action,
    pub reason: Option<String>,
    pub message_to: Option<String>,
}

type HookEvaluator = fn(&[hooks::Hook], &PolicyInput<'_>, Option<&PrivilegeCaller>) -> Verdict;
static HOOK_EVALUATOR: std::sync::OnceLock<HookEvaluator> = std::sync::OnceLock::new();

pub fn set_hook_evaluator(evaluator: HookEvaluator) {
    let _ = HOOK_EVALUATOR.set(evaluator);
}

static SESSION_ENDED: std::sync::OnceLock<fn(&str) -> bool> = std::sync::OnceLock::new();

/// ended-session check so the restore guard only protects live authors.
pub fn set_session_ended(ended: fn(&str) -> bool) {
    let _ = SESSION_ENDED.set(ended);
}

static PRESSURE_OFFER: std::sync::OnceLock<fn() -> Option<String>> = std::sync::OnceLock::new();

pub fn set_pressure_offer(offer: fn() -> Option<String>) {
    let _ = PRESSURE_OFFER.set(offer);
}

impl Verdict {
    pub fn strongest(self, other: Verdict) -> Verdict {
        if other.action.severity() > self.action.severity() {
            other
        } else {
            self
        }
    }

    pub fn allow() -> Verdict {
        Verdict {
            action: Action::Allow,
            reason: None,
            message_to: None,
        }
    }

    pub fn is_block(&self) -> bool {
        self.action == Action::Block
    }
}

impl Policy {
    pub fn empty() -> Policy {
        let heavy = HeavyCommandsPolicy::default();
        let compiled_heavy_patterns = compile_regex_list(&heavy.patterns);
        let compiled_heavy_excludes = compile_regex_list(&heavy.exclude_patterns);
        Policy {
            rules: Vec::new(),
            executable_hooks: Vec::new(),
            privilege: PrivilegePolicy::default(),
            heavy_commands: heavy,
            compiled_heavy_patterns,
            compiled_heavy_excludes,
        }
    }

    pub fn set_heavy_commands(&mut self, heavy_commands: HeavyCommandsPolicy) {
        self.compiled_heavy_patterns = compile_regex_list(&heavy_commands.patterns);
        self.compiled_heavy_excludes = compile_regex_list(&heavy_commands.exclude_patterns);
        self.heavy_commands = heavy_commands;
    }

    pub fn from_toml(raw: &str) -> Result<Policy> {
        let file: PolicyFile = toml::from_str(raw).context("parse policy toml")?;
        validate_policy_settings(&file)?;
        validate_blocked_model_rules(&file.runner.blocked_models)?;
        validate_withheld_action_rules(&file.runner.withheld_actions)?;
        validate_tier_rules(&file.runner.tier_rules)?;
        let mut policy = Policy::compile(file.rules)?;
        policy.set_heavy_commands(file.heavy_commands.unwrap_or_default());
        policy.privilege = file.privilege.unwrap_or_default();
        Ok(policy)
    }

    pub fn from_guards(path: &Path, guards: serde_json::Value) -> Result<Policy> {
        let hooks = guards
            .as_array()
            .context("guards must be a list")?
            .iter()
            .map(|guard| {
                let mut hook = guard.clone();
                if let Some(fields) = hook.as_object_mut() {
                    fields.insert("on".into(), "tool.before".into());
                    fields.insert("action".into(), "block".into());
                }
                hook
            })
            .collect::<Vec<_>>();
        Self::from_hooks(path, serde_json::json!({ "hooks": hooks }))
    }

    pub fn from_hooks(path: &Path, document: serde_json::Value) -> Result<Policy> {
        let file = hooks::HookFile::from_value(path, document)?.policy;
        let mut policy = Policy::compile(file.rules)?;
        policy.set_heavy_commands(file.heavy_commands.unwrap_or_default());
        policy.privilege = file.privilege.unwrap_or_default();
        Ok(policy)
    }

    pub fn validate_portable_toml(raw: &str) -> Result<()> {
        let file: PolicyFile = toml::from_str(raw).context("parse policy toml")?;
        validate_policy_settings(&file)?;
        Self::validate_portable_rules(&file.rules)?;
        Policy::check_rules(&file.rules)
    }

    fn validate_portable_rules(rules: &[Rule]) -> Result<()> {
        let fixed_home = regex::Regex::new(r"/(?:Users|home)/[A-Za-z0-9._-]+(?:/|\b)")
            .expect("portable policy path regex");
        let machine_id =
            regex::Regex::new(r"\bmc-[a-z0-9]{6,}\b").expect("portable policy machine id regex");
        for (index, rule) in rules.iter().enumerate() {
            for (field, value) in [
                ("match", Some(rule.fields.pattern.as_str())),
                ("cwd", rule.fields.cwd.as_deref()),
                ("unless", rule.fields.unless.as_deref()),
            ] {
                let Some(value) = value else {
                    continue;
                };
                let normalized = value.replace("\\/", "/");
                if fixed_home.is_match(&normalized) {
                    anyhow::bail!(
                        "portable policy rule {} {field} contains a machine-specific home path",
                        index + 1
                    );
                }
                if machine_id.is_match(&normalized) {
                    anyhow::bail!(
                        "portable policy rule {} {field} contains a stable machine id",
                        index + 1
                    );
                }
            }
        }
        Ok(())
    }

    /// load user then repo policy; malformed layers log and fail open.
    pub fn load_for(cwd: &Path) -> Policy {
        let mut rules = Vec::new();
        let mut executable_hooks = Vec::new();
        let mut heavy_commands = HeavyCommandsPolicy::default();
        let mut privilege = PrivilegePolicy::default();
        match load_loaded_policy_layers_for(cwd) {
            Ok(layers) => {
                for layer in layers {
                    rules.splice(0..0, layer.rules.iter().cloned());
                    executable_hooks.splice(0..0, layer.executable_hooks.iter().cloned());
                    if let Some(heavy) = layer.heavy_commands.clone() {
                        heavy_commands = heavy;
                    }
                    if let Some(configured) = layer.privilege.clone() {
                        privilege = configured;
                    }
                }
            }
            Err(error) => tracing::warn!("policy: {error:#}; no rules active"),
        }
        let mut policy = Policy::compile(rules).unwrap_or_else(|e| {
            tracing::warn!("policy: {e:#}; no rules active");
            Policy::empty()
        });
        policy.executable_hooks = executable_hooks;
        policy.set_heavy_commands(heavy_commands);
        policy.privilege = privilege;
        policy
    }

    pub(crate) fn check_rules(rules: &[Rule]) -> Result<()> {
        for rule in rules {
            anyhow::ensure!(
                !rule.fields.per_command || rule.fields.shell_aware,
                "per_command requires shell_aware"
            );
            for pattern in [
                Some(&rule.fields.pattern),
                rule.fields.cwd.as_ref(),
                rule.fields.unless.as_ref(),
            ]
            .into_iter()
            .flatten()
            {
                Matcher::check(pattern)?;
            }
            if let Some(pattern) = &rule.fields.allow_leased_ref_deletions {
                anyhow::ensure!(
                    rule.fields.shell_aware,
                    "leased ref deletions require shell_aware"
                );
                regex_syntax::parse(&format!(r"\A(?:{pattern})\z"))
                    .context("invalid leased deletion ref regex")?;
            }
        }
        Ok(())
    }

    fn compile(rules: Vec<Rule>) -> Result<Policy> {
        Self::check_rules(&rules)?;
        let mut compiled = Vec::with_capacity(rules.len());
        for rule in rules {
            let matcher = Matcher::build(&rule.fields.pattern)?;
            let cwd_matcher = rule.fields.cwd.as_deref().map(Matcher::build).transpose()?;
            let unless_matcher = rule
                .fields
                .unless
                .as_deref()
                .map(Matcher::build)
                .transpose()?;
            let leased_ref_regex = rule
                .fields
                .allow_leased_ref_deletions
                .as_ref()
                .map(|pattern| {
                    regex::Regex::new(&format!(r"\A(?:{pattern})\z"))
                        .context("invalid leased deletion ref regex")
                })
                .transpose()?;
            compiled.push(CompiledRule {
                rule,
                matcher,
                cwd_matcher,
                unless_matcher,
                leased_ref_regex,
            });
        }
        let heavy = HeavyCommandsPolicy::default();
        let compiled_heavy_patterns = compile_regex_list(&heavy.patterns);
        let compiled_heavy_excludes = compile_regex_list(&heavy.exclude_patterns);
        Ok(Policy {
            rules: compiled,
            executable_hooks: Vec::new(),
            privilege: PrivilegePolicy::default(),
            heavy_commands: heavy,
            compiled_heavy_patterns,
            compiled_heavy_excludes,
        })
    }

    pub fn evaluate(&self, input: &PolicyInput) -> Verdict {
        self.evaluate_for(input, None)
    }

    /// evaluate for a known caller; `None` counts as small for `unless_large_model`.
    pub fn evaluate_for(&self, input: &PolicyInput, caller: Option<&PrivilegeCaller>) -> Verdict {
        let large = || caller.is_some_and(|caller| caller.effective_allowed(&self.privilege));
        let shell_commands = input
            .command
            .map(mask_literal_message_args)
            .map(|command| executed_shell_commands(command, true));
        let mut best: Option<&CompiledRule> = None;
        for cr in &self.rules {
            let matches = if cr.rule.fields.shell_aware {
                shell_commands.as_ref().is_some_and(|commands| {
                    commands.iter().any(|command| {
                        if cr.rule.fields.detached_ok && command.detached {
                            return false;
                        }
                        let matches = |text, context| {
                            cr.matches(
                                &PolicyInput {
                                    event: input.event,
                                    tool: input.tool,
                                    command: Some(text),
                                    cwd: input.cwd,
                                },
                                command.remote,
                                command.remote_cwd.as_deref(),
                                context,
                                &large,
                            )
                        };
                        if cr.rule.fields.per_command {
                            unquoted_command_pieces(&command.text)
                                .into_iter()
                                .any(|piece| matches(piece, piece))
                        } else {
                            matches(&command.text, &command.context)
                        }
                    })
                })
            } else {
                cr.matches(input, false, None, input.command.unwrap_or(""), &large)
            };
            if !matches {
                continue;
            }
            let stronger = match best {
                None => true,
                Some(b) => cr.rule.fields.action.severity() > b.rule.fields.action.severity(),
            };
            if stronger {
                best = Some(cr);
            }
        }
        let verdict = match best {
            Some(cr) => Verdict {
                action: cr.rule.fields.action,
                reason: cr.rule.fields.say.clone(),
                message_to: cr.rule.fields.to.clone(),
            },
            None => Verdict::allow(),
        };

        if verdict.is_block() {
            return verdict;
        }

        // admission needs unmasked operands; rule matching masks literals separately.
        if input.event == CanonicalEvent::PreToolUse
            && input.tool.is_none_or(is_shell_tool)
            && !self.compiled_heavy_patterns.is_empty()
            && let Some(command) = input.command
        {
            let commands = executed_shell_commands(command.to_owned(), false);
            for cmd in commands
                .iter()
                .filter(|cmd| !cmd.remote && !cmd.single_frame_ffmpeg)
            {
                for piece in unquoted_command_pieces(&cmd.text) {
                    let Some(kind) = self.classify_heavy_text(piece, !cmd.direct) else {
                        continue;
                    };
                    if let Some(heavy_verdict) = self.heavy_placement(kind, piece, input.cwd)
                        && heavy_verdict.is_block()
                    {
                        return heavy_verdict;
                    }
                }
            }
        }

        verdict
    }

    pub fn check_heavy_placement(&self, command: &str, cwd: Option<&str>) -> Option<Verdict> {
        let kind = self.classify_heavy(command)?;
        self.heavy_placement(kind, command, cwd)
    }

    fn heavy_placement(
        &self,
        kind: HeavyCommandKind,
        command: &str,
        cwd: Option<&str>,
    ) -> Option<Verdict> {
        // an existing TM_WINDOW already carries resource admission.
        if std::env::var_os("TM_WINDOW").is_some() {
            return None;
        }

        if is_heavy_override_active(command) {
            tm_machine::paths::log_heavy_override(command, cwd);
            eprintln!(
                "[team-machine] TM_ALLOW_HEAVY override active: running heavy command locally"
            );
            return None;
        }

        let rerun = format!(
            "Rerun as `tm run --window heavy -- {}`: it runs the job on a machine that admits it (here, another Mac, or the Linux builder; a heavy window never queues: a refused heavy admission exits 75 at once); nobody needs to approve it",
            command.trim()
        );

        if self.heavy_commands.require_window && kind != HeavyCommandKind::Simulator {
            tm_machine::paths::record_heavy_refusal();
            return Some(Verdict {
                action: Action::Block,
                reason: Some(format!(
                    "heavy commands on this machine run in a resource window. {rerun}"
                )),
                message_to: None,
            });
        }

        if !tm_machine::paths::is_daemon_alive() {
            eprintln!("[team-machine] heavy command allowed: local daemon is unreachable");
            return Some(Verdict::allow());
        }

        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let cache = match tm_machine::machine::read_fresh_placement_cache(now_ms) {
            Ok(cache) => cache,
            Err(why) => {
                eprintln!("[team-machine] heavy command allowed: {why}");
                return Some(Verdict::allow());
            }
        };
        let Some(floor) = cache.local_heavy_minimum_idle_percent else {
            eprintln!(
                "[team-machine] heavy command allowed: the local daemon publishes no heavy idle floor"
            );
            return Some(Verdict::allow());
        };
        let local_idle = cache.local_cpu_idle_percent.unwrap_or(100.0);

        // refuse heavy work outside a window when the box is already below floor.
        if local_idle < floor {
            tm_machine::paths::record_heavy_refusal();
            let mut reason = format!(
                "{} is at {:.1}% CPU idle, under its {:.0}% heavy-work floor. {rerun}",
                cache.local_machine_label, local_idle, floor,
            );
            if let Some(offer) = PRESSURE_OFFER.get().and_then(|offer| offer()) {
                reason.push('\n');
                reason.push_str(&offer);
            }
            return Some(Verdict {
                action: Action::Block,
                reason: Some(reason),
                message_to: None,
            });
        }

        Some(Verdict::allow())
    }

    pub fn classify_heavy(&self, command: &str) -> Option<HeavyCommandKind> {
        if self.compiled_heavy_patterns.is_empty() {
            return None;
        }
        executed_shell_commands(command.to_owned(), false)
            .iter()
            .filter(|cmd| !cmd.remote && !cmd.single_frame_ffmpeg)
            .find_map(|cmd| {
                unquoted_command_pieces(&cmd.text)
                    .into_iter()
                    .find_map(|piece| self.classify_heavy_text(piece, !cmd.direct))
            })
    }

    // `reparse_exempt` is false for a transparent-wrapper child: its text is
    // argv joined with spaces, so quote boundaries are gone and the exemption
    // comes from the parsed argv (`ShellCommand::single_frame_ffmpeg`).
    fn classify_heavy_text(&self, command: &str, reparse_exempt: bool) -> Option<HeavyCommandKind> {
        if reparse_exempt && is_single_frame_ffmpeg(command) {
            return None;
        }
        let stripped = strip_quoted(command);
        let command = stripped.as_str();
        // drop lookup-only segments (`command -v`, `type`); uncertain syntax fails closed.
        let owned;
        let mut command = command;
        let parsed = split_shell_segments_detailed(command);
        if let Some(segments) = parsed.as_ref()
            && segments.iter().any(is_discovery_only_segment)
        {
            let kept: Vec<String> = segments
                .iter()
                .filter(|segment| !segment.words.is_empty() && !is_discovery_only_segment(segment))
                .map(|segment| segment.words.join(" "))
                .collect();
            if kept.is_empty() {
                return None;
            }
            owned = kept.join(" ");
            command = &owned;
        }
        // match exclusions against argv only for single substitution-free commands.
        let exclusion_argv = parsed.as_ref().and_then(|segments| {
            let [segment] = segments.as_slice() else {
                return None;
            };
            (!segment.runs_substitution.iter().any(|runs| *runs)).then(|| segment.words.join(" "))
        });
        for re in &self.compiled_heavy_excludes {
            if re.is_match(command)
                || exclusion_argv
                    .as_ref()
                    .is_some_and(|argv| re.is_match(argv))
            {
                return None;
            }
        }
        for (i, re) in self.compiled_heavy_patterns.iter().enumerate() {
            if re.is_match(command) {
                let pattern = self
                    .heavy_commands
                    .patterns
                    .get(i)
                    .map(String::as_str)
                    .unwrap_or("");
                let kind = classify_kind(command, pattern);
                // exempt only the ffmpeg pattern when no input opens.
                if pattern.to_ascii_lowercase().contains("ffmpeg") && !ffmpeg_opens_input(command) {
                    continue;
                }
                return Some(kind);
            }
        }
        None
    }
}

// inspect raw argv so quoted frame flags cannot exempt a transcode.
fn is_single_frame_ffmpeg(command: &str) -> bool {
    let Some(segments) = split_shell_segments_detailed(command) else {
        return false;
    };
    let [segment] = segments.as_slice() else {
        return false;
    };
    is_single_frame_ffmpeg_segment(segment)
}

fn is_single_frame_ffmpeg_segment(segment: &ShellSegment) -> bool {
    if segment.runs_substitution.iter().any(|runs| *runs) {
        return false;
    }
    let Some((_, start)) = skip_transparent_wrappers(segment) else {
        return false;
    };
    let words = &segment.words[start..];
    if words
        .first()
        .is_none_or(|word| shell_word_name(word) != "ffmpeg")
    {
        return false;
    }
    let mut args = &words[1..];
    let mut input = false;
    let mut single_frame = false;
    let mut output = false;
    let mut no_audio = false;
    let mut image_format = true;
    while let Some((arg, rest)) = args.split_first() {
        args = rest;
        match arg.as_str() {
            "-y" | "-n" | "-nostdin" | "-hide_banner" | "-sn" | "-dn" => {}
            "-an" => no_audio = true,
            "-i" | "-frames:v" | "-frames:v:0" | "-vframes" | "-ss" | "-sseof" | "-loglevel"
            | "-v" | "-vf" | "-filter:v" | "-filter_complex" | "-f" | "-q:v" | "-qscale:v"
            | "-c:v" | "-vcodec" | "-threads" | "-update" | "-map" | "-vsync" | "-fps_mode" => {
                let Some((value, rest)) = args.split_first() else {
                    return false;
                };
                args = rest;
                match arg.as_str() {
                    "-i" => {
                        if input || output {
                            return false;
                        }
                        input = true;
                        // frame limits before -i belong to the input, not the output.
                        single_frame = false;
                        no_audio = false;
                        image_format = true;
                    }
                    "-f" => image_format = matches!(value.as_str(), "image2" | "image2pipe"),
                    "-frames:v" | "-frames:v:0" | "-vframes" => single_frame = value == "1",
                    _ => {}
                }
            }
            _ if arg.starts_with('-') => return false,
            _ => {
                // video frame limits do not bound a muxed audio stream.
                let image = image_format
                    && std::path::Path::new(arg)
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| {
                            matches!(
                                ext.to_ascii_lowercase().as_str(),
                                "png" | "jpg" | "jpeg" | "webp" | "avif" | "bmp" | "tiff"
                            )
                        });
                if !input || !single_frame || output || (!image && !no_audio) {
                    return false;
                }
                output = true;
                single_frame = false;
            }
        }
    }
    output
}

/// false only for parsed invocations with no `-i`; unparsed commands stay heavy.
fn ffmpeg_opens_input(command: &str) -> bool {
    let Some(segments) = split_shell_segments_detailed(command) else {
        return true;
    };
    let mut saw_ffmpeg = false;
    for segment in &segments {
        if segment.runs_substitution.iter().any(|runs| *runs) {
            return true;
        }
        let Some((_, start)) = skip_transparent_wrappers(segment) else {
            continue;
        };
        let Some(args) = ffmpeg_args_from(&segment.words[start..]) else {
            continue;
        };
        saw_ffmpeg = true;
        if args.iter().any(|arg| arg == "-i" || arg.starts_with("-i=")) {
            return true;
        }
    }
    // fail closed if matched ffmpeg wasn't found in parsed argv.
    !saw_ffmpeg
}

fn ffmpeg_args_from(words: &[String]) -> Option<&[String]> {
    let mut idx = 0;
    while words
        .get(idx)
        .is_some_and(|word| matches!(shell_word_name(word), "xcrun" | "builtin"))
    {
        idx += 1;
    }
    if words
        .get(idx)
        .is_some_and(|word| shell_word_name(word) == "ffmpeg")
    {
        Some(&words[idx + 1..])
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeavyCommandKind {
    Simulator,
    Generic,
}

fn compile_regex_list(patterns: &[String]) -> Vec<regex::Regex> {
    patterns
        .iter()
        .filter_map(|p| match regex::Regex::new(p) {
            Ok(r) => Some(r),
            Err(e) => {
                tracing::warn!("policy: invalid regex pattern `{p}`: {e}");
                None
            }
        })
        .collect()
}

/// true for lookup-only commands (`command -v/-V`, `type`, `which`, `hash`) and help/version queries;
/// reads parser provenance so executed substitutions fail closed.
fn is_discovery_only_segment(segment: &ShellSegment) -> bool {
    let words = &segment.words;
    let runs = &segment.runs_substitution;
    if runs.len() != words.len() || runs.iter().any(|runs| *runs) {
        return false;
    }
    let mut idx = 0;
    while words.get(idx).is_some_and(|word| is_env_assignment(word)) {
        idx += 1;
    }
    // `builtin` adds no execution of its own; what matters is its operand.
    if words
        .get(idx)
        .is_some_and(|word| shell_word_name(word) == "builtin")
    {
        idx += 1;
        while words.get(idx).is_some_and(|word| is_env_assignment(word)) {
            idx += 1;
        }
    }
    let Some(program) = words.get(idx) else {
        return false;
    };
    let program = shell_word_name(program);
    if matches!(program, "type" | "which" | "hash") {
        return true;
    }
    // help or version queries print metadata only; any other flag fails closed.
    let tool = if program == "xcrun" { idx + 1 } else { idx };
    let args = words.get(tool + 1..).unwrap_or_default();
    if !args.is_empty()
        && args
            .iter()
            .all(|word| is_help_or_version_flag(word.as_str()))
    {
        return true;
    }
    if let Some((first, rest)) = args.split_first()
        && (first.as_str() == "help" || is_help_flag(first.as_str()))
        && rest
            .iter()
            .all(|word| is_help_or_version_flag(word.as_str()) || is_help_topic(word.as_str()))
    {
        return true;
    }
    if let Some((last, head)) = args.split_last()
        && is_help_flag(last.as_str())
        && !head.is_empty()
        && head.iter().all(|word| {
            word.as_str() == "help"
                || is_help_or_version_flag(word.as_str())
                || is_help_topic(word.as_str())
        })
    {
        return true;
    }
    if program != "command" {
        return false;
    }
    is_command_lookup(&words[idx + 1..])
}

/// `-help` is xcodebuild's spelling; `-v` is excluded (often verbose).
fn is_help_flag(word: &str) -> bool {
    matches!(word, "--help" | "-h" | "-help")
}

fn is_help_or_version_flag(word: &str) -> bool {
    is_help_flag(word) || matches!(word, "-version" | "--version" | "-V")
}

/// any leading dash (including `--`) fails closed so args stay work, not topics.
fn is_help_topic(word: &str) -> bool {
    !word.starts_with('-')
}

/// true when `command` uses `-v`/`-V` before `--`; `command -- foo` still runs `foo`.
fn is_command_lookup(tail: &[String]) -> bool {
    let mut saw_lookup = false;
    for word in tail {
        if word == "--" {
            break;
        }
        if word.len() > 1 && word.starts_with('-') {
            if word[1..].chars().any(|c| c == 'v' || c == 'V') {
                saw_lookup = true;
            }
        } else {
            break;
        }
    }
    saw_lookup
}

fn classify_kind(command: &str, pattern: &str) -> HeavyCommandKind {
    let lower_cmd = command.to_ascii_lowercase();
    let lower_pat = pattern.to_ascii_lowercase();
    if lower_pat.contains("xcodebuild") || lower_cmd.contains("xcodebuild") {
        HeavyCommandKind::Generic
    } else if lower_pat.contains("simctl")
        || lower_cmd.contains("simctl")
        || lower_pat.contains("simulator")
        || lower_cmd.contains("simulator")
        || lower_pat.contains("sim-claim")
        || lower_cmd.contains("sim-claim")
    {
        HeavyCommandKind::Simulator
    } else {
        HeavyCommandKind::Generic
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WindowCommandPlacement {
    Local,
    Remote,
    Portable,
    /// goes to automatic execution for heavy admission; stays local for quiet timing.
    Probe,
    /// needs macOS developer tools from checkout alone; any eligible Mac can run it.
    Mac,
    /// narrow bounded probe: runs locally under resource admission beside heavy slots.
    Narrow,
    /// bounded utility: runs in place without a quiet or heavy window.
    Exempt,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacJob {
    NotMac,
    AnyMac,
    ThisMac(String),
}

const MAC_BUILD_TOOLS: &[&str] = &[
    "xcodebuild",
    "pod",
    "xcrun",
    "gradlew",
    "gradle",
    "fastlane",
];
const MAC_DEVICE_TOOLS: &[&str] = &[
    "adb",
    "emulator",
    "open",
    "maestro",
    "osascript",
    "screencapture",
    "mac-resize-capture",
];
const MACHINE_PATH_MARKS: &[&str] = &[
    "/Users/",
    "~/",
    "$HOME",
    "${HOME}",
    "/tmp",
    "/private/",
    "/var/folders",
    "$TMPDIR",
    "${TMPDIR}",
    "/Volumes/",
];

/// allow running on another Mac only when all paths stay in checkout and no device tool runs.
pub fn mac_job(command: &str) -> MacJob {
    fn simple_commands(command: &str, depth: usize, out: &mut Vec<Vec<String>>) -> bool {
        if depth == 8 {
            return false;
        }
        let Some(segments) = split_shell_segments_detailed(command) else {
            return false;
        };
        for segment in segments
            .into_iter()
            .filter(|segment| !segment.words.is_empty())
        {
            if let Some(children) = executed_segments(&segment) {
                for child in children {
                    if child.remote || !simple_commands(&child.script, depth + 1, out) {
                        return false;
                    }
                }
            } else {
                out.push(segment.words);
            }
        }
        true
    }
    fn program(words: &[String]) -> &[String] {
        let mut words = words;
        while words.first().is_some_and(|word| is_env_assignment(word)) {
            words = &words[1..];
        }
        match words.first().map(|word| shell_word_name(word)) {
            Some("bundle") if words.get(1).is_some_and(|word| word == "exec") => &words[2..],
            Some("npx" | "bunx") => &words[1..],
            _ => words,
        }
    }
    let mut commands = Vec::new();
    if !simple_commands(command, 0, &mut commands) {
        let named = command
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .any(|word| MAC_BUILD_TOOLS.contains(&word));
        return if named {
            MacJob::ThisMac(
                "its shell shape (a heredoc, substitution or subshell) cannot be read to prove it builds from the checkout alone".into(),
            )
        } else {
            MacJob::NotMac
        };
    }
    let mut builds = false;
    for words in &commands {
        let words = program(words);
        let Some(name) = words.first().map(|word| shell_word_name(word)) else {
            continue;
        };
        if MAC_DEVICE_TOOLS.contains(&name) {
            return MacJob::ThisMac(format!("`{name}` drives this machine's devices or apps"));
        }
        let args = &words[1..];
        if !MAC_BUILD_TOOLS.contains(&name) {
            continue;
        }
        if name == "xcrun"
            && args
                .iter()
                .any(|arg| matches!(arg.as_str(), "simctl" | "devicectl" | "xctrace"))
        {
            return MacJob::ThisMac("it drives this machine's simulators or devices".into());
        }
        // a compiler driver launched through xcrun builds only the files it is given, so it needs no checkout copy.
        if name == "xcrun"
            && args.first().is_some_and(|arg| {
                matches!(
                    shell_word_name(arg),
                    "swiftc" | "swift" | "swift-frontend" | "clang" | "clang++"
                )
            })
        {
            continue;
        }
        // only the tool's own metadata arguments exempt it from build routing.
        let metadata_args =
            if name == "xcrun" && args.first().is_some_and(|arg| !arg.starts_with('-')) {
                &args[1..]
            } else {
                args
            };
        if !metadata_args.is_empty()
            && metadata_args.iter().all(|arg| {
                matches!(
                    arg.as_str(),
                    "-version" | "--version" | "-showsdks" | "-list" | "-help" | "--help"
                )
            })
        {
            continue;
        }
        // these flags make xcodebuild print and exit whatever else is named, so no build runs.
        if name == "xcodebuild"
            && args.iter().any(|arg| {
                matches!(
                    arg.as_str(),
                    "-showBuildSettings"
                        | "-showBuildSettingsForIndex"
                        | "-showdestinations"
                        | "-showTestPlans"
                )
            })
        {
            continue;
        }
        builds = true;
        if name == "xcodebuild" {
            if args
                .iter()
                .any(|arg| matches!(arg.as_str(), "test" | "test-without-building"))
            {
                return MacJob::ThisMac(
                    "`xcodebuild test` runs on this machine's simulators".into(),
                );
            }
            if args.windows(2).any(|pair| {
                pair[0] == "-destination" && (pair[1].contains("id=") || pair[1].contains("name="))
            }) {
                return MacJob::ThisMac(
                    "its -destination names one simulator; `generic/platform=iOS Simulator` builds anywhere".into(),
                );
            }
        }
        if matches!(name, "gradlew" | "gradle")
            && args.iter().any(|arg| {
                let task = arg.rsplit(':').next().unwrap_or(arg);
                task.starts_with("install") || task.starts_with("connected")
            })
        {
            return MacJob::ThisMac("its Gradle task installs onto this machine's devices".into());
        }
    }
    if !builds {
        return MacJob::NotMac;
    }
    if let Some(mark) = MACHINE_PATH_MARKS
        .iter()
        .find(|mark| names_machine_path(command, mark))
    {
        return MacJob::ThisMac(format!(
            "it names a path on this machine (`{mark}`); run it from the checkout with relative paths and print its output instead of writing it elsewhere"
        ));
    }
    MacJob::AnyMac
}

pub fn needs_console_aqua(command: &str) -> bool {
    match mac_job(command) {
        MacJob::ThisMac(reason) => {
            reason.contains("devices or apps")
                || reason.contains("simulators or devices")
                || reason.contains("`xcodebuild test`")
                || reason.contains("names one simulator")
                || reason.contains("installs onto this machine's devices")
        }
        MacJob::NotMac | MacJob::AnyMac => false,
    }
}

pub fn needs_agent_screen_recording(command: &str) -> bool {
    if !command.contains("screencapture") && !command.contains("mac-resize-capture") {
        return false;
    }
    executed_shell_commands(command.to_owned(), false)
        .iter()
        .filter(|script| !script.remote)
        .filter_map(|script| split_shell_segments_detailed(&script.text))
        .flatten()
        .any(|segment| {
            if is_discovery_only_segment(&segment) {
                return false;
            }
            let Some((_, start)) = skip_transparent_wrappers(&segment) else {
                return false;
            };
            let Some((program, args)) = segment.words[start..].split_first() else {
                return false;
            };
            match shell_word_name(program) {
                "screencapture" | "mac-resize-capture" | "mac-resize-capture.swift" => true,
                "swift" => args
                    .first()
                    .is_some_and(|script| shell_word_name(script) == "mac-resize-capture.swift"),
                "bun" => args.first().is_some_and(|script| {
                    shell_word_name(script) == "mac-frame-bench.ts"
                        && args[1..]
                            .iter()
                            .any(|arg| shell_word_name(arg) == "mac-resize-capture")
                }),
                _ => false,
            }
        })
}

/// match path marks at word start so checkout-relative `scripts/tmp/x` stays allowed.
fn names_machine_path(command: &str, mark: &str) -> bool {
    command.match_indices(mark).any(|(at, _)| {
        command[..at].chars().next_back().is_none_or(|before| {
            !(before.is_alphanumeric() || matches!(before, '_' | '.' | '-' | '/'))
        })
    })
}

pub fn load_command_placement_for(cwd: &Path) -> Result<CommandPlacementPolicy> {
    let mut policy = CommandPlacementPolicy::default();
    for layer in load_policy_layers_for(cwd)? {
        if let Some(configured) = layer.command_placement.clone() {
            overlay_command_placement(&mut policy, configured);
        }
    }
    Ok(policy)
}

fn overlay_command_placement(
    policy: &mut CommandPlacementPolicy,
    configured: CommandPlacementLayer,
) {
    if configured.route_mac_builds.is_none() && configured.rules.is_none() {
        *policy = CommandPlacementPolicy::default();
        return;
    }
    if let Some(route_mac_builds) = configured.route_mac_builds {
        policy.route_mac_builds = route_mac_builds;
    }
    let Some(rules) = configured.rules else {
        return;
    };
    if rules.is_empty() {
        policy.rules.clear();
    }
    for rule in rules {
        match policy
            .rules
            .iter_mut()
            .find(|existing| existing.command_regex == rule.command_regex)
        {
            Some(existing) => *existing = rule,
            None => policy.rules.push(rule),
        }
    }
}

pub fn window_command_placement(command: &str) -> Result<WindowCommandPlacement> {
    let policy = load_command_placement_for(&std::env::current_dir()?)?;
    Ok(window_command_placement_with_policy(command, &policy))
}

/// strip placement-neutral bun runtime flags for matching only; argv runs intact.
fn normalize_bun_placement_words(words: &[String]) -> Vec<String> {
    if !words
        .first()
        .is_some_and(|word| shell_word_name(word) == "bun")
    {
        return words.to_vec();
    }
    const VALUE_FLAGS: &[&str] = &["--conditions", "--preload"];
    fn skip_flags(words: &[String], mut idx: usize) -> usize {
        while idx < words.len() {
            let word = &words[idx];
            if word == "--" {
                break;
            }
            if word
                .split_once('=')
                .is_some_and(|(flag, _)| VALUE_FLAGS.contains(&flag))
            {
                idx += 1;
                continue;
            }
            if VALUE_FLAGS.contains(&word.as_str()) {
                idx += 1;
                if idx < words.len() {
                    idx += 1;
                }
                continue;
            }
            break;
        }
        idx
    }
    let mut idx = skip_flags(words, 1);
    let mut out = vec![words[0].clone()];
    if words.get(idx).is_some_and(|word| word == "run") {
        out.push(words[idx].clone());
        idx = skip_flags(words, idx + 1);
    }
    out.extend_from_slice(&words[idx..]);
    out
}

/// strip system bin prefixes only, leaving repo script paths intact.
fn system_command_words(words: &[String]) -> Vec<String> {
    const SYSTEM_BINS: &[&str] = &[
        "/bin/",
        "/sbin/",
        "/usr/bin/",
        "/usr/sbin/",
        "/usr/local/bin/",
        "/opt/homebrew/bin/",
    ];
    let mut out = words.to_vec();
    if let Some(first) = out.first_mut()
        && let Some(name) = SYSTEM_BINS.iter().find_map(|dir| first.strip_prefix(dir))
        && !name.contains('/')
    {
        *first = name.to_string();
    }
    out
}

pub fn window_command_placement_with_policy(
    command: &str,
    policy: &CommandPlacementPolicy,
) -> WindowCommandPlacement {
    fn classify(
        command: &str,
        policy: &CommandPlacementPolicy,
        depth: usize,
    ) -> WindowCommandPlacement {
        use WindowCommandPlacement::Local;
        if depth == 8 {
            return Local;
        }
        let Some(segments) = split_shell_segments_detailed(command) else {
            return Local;
        };
        if let [segment] = segments.as_slice() {
            return classify_segment(segment, policy, depth);
        }
        let mut chain = WindowCommandPlacement::Exempt;
        for segment in &segments {
            if segment.separator == ShellSeparator::Background {
                return Local;
            }
            match classify_segment(segment, policy, depth) {
                WindowCommandPlacement::Exempt => {}
                WindowCommandPlacement::Narrow => chain = WindowCommandPlacement::Narrow,
                _ => return Local,
            }
        }
        chain
    }
    fn classify_segment(
        segment: &ShellSegment,
        policy: &CommandPlacementPolicy,
        depth: usize,
    ) -> WindowCommandPlacement {
        use WindowCommandPlacement::{Local, Remote};
        // slice words and provenance together across `mise exec --`.
        let owned;
        let segment = if segment
            .words
            .first()
            .is_some_and(|word| shell_word_name(word) == "mise")
            && segment.words.get(1).is_some_and(|word| word == "exec")
        {
            let Some(separator) = segment.words.iter().position(|word| word == "--") else {
                return Local;
            };
            let (Some(words), Some(runs)) = (
                segment.words.get(separator + 1..),
                segment.runs_substitution.get(separator + 1..),
            ) else {
                return Local;
            };
            owned = ShellSegment {
                separator: segment.separator,
                words: words.to_vec(),
                runs_substitution: runs.to_vec(),
            };
            &owned
        } else {
            segment
        };
        let words = segment.words.as_slice();
        if words
            .first()
            .is_some_and(|word| shell_word_name(word) == "tm")
            && (words.get(1).is_some_and(|word| word == "exec") || tm_run_machine(&words[1..]))
        {
            return Remote;
        }
        let rendered = normalize_bun_placement_words(&system_command_words(words)).join(" ");
        for rule in &policy.rules {
            let matched = regex::Regex::new(&rule.command_regex)
                .is_ok_and(|pattern| pattern.is_match(&rendered));
            let excepted = rule.unless_regex.as_ref().is_some_and(|pattern| {
                regex::Regex::new(pattern).is_ok_and(|pattern| pattern.is_match(&rendered))
            });
            if matched && !excepted {
                return rule.placement;
            }
        }
        if let Some(children) = executed_segments(segment) {
            if children.iter().any(|child| child.remote) {
                return Remote;
            }
            let Some(first) = children.into_iter().next() else {
                return Local;
            };
            // keep parsed argv for wrapper children; joining would lose word boundaries.
            if first.direct
                && let Some((_, idx)) = skip_transparent_wrappers(segment)
            {
                let child = ShellSegment {
                    separator: segment.separator,
                    words: segment.words[idx..].to_vec(),
                    runs_substitution: segment.runs_substitution[idx..].to_vec(),
                };
                return classify_segment(&child, policy, depth + 1);
            }
            return classify(&first.script, policy, depth + 1);
        }
        Local
    }
    match classify(command, policy, 0) {
        WindowCommandPlacement::Local
            if policy.route_mac_builds && mac_job(command) == MacJob::AnyMac =>
        {
            WindowCommandPlacement::Mac
        }
        placement => placement,
    }
}

fn is_heavy_override_active(command: &str) -> bool {
    if std::env::var("TM_ALLOW_HEAVY")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
        || std::env::var("TM_LOCAL_HEAVY")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
    {
        return true;
    }
    let trimmed = command.trim_start();
    trimmed.starts_with("TM_ALLOW_HEAVY=1")
        || trimmed.starts_with("TM_LOCAL_HEAVY=1")
        || trimmed.contains(" TM_ALLOW_HEAVY=1")
        || trimmed.contains(" TM_LOCAL_HEAVY=1")
}

struct ShellCommand {
    text: String,
    context: String,
    remote: bool,
    remote_cwd: Option<String>,
    direct: bool,
    // detached under `tm wait --exec`.
    detached: bool,
    // parsed argv preserves quote boundaries for one-frame extraction.
    single_frame_ffmpeg: bool,
}

#[derive(Clone)]
enum ChildCwd {
    Inherit,
    Set(Option<String>),
}

struct ExecutedChild {
    script: String,
    remote: bool,
    direct: bool,
    cwd: ChildCwd,
}

/// decode carrier scripts recursively through the rule matcher.
fn executed_shell_commands(command: String, mask_literals: bool) -> Vec<ShellCommand> {
    const MAX_DEPTH: usize = 8;
    let mut commands = vec![ShellCommand {
        context: command.clone(),
        text: command,
        remote: false,
        remote_cwd: None,
        direct: false,
        detached: false,
        single_frame_ffmpeg: false,
    }];
    let mut cursor = 0;
    let mut depths = vec![0];
    while cursor < commands.len() {
        let depth = depths[cursor];
        if depth < MAX_DEPTH
            && let Some(segments) = split_shell_segments_detailed(&commands[cursor].text)
        {
            for segment in segments {
                let detached = commands[cursor].detached
                    || skip_transparent_wrappers(&segment).is_some_and(|(_, idx)| {
                        segment
                            .words
                            .get(idx)
                            .is_some_and(|word| shell_word_name(word) == "tm")
                            && segment
                                .words
                                .get(idx + 1)
                                .is_some_and(|word| word == "wait")
                    });
                for child in executed_segments(&segment).into_iter().flatten() {
                    let script = if mask_literals {
                        mask_literal_message_args(&child.script)
                    } else {
                        child.script
                    };
                    let remote_cwd = match child.cwd {
                        ChildCwd::Inherit => commands[cursor].remote_cwd.clone(),
                        ChildCwd::Set(cwd) => cwd,
                    };
                    commands.push(ShellCommand {
                        context: if child.direct {
                            commands[cursor].context.clone()
                        } else {
                            script.clone()
                        },
                        text: script,
                        remote: child.remote || commands[cursor].remote,
                        remote_cwd,
                        direct: child.direct,
                        detached,
                        single_frame_ffmpeg: child.direct
                            && is_single_frame_ffmpeg_segment(&segment),
                    });
                    depths.push(depth + 1);
                }
            }
        }
        cursor += 1;
    }
    commands
}

/// returns `(wrapper_start, target_cmd_idx)`, preserving argv quote boundaries.
fn skip_transparent_wrappers(segment: &ShellSegment) -> Option<(usize, usize)> {
    let words = &segment.words;
    let runs = &segment.runs_substitution;
    let mut idx = 0;
    while words.get(idx).is_some_and(|word| is_env_assignment(word)) {
        idx += 1;
    }
    let original = idx;
    loop {
        match shell_word_name(words.get(idx)?) {
            "sudo" | "doas" => {
                idx += 1;
                skip_carrier_flags(
                    words,
                    &mut idx,
                    &[
                        "-u",
                        "-g",
                        "-h",
                        "-p",
                        "-C",
                        "-T",
                        "-r",
                        "-t",
                        "--user",
                        "--group",
                        "--host",
                        "--prompt",
                        "--close-from",
                        "--command-timeout",
                        "--role",
                        "--type",
                    ],
                );
            }
            "env" => {
                let env = idx;
                idx += 1;
                skip_env_flags(words, &mut idx).then_some(())?;
                while words.get(idx).is_some_and(|word| is_env_assignment(word)) {
                    idx += 1;
                }
                if idx == words.len() {
                    return Some((original, env));
                }
            }
            "command" => {
                idx += 1;
                // skip `command -v` only when provenance shows no substitution executes.
                let inert = runs.len() == words.len()
                    && runs
                        .get(idx..)
                        .is_some_and(|tail| !tail.iter().any(|runs| *runs));
                if is_command_lookup(&words[idx..]) && inert {
                    return None;
                }
                skip_leading_flags(words, &mut idx);
            }
            "nohup" | "time" => {
                idx += 1;
                skip_leading_flags(words, &mut idx);
            }
            "nice" => {
                idx += 1;
                skip_nice_flags(words, &mut idx).then_some(())?;
            }
            "timeout" => {
                idx += 1;
                skip_timeout_args(words, &mut idx).then_some(())?;
            }
            "exec" => {
                idx += 1;
                skip_exec_args(words, &mut idx).then_some(())?;
            }
            "xargs" => {
                idx += 1;
                skip_carrier_flags(
                    words,
                    &mut idx,
                    &[
                        "-E",
                        "-I",
                        "-L",
                        "-n",
                        "-P",
                        "-s",
                        "--eof",
                        "--replace",
                        "--max-lines",
                        "--max-args",
                        "--max-procs",
                        "--max-chars",
                        "--delimiter",
                    ],
                );
            }
            _ => break,
        }
    }
    Some((original, idx))
}

/// extract child scripts from executor calls, tracking ssh path scope.
fn executed_segments(segment: &ShellSegment) -> Option<Vec<ExecutedChild>> {
    let words = &segment.words;
    let (original, mut idx) = skip_transparent_wrappers(segment)?;
    let name = shell_word_name(words.get(idx)?);
    if name == "ssh" {
        let mut options = std::collections::HashMap::new();
        let mut host = false;
        idx += 1;
        while let Some(word) = words.get(idx) {
            if word == "--" {
                idx += 1;
                break;
            }
            let Some(flags) = word.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
                if !host {
                    host = true;
                    idx += 1;
                    continue;
                }
                break;
            };
            for (offset, flag) in flags.char_indices() {
                if matches!(flag, 'G' | 'V' | 'Q') {
                    return None;
                }
                if "BbcDEeFIiJLlmOoPpRSWw".contains(flag) {
                    let value = if offset + flag.len_utf8() < flags.len() {
                        &flags[offset + flag.len_utf8()..]
                    } else {
                        idx += 1;
                        words.get(idx)?
                    };
                    if flag == 'o' {
                        let value = value.trim_start();
                        let end = value
                            .find(|c: char| c == '=' || c.is_ascii_whitespace())
                            .unwrap_or(value.len());
                        let key = value[..end].to_ascii_lowercase();
                        let value = value[end..]
                            .trim_start()
                            .strip_prefix('=')
                            .unwrap_or(&value[end..])
                            .trim_start();
                        // ssh takes the first value for each option. proxy jump
                        // and proxy command also exclude one another.
                        if !matches!(key.as_str(), "proxycommand" | "proxyjump")
                            || !(options.contains_key("proxycommand")
                                || options.contains_key("proxyjump"))
                        {
                            options.entry(key).or_insert_with(|| value.to_owned());
                        }
                    } else if flag == 'J'
                        && !(options.contains_key("proxycommand")
                            || options.contains_key("proxyjump"))
                    {
                        options.insert("proxyjump".to_owned(), value.to_owned());
                    }
                    break;
                }
            }
            idx += 1;
        }
        if !host {
            let destination = words.get(idx)?;
            if destination.starts_with('-') {
                return None;
            }
            idx += 1;
        }
        let mut children = Vec::new();
        for key in ["proxycommand", "localcommand", "knownhostscommand"] {
            if key == "localcommand"
                && options
                    .get("permitlocalcommand")
                    .is_some_and(|value| value == "no")
            {
                continue;
            }
            if let Some(script) = options.get(key).filter(|value| value.as_str() != "none") {
                children.push(ExecutedChild {
                    script: script.clone(),
                    remote: false,
                    direct: false,
                    cwd: ChildCwd::Inherit,
                });
            }
        }
        let script = words.get(idx..)?.join(" ");
        if !script.is_empty() {
            children.push(ExecutedChild {
                script,
                remote: true,
                direct: false,
                cwd: ChildCwd::Set(None),
            });
        } else if let Some(script) = options
            .get("remotecommand")
            .filter(|value| value.as_str() != "none")
        {
            children.push(ExecutedChild {
                script: script.clone(),
                remote: true,
                direct: false,
                cwd: ChildCwd::Set(None),
            });
        }
        return (!children.is_empty()).then_some(children);
    }
    if is_shell_interpreter(name) {
        return shell_script(&words[idx..]).map(|script| {
            vec![ExecutedChild {
                script,
                remote: false,
                direct: false,
                cwd: ChildCwd::Inherit,
            }]
        });
    }
    if name == "tm" && words.get(idx + 1).is_some_and(|word| word == "wait") {
        return tm_wait_script(&words[idx + 2..]).map(|script| {
            vec![ExecutedChild {
                script,
                remote: false,
                direct: false,
                cwd: ChildCwd::Inherit,
            }]
        });
    }
    if name == "tm"
        && words
            .get(idx + 1)
            .is_some_and(|word| word == "run" || word == "r")
        && words.get(idx + 2).is_some_and(|word| word == "local")
    {
        let rest = words.get(idx + 3..)?;
        let rest_runs = segment.runs_substitution.get(idx + 3..)?;
        let script = if rest.first().is_some_and(|word| word == "-c") {
            rest.get(1)?.clone()
        } else {
            let skip = usize::from(rest.first().is_some_and(|word| word == "--"));
            let args = rest.get(skip..)?;
            let runs = rest_runs.get(skip..)?;
            args.iter()
                .zip(runs)
                .map(|(word, runs)| {
                    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./=:@%+,".contains(c);
                    if *runs || word.is_empty() || word.chars().all(plain) {
                        word.clone()
                    } else {
                        format!("'{}'", word.replace('\'', "'\\''"))
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        };
        return (!script.is_empty()).then(|| {
            vec![ExecutedChild {
                script,
                remote: false,
                direct: false,
                cwd: ChildCwd::Inherit,
            }]
        });
    }
    let exec = words.get(idx + 1).is_some_and(|word| word == "exec");
    if name == "tm" && (exec || tm_run_machine(&words[idx + 1..])) {
        // after `--`, single arg runs via `sh -c` and multi-word argv is requoted;
        // local `tm run` jobs are admitted as a whole.
        let sep = idx + 2 + words.get(idx + 2..)?.iter().position(|word| word == "--")?;
        let start = sep + 1;
        let flags = &words[idx + 2..sep];
        let runs = &segment.runs_substitution[idx + 2..sep];
        let cwd = if exec {
            tm_exec_cwd(flags, runs)
        } else {
            tm_run_cwd(flags, runs)
        };
        let child = if let [script] = &words[start..] {
            script.clone()
        } else {
            words[start..]
                .iter()
                .zip(&segment.runs_substitution[start..])
                .map(|(word, runs)| {
                    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./=:@%+,".contains(c);
                    if *runs || word.is_empty() || word.chars().all(plain) {
                        word.clone()
                    } else {
                        format!("'{}'", word.replace('\'', "'\\''"))
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        };
        return (!child.is_empty()).then(|| {
            vec![ExecutedChild {
                script: child,
                remote: true,
                direct: false,
                cwd: ChildCwd::Set(cwd),
            }]
        });
    }
    if name == "eval" {
        let mut args = words.get(idx + 1..)?;
        if args.first().is_some_and(|word| word == "--") {
            args = &args[1..];
        }
        let script = args.join(" ");
        return (!script.is_empty()).then(|| {
            vec![ExecutedChild {
                script,
                remote: false,
                direct: false,
                cwd: ChildCwd::Inherit,
            }]
        });
    }
    (idx > original).then(|| {
        // requote literal child words; substitution words stay raw to fail closed.
        let child = words[idx..]
            .iter()
            .zip(&segment.runs_substitution[idx..])
            .map(|(word, runs)| {
                let plain = |c: char| c.is_ascii_alphanumeric() || "_-./=:@%+,".contains(c);
                if *runs || word.is_empty() || word.chars().all(plain) {
                    word.clone()
                } else {
                    format!("'{}'", word.replace('\'', "'\\''"))
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        vec![ExecutedChild {
            script: child,
            remote: false,
            direct: true,
            cwd: ChildCwd::Inherit,
        }]
    })
}

fn tm_run_machine(words: &[String]) -> bool {
    words
        .first()
        .is_some_and(|word| matches!(word.as_str(), "run" | "r"))
        && words
            .iter()
            .take_while(|word| *word != "--")
            .any(|word| word == "--machine" || word.starts_with("--machine="))
        && words.iter().any(|word| word == "--")
}

fn tm_run_cwd(flags: &[String], runs: &[bool]) -> Option<String> {
    let at = flags
        .iter()
        .position(|flag| flag == "--cwd" || flag.starts_with("--cwd="))?;
    if *runs.get(at).unwrap_or(&true) {
        return None;
    }
    match flags[at].strip_prefix("--cwd=") {
        Some(cwd) => Some(cwd.to_string()),
        None if !*runs.get(at + 1).unwrap_or(&true) => flags.get(at + 1).cloned(),
        None => None,
    }
}

/// extract explicit `--cwd` before `--` when all flags are static and not `--local`.
fn tm_exec_cwd(flags: &[String], runs: &[bool]) -> Option<String> {
    let mut cwd: Option<String> = None;
    let mut is_local = false;
    let mut has_kind = false;
    let mut seen_machine = false;
    let mut i = 0;
    while i < flags.len() {
        if *runs.get(i).unwrap_or(&true) {
            return None;
        }
        let word = &flags[i];
        match word.as_str() {
            "--local" => is_local = true,
            "--stdin" => {}
            "--cwd" => {
                i += 1;
                if *runs.get(i).unwrap_or(&true) || cwd.is_some() {
                    return None;
                }
                cwd = Some(flags.get(i)?.clone());
            }
            "--machine" | "--cores" | "--kind" | "--param" | "--timeout" | "--permissions" => {
                if word == "--kind" {
                    has_kind = true;
                }
                i += 1;
                if i >= flags.len() || *runs.get(i).unwrap_or(&true) {
                    return None;
                }
            }
            _ if word.starts_with("--cwd=") => {
                if cwd.is_some() {
                    return None;
                }
                cwd = Some(word["--cwd=".len()..].to_string());
            }
            _ if word.starts_with("--kind=") => has_kind = true,
            _ if word.starts_with("--machine=")
                || word.starts_with("--cores=")
                || word.starts_with("--param=")
                || word.starts_with("--timeout=")
                || word.starts_with("--permissions=") => {}
            _ if word.starts_with('-') => return None,
            _ => {
                if seen_machine {
                    return None;
                }
                seen_machine = true;
            }
        }
        i += 1;
    }
    if is_local && !has_kind {
        return None;
    }
    cwd
}

/// parse `WaitArgs` shell payload; stop on unknown flags or value-taking options.
fn tm_wait_script(words: &[String]) -> Option<String> {
    let mut script = None;
    let mut idx = 0;
    while let Some(word) = words.get(idx) {
        if word == "--" {
            return (idx + 1 == words.len()).then_some(script).flatten();
        }
        let (flag, inline) = word
            .split_once('=')
            .map_or((word.as_str(), None), |(flag, value)| (flag, Some(value)));
        match flag {
            "--exec" | "--timeout" | "--label" | "--session" => {
                let value = if let Some(value) = inline {
                    value
                } else {
                    idx += 1;
                    let value = words.get(idx)?;
                    if value.starts_with('-') {
                        return None;
                    }
                    value
                };
                if flag == "--exec" {
                    if script.is_some() {
                        return None;
                    }
                    script = Some(value.to_owned());
                }
            }
            "--full" | "--json" if inline.is_none() => {}
            _ => return None,
        }
        idx += 1;
    }
    script
}

fn skip_carrier_flags(words: &[String], idx: &mut usize, value_flags: &[&str]) {
    while let Some(word) = words.get(*idx) {
        if word == "--" {
            *idx += 1;
            break;
        }
        if value_flags.contains(&word.as_str()) {
            *idx += 2;
        } else if word.len() > 1 && word.starts_with('-') {
            *idx += 1;
        } else {
            break;
        }
    }
}

#[derive(Clone, Copy)]
struct ShellWord {
    start: usize,
    end: usize,
    dynamic: bool,
}

/// mask literal message arguments only; uncertain syntax stays untouched.
fn mask_literal_message_args(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut commands: Vec<Vec<ShellWord>> = vec![Vec::new()];
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' | b'\r' => i += 1,
            b'\n' | b';' | b'&' | b'|' | b'(' | b')' => {
                commands.push(Vec::new());
                i += 1;
            }
            b'<' if bytes.get(i + 1) == Some(&b'<') => return raw.to_owned(),
            _ => {
                let start = i;
                let mut dynamic = false;
                let mut quote = None;
                while i < bytes.len() {
                    let c = bytes[i];
                    if let Some(q) = quote {
                        if c == q {
                            quote = None;
                            i += 1;
                        } else if q == b'"' && c == b'\\' && i + 1 < bytes.len() {
                            i += 2;
                        } else if q == b'"'
                            && (c == b'`' || (c == b'$' && bytes.get(i + 1) == Some(&b'(')))
                        {
                            dynamic = true;
                            i = skip_shell_expansion(bytes, i);
                        } else {
                            i += 1;
                        }
                    } else if matches!(c, b'\'' | b'"') {
                        quote = Some(c);
                        i += 1;
                    } else if c == b'\\' && i + 1 < bytes.len() {
                        i += 2;
                    } else if c == b'`'
                        || ((c == b'$' || c == b'<' || c == b'>')
                            && bytes.get(i + 1) == Some(&b'('))
                    {
                        dynamic = true;
                        i = skip_shell_expansion(bytes, i);
                    } else if matches!(
                        c,
                        b' ' | b'\t' | b'\r' | b'\n' | b';' | b'&' | b'|' | b'(' | b')'
                    ) {
                        break;
                    } else if c == b'<' && bytes.get(i + 1) == Some(&b'<') {
                        return raw.to_owned();
                    } else {
                        i += 1;
                    }
                }
                if quote.is_some() {
                    return raw.to_owned();
                }
                commands.last_mut().unwrap().push(ShellWord {
                    start,
                    end: i,
                    dynamic,
                });
            }
        }
    }

    let mut spans = Vec::new();
    for words in commands {
        if words.is_empty() {
            continue;
        }
        let word_str = |word: &ShellWord| &raw[word.start..word.end];
        let literal = |index: usize| -> Option<&str> {
            let word = words.get(index)?;
            (!word.dynamic).then(|| word_str(word))
        };
        let mut cmd_idx = 0;
        while cmd_idx < words.len() {
            if let Some(w) = literal(cmd_idx)
                && let Some((name, _)) = w.split_once('=')
                && !name.is_empty()
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !name.starts_with(|c: char| c.is_ascii_digit())
            {
                cmd_idx += 1;
                continue;
            }
            break;
        }

        let mut idx = cmd_idx;
        while idx < words.len() {
            let Some(w) = literal(idx) else {
                break;
            };
            let unquoted = strip_word_quotes(w);
            let name = shell_word_name(unquoted);
            match name {
                "sudo" | "doas" => {
                    idx += 1;
                    while let Some(w) = literal(idx) {
                        if w == "--" {
                            idx += 1;
                            break;
                        }
                        if matches!(
                            w,
                            "-u" | "-g"
                                | "-h"
                                | "-p"
                                | "-C"
                                | "-T"
                                | "-r"
                                | "-t"
                                | "--user"
                                | "--group"
                                | "--host"
                                | "--prompt"
                        ) {
                            idx += 2;
                        } else if w.len() > 1 && w.starts_with('-') {
                            idx += 1;
                        } else {
                            break;
                        }
                    }
                }
                "env" => {
                    idx += 1;
                    while let Some(w) = literal(idx) {
                        if w == "--" {
                            idx += 1;
                            break;
                        }
                        if w == "-u" || w == "--unset" {
                            idx += 2;
                            continue;
                        }
                        if w.contains('=') && !w.starts_with('-') {
                            idx += 1;
                            continue;
                        }
                        if w.starts_with('-') {
                            idx += 1;
                            continue;
                        }
                        break;
                    }
                }
                "command" | "nohup" | "time" | "stdbuf" => {
                    idx += 1;
                    while let Some(w) = literal(idx) {
                        if w == "--" {
                            idx += 1;
                            break;
                        }
                        if w.starts_with('-') {
                            idx += 1;
                            continue;
                        }
                        break;
                    }
                }
                "nice" => {
                    idx += 1;
                    while let Some(w) = literal(idx) {
                        if w == "-n" || w == "--adjustment" {
                            idx += 2;
                        } else if w.starts_with('-') {
                            idx += 1;
                        } else {
                            break;
                        }
                    }
                }
                "timeout" => {
                    idx += 1;
                    while let Some(w) = literal(idx) {
                        if w == "-s" || w == "--signal" || w == "-k" || w == "--kill-after" {
                            idx += 2;
                        } else if w.starts_with('-') {
                            idx += 1;
                        } else {
                            idx += 1;
                            break;
                        }
                    }
                }
                "exec" => {
                    idx += 1;
                    while let Some(w) = literal(idx) {
                        if w == "-a" {
                            idx += 2;
                        } else if w.starts_with('-') {
                            idx += 1;
                        } else {
                            break;
                        }
                    }
                }
                _ => break,
            }
        }

        let Some(cmd_word) = literal(idx) else {
            continue;
        };
        let cmd_unquoted = strip_word_quotes(cmd_word);
        let cmd_name = shell_word_name(cmd_unquoted);

        if is_shell_interpreter(cmd_name)
            || (cmd_name == "tm"
                && literal(idx + 1).is_some_and(|word| {
                    matches!(strip_word_quotes(word), "wait" | "exec" | "run" | "r")
                }))
            || matches!(
                cmd_name,
                "ssh" | "mosh" | "rsh" | "eval" | "source" | "." | "xargs" | "find"
            )
        {
            continue;
        }

        if cmd_name == "rm" || cmd_name == "pkill" || cmd_name == "gh" {
            continue;
        }
        if cmd_name == "git" {
            let mut sub_idx = idx + 1;
            let mut is_guarded_git = false;
            while sub_idx < words.len() {
                let Some(sub_word) = literal(sub_idx) else {
                    break;
                };
                let sub_unquoted = strip_word_quotes(sub_word);
                // routing values are arguments, not the git subcommand.
                if matches!(sub_unquoted, "-C" | "--git-dir" | "--work-tree") {
                    sub_idx += 2;
                    continue;
                }
                if sub_unquoted.starts_with('-') {
                    sub_idx += 1;
                    continue;
                }
                if matches!(
                    sub_unquoted,
                    "reset" | "push" | "checkout" | "switch" | "restore" | "clean" | "stash"
                ) {
                    is_guarded_git = true;
                }
                break;
            }
            if is_guarded_git {
                continue;
            }
        }

        // mask quoted non-carrier args and message flag values as inert data.
        let mut arg_idx = idx + 1;
        let mut exclusion_options = matches!(cmd_name, "tar" | "grep");
        let mut option_values = 0;
        while let Some(word) = words.get(arg_idx) {
            if exclusion_options {
                if option_values > 0 {
                    option_values -= 1;
                    arg_idx += 1;
                    continue;
                }
                if word.dynamic {
                    // uncertain arguments can change how subsequent options are parsed.
                    exclusion_options = false;
                } else {
                    let s = word_str(word);
                    if s == "--" {
                        exclusion_options = false;
                    } else if let Some(value) = s.strip_prefix("--exclude=") {
                        spans.push((word.end - value.len(), word.end));
                        arg_idx += 1;
                        continue;
                    } else if s == "--exclude" {
                        if let Some(next) = words.get(arg_idx + 1)
                            && !next.dynamic
                        {
                            spans.push((next.start, next.end));
                            arg_idx += 2;
                            continue;
                        }
                        exclusion_options = false;
                    } else if s.starts_with("--") {
                        if !s.contains('=') {
                            option_values = usize::from(match cmd_name {
                                "tar" => matches!(
                                    s,
                                    "--file"
                                        | "--directory"
                                        | "--files-from"
                                        | "--exclude-from"
                                        | "--blocking-factor"
                                ),
                                "grep" => matches!(
                                    s,
                                    "--regexp"
                                        | "--file"
                                        | "--max-count"
                                        | "--after-context"
                                        | "--before-context"
                                        | "--context"
                                        | "--devices"
                                        | "--directories"
                                        | "--label"
                                        | "--include"
                                        | "--exclude-dir"
                                        | "--exclude-from"
                                ),
                                _ => false,
                            });
                        }
                    } else if s.starts_with('-') || (cmd_name == "tar" && arg_idx == idx + 1) {
                        let value_flags = if cmd_name == "tar" {
                            "fCTXb"
                        } else {
                            "efmABCDd"
                        };
                        let flags = s.strip_prefix('-').unwrap_or(s);
                        if !s.starts_with('-') {
                            // old-style tar values follow the option word in order.
                            option_values =
                                flags.chars().filter(|c| value_flags.contains(*c)).count();
                        } else if let Some(position) = flags.find(|c| value_flags.contains(c)) {
                            option_values = usize::from(position + 1 == flags.len());
                        }
                    } else if cmd_name == "grep" {
                        // inherited POSIXLY_CORRECT stops option parsing at the first operand.
                        exclusion_options = false;
                    }
                }
            }
            if word.dynamic {
                arg_idx += 1;
                continue;
            }
            let s = word_str(word);
            if (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
                || (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
            {
                spans.push((word.start, word.end));
                arg_idx += 1;
                continue;
            }
            if let Some((flag, val)) = s.split_once('=')
                && ((val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
                    || (val.starts_with('"') && val.ends_with('"') && val.len() >= 2))
            {
                spans.push((word.start + flag.len() + 1, word.end));
                arg_idx += 1;
                continue;
            }
            if matches!(s, "-m" | "--message" | "-p" | "--prompt" | "--body")
                && let Some(next_word) = words.get(arg_idx + 1)
                && !next_word.dynamic
            {
                spans.push((next_word.start, next_word.end));
                arg_idx += 2;
                continue;
            }
            arg_idx += 1;
        }
    }
    let mut result = raw.to_owned();
    spans.sort_unstable();
    spans.dedup();
    for (start, end) in spans.into_iter().rev() {
        result.replace_range(start..end, "");
    }
    result
}

fn strip_word_quotes(s: &str) -> &str {
    let s = s.trim_start_matches('\\');
    if s.len() >= 2
        && ((s.starts_with('\'') && s.ends_with('\'')) || (s.starts_with('"') && s.ends_with('"')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn skip_shell_expansion(bytes: &[u8], mut i: usize) -> usize {
    if bytes[i] == b'`' {
        i += 1;
        while i < bytes.len() {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
            } else if bytes[i] == b'`' {
                return i + 1;
            } else {
                i += 1;
            }
        }
        return i;
    }
    i += 2;
    let mut depth = 1;
    let mut quote = None;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            c if quote == Some(c) => {
                quote = None;
                i += 1;
            }
            b'\'' | b'"' if quote.is_none() => {
                quote = Some(bytes[i]);
                i += 1;
            }
            b'(' if quote.is_none() => {
                depth += 1;
                i += 1;
            }
            b')' if quote.is_none() => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => i += 1,
        }
    }
    i
}

pub fn load_withheld_actions_for(cwd: &Path) -> Result<Vec<WithheldActionRule>> {
    let mut rules = Vec::new();
    for layer in load_policy_layers_for(cwd)? {
        rules.extend(layer.runner.withheld_actions.iter().cloned());
    }
    validate_withheld_action_rules(&rules)?;
    Ok(rules)
}

pub fn validate_withheld_action_rules(rules: &[WithheldActionRule]) -> Result<()> {
    let mut names = std::collections::BTreeSet::new();
    for rule in rules {
        if rule.name.is_empty()
            || !rule
                .name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        {
            anyhow::bail!(
                "withheld action rule `{}` is not a safe identifier",
                rule.name
            );
        }
        if !names.insert(rule.name.as_str()) {
            anyhow::bail!("withheld action rule `{}` is repeated", rule.name);
        }
        if rule.actions.is_empty() {
            anyhow::bail!("withheld action rule `{}` names no actions", rule.name);
        }
        regex::Regex::new(&rule.model_regex).with_context(|| {
            format!(
                "withheld action rule `{}` has invalid model_regex `{}`",
                rule.name, rule.model_regex
            )
        })?;
    }
    Ok(())
}

pub fn load_blocked_models_for(cwd: &Path) -> Result<Vec<BlockedModelRule>> {
    let mut rules = Vec::new();
    for layer in load_policy_layers_for(cwd)? {
        rules.extend(layer.runner.blocked_models.iter().cloned());
    }
    validate_blocked_model_rules(&rules)?;
    Ok(rules)
}

pub fn validate_blocked_model_rules(rules: &[BlockedModelRule]) -> Result<()> {
    let mut names = std::collections::BTreeSet::new();
    for rule in rules {
        if rule.name.is_empty()
            || !rule
                .name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        {
            anyhow::bail!(
                "blocked model rule `{}` is not a safe identifier",
                rule.name
            );
        }
        if !names.insert(rule.name.as_str()) {
            anyhow::bail!("blocked model rule `{}` is repeated", rule.name);
        }
        if rule.model_regex.trim().is_empty() {
            anyhow::bail!(
                "blocked model rule `{}` has an empty model_regex",
                rule.name
            );
        }
        regex::Regex::new(&rule.model_regex).with_context(|| {
            format!(
                "blocked model rule `{}` has invalid model_regex `{}`",
                rule.name, rule.model_regex
            )
        })?;
        if rule.use_instead.trim().is_empty() {
            anyhow::bail!(
                "blocked model rule `{}` has an empty use_instead",
                rule.name
            );
        }
    }
    Ok(())
}

pub fn validate_tier_rules(rules: &[TierRule]) -> Result<()> {
    let mut names = std::collections::BTreeSet::new();
    for rule in rules {
        if rule.name.is_empty()
            || !rule
                .name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        {
            anyhow::bail!("tier rule `{}` is not a safe identifier", rule.name);
        }
        if !names.insert(rule.name.as_str()) {
            anyhow::bail!("tier rule `{}` is repeated", rule.name);
        }
        if rule.model_regex.trim().is_empty() {
            anyhow::bail!("tier rule `{}` has an empty model_regex", rule.name);
        }
        regex::Regex::new(&rule.model_regex).with_context(|| {
            format!(
                "tier rule `{}` has invalid model_regex `{}`",
                rule.name, rule.model_regex
            )
        })?;
        if let Some(effort) = rule.effort_regex.as_deref() {
            regex::Regex::new(effort).with_context(|| {
                format!(
                    "tier rule `{}` has invalid effort_regex `{effort}`",
                    rule.name
                )
            })?;
        }
        if let Some(caller) = rule.agent_caller_except_regex.as_deref() {
            regex::Regex::new(caller).with_context(|| {
                format!(
                    "tier rule `{}` has invalid agent_caller_except_regex `{caller}`",
                    rule.name
                )
            })?;
        }
        if rule.use_instead.trim().is_empty() {
            anyhow::bail!("tier rule `{}` has an empty use_instead", rule.name);
        }
    }
    Ok(())
}

#[derive(Default)]
pub struct TierAdmissionPolicy {
    pub rules: Vec<TierRule>,
    pub sizes: Vec<ModelSize>,
    pub allowed_models: Vec<ModelEffortRule>,
}

pub fn load_tier_admission_for(cwd: &Path) -> Result<TierAdmissionPolicy> {
    tier_admission_policy(load_policy_layers_for(cwd)?)
}

fn tier_admission_policy(layers: Vec<Arc<PolicyFile>>) -> Result<TierAdmissionPolicy> {
    let mut policy = TierAdmissionPolicy::default();
    for layer in layers {
        overlay_tier_rules(&mut policy.rules, layer.runner.tier_rules.clone());
        if let Some(sizes) = layer
            .models
            .as_ref()
            .and_then(|models| models.sizes.as_ref())
        {
            policy.sizes.clone_from(sizes);
        }
        if let Some(privilege) = &layer.privilege {
            policy.allowed_models.clone_from(&privilege.allowed_models);
        }
    }
    validate_tier_rules(&policy.rules)?;
    Ok(policy)
}

fn overlay_tier_rules(rules: &mut Vec<TierRule>, configured: Vec<TierRule>) {
    for rule in configured {
        match rules.iter_mut().find(|existing| existing.name == rule.name) {
            Some(existing) => *existing = rule,
            None => rules.push(rule),
        }
    }
}

/// parse explicit policy data without engine defaults.
pub fn tier_rules_from_toml(raw: &str) -> Result<Vec<TierRule>> {
    let file: PolicyFile = toml::from_str(raw).context("parse policy toml")?;
    validate_tier_rules(&file.runner.tier_rules)?;
    Ok(file.runner.tier_rules)
}

#[derive(Debug, Clone)]
pub struct Layer(Result<Arc<PolicyFile>, Arc<str>>);

impl Layer {
    pub fn parse(path: &Path, document: serde_json::Value) -> Self {
        Self(
            hooks::HookFile::from_value(path, document)
                .map(|file| {
                    let mut policy = file.policy;
                    policy.executable_hooks = file
                        .hooks
                        .into_iter()
                        .filter(|hook| {
                            hook.event.harness_event().is_some()
                                && !matches!(hook.operation, hooks::HookOperation::Action(_))
                        })
                        .collect();
                    Arc::new(policy)
                })
                .map_err(|error| format!("{error:#}").into()),
        )
    }
}

/// compiled policy layers (user then repo) and stamp.
pub struct Layers {
    pub layers: Vec<Layer>,
    pub stamp: String,
    /// repo layer load error: guards keep valid layers, restrictions refuse.
    pub broken: Option<String>,
}

pub type LayerSource = fn(&Path) -> Result<Layers>;

static LAYER_SOURCE: std::sync::OnceLock<LayerSource> = std::sync::OnceLock::new();

pub fn set_layer_source(source: LayerSource) {
    let _ = LAYER_SOURCE.set(source);
}

fn layers_for(cwd: &Path) -> Result<Layers> {
    (LAYER_SOURCE.get().context("policy has no layer source")?)(cwd)
}

/// fail closed if any layer failed to load so restrictions cannot lapse silently.
fn load_policy_layers_for(cwd: &Path) -> Result<Vec<Arc<PolicyFile>>> {
    let loaded = layers_for(cwd)?;
    if let Some(broken) = loaded.broken {
        anyhow::bail!("{broken}");
    }
    decode_layers(loaded).collect()
}

/// skip broken layers so a bad repo guard cannot disable fleet guards.
fn load_loaded_policy_layers_for(cwd: &Path) -> Result<Vec<Arc<PolicyFile>>> {
    Ok(decode_layers(layers_for(cwd)?)
        .filter_map(|layer| {
            layer
                .inspect_err(|error| tracing::warn!("policy: {error:#}; that layer is off"))
                .ok()
        })
        .collect())
}

fn decode_layers(Layers { layers, .. }: Layers) -> impl Iterator<Item = Result<Arc<PolicyFile>>> {
    layers
        .into_iter()
        .map(|Layer(layer)| layer.map_err(|error| anyhow::anyhow!("{error}")))
}

pub fn load_model_settings_for(cwd: &Path) -> Result<ModelSettings> {
    let mut settings = ModelSettings::default();
    for layer in load_policy_layers_for(cwd)? {
        if let Some(models) = layer.models.clone() {
            merge_model_settings(&mut settings, models);
        }
    }
    Ok(settings)
}

/// last `[models]` wins; omitted `sizes` keeps earlier ladder, empty clears it.
fn merge_model_settings(settings: &mut ModelSettings, layer: ModelSettings) {
    if layer.sizes.is_some() {
        *settings = layer;
    } else {
        let sizes = settings.sizes.take();
        *settings = layer;
        settings.sizes = sizes;
    }
}

pub fn validate_model_sizes(sizes: &[ModelSize]) -> Result<()> {
    // rows sharing a name form one rung and must stay contiguous.
    let mut names = std::collections::BTreeSet::new();
    let mut previous: Option<&str> = None;
    for size in sizes {
        if size.name.is_empty()
            || !size
                .name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        {
            anyhow::bail!("model size `{}` is not a safe identifier", size.name);
        }
        if previous != Some(size.name.as_str()) && !names.insert(size.name.as_str()) {
            anyhow::bail!("model size `{}` is repeated", size.name);
        }
        previous = Some(size.name.as_str());
        cached_regex(&size.model_regex).with_context(|| {
            format!(
                "model size `{}` has invalid model_regex `{}`",
                size.name, size.model_regex
            )
        })?;
        if let Some(effort) = size.effort_regex.as_deref() {
            cached_regex(effort).with_context(|| {
                format!(
                    "model size `{}` has invalid effort_regex `{effort}`",
                    size.name
                )
            })?;
        }
    }
    Ok(())
}

/// rung index on ladder (last match wins).
pub fn model_size_index(
    sizes: &[ModelSize],
    model: Option<&str>,
    effort: Option<&str>,
) -> Option<usize> {
    let model = model?;
    let row = sizes.iter().rposition(|size| {
        cached_regex(&size.model_regex).is_ok_and(|pattern| pattern.is_match(model))
            && size.effort_regex.as_ref().is_none_or(|pattern| {
                effort.is_some_and(|effort| {
                    cached_regex(pattern).is_ok_and(|pattern| pattern.is_match(effort))
                })
            })
    })?;
    model_size_names(sizes).position(|name| name == sizes[row].name)
}

pub fn model_size_names(sizes: &[ModelSize]) -> impl Iterator<Item = &str> {
    let mut previous: Option<&str> = None;
    sizes.iter().filter_map(move |size| {
        if previous == Some(size.name.as_str()) {
            None
        } else {
            previous = Some(size.name.as_str());
            previous
        }
    })
}

pub fn load_mail_policy_for(cwd: &Path) -> Result<MailPolicy> {
    Ok(load_policy_layers_for(cwd)?
        .into_iter()
        .rev()
        .find_map(|layer| layer.mail)
        .unwrap_or_default())
}

pub fn load_owner_updates_policy_for(cwd: &Path) -> Result<OwnerUpdatesPolicy> {
    Ok(load_policy_layers_for(cwd)?
        .into_iter()
        .rev()
        .find_map(|layer| layer.owner_updates.clone())
        .unwrap_or_default())
}

pub fn load_context_notice_policy() -> Result<ContextNoticePolicy> {
    Ok(load_policy_layers_for(Path::new("/"))?
        .into_iter()
        .rev()
        .find_map(|layer| layer.context_notice.clone())
        .unwrap_or_default())
}

pub fn load_model_price_for(cwd: &Path, model: &str) -> Result<Option<ModelPrice>> {
    Ok(load_policy_layers_for(cwd)?
        .iter()
        .rev()
        .find_map(|layer| layer.model_prices.as_ref())
        .and_then(|prices| {
            prices.iter().find(|price| {
                cached_regex(&price.model_regex).is_ok_and(|pattern| pattern.is_match(model))
            })
        })
        .cloned())
}

pub fn load_group_exclusions_for(cwd: &Path) -> Result<Vec<GroupModelRule>> {
    let mut rules = Vec::new();
    for layer in load_policy_layers_for(cwd)? {
        rules.extend(layer.runner.group_exclusions.iter().cloned());
    }
    validate_group_exclusions(&rules)?;
    Ok(rules)
}

/// process-wide compiled regex cache for hot-path exclusion matching.
fn cached_regex(pattern: &str) -> Result<regex::Regex, regex::Error> {
    static COMPILED: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, regex::Regex>>,
    > = std::sync::OnceLock::new();
    let cache = COMPILED.get_or_init(Default::default);
    if let Some(regex) = cache.lock().unwrap_or_else(|p| p.into_inner()).get(pattern) {
        return Ok(regex.clone());
    }
    let regex = regex::Regex::new(pattern)?;
    let mut compiled = cache.lock().unwrap_or_else(|p| p.into_inner());
    if compiled.len() >= 256 {
        compiled.clear();
    }
    compiled.insert(pattern.to_string(), regex.clone());
    Ok(regex)
}

fn validate_group_exclusions(rules: &[GroupModelRule]) -> Result<()> {
    let mut names = std::collections::BTreeSet::new();
    for rule in rules {
        anyhow::ensure!(!rule.name.trim().is_empty(), "empty group exclusion name");
        anyhow::ensure!(
            names.insert(&rule.name),
            "duplicate group exclusion `{}`",
            rule.name
        );
        cached_regex(&rule.model_regex).context("invalid group exclusion regex")?;
        anyhow::ensure!(
            !rule.model_regex.trim().is_empty(),
            "empty group exclusion regex"
        );
    }
    Ok(())
}

pub fn group_exclusion_reason<'a>(
    rules: &'a [GroupModelRule],
    group: Option<&str>,
    models: &[String],
) -> Option<&'a str> {
    let group = group?;
    rules.iter().find_map(|rule| {
        if !rule.groups.is_empty() && !rule.groups.iter().any(|name| name == group) {
            return None;
        }
        let pattern = cached_regex(&rule.model_regex).ok()?;
        models
            .iter()
            .any(|model| pattern.is_match(model))
            .then_some(rule.reason.as_str())
    })
}

pub fn load_privilege_policy_for(cwd: &Path) -> Result<PrivilegePolicy> {
    load_policy_layers_for(cwd).map(privilege_policy)
}

pub fn load_measurement_policy_for(cwd: &Path) -> Result<MeasurementPolicy> {
    Ok(load_policy_layers_for(cwd)?
        .into_iter()
        .rev()
        .find_map(|layer| layer.measurement.clone())
        .unwrap_or_default())
}

pub fn load_global_privilege_policy() -> Result<PrivilegePolicy> {
    load_policy_layers_for(Path::new("/")).map(privilege_policy)
}

fn privilege_policy(layers: Vec<Arc<PolicyFile>>) -> PrivilegePolicy {
    layers
        .into_iter()
        .rev()
        .find_map(|layer| layer.privilege.clone())
        .unwrap_or_default()
}

fn validate_privilege_policy(policy: &PrivilegePolicy) -> Result<()> {
    if policy.enabled {
        anyhow::ensure!(
            policy.confirm_window_ms > 0,
            "enabled privilege policy needs a positive confirm_window_ms"
        );
    }
    validate_model_effort_rules(&policy.allowed_models)
}

pub fn validate_model_effort_rules(rules: &[ModelEffortRule]) -> Result<()> {
    for rule in rules {
        cached_regex(&rule.model_regex).context("invalid model regex")?;
        if let Some(effort) = &rule.effort_regex {
            cached_regex(effort).context("invalid effort regex")?;
        }
    }
    Ok(())
}

pub fn model_effort_allowed(
    rules: &[ModelEffortRule],
    model: Option<&str>,
    effort: Option<&str>,
) -> bool {
    rules.iter().any(|rule| {
        model.is_some_and(|model| {
            cached_regex(&rule.model_regex).is_ok_and(|pattern| pattern.is_match(model))
        }) && rule.effort_regex.as_ref().is_none_or(|pattern| {
            effort.is_some_and(|effort| {
                cached_regex(pattern).is_ok_and(|pattern| pattern.is_match(effort))
            })
        })
    })
}

impl CompiledRule {
    fn matches(
        &self,
        input: &PolicyInput,
        remote: bool,
        remote_cwd: Option<&str>,
        context: &str,
        large: &dyn Fn() -> bool,
    ) -> bool {
        if !self.rule.on.is_empty() && !self.rule.on.contains(&input.event) {
            return false;
        }
        // shell-aware rules default to shell tools so file edits do not match.
        if !self.rule.fields.tools.is_empty() {
            match input.tool {
                Some(t)
                    if self
                        .rule
                        .fields
                        .tools
                        .iter()
                        .any(|x| x.eq_ignore_ascii_case(t)) => {}
                _ => return false,
            }
        } else if self.rule.fields.shell_aware {
            match input.tool {
                Some(t) if is_shell_tool(t) => {}
                _ => return false,
            }
        }
        if let Some(cwd_matcher) = &self.cwd_matcher
            && !cwd_scope_hit(context, input.cwd, cwd_matcher, &self.matcher)
        {
            return false;
        }
        if self.rule.fields.unless_large_model && large() {
            return false;
        }
        let raw = input.command.unwrap_or("");
        let stripped = self.rule.fields.shell_aware.then(|| strip_quoted(raw));
        let haystack = stripped.as_deref().unwrap_or(raw);
        if !self.matcher.is_match(haystack) {
            return false;
        }
        if self.rule.fields.primary_checkout_only && !is_primary_checkout(context, input.cwd) {
            return false;
        }
        if self.rule.fields.allow_cd_outside_cwd
            && self
                .cwd_matcher
                .as_ref()
                .is_some_and(|cwd| cd_runs_outside_scope(context, cwd))
        {
            return false;
        }
        // exempt only when all targets prove strictly inside cwd; fail closed.
        if self.rule.fields.allow_inside_cwd
            && if remote {
                remote_rm_targets_confined(
                    context,
                    remote_cwd,
                    &self.rule.fields.protected_roots,
                    self.rule.fields.allow_named_rm_for_large_model && large(),
                )
            } else {
                rm_targets_confined_with_opts(
                    context,
                    input.cwd,
                    &self.rule.fields.protected_roots,
                    &self.rule.fields.scratch_roots,
                    self.rule.fields.allow_named_rm_for_large_model && large(),
                )
            }
        {
            return false;
        }
        if self
            .leased_ref_regex
            .as_ref()
            .is_some_and(|refs| leased_ref_deletions_confined(context, refs, 0))
        {
            return false;
        }
        match &self.unless_matcher {
            Some(unless) if self.rule.fields.per_command => !unless.is_match(haystack),
            // whole-command rules may need the surrounding execution context,
            // including quoted paths or arguments.
            Some(unless) => !unless.is_match(context) && !unless.is_match(&strip_quoted(context)),
            None => true,
        }
    }
}

/// prove the full execution frame covers only exact-tip leased deletions.
fn leased_ref_deletions_confined(command: &str, refs: &regex::Regex, depth: usize) -> bool {
    if depth >= 8 {
        return false;
    }
    let Some(segments) = split_shell_segments_detailed(command) else {
        return false;
    };
    let mut found = false;
    for segment in segments.iter().filter(|segment| !segment.words.is_empty()) {
        if segment.runs_substitution.iter().any(|runs| *runs) {
            return false;
        }
        let Some((_, idx)) = skip_transparent_wrappers(segment) else {
            return false;
        };
        // xargs appends operands from stdin; its child argv is not complete.
        if segment.words[..idx]
            .iter()
            .any(|word| !is_plain_path(word) || shell_word_name(word) == "xargs")
        {
            return false;
        }
        let words = &segment.words[idx..];
        let name = shell_word_name(&words[0]);
        let safe = if name == "git" {
            exact_leased_push(words, refs).is_some()
        } else if is_shell_interpreter(name)
            || matches!(name, "ssh" | "eval")
            || (name == "tm" && words.get(1).is_some_and(|word| word == "wait"))
        {
            executed_segments(segment).is_some_and(|children| {
                children
                    .iter()
                    .all(|child| leased_ref_deletions_confined(&child.script, refs, depth + 1))
            })
        } else {
            false
        };
        if !safe {
            return false;
        }
        found = true;
    }
    found
}

fn exact_leased_push(words: &[String], refs: &regex::Regex) -> Option<()> {
    let mut idx = 1;
    while words.get(idx).is_some_and(|word| word == "-C") {
        idx += 1;
        is_plain_path(words.get(idx)?).then_some(())?;
        idx += 1;
    }
    (words.get(idx)? == "push").then_some(())?;
    let mut leases = std::collections::HashMap::new();
    let mut operands = Vec::new();
    let mut delete = false;
    let mut options = true;
    for word in &words[idx + 1..] {
        if options && word == "--" {
            options = false;
        } else if options && let Some(value) = word.strip_prefix("--force-with-lease=") {
            let (reference, expected) = value.split_once(':')?;
            qualified_deletion_ref(reference).then_some(())?;
            (matches!(expected.len(), 40 | 64)
                && expected.bytes().all(|byte| byte.is_ascii_hexdigit())
                && expected.bytes().any(|byte| byte != b'0'))
            .then_some(())?;
            leases.insert(reference, expected).is_none().then_some(())?;
        } else if options && matches!(word.as_str(), "--delete" | "-d") {
            delete = true;
        } else if options && matches!(word.as_str(), "--atomic" | "--porcelain" | "--dry-run") {
        } else {
            (!word.starts_with('-') && is_plain_path(word)).then_some(())?;
            operands.push(word.as_str());
        }
    }
    let (_, deletions) = operands.split_first()?;
    (!deletions.is_empty()).then_some(())?;
    for operand in deletions {
        let reference = if delete {
            operand
        } else {
            operand.strip_prefix(':')?
        };
        (qualified_deletion_ref(reference) && refs.is_match(reference)).then_some(())?;
        leases.remove(reference)?;
    }
    leases.is_empty().then_some(())
}

fn qualified_deletion_ref(reference: &str) -> bool {
    reference.starts_with("refs/")
        && is_plain_path(reference)
        && !reference.contains("..")
        && !reference.contains(':')
        && !reference.ends_with('.')
        && !reference.chars().any(char::is_control)
        && reference
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}

/// check `cwd` scope against explicit repo routing (`-C`, `--git-dir`, `cd`);
/// unproven routing fails closed to tool cwd.
fn cwd_scope_hit(
    context: &str,
    cwd: Option<&str>,
    matcher: &Matcher,
    command_matcher: &Matcher,
) -> bool {
    let Some(cwd) = cwd else {
        return false;
    };
    match command_repository_scopes(context, cwd, command_matcher) {
        Some(targets) => targets.iter().any(|target| {
            matcher.is_match(target)
                || match enclosing_repository(Path::new(target)) {
                    Some(Some(repository)) => matcher.is_match(&repository.to_string_lossy()),
                    // unreadable repo pointer fails closed.
                    None => true,
                    Some(None) => false,
                }
        }),
        None => matcher.is_match(cwd),
    }
}

/// record provable absolute repo pointers; relative or dynamic ones stay unproven.
fn record_absolute_scopes(
    words: &[String],
    base: &Path,
    targets: &mut Vec<String>,
    saw_routing: &mut bool,
) {
    let mut i = 0;
    while i < words.len() {
        let word = &words[i];
        if word == "-C" || word == "--git-dir" || word == "--work-tree" {
            if let Some(target) = words.get(i + 1)
                && Path::new(target).is_absolute()
                && is_plain_path(target)
            {
                targets.push(resolve_scope_string(base, target));
                *saw_routing = true;
            }
            i += 2;
            continue;
        }
        let inline = word
            .strip_prefix("-C")
            .filter(|target| !target.is_empty())
            .or_else(|| word.strip_prefix("--git-dir="))
            .or_else(|| word.strip_prefix("--work-tree="))
            .or_else(|| {
                word.split_once('=')
                    .filter(|(key, _)| matches!(*key, "GIT_DIR" | "GIT_WORK_TREE"))
                    .map(|(_, value)| value)
            });
        if let Some(target) = inline
            && Path::new(target).is_absolute()
            && is_plain_path(target)
        {
            targets.push(resolve_scope_string(base, target));
            *saw_routing = true;
        }
        i += 1;
    }
}

/// repo scopes targeted by explicit routing; unproven steps fail closed to cwd while keeping proved targets.
/// truncating constructs (subshells, substitutions, dynamic redirs) keep the proved prefix and fail closed.
fn command_repository_scopes(
    command: &str,
    cwd: &str,
    command_matcher: &Matcher,
) -> Option<Vec<String>> {
    let (segments, complete) = split_shell_segments_raw(command, true, None);
    let base = PathBuf::from(cwd);
    // `None` means relative pointers prove nothing; absolute ones still prove targets.
    let mut effective: Option<PathBuf> = Some(base.clone());
    let mut saw_routing = false;
    let mut saw_git = false;
    let mut unproven = !complete;
    let mut targets: Vec<String> = Vec::new();
    // earlier states possible after `;`/newline if a `cd` in the chain failed.
    let mut chain_dirs: Vec<PathBuf> = Vec::new();
    let mut fallback_dirs: Vec<PathBuf> = Vec::new();
    // cwd at pipeline start; pipe subshells cannot move the parent shell.
    let mut pipeline_parent: Option<PathBuf> = effective.clone();
    let mut in_pipeline = false;
    // parent cwd before this list; a background `&` runs the list in a subshell.
    let mut list_start: Option<PathBuf> = effective.clone();
    let mut list_start_fallback: Vec<PathBuf> = Vec::new();
    // parent cwd before the previous segment, seen on `||`.
    let mut prev_start: Option<PathBuf> = effective.clone();
    for (index, seg) in segments.iter().enumerate() {
        // trailing/empty segment marks unproven without dropping prior targets.
        if seg.words.is_empty() {
            unproven = true;
            continue;
        }
        if in_pipeline && effective.is_some() {
            effective = pipeline_parent.clone();
        }
        in_pipeline = matches!(seg.separator, ShellSeparator::Pipe)
            || segments
                .get(index + 1)
                .is_some_and(|next| matches!(next.separator, ShellSeparator::Pipe));
        match seg.separator {
            ShellSeparator::Start | ShellSeparator::And => {}
            ShellSeparator::Sequence | ShellSeparator::Pipe => {
                fallback_dirs.append(&mut chain_dirs);
            }
            ShellSeparator::Or => {
                if effective.is_some() {
                    effective = prev_start.clone();
                }
                fallback_dirs.append(&mut chain_dirs);
            }
            // backgrounded list ran in a subshell; restore parent cwd.
            ShellSeparator::Background => {
                effective = list_start.clone();
                chain_dirs.clear();
                fallback_dirs = list_start_fallback.clone();
            }
        }
        if matches!(
            seg.separator,
            ShellSeparator::Start | ShellSeparator::Sequence | ShellSeparator::Background
        ) {
            list_start = effective.clone();
            list_start_fallback = fallback_dirs.clone();
        }
        if !matches!(seg.separator, ShellSeparator::Pipe) {
            pipeline_parent = effective.clone();
        }
        prev_start = effective.clone();
        if let Some(dir) = effective.as_ref() {
            chain_dirs.push(dir.clone());
        }
        let segment = &seg.words;
        let earlier_targets = targets.len();
        let earlier_routing = saw_routing;
        let earlier_unproven = unproven;
        let mut idx = 0;
        let mut elevated = false;
        // segment runs under `env -C`: absolute pointers prove, relative ones do not.
        let mut child_dir_unproven = false;
        while idx < segment.len() && is_env_assignment(&segment[idx]) {
            let Some((key, value)) = segment[idx].split_once('=') else {
                unproven = true;
                break;
            };
            if matches!(key, "GIT_DIR" | "GIT_WORK_TREE") {
                if !is_plain_path(value) {
                    unproven = true;
                } else if Path::new(value).is_absolute() {
                    targets.push(resolve_scope_string(&base, value));
                    saw_routing = true;
                } else if let Some(dir) = effective.as_ref() {
                    targets.push(resolve_scope_string(dir, value));
                    saw_routing = true;
                } else {
                    unproven = true;
                }
            } else if key == "GIT_COMMON_DIR" {
                unproven = true;
            }
            idx += 1;
        }
        while let Some(word) = segment.get(idx) {
            match shell_word_name(word) {
                "sudo" | "doas" => {
                    elevated = true;
                    idx += 1;
                    skip_leading_flags(segment, &mut idx);
                }
                "command" | "nohup" | "time" => {
                    idx += 1;
                    skip_leading_flags(segment, &mut idx);
                }
                "env" => {
                    idx += 1;
                    while let Some(word) = segment.get(idx) {
                        if word == "--" {
                            idx += 1;
                            break;
                        }
                        if word == "-u" || word == "--unset" {
                            idx += 2;
                            continue;
                        }
                        if word == "-C" || word.starts_with("--chdir") {
                            unproven = true;
                            child_dir_unproven = true;
                            if word.contains('=') {
                                idx += 1;
                            } else {
                                idx += 2;
                            }
                            continue;
                        }
                        if is_env_assignment(word) {
                            let Some((key, value)) = word.split_once('=') else {
                                unproven = true;
                                idx += 1;
                                continue;
                            };
                            if matches!(key, "GIT_DIR" | "GIT_WORK_TREE") {
                                if !is_plain_path(value) {
                                    unproven = true;
                                } else if Path::new(value).is_absolute() {
                                    targets.push(resolve_scope_string(&base, value));
                                    saw_routing = true;
                                } else if !child_dir_unproven {
                                    if let Some(dir) = effective.as_ref() {
                                        targets.push(resolve_scope_string(dir, value));
                                        saw_routing = true;
                                    } else {
                                        unproven = true;
                                    }
                                } else {
                                    unproven = true;
                                }
                            } else if key == "GIT_COMMON_DIR" {
                                unproven = true;
                            }
                            idx += 1;
                            continue;
                        }
                        if word.starts_with('-') {
                            idx += 1;
                            continue;
                        }
                        break;
                    }
                }
                "nice" => {
                    idx += 1;
                    if !skip_nice_flags(segment, &mut idx) {
                        // unparsable prefix marks unproven while keeping later absolute pointers.
                        unproven = true;
                        record_absolute_scopes(
                            &segment[idx..],
                            &base,
                            &mut targets,
                            &mut saw_routing,
                        );
                        break;
                    }
                }
                "timeout" => {
                    idx += 1;
                    if !skip_timeout_args(segment, &mut idx) {
                        unproven = true;
                        record_absolute_scopes(
                            &segment[idx..],
                            &base,
                            &mut targets,
                            &mut saw_routing,
                        );
                        break;
                    }
                }
                "exec" => {
                    idx += 1;
                    if !skip_exec_args(segment, &mut idx) {
                        unproven = true;
                        record_absolute_scopes(
                            &segment[idx..],
                            &base,
                            &mut targets,
                            &mut saw_routing,
                        );
                        break;
                    }
                }
                _ => break,
            }
        }
        let Some(program) = segment.get(idx) else {
            continue;
        };
        match shell_word_name(program) {
            "cd" => {
                // elevated `cd` runs in a child and never moves this shell.
                if elevated {
                    continue;
                }
                let mut args = &segment[idx + 1..];
                if args.first().is_some_and(|word| word == "--") {
                    args = &args[1..];
                }
                let [target] = args else {
                    unproven = true;
                    effective = None;
                    continue;
                };
                if target == "-" || !is_plain_path(target) {
                    unproven = true;
                    effective = None;
                    continue;
                }
                if Path::new(target).is_absolute() {
                    // absolute `cd` re-proves cwd even after an unproven step.
                    effective = Some(resolve_scope_path(&base, target));
                    saw_routing = true;
                } else if let Some(dir) = effective.as_ref() {
                    effective = Some(resolve_scope_path(dir, target));
                    saw_routing = true;
                } else {
                    unproven = true;
                }
            }
            "git" => {
                // check both full segment and stripped tail for transparent wrappers.
                if !command_matcher.is_match(&segment.join(" "))
                    && !command_matcher.is_match(&segment[idx..].join(" "))
                {
                    targets.truncate(earlier_targets);
                    saw_routing = earlier_routing;
                    unproven = earlier_unproven;
                    continue;
                }
                let shell_directory = effective.clone();
                saw_git = true;
                let mut i = idx + 1;
                while i < segment.len() {
                    let word = &segment[i];
                    if word == "-C" {
                        match segment.get(i + 1) {
                            Some(target)
                                if is_plain_path(target)
                                    && (Path::new(target).is_absolute()
                                        || (!child_dir_unproven && effective.is_some())) =>
                            {
                                if Path::new(target).is_absolute() {
                                    effective = Some(resolve_scope_path(&base, target));
                                } else if let Some(dir) = effective.as_ref() {
                                    let dir = dir.clone();
                                    effective = Some(resolve_scope_path(&dir, target));
                                }
                                saw_routing = true;
                            }
                            _ => unproven = true,
                        }
                        i += 2;
                    } else if let Some(target) = word.strip_prefix("-C")
                        && !target.is_empty()
                    {
                        if is_plain_path(target) && Path::new(target).is_absolute() {
                            effective = Some(resolve_scope_path(&base, target));
                            saw_routing = true;
                        } else if is_plain_path(target)
                            && !child_dir_unproven
                            && let Some(dir) = effective.as_ref()
                        {
                            let dir = dir.clone();
                            effective = Some(resolve_scope_path(&dir, target));
                            saw_routing = true;
                        } else {
                            unproven = true;
                        }
                        i += 1;
                    } else if word == "--git-dir" || word == "--work-tree" {
                        match segment.get(i + 1) {
                            Some(target)
                                if is_plain_path(target)
                                    && (Path::new(target).is_absolute()
                                        || (!child_dir_unproven && effective.is_some())) =>
                            {
                                if Path::new(target).is_absolute() {
                                    targets.push(resolve_scope_string(&base, target));
                                } else if let Some(dir) = effective.as_ref() {
                                    targets.push(resolve_scope_string(dir, target));
                                }
                                saw_routing = true;
                            }
                            _ => unproven = true,
                        }
                        i += 2;
                    } else if let Some(target) = word
                        .strip_prefix("--git-dir=")
                        .or_else(|| word.strip_prefix("--work-tree="))
                    {
                        if is_plain_path(target) && Path::new(target).is_absolute() {
                            targets.push(resolve_scope_string(&base, target));
                            saw_routing = true;
                        } else if is_plain_path(target)
                            && !child_dir_unproven
                            && let Some(dir) = effective.as_ref()
                        {
                            targets.push(resolve_scope_string(dir, target));
                            saw_routing = true;
                        } else {
                            unproven = true;
                        }
                        i += 1;
                    } else if word == "-c" {
                        // config overrides may repoint worktree; later absolute pointers still prove.
                        unproven = true;
                        i += 2;
                    } else if word.starts_with('-') {
                        i += 1;
                    } else {
                        break;
                    }
                }
                if child_dir_unproven {
                    unproven = true;
                } else if let Some(dir) = effective.as_ref() {
                    targets.push(dir.to_string_lossy().to_string());
                    // `git -C` replaced shell cwd, so earlier failed `cd` states do not apply.
                    if effective == shell_directory {
                        targets.extend(
                            fallback_dirs
                                .iter()
                                .map(|dir| dir.to_string_lossy().to_string()),
                        );
                    }
                } else {
                    unproven = true;
                }
                // git -C affects this process, never the next shell command.
                effective = shell_directory;
            }
            "cargo" => {}
            "pushd" => {
                if elevated {
                    continue;
                }
                let mut args = &segment[idx + 1..];
                if args.first().is_some_and(|word| word == "--") {
                    args = &args[1..];
                }
                let [target] = args else {
                    unproven = true;
                    effective = None;
                    continue;
                };
                if target == "-" || target.starts_with('+') || !is_plain_path(target) {
                    unproven = true;
                    effective = None;
                    continue;
                }
                if Path::new(target).is_absolute() {
                    effective = Some(resolve_scope_path(&base, target));
                    saw_routing = true;
                } else if let Some(dir) = effective.as_ref() {
                    let dir = dir.clone();
                    effective = Some(resolve_scope_path(&dir, target));
                    saw_routing = true;
                } else {
                    unproven = true;
                }
            }
            _ => {
                // same-shell execution can move the repo; children leave this shell's cwd alone.
                if matches!(shell_word_name(program), "source" | "." | "eval" | "popd") {
                    unproven = true;
                    effective = None;
                }
            }
        }
    }
    if !saw_git || !saw_routing {
        return None;
    }
    if unproven && !targets.iter().any(|target| target == cwd) {
        // fail closed to tool cwd without dropping proved targets.
        targets.push(cwd.to_string());
    }
    Some(targets)
}

fn resolve_scope_path(base: &Path, target: &str) -> PathBuf {
    let joined = if Path::new(target).is_absolute() {
        PathBuf::from(target)
    } else {
        base.join(target)
    };
    joined
        .canonicalize()
        .unwrap_or_else(|_| normalize_path(&joined))
}

fn resolve_scope_string(base: &Path, target: &str) -> String {
    resolve_scope_path(base, target)
        .to_string_lossy()
        .to_string()
}

fn is_simple_shell_word(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
}

fn is_primary_checkout(command: &str, cwd: Option<&str>) -> bool {
    let session_dir = cwd.map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    let mut effective_cwd = session_dir.clone();
    let mut git_dir_override: Option<String> = None;
    let mut work_tree_override: Option<String> = None;

    if let Some(segments) = split_shell_segments(command) {
        for segment in segments {
            let mut idx = 0;
            let mut seg_git_dir = None;
            let mut seg_work_tree = None;
            while idx < segment.len() && is_env_assignment(&segment[idx]) {
                if let Some((k, v)) = segment[idx].split_once('=') {
                    if k == "GIT_DIR" {
                        seg_git_dir = Some(v.to_string());
                    } else if k == "GIT_WORK_TREE" {
                        seg_work_tree = Some(v.to_string());
                    }
                }
                idx += 1;
            }
            while idx < segment.len() {
                match shell_word_name(&segment[idx]) {
                    "sudo" | "doas" | "command" | "nohup" | "time" => {
                        idx += 1;
                        skip_leading_flags(&segment, &mut idx);
                    }
                    "env" => {
                        idx += 1;
                        while idx < segment.len() {
                            let w = &segment[idx];
                            if w == "--" {
                                idx += 1;
                                break;
                            }
                            if w == "-u" || w == "--unset" {
                                idx += 2;
                                continue;
                            }
                            if is_env_assignment(w) {
                                if let Some((k, v)) = w.split_once('=') {
                                    if k == "GIT_DIR" {
                                        seg_git_dir = Some(v.to_string());
                                    } else if k == "GIT_WORK_TREE" {
                                        seg_work_tree = Some(v.to_string());
                                    }
                                }
                                idx += 1;
                                continue;
                            }
                            if w.starts_with('-') {
                                idx += 1;
                                continue;
                            }
                            break;
                        }
                    }
                    "nice" => {
                        idx += 1;
                        let _ = skip_nice_flags(&segment, &mut idx);
                    }
                    "timeout" => {
                        idx += 1;
                        let _ = skip_timeout_args(&segment, &mut idx);
                    }
                    "exec" => {
                        idx += 1;
                        let _ = skip_exec_args(&segment, &mut idx);
                    }
                    _ => break,
                }
            }
            let Some(cmd) = segment.get(idx) else {
                continue;
            };
            if shell_word_name(cmd) == "cd" {
                if let SegmentAction::Cd(target) = cd_action(&segment[idx + 1..]) {
                    let next = if Path::new(&target).is_absolute() {
                        PathBuf::from(target)
                    } else {
                        effective_cwd.join(target)
                    };
                    effective_cwd = next.canonicalize().unwrap_or(next);
                }
                continue;
            }
            if shell_word_name(cmd) == "git" {
                let mut i = idx + 1;
                while i < segment.len() {
                    let w = &segment[i];
                    if w == "-C" {
                        if let Some(target) = segment.get(i + 1) {
                            let next = if Path::new(target).is_absolute() {
                                PathBuf::from(target)
                            } else {
                                effective_cwd.join(target)
                            };
                            effective_cwd = next.canonicalize().unwrap_or(next);
                            i += 2;
                            continue;
                        }
                    } else if let Some(target) = w.strip_prefix("-C") {
                        if !target.is_empty() {
                            let next = if Path::new(target).is_absolute() {
                                PathBuf::from(target)
                            } else {
                                effective_cwd.join(target)
                            };
                            effective_cwd = next.canonicalize().unwrap_or(next);
                            i += 1;
                            continue;
                        }
                    } else if w == "--git-dir" {
                        if let Some(target) = segment.get(i + 1) {
                            let next = if Path::new(target).is_absolute() {
                                PathBuf::from(target)
                            } else {
                                effective_cwd.join(target)
                            };
                            seg_git_dir = Some(next.to_string_lossy().to_string());
                            i += 2;
                            continue;
                        }
                    } else if let Some(target) = w.strip_prefix("--git-dir=") {
                        let next = if Path::new(target).is_absolute() {
                            PathBuf::from(target)
                        } else {
                            effective_cwd.join(target)
                        };
                        seg_git_dir = Some(next.to_string_lossy().to_string());
                        i += 1;
                        continue;
                    } else if w == "--work-tree" {
                        if let Some(target) = segment.get(i + 1) {
                            let next = if Path::new(target).is_absolute() {
                                PathBuf::from(target)
                            } else {
                                effective_cwd.join(target)
                            };
                            seg_work_tree = Some(next.to_string_lossy().to_string());
                            i += 2;
                            continue;
                        }
                    } else if let Some(target) = w.strip_prefix("--work-tree=") {
                        let next = if Path::new(target).is_absolute() {
                            PathBuf::from(target)
                        } else {
                            effective_cwd.join(target)
                        };
                        seg_work_tree = Some(next.to_string_lossy().to_string());
                        i += 1;
                        continue;
                    } else if w == "-c" {
                        i += 2;
                        continue;
                    } else if w.starts_with('-') {
                        i += 1;
                        continue;
                    }
                    break;
                }
                git_dir_override = seg_git_dir;
                work_tree_override = seg_work_tree;
                break;
            }
        }
    } else {
        let Some(cwd) = cwd else { return false };
        effective_cwd = PathBuf::from(cwd);
    }

    if cwd.is_none() && effective_cwd == Path::new(".") && git_dir_override.is_none() {
        return false;
    }

    if let Some(ref mut gd) = git_dir_override {
        let p = Path::new(gd);
        if !p.is_absolute() {
            *gd = effective_cwd.join(p).to_string_lossy().to_string();
        }
    }
    if let Some(ref mut wt) = work_tree_override {
        let p = Path::new(wt);
        if !p.is_absolute() {
            *wt = effective_cwd.join(p).to_string_lossy().to_string();
        }
    }

    let mut git_cmd = std::process::Command::new("git");
    git_cmd.args([
        "rev-parse",
        "--path-format=absolute",
        "--git-dir",
        "--git-common-dir",
    ]);
    git_cmd.current_dir(&effective_cwd);
    if let Some(ref gd) = git_dir_override {
        git_cmd.env("GIT_DIR", gd);
    }
    if let Some(ref wt) = work_tree_override {
        git_cmd.env("GIT_WORK_TREE", wt);
    }
    let Ok(output) = git_cmd.output() else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let Ok(text) = std::str::from_utf8(&output.stdout) else {
        return false;
    };
    let mut dirs = text.lines();
    matches!(
        (dirs.next(), dirs.next(), dirs.next()),
        (Some(git), Some(common), None) if git == common
    )
}

fn cd_runs_outside_scope(command: &str, cwd_matcher: &Matcher) -> bool {
    // only `&&` guarantees later commands inherit `cd`; keep segments separate.
    let mut pieces = command.split("&&");
    let Some(before) = pieces.next().and_then(split_shell_segments) else {
        return false;
    };
    if before.len() != 1 {
        return false;
    }
    let mut has_command = false;
    for piece in pieces {
        if piece.chars().any(|ch| matches!(ch, ';' | '|' | '&' | '\n'))
            || is_shell_consumer(piece.trim())
            || executes_quoted_strings(piece)
        {
            return false;
        }
        let Some(segments) = split_shell_segments(piece) else {
            return false;
        };
        if segments.len() != 1 || segments[0].is_empty() {
            return false;
        }
        // only bare git/cargo proves inherited cwd without wrappers or overrides.
        if !matches!(segments[0][0].as_str(), "git" | "cargo") {
            return false;
        }
        if segments[0].iter().any(|word| {
            matches!(shell_word_name(word), "cd" | "pushd" | "popd")
                || word.starts_with("-C")
                || word.starts_with("-c")
                || word == "--manifest-path"
                || word.starts_with("--manifest-path=")
                || word == "--chdir"
                || word.starts_with("--chdir=")
                || word == "--git-dir"
                || word.starts_with("--git-dir=")
                || word == "--work-tree"
                || word.starts_with("--work-tree=")
                || word.starts_with("GIT_DIR=")
                || word.starts_with("GIT_WORK_TREE=")
                || word.chars().any(|ch| matches!(ch, '$' | '`'))
        }) {
            return false;
        }
        has_command = true;
    }
    if !has_command {
        return false;
    }
    let [verb, target] = before[0].as_slice() else {
        return false;
    };
    if verb != "cd" || !Path::new(target).is_absolute() || !is_plain_path(target) {
        return false;
    }
    let Ok(target) = Path::new(target).canonicalize() else {
        return false;
    };
    if cwd_matcher.is_match(target.to_string_lossy().as_ref()) {
        return false;
    }
    // resolve enclosing repo rather than cwd: a `.git` file can point outside.
    match enclosing_repository(&target) {
        Some(Some(repository)) => !cwd_matcher.is_match(repository.to_string_lossy().as_ref()),
        Some(None) => true,
        None => false,
    }
}

/// enclosing primary repo via `.git` / `commondir`; `None` on unreadable pointer.
fn enclosing_repository(dir: &Path) -> Option<Option<PathBuf>> {
    let mut current = Some(dir);
    while let Some(candidate) = current {
        let dot_git = candidate.join(".git");
        if dot_git.is_dir() {
            return Some(Some(candidate.to_path_buf()));
        }
        if dot_git.is_file() {
            let pointer = std::fs::read_to_string(&dot_git).ok()?;
            let gitdir = pointer.trim().strip_prefix("gitdir:")?.trim();
            let gitdir = candidate.join(gitdir).canonicalize().ok()?;
            let common = match std::fs::read_to_string(gitdir.join("commondir")) {
                Ok(common) => gitdir.join(common.trim()).canonicalize().ok()?,
                Err(_) => gitdir,
            };
            return Some(Some(common.parent()?.to_path_buf()));
        }
        current = candidate.parent();
    }
    Some(None)
}

/// skipped heredoc body and its expanded substitution spans.
struct SkippedHeredocBody {
    intro_end: usize,
    body_end: usize,
    subs: Vec<(usize, usize)>,
}

/// split at unquoted `;`, `|`, `&`, and newlines so exclusions scope to one piece.
fn unquoted_command_pieces(raw: &str) -> Vec<&str> {
    let chars: Vec<char> = raw.chars().collect();
    let mut offsets: Vec<usize> = raw.char_indices().map(|(offset, _)| offset).collect();
    offsets.push(raw.len());
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    // non-shell heredoc bodies are inert data.
    let mut body: Option<SkippedHeredocBody> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        match (quote, c) {
            (Some('\''), '\'') => quote = None,
            (Some('\''), _) => {}
            (_, '\\') => escaped = true,
            (Some('"'), '"') => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, '<' | '>') if chars.get(i + 1) == Some(&'&') => i += 1,
            (None, '>') if chars.get(i + 1) == Some(&'|') => i += 1,
            (None, '&') if chars.get(i + 1) == Some(&'>') => {}
            (None, '<') if body.is_none() && chars.get(i + 1) == Some(&'<') => {
                if let Some(span) = try_consume_heredoc(&chars, i, &raw[start..offsets[i]])
                    && span.text.ends_with("__HEREDOC_STRIPPED__\n")
                    && let Some(intro_end) = (i..span.end).find(|&k| chars[k] == '\n')
                {
                    body = Some(SkippedHeredocBody {
                        intro_end,
                        body_end: span.end,
                        subs: span.subs,
                    });
                }
            }
            (None, '#')
                if i == start
                    || matches!(chars[i - 1], ' ' | '\t')
                        && chars[..i - 1]
                            .iter()
                            .rev()
                            .take_while(|&&c| c == '\\')
                            .count()
                            .is_multiple_of(2) =>
            {
                pieces.push(&raw[start..offsets[i]]);
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                start = offsets[i];
                continue;
            }
            (None, ';' | '|' | '&' | '\n') => {
                pieces.push(&raw[start..offsets[i]]);
                start = offsets[i + 1];
                if body.as_ref().is_some_and(|held| held.intro_end == i) {
                    let held = body.take().expect("heredoc body tracked");
                    for (sub_start, sub_end) in held.subs {
                        // split executed substitutions so chained commands match at piece start.
                        pieces.extend(split_kept_substitution(
                            &raw[offsets[sub_start]..offsets[sub_end]],
                        ));
                    }
                    start = offsets[held.body_end];
                    i = held.body_end;
                    continue;
                }
            }
            (None, _) => {}
        }
        i += 1;
    }
    pieces.push(&raw[start..]);
    pieces.retain(|piece| !piece.trim().is_empty());
    pieces
}

fn strip_quoted(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut offsets: Vec<usize> = raw.char_indices().map(|(offset, _)| offset).collect();
    offsets.push(raw.len());
    let n = chars.len();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    while i < n {
        let c = chars[i];
        match c {
            '$' if i + 1 < n && chars[i + 1] == '\'' => {
                // ansi-c quoting can spell command words such as `git $'reset'`.
                i += 2;
                let start_idx = i;
                while i < n && chars[i] != '\'' {
                    i += 1;
                }
                let word: String = chars[start_idx..i].iter().collect();
                if is_simple_shell_word(&word) {
                    out.push_str(&word);
                } else {
                    out.push_str("''");
                }
                if i < n {
                    i += 1;
                }
            }
            '\'' => {
                i += 1;
                let start_idx = i;
                while i < n && chars[i] != '\'' {
                    i += 1;
                }
                let word: String = chars[start_idx..i].iter().collect();
                if word.is_empty() {
                    // empty quotes splice adjacent command-word fragments.
                } else if is_simple_shell_word(&word) {
                    out.push_str(&word);
                } else {
                    out.push('\'');
                    out.push('\'');
                }
                if i < n {
                    i += 1;
                }
            }
            '"' => {
                i += 1;
                let start_idx = i;
                let mut escaped = false;
                let mut has_subst = false;
                let mut sub_out = String::new();
                while i < n {
                    if escaped {
                        escaped = false;
                        i += 1;
                        continue;
                    }
                    match chars[i] {
                        '\\' => {
                            escaped = true;
                            i += 1;
                        }
                        '`' => {
                            has_subst = true;
                            let end = skip_shell_expansion(raw.as_bytes(), offsets[i]);
                            let text = &raw[offsets[i]..end];
                            sub_out.push_str(text);
                            i += text.chars().count();
                        }
                        '$' if chars.get(i + 1) == Some(&'(') => {
                            has_subst = true;
                            let start = offsets[i];
                            let end = skip_shell_expansion(raw.as_bytes(), start);
                            let text = &raw[start..end];
                            sub_out.push_str(text);
                            i += text.chars().count();
                        }
                        '"' => break,
                        _ => i += 1,
                    }
                }
                if has_subst {
                    out.push('"');
                    out.push_str(&sub_out);
                    out.push('"');
                } else {
                    let word: String = chars[start_idx..i].iter().collect();
                    if word.is_empty() {
                        // empty quotes splice adjacent command-word fragments.
                    } else if is_simple_shell_word(&word) {
                        out.push_str(&word);
                    } else {
                        out.push('"');
                        out.push('"');
                    }
                }
                if i < n {
                    i += 1;
                }
            }
            '\\' => {
                if i + 1 < n && chars[i + 1] == '\n' {
                    i += 2;
                } else if i + 1 < n
                    && (chars[i + 1].is_ascii_alphanumeric()
                        || chars[i + 1] == '_'
                        || chars[i + 1] == '-')
                {
                    i += 1;
                    out.push(chars[i]);
                    i += 1;
                } else {
                    out.push(c);
                    i += 1;
                    if i < n {
                        out.push(chars[i]);
                        i += 1;
                    }
                }
            }
            '<' if i + 1 < n && chars[i + 1] == '<' => match try_consume_heredoc(&chars, i, &out) {
                Some(span) => {
                    out.push_str(&span.text);
                    i = span.end;
                }
                None => {
                    out.push(c);
                    i += 1;
                }
            },
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

struct HeredocSpan {
    text: String,
    end: usize,
    opener_end: usize,
    intro_end: usize,
    inert: bool,
    /// substitution spans inside an unquoted body; always empty when quoted.
    subs: Vec<(usize, usize)>,
}

/// returns `None` when not a terminated heredoc so caller leaves text unblanked.
fn try_consume_heredoc(chars: &[char], start: usize, out_so_far: &str) -> Option<HeredocSpan> {
    let n = chars.len();
    let mut j = start + 2;
    if j < n && (chars[j] == '-' || chars[j] == '~') {
        j += 1;
    }
    while j < n && (chars[j] == ' ' || chars[j] == '\t') {
        j += 1;
    }
    let quote = if j < n && (chars[j] == '\'' || chars[j] == '"') {
        let q = chars[j];
        j += 1;
        Some(q)
    } else if j < n && chars[j] == '\\' {
        j += 1;
        Some('\\')
    } else {
        None
    };
    let quoted = quote.is_some();
    let word_start = j;
    while j < n
        && (chars[j].is_alphanumeric() || chars[j] == '_' || chars[j] == '-' || chars[j] == '.')
    {
        j += 1;
    }
    if j == word_start {
        return None;
    }
    let delim: String = chars[word_start..j].iter().collect();
    if let Some(q) = quote
        && q != '\\'
    {
        if j < n && chars[j] == q {
            j += 1;
        } else {
            return None;
        }
    }

    let opener_end = j;
    let intro_start = start;
    while j < n && chars[j] != '\n' {
        j += 1;
    }
    if j < n {
        j += 1;
    }
    let intro_end = j.saturating_sub(1);
    let intro: String = chars[intro_start..j].iter().collect();

    let mut body_end = j;
    let mut found = false;
    let mut literal_terminator = false;
    let mut k = j;
    while k <= n {
        let mut line_end = k;
        while line_end < n && chars[line_end] != '\n' {
            line_end += 1;
        }
        let line: String = chars[k..line_end].iter().collect();
        if line.trim() == delim {
            literal_terminator = line == delim
                || (chars.get(start + 2) == Some(&'-') && line.trim_start_matches('\t') == delim);
            body_end = if line_end < n { line_end + 1 } else { line_end };
            found = true;
            break;
        }
        if line_end >= n {
            break;
        }
        k = line_end + 1;
    }
    if !found {
        return None;
    }

    if is_shell_consumer(command_tail(out_so_far))
        || has_shell_pipeline(&intro)
        || command_substitution_runs_at_command_position(out_so_far)
    {
        // shell consumer executes the heredoc body; keep it verbatim for matchers.
        let verbatim: String = chars[intro_start..body_end].iter().collect();
        return Some(HeredocSpan {
            text: verbatim,
            end: body_end,
            opener_end,
            intro_end,
            inert: false,
            subs: Vec::new(),
        });
    }
    if !quoted {
        // unquoted bodies retain only substitutions; unscannable bodies stay intact.
        let subs = heredoc_substitution_spans(&chars[j..body_end])?;
        let mut text = intro.clone();
        for &(start, end) in &subs {
            text.push_str(&chars[j + start..j + end].iter().collect::<String>());
            text.push('\n');
        }
        text.push_str("__HEREDOC_STRIPPED__\n");
        let subs = subs
            .into_iter()
            .map(|(start, end)| (j + start, j + end))
            .collect();
        return Some(HeredocSpan {
            text,
            end: body_end,
            opener_end,
            intro_end,
            inert: false,
            subs,
        });
    }
    Some(HeredocSpan {
        text: format!("{intro}__HEREDOC_STRIPPED__\n"),
        end: body_end,
        opener_end,
        intro_end,
        inert: literal_terminator,
        subs: Vec::new(),
    })
}

/// `$(...)`/backtick spans in an unquoted heredoc body; `None` fails closed to intact body.
fn heredoc_substitution_spans(body: &[char]) -> Option<Vec<(usize, usize)>> {
    let mut spans = Vec::new();
    let mut i = 0;
    while i < body.len() {
        match body[i] {
            '\\' => i += 2,
            '$' if body.get(i + 1) == Some(&'(') => {
                let end = balanced_substitution_end(body, i + 2)?;
                spans.push((i, end));
                i = end;
            }
            '`' => {
                let end = skip_backquoted(body, i)?;
                spans.push((i, end));
                i = end;
            }
            _ => i += 1,
        }
    }
    Some(spans)
}

fn skip_single_quoted(body: &[char], open: usize) -> Option<usize> {
    let mut i = open + 1;
    while i < body.len() && body[i] != '\'' {
        i += 1;
    }
    if i >= body.len() {
        return None;
    }
    Some(i + 1)
}

fn skip_backquoted(body: &[char], open: usize) -> Option<usize> {
    let mut i = open + 1;
    loop {
        if i >= body.len() {
            return None;
        }
        if body[i] == '\\' {
            i += 2;
            continue;
        }
        i += 1;
        if body[i - 1] == '`' {
            return Some(i);
        }
    }
}

/// index past `"` inside a command substitution; tracks nested expansions so inner quotes cannot truncate.
fn skip_substitution_dquote(body: &[char], open: usize) -> Option<usize> {
    let mut i = open + 1;
    while i < body.len() {
        match body[i] {
            '\\' => i += 2,
            '"' => return Some(i + 1),
            '`' => i = skip_backquoted(body, i)?,
            '$' if body.get(i + 1) == Some(&'{') => {
                i = skip_substitution_brace(body, i)?;
            }
            '$' if body.get(i + 1) == Some(&'(') => {
                i = balanced_substitution_end(body, i + 2)?;
            }
            _ => i += 1,
        }
    }
    None
}

/// index past `}` of `${...}` inside a command substitution so inner `)` cannot alter paren depth.
fn skip_substitution_brace(body: &[char], open: usize) -> Option<usize> {
    let mut depth = 1;
    let mut i = open + 2;
    while i < body.len() {
        match body[i] {
            '\\' => i += 2,
            '\'' => i = skip_single_quoted(body, i)?,
            '"' => i = skip_substitution_dquote(body, i)?,
            '`' => i = skip_backquoted(body, i)?,
            '$' if body.get(i + 1) == Some(&'{') => {
                depth += 1;
                i += 2;
            }
            '$' if body.get(i + 1) == Some(&'(') => {
                i = balanced_substitution_end(body, i + 2)?;
            }
            '}' => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => i += 1,
        }
    }
    None
}

/// split nested command substitutions so each command starts a piece for anchored matchers.
fn split_kept_substitution(span: &str) -> Vec<&str> {
    let chars: Vec<char> = span.chars().collect();
    let mut offsets: Vec<usize> = span.char_indices().map(|(offset, _)| offset).collect();
    offsets.push(span.len());
    let mut pieces = Vec::new();
    split_span_level(&chars, &offsets, span, 0, chars.len(), &mut pieces);
    pieces.retain(|piece| !piece.trim().is_empty());
    pieces
}

fn split_span_level<'a>(
    chars: &[char],
    offsets: &[usize],
    span: &'a str,
    from: usize,
    to: usize,
    pieces: &mut Vec<&'a str>,
) {
    let mut start = from;
    let mut i = from;
    while i < to {
        match chars[i] {
            '\\' => i += 2,
            '\'' => match skip_single_quoted(chars, i) {
                Some(end) if end <= to => i = end,
                _ => i += 1,
            },
            '"' => match skip_substitution_dquote(chars, i) {
                Some(end) if end <= to => {
                    descend_span_level(chars, offsets, span, i + 1, end - 1, true, pieces);
                    i = end;
                }
                _ => i += 1,
            },
            '$' if chars.get(i + 1) == Some(&'{') => match skip_substitution_brace(chars, i) {
                Some(end) if end <= to => {
                    descend_span_level(chars, offsets, span, i + 2, end - 1, false, pieces);
                    i = end;
                }
                _ => i += 1,
            },
            '<' if chars.get(i + 1) == Some(&'<') => {
                match nested_heredoc_subs(chars, offsets, span, i, to) {
                    Some((end, subs)) => {
                        for (from, to) in subs {
                            split_span_level(chars, offsets, span, from, to, pieces);
                        }
                        i = end;
                    }
                    None => i += 1,
                }
            }
            ';' | '|' | '&' | '\n' => {
                pieces.push(&span[offsets[start]..offsets[i]]);
                start = i + 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    pieces.push(&span[offsets[start]..offsets[to]]);
}

/// expose nested substitutions inside skipped ranges whose own separators are literal.
fn descend_span_level<'a>(
    chars: &[char],
    offsets: &[usize],
    span: &'a str,
    from: usize,
    to: usize,
    in_dquote: bool,
    pieces: &mut Vec<&'a str>,
) {
    let mut i = from;
    while i < to {
        match chars[i] {
            '\\' => i += 2,
            '\'' if !in_dquote => match skip_single_quoted(chars, i) {
                Some(end) if end <= to => i = end,
                _ => i += 1,
            },
            '"' => match skip_substitution_dquote(chars, i) {
                Some(end) if end <= to => {
                    descend_span_level(chars, offsets, span, i + 1, end - 1, true, pieces);
                    i = end;
                }
                _ => i += 1,
            },
            '$' if chars.get(i + 1) == Some(&'{') => match skip_substitution_brace(chars, i) {
                Some(end) if end <= to => {
                    descend_span_level(chars, offsets, span, i + 2, end - 1, false, pieces);
                    i = end;
                }
                _ => i += 1,
            },
            '$' | '<' | '>'
                if chars.get(i + 1) == Some(&'(') && (chars[i] == '$' || !in_dquote) =>
            {
                match balanced_substitution_end(chars, i + 2) {
                    Some(end) if end <= to => {
                        split_span_level(chars, offsets, span, i, end, pieces);
                        i = end;
                    }
                    _ => i += 1,
                }
            }
            '`' => match skip_backquoted(chars, i) {
                Some(end) if end <= to => {
                    split_span_level(chars, offsets, span, i, end, pieces);
                    i = end;
                }
                _ => i += 1,
            },
            '<' if chars.get(i + 1) == Some(&'<') => {
                match nested_heredoc_subs(chars, offsets, span, i, to) {
                    Some((end, subs)) => {
                        for (from, to) in subs {
                            split_span_level(chars, offsets, span, from, to, pieces);
                        }
                        i = end;
                    }
                    None => i += 1,
                }
            }
            _ => i += 1,
        }
    }
}

/// nested heredoc end and expanded substitution spans; `None` if unparsed or shell-consumed.
fn nested_heredoc_subs(
    chars: &[char],
    offsets: &[usize],
    span: &str,
    at: usize,
    to: usize,
) -> Option<(usize, Vec<(usize, usize)>)> {
    let found = try_consume_heredoc(chars, at, &span[..offsets[at]])?;
    if !found.text.ends_with("__HEREDOC_STRIPPED__\n") || found.end > to {
        return None;
    }
    Some((found.end, found.subs))
}

fn balanced_substitution_end(body: &[char], open: usize) -> Option<usize> {
    let mut depth = 1;
    let mut i = open;
    while i < body.len() {
        match body[i] {
            '\\' => i += 2,
            '\'' => i = skip_single_quoted(body, i)?,
            '"' => i = skip_substitution_dquote(body, i)?,
            '`' => i = skip_backquoted(body, i)?,
            '$' if body.get(i + 1) == Some(&'{') => {
                i = skip_substitution_brace(body, i)?;
            }
            '$' if body.get(i + 1) == Some(&'(') => {
                depth += 1;
                i += 2;
            }
            '(' => {
                depth += 1;
                i += 1;
            }
            ')' => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            '<' if body.get(i + 1) == Some(&'<') => return None,
            _ => i += 1,
        }
    }
    None
}

fn command_substitution_runs_at_command_position(before: &str) -> bool {
    let Some(start) = before.rfind("$(") else {
        return false;
    };
    before[start + 2..].trim() == "cat" && command_tail(&before[..start]).is_empty()
}

fn has_shell_pipeline(intro: &str) -> bool {
    let mut parts = intro.split('|');
    let _ = parts.next();
    for part in parts {
        let trimmed = part.trim().trim_start_matches('(').trim();
        if is_shell_consumer(trimmed) || executes_quoted_strings(trimmed) {
            return true;
        }
    }
    false
}

/// text after the last command separator in `s`.
fn command_tail(s: &str) -> &str {
    // separators below are 1-byte ASCII, so `idx + 1` is a valid boundary.
    match s.rfind(['\n', ';', '&', '|', '`', '(']) {
        Some(idx) => s[idx + 1..].trim_start(),
        None => s.trim_start(),
    }
}

fn is_shell_consumer(tail: &str) -> bool {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(
            r"^(?:sudo\s+|env\s+\S+\s+|[a-zA-Z_][a-zA-Z0-9_]*=\S*\s+)*(?:(?:\S*/)?(?:ba|z|da|k|a)?sh\b|eval\b|source\b|\.\s|ssh\s)",
        )
        .expect("static regex")
    })
    .is_match(tail)
}

fn executes_quoted_strings(raw: &str) -> bool {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r"(?:\b(?:ba|z|da|k|a)?sh\b[^\n;|&]*\s-[a-zA-Z]*c\b)|\beval\b|\bxargs\b")
            .expect("static regex")
    })
    .is_match(raw)
}

/// default targets for shell-aware rules so file-edit tools do not match.
const SHELL_TOOLS: &[&str] = &[
    "Bash",
    "shell",
    "local_shell",
    "exec_command",
    "run_terminal_cmd",
    "terminal",
    "execute",
];

fn is_shell_tool(tool: &str) -> bool {
    SHELL_TOOLS.iter().any(|x| x.eq_ignore_ascii_case(tool))
}

/// true when every recursive `rm` resolves strictly inside cwd (or `cd <parent> && rm -rf <child>` under home);
/// fails closed on globs, vars, substitutions, subshells, scratch roots, or sudo.
fn rm_targets_confined_with_opts(
    command: &str,
    cwd: Option<&str>,
    custom_protected: &[String],
    scratch: &[String],
    named: bool,
) -> bool {
    let Some(cwd) = cwd.map(str::trim).filter(|cwd| !cwd.is_empty()) else {
        return false;
    };
    let cwd = PathBuf::from(cwd);
    if !cwd.is_absolute() {
        return false;
    }
    let base = normalize_path(&cwd);

    let mut protected_roots = default_protected_roots();
    protected_roots.extend(custom_protected.iter().map(PathBuf::from));

    let home = tm_machine::paths::login_home_dir().ok();
    let scratch: Vec<PathBuf> = scratch
        .iter()
        .filter_map(|root| match root.strip_prefix("~/") {
            Some(rest) => home.as_ref().map(|home| home.join(rest)),
            None => Some(PathBuf::from(root)),
        })
        .map(|root| normalize_path(&root))
        .collect();
    let rules = RmRoots {
        protected: &protected_roots,
        scratch: &scratch,
        home: home.as_deref(),
    };
    run_rm_target_check_with_opts(&base, &base, command, 0, &rules, named) == Some(true)
}

struct RmRoots<'a> {
    protected: &'a [PathBuf],
    scratch: &'a [PathBuf],
    home: Option<&'a Path>,
}

/// an operand strictly below a configured scratch root, both as written and
/// with symlinks resolved, so a link inside scratch cannot reach elsewhere.
fn scratch_operand(operand: &str, effective: &Path, roots: &RmRoots) -> bool {
    let expanded = match (operand.strip_prefix("~/"), roots.home) {
        (Some(rest), Some(home)) => home.join(rest),
        (Some(_), None) => return false,
        (None, _) => PathBuf::from(operand),
    };
    let text = expanded.to_string_lossy();
    if !is_plain_path(&text) || text.split('/').any(|part| part == "..") {
        return false;
    }
    let joined = normalize_path(&effective.join(&expanded));
    let real = resolve_deepest_existing(&joined).unwrap_or_else(|| joined.clone());
    let real_roots: Vec<PathBuf> = roots
        .scratch
        .iter()
        .map(|root| root.canonicalize().unwrap_or_else(|_| root.clone()))
        .collect();
    let below = |path: &Path| {
        roots
            .scratch
            .iter()
            .chain(&real_roots)
            .any(|root| is_strictly_inside(path, root))
            && !is_protected_root(path, roots.protected)
    };
    below(&joined) && below(&real)
}

/// remote `rm -rf` containment: needs `cd <parent> && rm -rf <child>` or `tm exec --cwd <parent>` with depth >= 3 outside protected roots.
/// when `named` is true, literal depth >= 3 paths outside protected roots and parent chain also pass.
fn remote_rm_targets_confined(
    command: &str,
    remote_cwd: Option<&str>,
    custom_protected: &[String],
    named: bool,
) -> bool {
    let Some(segments) = split_shell_segments_detailed(command) else {
        return false;
    };
    let mut protected_roots = default_protected_roots();
    protected_roots.extend(custom_protected.iter().map(PathBuf::from));
    let initial_parent = remote_cwd.and_then(|dir| validated_remote_parent(dir, &protected_roots));
    let mut parent = initial_parent.clone();
    let mut changed_dir = false;
    let mut destructive_found = false;
    for seg in &segments {
        if !matches!(seg.separator, ShellSeparator::Start | ShellSeparator::And) {
            parent = if changed_dir {
                None
            } else {
                initial_parent.clone()
            };
        }
        match classify_segment(&seg.words) {
            SegmentAction::Ignore => {}
            SegmentAction::Cd(target) => {
                let Some(path) = validated_remote_parent(&target, &protected_roots) else {
                    return false;
                };
                parent = Some(path);
                changed_dir = true;
            }
            SegmentAction::Rm {
                sudo,
                destructive,
                operands,
            } => {
                if !destructive {
                    continue;
                }
                if sudo
                    || operands.is_empty()
                    || !operands.iter().all(|operand| {
                        remote_rm_operand_allowed(
                            operand,
                            parent.as_deref(),
                            &protected_roots,
                            named,
                        )
                    })
                {
                    return false;
                }
                destructive_found = true;
            }
            _ => return false,
        }
    }
    destructive_found
}

fn validated_remote_parent(target: &str, protected_roots: &[PathBuf]) -> Option<PathBuf> {
    let path = Path::new(target);
    if !is_plain_path(target) || !path.is_absolute() || target.split('/').any(|part| part == "..") {
        return None;
    }
    let path = normalize_path(path);
    if path.components().count() < 4 || is_protected_root(&path, protected_roots) {
        return None;
    }
    Some(path)
}

fn remote_rm_operand_allowed(
    operand: &str,
    parent: Option<&Path>,
    protected_roots: &[PathBuf],
    named: bool,
) -> bool {
    if let Some(base) = parent {
        if is_exact_child_name(operand)
            || operand.strip_prefix("./").is_some_and(is_exact_child_name)
        {
            return true;
        }
        if Path::new(operand).is_absolute()
            && is_plain_path(operand)
            && !operand.split('/').any(|part| part == "..")
        {
            let norm = normalize_path(Path::new(operand));
            if norm.parent() == Some(base)
                && norm
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(is_exact_child_name)
            {
                return true;
            }
        }
    }
    if !named
        || !is_plain_path(operand)
        || operand == "."
        || operand.split('/').any(|part| part == "..")
    {
        return false;
    }
    let resolved = if Path::new(operand).is_absolute() {
        normalize_path(Path::new(operand))
    } else if let Some(base) = parent {
        normalize_path(&base.join(operand))
    } else {
        return false;
    };
    !is_protected_root(&resolved, protected_roots)
        && resolved.components().count() >= 4
        && parent.is_none_or(|base| !base.starts_with(&resolved))
}

#[cfg(test)]
pub(crate) fn rm_targets_confined(command: &str, cwd: Option<&str>) -> bool {
    rm_targets_confined_with_opts(command, cwd, &[], &[], false)
}

fn run_rm_target_check_with_opts(
    session: &Path,
    root: &Path,
    command: &str,
    depth: usize,
    roots: &RmRoots,
    named: bool,
) -> Option<bool> {
    let protected_roots = roots.protected;
    if depth > 8 || is_protected_root(root, protected_roots) {
        return None;
    }
    let segments = split_shell_segments_detailed(command)?;
    let mut effective = root.to_path_buf();
    let mut destructive_found = false;
    let mut pipeline_confined = false;
    // earlier literal assignments propagate across segments outside pipelines or command prefixes.
    let mut vars: std::collections::HashMap<String, String> = Default::default();

    for (index, seg) in segments.iter().enumerate() {
        if seg.separator != ShellSeparator::Pipe {
            pipeline_confined = false;
        }
        if !seg.words.is_empty() && seg.words.iter().all(|w| is_env_assignment(w)) {
            let piped = seg.separator == ShellSeparator::Pipe
                || segments
                    .get(index + 1)
                    .is_some_and(|next| next.separator == ShellSeparator::Pipe);
            for word in &seg.words {
                let (name, value) = word.split_once('=').unwrap_or_default();
                let value = expand_assigned(value, &vars);
                if !piped && is_plain_path(&value) {
                    vars.insert(name.to_string(), value);
                } else {
                    vars.remove(name);
                }
            }
            continue;
        }
        let words: Vec<String> = seg
            .words
            .iter()
            .map(|word| expand_assigned(word, &vars))
            .collect();

        match classify_segment(&words) {
            SegmentAction::Ignore => {
                if seg.separator == ShellSeparator::Pipe && pipeline_confined {
                    let first_word = seg.words.first().map(|w| shell_word_name(w));
                    if !matches!(
                        first_word,
                        Some(
                            "grep"
                                | "egrep"
                                | "fgrep"
                                | "sort"
                                | "uniq"
                                | "head"
                                | "tail"
                                | "tr"
                                | "cat"
                        )
                    ) {
                        pipeline_confined = false;
                    }
                }
            }
            SegmentAction::Fail => return None,
            SegmentAction::Cd(target) if named => {
                if !is_plain_path(&target) {
                    return None;
                }
                effective = normalize_path(&effective.join(&target));
            }
            SegmentAction::Cd(target) => {
                effective = retarget_cd(&target, &effective, session, protected_roots)?;
            }
            SegmentAction::Shell { script, sudo } => {
                match run_rm_target_check_with_opts(
                    session,
                    &effective,
                    &script,
                    depth + 1,
                    roots,
                    named,
                ) {
                    None => return None,
                    Some(false) => {}
                    Some(true) if sudo => return None,
                    Some(true) => destructive_found = true,
                }
            }
            SegmentAction::Rm {
                sudo,
                destructive,
                operands,
            } => {
                if !destructive {
                    continue;
                }
                destructive_found = true;
                if sudo || operands.is_empty() {
                    return None;
                }
                if !roots.scratch.is_empty()
                    && operands
                        .iter()
                        .all(|operand| scratch_operand(operand, &effective, roots))
                {
                    continue;
                }
                if is_protected_root(&effective, protected_roots) {
                    return None;
                }
                if named {
                    if !operands.iter().all(|operand| {
                        named_operand_allowed(operand, &effective, session, protected_roots)
                    }) {
                        return None;
                    }
                    continue;
                }
                // outside the session, only exact child names of the cd parent
                if !effective.starts_with(session)
                    && operands.iter().any(|operand| !is_exact_child_name(operand))
                {
                    return None;
                }
                if !operands.iter().all(|operand| {
                    is_plain_path(operand) && operand_confined(operand, &effective, protected_roots)
                }) {
                    return None;
                }
            }
            SegmentAction::Find {
                sudo,
                roots,
                destructive,
            } => {
                // a cd outside the session may only name exact rm children
                if !effective.starts_with(session) {
                    return None;
                }
                // confined when root is `.` or strictly inside cwd; shared across -delete/-exec and pipes.
                let roots_confined = !roots.is_empty()
                    && roots.iter().all(|r| {
                        if !is_plain_path(r) {
                            return false;
                        }
                        if r == "." || r == "./" {
                            return !is_protected_root(&effective, protected_roots);
                        }
                        target_confined(r, &effective)
                            && !holds_tracked_files_in_a_primary_checkout(&effective.join(r))
                    });

                pipeline_confined = roots_confined;

                if destructive {
                    destructive_found = true;
                    if sudo || is_protected_root(&effective, protected_roots) || !roots_confined {
                        return None;
                    }
                }
            }
            SegmentAction::Xargs { sudo, destructive } => {
                if !destructive {
                    continue;
                }
                destructive_found = true;
                if !effective.starts_with(session)
                    || sudo
                    || is_protected_root(&effective, protected_roots)
                {
                    return None;
                }
                if seg.separator == ShellSeparator::Pipe && pipeline_confined {
                    // confined to cwd
                } else {
                    return None;
                }
            }
        }
    }
    Some(destructive_found)
}

/// expand literal command-local `$NAME` / `${NAME}` vars; other vars stay unresolved.
fn expand_assigned(word: &str, vars: &std::collections::HashMap<String, String>) -> String {
    if vars.is_empty() || !word.contains('$') {
        return word.to_string();
    }
    let mut out = String::with_capacity(word.len());
    let mut rest = word;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let (name, consumed) = if let Some(braced) = after.strip_prefix('{') {
            match braced.find('}') {
                Some(end) => (&braced[..end], end + 2),
                None => ("", 0),
            }
        } else {
            let end = after
                .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                .unwrap_or(after.len());
            (&after[..end], end)
        };
        match vars.get(name).filter(|_| !name.is_empty()) {
            Some(value) => {
                out.push_str(value);
                rest = &after[consumed..];
            }
            None => {
                out.push('$');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

enum SegmentAction {
    Ignore,
    Fail,
    Cd(String),
    Shell {
        script: String,
        sudo: bool,
    },
    Rm {
        sudo: bool,
        destructive: bool,
        operands: Vec<String>,
    },
    Find {
        sudo: bool,
        roots: Vec<String>,
        destructive: bool,
    },
    Xargs {
        sudo: bool,
        destructive: bool,
    },
}

fn classify_segment(words: &[String]) -> SegmentAction {
    let mut idx = 0;
    let mut sudo = false;
    loop {
        while idx < words.len() && is_env_assignment(&words[idx]) {
            idx += 1;
        }
        let Some(word) = words.get(idx) else {
            return SegmentAction::Ignore;
        };
        match shell_word_name(word) {
            "sudo" | "doas" => {
                sudo = true;
                idx += 1;
                skip_leading_flags(words, &mut idx);
            }
            "command" | "nohup" | "time" => {
                idx += 1;
                skip_leading_flags(words, &mut idx);
            }
            "env" => {
                idx += 1;
                let flags = idx;
                if !skip_env_flags(words, &mut idx) {
                    return SegmentAction::Fail;
                }
                // a directory change the cd tracking cannot see
                if words[flags..idx].iter().any(|word| {
                    word.starts_with("-C") || word.starts_with("--chdir") || word.starts_with("-S")
                }) {
                    return SegmentAction::Fail;
                }
            }
            "nice" => {
                idx += 1;
                if !skip_nice_flags(words, &mut idx) {
                    return SegmentAction::Fail;
                }
            }
            "timeout" => {
                idx += 1;
                if !skip_timeout_args(words, &mut idx) {
                    return SegmentAction::Fail;
                }
            }
            "exec" => {
                idx += 1;
                if !skip_exec_args(words, &mut idx) {
                    return SegmentAction::Fail;
                }
            }
            _ => break,
        }
    }
    let Some(command) = words.get(idx) else {
        return SegmentAction::Ignore;
    };
    let tail = &words[idx..];

    if shell_word_name(command) == "xargs" {
        return classify_xargs(tail, sudo);
    }
    if shell_word_name(command) == "find" {
        return classify_find(tail, sudo);
    }

    if tail.iter().any(|word| shell_word_name(word) == "xargs") {
        return SegmentAction::Fail;
    }

    // match `rm` before `shell_script` so `rm -rf bash -c` stays operands.
    if shell_word_name(command) == "rm" {
        let (destructive, operands) = rm_invocation(&tail[1..]);
        return SegmentAction::Rm {
            sudo,
            destructive,
            operands,
        };
    }
    if let Some(script) = shell_script(tail) {
        return SegmentAction::Shell { script, sudo };
    }
    match shell_word_name(command) {
        "cd" => {
            if sudo {
                SegmentAction::Fail
            } else {
                cd_action(&tail[1..])
            }
        }
        // moves the directory without the `cd` the checks resolve
        "pushd" | "popd" | "chdir" => SegmentAction::Fail,
        "eval" => SegmentAction::Shell {
            script: tail[1..].join(" "),
            sudo,
        },
        _ => {
            if tail.iter().any(|word| is_rm_word(word)) {
                SegmentAction::Fail
            } else {
                SegmentAction::Ignore
            }
        }
    }
}

fn classify_find(tail: &[String], sudo: bool) -> SegmentAction {
    let mut roots = Vec::new();
    let mut destructive = false;
    let mut idx = 1;
    while idx < tail.len() {
        let arg = &tail[idx];
        if matches!(arg.as_str(), "-H" | "-L" | "-P" | "-E" | "-X") {
            idx += 1;
            continue;
        }
        if arg.starts_with('-') || arg == "(" || arg == "!" {
            break;
        }
        roots.push(arg.clone());
        idx += 1;
    }
    while idx < tail.len() {
        let arg = &tail[idx];
        if arg == "-delete" {
            destructive = true;
        } else if matches!(arg.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")
            && let Some(next_cmd) = tail.get(idx + 1)
        {
            if shell_word_name(next_cmd) == "rm" {
                destructive = true;
            } else if is_shell_interpreter(next_cmd) {
                return SegmentAction::Fail;
            }
        }
        idx += 1;
    }
    SegmentAction::Find {
        sudo,
        roots,
        destructive,
    }
}

fn classify_xargs(tail: &[String], sudo: bool) -> SegmentAction {
    let mut idx = 1;
    skip_carrier_flags(
        tail,
        &mut idx,
        &[
            "-E",
            "-I",
            "-L",
            "-n",
            "-P",
            "-s",
            "-d",
            "--eof",
            "--replace",
            "--max-lines",
            "--max-args",
            "--max-procs",
            "--max-chars",
            "--delimiter",
        ],
    );
    let Some(cmd) = tail.get(idx) else {
        return SegmentAction::Fail;
    };
    if shell_word_name(cmd) == "rm" {
        let (destructive, _) = rm_invocation(&tail[idx + 1..]);
        let carries_recursive = tail[idx + 1..].iter().any(|a| {
            if a.starts_with('-') && !a.starts_with("--") {
                a.contains('r') || a.contains('R')
            } else {
                a == "--recursive"
            }
        });
        SegmentAction::Xargs {
            sudo,
            destructive: destructive || carries_recursive,
        }
    } else {
        SegmentAction::Ignore
    }
}

/// single `cd` target; fails closed on bare `cd`, `cd -`, flags, or extra operands.
fn cd_action(args: &[String]) -> SegmentAction {
    let mut idx = 0;
    while let Some(flag) = args.get(idx) {
        if flag == "--" {
            idx += 1;
            break;
        }
        if matches!(flag.as_str(), "-P" | "-L" | "-e" | "-@") {
            idx += 1;
            continue;
        }
        if flag.starts_with('-') {
            return SegmentAction::Fail;
        }
        break;
    }
    match (args.get(idx), args.get(idx + 1)) {
        // expand unquoted `~`; quoted `~` fails `cd` at runtime and halts `&&`.
        (Some(target), None) => match (target.strip_prefix('~'), std::env::var("HOME")) {
            (Some(rest), Ok(home)) if rest.is_empty() || rest.starts_with('/') => {
                SegmentAction::Cd(format!("{home}{rest}"))
            }
            _ => SegmentAction::Cd(target.clone()),
        },
        _ => SegmentAction::Fail,
    }
}

fn shell_script(tail: &[String]) -> Option<String> {
    for (index, word) in tail.iter().enumerate() {
        if !is_shell_interpreter(word) {
            continue;
        }
        let mut flag = index + 1;
        while flag < tail.len() {
            let arg = &tail[flag];
            if is_short_flag_cluster(arg) {
                if arg.contains('c') {
                    return Some(tail.get(flag + 1).cloned().unwrap_or_default());
                }
                flag += 1;
            } else if arg.len() > 2 && arg.starts_with("--") {
                // bare `--` stops flag scanning so following file operands aren't inline scripts.
                flag += 1;
                if (arg == "--rcfile" || arg == "--init-file") && flag < tail.len() {
                    flag += 1;
                }
            } else {
                break;
            }
        }
    }
    None
}

fn rm_invocation(args: &[String]) -> (bool, Vec<String>) {
    let mut recursive = false;
    let mut operands = Vec::new();
    let mut after_double_dash = false;
    for arg in args {
        if !after_double_dash {
            if arg == "--" {
                after_double_dash = true;
                continue;
            }
            if arg == "--recursive" {
                recursive = true;
                continue;
            }
            if arg.starts_with('-') && arg.len() > 1 && !arg.starts_with("--") {
                for ch in arg[1..].chars() {
                    if ch == 'r' || ch == 'R' {
                        recursive = true;
                    }
                }
                continue;
            }
            if arg.starts_with('-') {
                continue;
            }
        }
        operands.push(arg.clone());
    }
    (recursive, operands)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellSeparator {
    Start,
    /// `;` or newline: resets `cd`.
    Sequence,
    /// `&&`: propagates `cd`.
    And,
    /// `||`: sees cwd from before previous command.
    Or,
    /// `&`: subshell, resets `cd`.
    Background,
    Pipe,
}

struct ShellSegment {
    separator: ShellSeparator,
    words: Vec<String>,
    /// per-word provenance: true when double quotes execute a command substitution.
    runs_substitution: Vec<bool>,
}

/// split command into segments; returns `None` on unsupported constructs to fail closed.
fn split_shell_segments_detailed(command: &str) -> Option<Vec<ShellSegment>> {
    let (segments, complete) = split_shell_segments_raw(command, false, None);
    if complete { Some(segments) } else { None }
}

/// canonical splitter: returns parsed prefix + `false` on truncation (used by `command_repository_scopes`).
fn split_shell_segments_raw(
    command: &str,
    scope_data_heredocs: bool,
    mut input_files: Option<&mut Vec<String>>,
) -> (Vec<ShellSegment>, bool) {
    let chars: Vec<char> = command.chars().collect();
    let n = chars.len();
    let mut segments: Vec<ShellSegment> = vec![ShellSegment {
        separator: ShellSeparator::Start,
        words: Vec::new(),
        runs_substitution: Vec::new(),
    }];
    let mut word = String::new();
    let mut started = false;
    let mut word_runs = false;
    let mut heredoc_body: Option<(usize, usize)> = None;
    let mut i = 0;
    while i < n {
        let ch = chars[i];
        match ch {
            '#' if !started => {
                while i < n && chars[i] != '\n' {
                    i += 1;
                }
            }
            ' ' | '\t' => {
                push_word_to_segment(&mut segments, &mut word, &mut started, &mut word_runs);
                i += 1;
            }
            '\n' | ';' => {
                push_word_to_segment(&mut segments, &mut word, &mut started, &mut word_runs);
                if heredoc_body.is_some_and(|(intro_end, _)| intro_end == i) {
                    i = heredoc_body.take().unwrap().1;
                } else {
                    i += 1;
                }
                segments.push(ShellSegment {
                    separator: ShellSeparator::Sequence,
                    words: Vec::new(),
                    runs_substitution: Vec::new(),
                });
            }
            '&' => {
                push_word_to_segment(&mut segments, &mut word, &mut started, &mut word_runs);
                let separator = if chars.get(i + 1) == Some(&'&') {
                    i += 2;
                    ShellSeparator::And
                } else {
                    i += 1;
                    ShellSeparator::Background
                };
                segments.push(ShellSegment {
                    separator,
                    words: Vec::new(),
                    runs_substitution: Vec::new(),
                });
            }
            '|' => {
                push_word_to_segment(&mut segments, &mut word, &mut started, &mut word_runs);
                if chars.get(i + 1) == Some(&'|') {
                    i += 2;
                    segments.push(ShellSegment {
                        separator: ShellSeparator::Or,
                        words: Vec::new(),
                        runs_substitution: Vec::new(),
                    });
                } else {
                    if chars.get(i + 1) == Some(&'&') {
                        i += 2;
                    } else {
                        i += 1;
                    }
                    segments.push(ShellSegment {
                        separator: ShellSeparator::Pipe,
                        words: Vec::new(),
                        runs_substitution: Vec::new(),
                    });
                }
            }
            '\'' => {
                started = true;
                i += 1;
                // single-quoted text never executes; keep literal without setting word_runs.
                while i < n && chars[i] != '\'' {
                    word.push(chars[i]);
                    i += 1;
                }
                if i >= n {
                    push_word_to_segment(&mut segments, &mut word, &mut started, &mut word_runs);
                    return (segments, false);
                }
                i += 1;
            }
            '"' => {
                started = true;
                i += 1;
                let mut content = String::new();
                let mut has_subst = false;
                while i < n && chars[i] != '"' {
                    if chars[i] == '\\'
                        && i + 1 < n
                        && matches!(chars[i + 1], '"' | '\\' | '$' | '`')
                    {
                        content.push(chars[i + 1]);
                        i += 2;
                    } else {
                        if chars[i] == '`' || (chars[i] == '$' && chars.get(i + 1) == Some(&'(')) {
                            has_subst = true;
                        }
                        content.push(chars[i]);
                        i += 1;
                    }
                }
                if i >= n {
                    word.push_str(&content);
                    if has_subst {
                        word_runs = true;
                    }
                    push_word_to_segment(&mut segments, &mut word, &mut started, &mut word_runs);
                    return (segments, false);
                }
                i += 1;
                if has_subst {
                    word_runs = true;
                    word.push('"');
                    word.push_str(&content);
                    word.push('"');
                } else {
                    word.push_str(&content);
                }
            }
            '\\' => {
                if i + 1 >= n {
                    push_word_to_segment(&mut segments, &mut word, &mut started, &mut word_runs);
                    return (segments, false);
                }
                if chars[i + 1] != '\n' {
                    started = true;
                    word.push(chars[i + 1]);
                }
                i += 2;
            }
            '$' if input_files.is_some() && chars.get(i + 1) == Some(&'(') => {
                let Some(end) = balanced_substitution_end(&chars, i + 2) else {
                    return (segments, false);
                };
                started = true;
                word_runs = true;
                word.extend(chars[i..end].iter());
                i = end;
            }
            '`' | '(' | ')' => {
                push_word_to_segment(&mut segments, &mut word, &mut started, &mut word_runs);
                return (segments, false);
            }
            '>' => {
                if started && word.chars().all(|c| c.is_ascii_digit()) {
                    word.clear();
                    started = false;
                    word_runs = false;
                } else {
                    push_word_to_segment(&mut segments, &mut word, &mut started, &mut word_runs);
                }
                i += 1;
                if chars.get(i) == Some(&'>') || chars.get(i) == Some(&'|') {
                    i += 1;
                }
                if chars.get(i) == Some(&'&') {
                    i += 1;
                    while chars
                        .get(i)
                        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '-')
                    {
                        i += 1;
                    }
                } else {
                    match skip_redirection_target(&chars, i) {
                        Some(next) => i = next,
                        None => return (segments, false),
                    }
                }
            }
            '<' => {
                if let Some(files) = input_files.as_deref_mut()
                    && !matches!(chars.get(i + 1), Some('<' | '(' | '&'))
                    && let Some(next) = skip_redirection_target(&chars, i + 1)
                {
                    if started && word.chars().all(|c| c.is_ascii_digit()) {
                        word.clear();
                        started = false;
                        word_runs = false;
                    } else {
                        push_word_to_segment(
                            &mut segments,
                            &mut word,
                            &mut started,
                            &mut word_runs,
                        );
                    }
                    let raw: String = chars[i + 1..next].iter().collect();
                    if let Some(segments) = split_shell_segments_detailed(&raw)
                        && let [segment] = segments.as_slice()
                        && let [file] = segment.words.as_slice()
                    {
                        files.push(file.clone());
                    }
                    i = next;
                    continue;
                }
                push_word_to_segment(&mut segments, &mut word, &mut started, &mut word_runs);
                if scope_data_heredocs && heredoc_body.is_none() && chars.get(i + 1) == Some(&'<') {
                    let prefix: String = chars[..i].iter().collect();
                    if let Some(span) = try_consume_heredoc(&chars, i, &prefix)
                        && span.inert
                    {
                        // keep commands after the opener; drop only the inert data body.
                        heredoc_body = Some((span.intro_end, span.end));
                        i = span.opener_end;
                        continue;
                    }
                }
                return (segments, false);
            }
            _ => {
                started = true;
                word.push(ch);
                i += 1;
            }
        }
    }
    push_word_to_segment(&mut segments, &mut word, &mut started, &mut word_runs);
    if segments.len() == 1 && segments[0].words.is_empty() {
        return (Vec::new(), true);
    }
    (segments, true)
}

fn push_word_to_segment(
    segments: &mut [ShellSegment],
    word: &mut String,
    started: &mut bool,
    word_runs: &mut bool,
) {
    if *started {
        if let Some(segment) = segments.last_mut() {
            segment.words.push(std::mem::take(word));
            segment.runs_substitution.push(*word_runs);
        }
        *started = false;
    }
    *word_runs = false;
}

fn split_shell_segments(command: &str) -> Option<Vec<Vec<String>>> {
    split_shell_segments_detailed(command).map(|segs| segs.into_iter().map(|s| s.words).collect())
}

/// fail closed when a redirection target executes a substitution so callers match raw text.
fn skip_redirection_target(chars: &[char], mut i: usize) -> Option<usize> {
    let n = chars.len();
    while i < n && (chars[i] == ' ' || chars[i] == '\t') {
        i += 1;
    }
    while i < n && !matches!(chars[i], ' ' | '\t' | '\n' | ';' | '&' | '|' | '>' | '<') {
        match chars[i] {
            '\'' => {
                i += 1;
                while i < n && chars[i] != '\'' {
                    i += 1;
                }
                if i >= n {
                    return None;
                }
                i += 1;
            }
            '"' => {
                i += 1;
                while i < n && chars[i] != '"' {
                    if chars[i] == '\\' && i + 1 < n {
                        i += 2;
                    } else {
                        if chars[i] == '`' || (chars[i] == '$' && chars.get(i + 1) == Some(&'(')) {
                            return None;
                        }
                        i += 1;
                    }
                }
                if i >= n {
                    return None;
                }
                i += 1;
            }
            '\\' => {
                if i + 1 >= n {
                    return None;
                }
                i += 2;
            }
            '$' if chars.get(i + 1) == Some(&'(') => return None,
            '`' => return None,
            _ => i += 1,
        }
    }
    Some(i)
}

fn shell_word_name(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

fn is_rm_word(word: &str) -> bool {
    shell_word_name(word) == "rm"
}

fn is_shell_interpreter(word: &str) -> bool {
    matches!(
        shell_word_name(word),
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "ash"
    )
}

fn is_short_flag_cluster(word: &str) -> bool {
    word.len() > 1
        && word.starts_with('-')
        && !word.starts_with("--")
        && word[1..].chars().all(|ch| ch.is_ascii_alphabetic())
}

fn is_env_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn skip_leading_flags(words: &[String], idx: &mut usize) {
    while let Some(word) = words.get(*idx) {
        if word == "--" {
            *idx += 1;
            break;
        }
        if word.len() > 1 && word.starts_with('-') {
            *idx += 1;
        } else {
            break;
        }
    }
}

/// false when `-u`/`--unset` lacks its operand.
fn skip_env_flags(words: &[String], idx: &mut usize) -> bool {
    while let Some(word) = words.get(*idx) {
        match word.as_str() {
            "--" => {
                *idx += 1;
                break;
            }
            "-u" | "--unset" => {
                if *idx + 1 >= words.len() {
                    *idx = words.len();
                    return false;
                }
                *idx += 2;
            }
            _ if word.len() > 1 && word.starts_with('-') => *idx += 1,
            _ => break,
        }
    }
    true
}

fn skip_nice_flags(words: &[String], idx: &mut usize) -> bool {
    while let Some(word) = words.get(*idx) {
        if word == "-n" || word == "--adjustment" {
            *idx += 2;
        } else if word.starts_with("--adjustment=")
            || (word.starts_with("-n") && word.len() > 2)
            || (word.len() > 1
                && word.starts_with('-')
                && word[1..].chars().all(|ch| ch.is_ascii_digit()))
        {
            *idx += 1;
        } else if word.len() > 1 && word.starts_with('-') {
            return false;
        } else {
            break;
        }
    }
    true
}

fn skip_timeout_args(words: &[String], idx: &mut usize) -> bool {
    while let Some(word) = words.get(*idx) {
        match word.as_str() {
            "-s" | "--signal" | "-k" | "--kill-after" => *idx += 2,
            "--" => {
                *idx += 1;
                break;
            }
            "-v" | "--preserve-status" | "--foreground" => *idx += 1,
            _ if word.starts_with("--signal=") || word.starts_with("--kill-after=") => *idx += 1,
            _ if word.len() > 1 && word.starts_with('-') => return false,
            _ => {
                *idx += 1;
                break;
            }
        }
    }
    true
}

fn skip_exec_args(words: &[String], idx: &mut usize) -> bool {
    while let Some(word) = words.get(*idx) {
        match word.as_str() {
            "-a" => *idx += 2,
            "--" => {
                *idx += 1;
                break;
            }
            _ if word.len() > 1 && word.starts_with('-') => *idx += 1,
            _ => break,
        }
    }
    true
}

/// require a literal unquoted path with no expansions, globs, tildes, or separators.
fn is_plain_path(value: &str) -> bool {
    !value.is_empty()
        && !value.chars().any(|ch| {
            matches!(
                ch,
                '$' | '`'
                    | '*'
                    | '?'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '~'
                    | '!'
                    | '('
                    | ')'
                    | '&'
                    | ';'
                    | '|'
                    | '<'
                    | '>'
                    | '"'
                    | '\''
                    | '\\'
                    | ' '
                    | '\t'
                    | '\n'
            )
        })
}

/// require strict lexical containment plus symlink resolution via deepest existing ancestor.
fn target_confined(target: &str, base: &Path) -> bool {
    let joined = normalize_path(&base.join(target));
    if !is_strictly_inside(&joined, base) {
        return false;
    }
    let real_base = resolve_deepest_existing(base).unwrap_or_else(|| base.to_path_buf());
    match resolve_deepest_existing(&joined) {
        Some(real) => is_strictly_inside(&real, &real_base),
        None => false,
    }
}

fn is_strictly_inside(child: &Path, parent: &Path) -> bool {
    child != parent && child.starts_with(parent)
}

pub fn resolve_deepest_existing(path: &Path) -> Option<PathBuf> {
    let mut current = path.to_path_buf();
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(real) = current.canonicalize() {
            let mut resolved = real;
            for name in missing.iter().rev() {
                resolved.push(name);
            }
            return Some(resolved);
        }
        let name = current.file_name()?.to_os_string();
        missing.push(name);
        if !current.pop() {
            return None;
        }
    }
}

/// lexically resolve `.` and `..` without filesystem I/O.
fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::RootDir => out.push("/"),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => out.push(name),
            Component::Prefix(_) => {}
        }
    }
    if out.as_os_str().is_empty() {
        out.push("/");
    }
    out
}

fn default_protected_roots() -> Vec<PathBuf> {
    let mut roots = vec![
        PathBuf::from("/"),
        PathBuf::from("/Users"),
        PathBuf::from("/home"),
    ];
    if let Ok(home) = tm_machine::paths::login_home_dir() {
        roots.push(home);
    }
    roots
}

/// allow same-command `cd <parent> && rm -rf <child>` only under login home outside scratch roots.
fn outside_cd_parent(
    target: &str,
    effective: &Path,
    session: &Path,
    protected_roots: &[PathBuf],
) -> Option<PathBuf> {
    if !target.starts_with('/') || target.split('/').any(|part| part == "..") {
        return None;
    }
    let next = normalize_path(&effective.join(target));
    let real = resolve_deepest_existing(&next).unwrap_or_else(|| next.clone());
    let real = normalize_path(&real);
    let fence = login_home_fence(session)?;
    if is_protected_root(&next, protected_roots) || is_protected_root(&real, protected_roots) {
        return None;
    }
    if !is_strictly_inside(&next, &fence) || !is_strictly_inside(&real, &fence) {
        return None;
    }
    if inside_foreign_protected(&next, session, protected_roots)
        || inside_foreign_protected(&real, session, protected_roots)
    {
        return None;
    }
    Some(next)
}

fn login_home_fence(session: &Path) -> Option<PathBuf> {
    let home = tm_machine::paths::login_home_dir().ok()?;
    let home = normalize_path(&home);
    let session = normalize_path(session);
    session.starts_with(&home).then_some(home)
}

fn inside_foreign_protected(path: &Path, session: &Path, protected_roots: &[PathBuf]) -> bool {
    let path = normalize_path(path);
    let session = normalize_path(session);
    protected_roots.iter().any(|root| {
        let root = normalize_path(root);
        root != Path::new("/") && path.starts_with(&root) && !session.starts_with(&root)
    })
}

fn retarget_cd(
    target: &str,
    effective: &Path,
    session: &Path,
    protected_roots: &[PathBuf],
) -> Option<PathBuf> {
    if !is_plain_path(target) {
        return None;
    }
    let next = normalize_path(&effective.join(target));
    if next.starts_with(session) {
        return Some(next);
    }
    outside_cd_parent(target, effective, session, protected_roots)
}

/// permit large-model `rm` on literal paths outside protected roots, ancestors, cwd chain, and tracked primary files.
fn named_operand_allowed(
    operand: &str,
    effective: &Path,
    session: &Path,
    protected_roots: &[PathBuf],
) -> bool {
    if !is_plain_path(operand) || operand == "." || operand.split('/').any(|part| part == "..") {
        return false;
    }
    let joined = normalize_path(&effective.join(operand));
    let real = resolve_deepest_existing(&joined).unwrap_or_else(|| joined.clone());
    let depth = |path: &Path| path.components().count().saturating_sub(1);
    let deep_enough =
        |path: &Path| depth(path) >= 3 || path.starts_with("/tmp") && depth(path) >= 2;
    let session_real = resolve_deepest_existing(session).unwrap_or_else(|| session.to_path_buf());
    [&joined, &real].iter().all(|path| {
        !is_protected_root(path, protected_roots)
            && deep_enough(path)
            && !session.starts_with(path)
            && !session_real.starts_with(path)
    }) && !holds_tracked_files_in_a_primary_checkout(&joined)
}

fn is_exact_child_name(operand: &str) -> bool {
    is_plain_path(operand) && !operand.contains('/') && operand != "." && operand != ".."
}

fn is_protected_root(path: &Path, protected_roots: &[PathBuf]) -> bool {
    let norm = normalize_path(path);
    if norm == Path::new("/") {
        return true;
    }
    protected_roots.iter().any(|root| {
        let norm_root = normalize_path(root);
        norm == norm_root || norm_root.starts_with(&norm)
    })
}

fn operand_confined(target: &str, base: &Path, protected_roots: &[PathBuf]) -> bool {
    let joined = normalize_path(&base.join(target));
    if is_protected_root(&joined, protected_roots) {
        return false;
    }
    // target must stay strictly inside cwd; scratch roots stay protected.
    if is_strictly_inside(&joined, base) {
        return target_confined(target, base)
            && !holds_tracked_files_in_a_primary_checkout(&joined);
    }
    false
}

/// protect tracked primary-checkout files against `rm -rf` even inside cwd (use `git rm`);
/// linked worktrees follow the cwd rule alone; git failures fail closed.
fn holds_tracked_files_in_a_primary_checkout(target: &Path) -> bool {
    let Some(real) = resolve_deepest_existing(target) else {
        return true;
    };
    if !real.exists() {
        return false;
    }
    if real.join(".git").exists() {
        // ignore nested `.git` so tracked source cannot masquerade as a fixture.
        if real
            .ancestors()
            .skip(1)
            .any(|dir| dir.join(".git").exists())
        {
            return true;
        }
    }
    // check every ancestor primary checkout so nested markers cannot hide tracked files.
    for top in real.ancestors().skip(1) {
        if !top.join(".git").is_dir() {
            continue;
        }
        let rel = real.strip_prefix(top).expect("top is an ancestor");
        match std::process::Command::new("git")
            .arg("-C")
            .arg(top)
            .args(["ls-files", "-z", "--"])
            .arg(rel)
            .stderr(std::process::Stdio::null())
            .output()
        {
            Ok(output) if output.status.success() && output.stdout.is_empty() => {}
            _ => return true,
        }
    }
    false
}

#[cfg(test)]
fn recommended_guardrails() -> Policy {
    let guards = include_str!("../../../config/rules/tool-call.guards.json");
    Policy::from_guards(
        Path::new("tool-call.guards.json"),
        serde_json::from_str(guards).unwrap(),
    )
    .expect("shipped guards compile")
}

#[cfg(test)]
fn repository_guardrails() -> Policy {
    let guards = include_str!("../../../.team-machine/rules/tool-call.guards.json");
    Policy::from_guards(
        Path::new("tool-call.guards.json"),
        serde_json::from_str(guards).unwrap(),
    )
    .expect("repository guards compile")
}

#[cfg(test)]
fn yaml_hooks(path: &Path, raw: &str) -> Result<Policy> {
    Policy::from_hooks(path, serde_yaml::from_str(raw)?)
}

pub fn command_haystack(input: Option<&serde_json::Value>) -> String {
    let Some(v) = input else {
        return String::new();
    };
    if let Some(cmd) = v.get("command").and_then(|c| c.as_str()) {
        return cmd.to_string();
    }
    v.to_string()
}

const ENV_READ_REASON: &str = "Env values never go in a transcript. Check a variable name with `grep -c '^NAME=' <file>` (Team Machine guardrail).";

fn is_proc_environ(word: &str) -> bool {
    let word = strip_word_quotes(word);
    word.trim_start_matches('/')
        .strip_prefix("proc/")
        .and_then(|path| path.strip_suffix("/environ"))
        .is_some_and(|process| word.starts_with('/') && !process.is_empty())
}

fn is_env_file(word: &str) -> bool {
    let file = shell_word_name(word);
    !matches!(file, ".env.example" | ".env.sample" | ".env.template")
        && file
            .strip_prefix(".env")
            .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with(['.', '*', '?', '[']))
}

fn search_reads_env(program: &str, args: &[String]) -> bool {
    if program == "grep"
        && let [flag, pattern, paths @ ..] = args
        && flag == "-c"
        && pattern
            .strip_prefix('^')
            .is_some_and(|pattern| pattern.ends_with('=') && is_env_assignment(pattern))
        && !paths.is_empty()
        && paths
            .iter()
            .all(|path| !path.starts_with('-') && !is_proc_environ(path))
    {
        return false;
    }
    let mut pattern_given = false;
    let mut options = true;
    let mut paths = false;
    let mut args = args.iter().map(String::as_str);
    let sensitive = |word: &str| is_env_file(word) || is_proc_environ(word);
    let glob_is_sensitive = |word: &str| !word.starts_with('!') && sensitive(word);
    while let Some(arg) = args.next() {
        match arg {
            "--" if options => options = false,
            "--files" if options && program == "rg" => return false,
            "-e" | "--regexp" if options => {
                args.next();
                pattern_given = true;
            }
            "-f" | "--file" if options => {
                if args.next().is_some_and(sensitive) {
                    return true;
                }
                pattern_given = true;
            }
            "-g" | "--glob" | "--iglob" | "--include" if options => {
                paths |= args.next().is_some_and(glob_is_sensitive);
            }
            "--exclude" | "--exclude-dir" | "-m" | "--max-count" | "-A" | "-B" | "-C"
                if options =>
            {
                args.next();
            }
            _ if options && arg.starts_with("--regexp=") => pattern_given = true,
            _ if options && arg.starts_with("--file=") => {
                if sensitive(&arg["--file=".len()..]) {
                    return true;
                }
                pattern_given = true;
            }
            _ if options && arg.starts_with("--") => {
                if let Some(("--glob" | "--iglob" | "--include", glob)) = arg.split_once('=') {
                    paths |= glob_is_sensitive(glob);
                }
            }
            _ if options && arg.starts_with('-') && arg.len() > 1 => {
                if let Some(file) = arg.strip_prefix("-f").filter(|file| !file.is_empty()) {
                    if sensitive(file) {
                        return true;
                    }
                    pattern_given = true;
                } else if arg.starts_with("-e") {
                    pattern_given = true;
                } else if let Some(glob) = arg.strip_prefix("-g") {
                    paths |= glob_is_sensitive(glob);
                }
            }
            _ if pattern_given => paths |= sensitive(arg),
            _ => pattern_given = true,
        }
    }
    paths
}

fn segment_reads_env(segment: &ShellSegment) -> bool {
    let Some((_, start)) = skip_transparent_wrappers(segment) else {
        return false;
    };
    let [program, args @ ..] = &segment.words[start..] else {
        return false;
    };
    match shell_word_name(program) {
        // a terminal env has no utility after the flags and assignments.
        "env" => {
            !matches!(args, [flag] if matches!(flag.as_str(), "-i" | "--ignore-environment" | "--help" | "--version"))
        }
        "printenv" => {
            let mut first_name = 0;
            skip_leading_flags(args, &mut first_name);
            first_name == args.len()
                && !matches!(args, [flag] if matches!(flag.as_str(), "--help" | "--version"))
        }
        name @ ("grep" | "egrep" | "fgrep" | "rg") => search_reads_env(name, args),
        name @ ("cat" | "head" | "tail" | "sed" | "awk") => args.iter().any(|arg| {
            let path = if matches!(name, "sed" | "awk") {
                arg.strip_prefix("--file=")
                    .or_else(|| arg.strip_prefix("-f"))
                    .unwrap_or(arg)
            } else {
                arg
            };
            is_env_file(path) || is_proc_environ(path)
        }),
        "echo" | "printf" | "ls" | "stat" | "test" | "[" | "[[" => false,
        _ => args.iter().any(|arg| is_proc_environ(arg)),
    }
}

fn shell_reads_env(command: &str, depth: usize) -> bool {
    if depth >= 8 {
        return false;
    }
    unquoted_command_pieces(command).into_iter().any(|piece| {
        let piece = piece.trim_start();
        let piece = piece
            .strip_prefix("$(")
            .or_else(|| piece.strip_prefix("<("))
            .or_else(|| piece.strip_prefix(">("))
            .unwrap_or(piece);
        let piece = piece.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '(' | '`'));
        let mut inputs = Vec::new();
        let (segments, _) = split_shell_segments_raw(piece, false, Some(&mut inputs));
        if inputs
            .iter()
            .any(|path| is_proc_environ(path) || is_env_file(path))
        {
            return true;
        }
        for mut segment in segments {
            let prefix = segment
                .words
                .iter()
                .take_while(|word| {
                    matches!(
                        word.as_str(),
                        "!" | "{" | "if" | "then" | "elif" | "else" | "while" | "until" | "do"
                    )
                })
                .count();
            segment.words.drain(..prefix);
            segment.runs_substitution.drain(..prefix);
            if segment_reads_env(&segment)
                || executed_segments(&segment)
                    .into_iter()
                    .flatten()
                    .any(|child| !child.direct && shell_reads_env(&child.script, depth + 1))
            {
                return true;
            }
        }
        if piece.contains("$(")
            || piece.contains('`')
            || piece.contains("<(")
            || piece.contains(">(")
        {
            let chars: Vec<_> = piece.chars().collect();
            let offsets: Vec<_> = piece
                .char_indices()
                .map(|(i, _)| i)
                .chain(std::iter::once(piece.len()))
                .collect();
            let mut substitutions = Vec::new();
            descend_span_level(
                &chars,
                &offsets,
                piece,
                0,
                chars.len(),
                false,
                &mut substitutions,
            );
            return substitutions
                .into_iter()
                .any(|sub| shell_reads_env(sub, depth + 1));
        }
        false
    })
}

/// the remote shell uses the same decision without loading configured hooks.
pub fn run_env_read_check() -> i32 {
    use std::io::Read;
    let mut command = String::new();
    let block =
        std::io::stdin().read_to_string(&mut command).is_ok() && shell_reads_env(&command, 0);
    let decision = if block { "block" } else { "allow" };
    println!(
        "{}",
        serde_json::json!({
            "decision": decision,
            "reason": block.then_some(ENV_READ_REASON),
        })
    );
    0
}

pub fn run_policy_check(event: &str, tool: Option<&str>, cwd: Option<&str>) -> i32 {
    use std::io::Read;
    let mut command = String::new();
    let _ = std::io::stdin().read_to_string(&mut command);

    let dir = resolve_hook_cwd(cwd);
    let verdict = evaluate_hook(&Policy::load_for(&dir), event, tool, &command, &dir);
    let decision = if verdict.is_block() { "block" } else { "allow" };
    let out = serde_json::json!({ "decision": decision, "reason": verdict.reason });
    println!("{out}");
    0
}

/// codex native `PreToolUse` hook; exits 0 fail-open on unrecognized input.
pub fn run_codex_hook_check() -> i32 {
    use std::io::Read;
    let mut payload = Vec::new();
    if std::io::stdin().read_to_end(&mut payload).is_err() {
        return 0;
    }
    let Ok(payload) = serde_json::from_slice::<serde_json::Value>(&payload) else {
        return 0;
    };
    let session_dir = resolve_hook_cwd(payload.get("cwd").and_then(|c| c.as_str()));
    let dir = tool_workdir(&payload, &session_dir, "tool_name", "tool_input");
    if let Some(out) = codex_hook_denial(&payload, &Policy::load_for(&dir), &dir) {
        println!("{out}");
    }
    0
}

pub fn run_muse_hook_check() -> i32 {
    run_codex_hook_check()
}

fn codex_hook_denial(
    payload: &serde_json::Value,
    policy: &Policy,
    cwd: &Path,
) -> Option<serde_json::Value> {
    let event = payload.get("hook_event_name")?.as_str()?;
    // permissionDecision is only valid on PreToolUse.
    if CanonicalEvent::parse(event) != Some(CanonicalEvent::PreToolUse) {
        return None;
    }
    let tool = payload.get("tool_name").and_then(|t| t.as_str());
    let command = command_haystack(payload.get("tool_input"));
    if tool.is_some_and(|tool| is_shell_tool(tool) || tool == "Monitor")
        && shell_reads_env(&command, 0)
    {
        return Some(pre_tool_use_deny_output(ENV_READ_REASON));
    }
    let caller = PrivilegeCaller::from_env().or_else(|| {
        payload
            .get("sessionId")
            .or_else(|| payload.get("session_id"))
            .and_then(|s| s.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(PrivilegeCaller::from_session)
    });
    let verdict = evaluate_hook_with_caller(policy, event, tool, &command, cwd, caller);
    if !verdict.is_block() {
        return None;
    }
    Some(pre_tool_use_deny_output(
        verdict
            .reason
            .as_deref()
            .unwrap_or("blocked by Team Machine policy"),
    ))
}

/// grok native `PreToolUse` hook; exits 0 fail-open on unrecognized input.
pub fn run_grok_hook_check() -> i32 {
    use std::io::Read;
    let mut payload = Vec::new();
    if std::io::stdin().read_to_end(&mut payload).is_err() {
        return 0;
    }
    let Ok(payload) = serde_json::from_slice::<serde_json::Value>(&payload) else {
        return 0;
    };
    let session_dir = resolve_hook_cwd(
        payload
            .get("cwd")
            .and_then(|c| c.as_str())
            .or_else(|| payload.get("workspaceRoot").and_then(|c| c.as_str())),
    );
    let dir = tool_workdir(&payload, &session_dir, "toolName", "toolInput");
    match grok_hook_denial(&payload, &Policy::load_for(&dir), &dir) {
        Some(out) => println!("{out}"),
        // silence logs a hook failure in grok; allow means "not blocked" without auto-approving.
        None => println!("{{\"decision\":\"allow\"}}"),
    }
    0
}

/// normalize grok's `run_terminal_command` to `Bash` for shell-aware rules.
fn grok_hook_denial(
    payload: &serde_json::Value,
    policy: &Policy,
    cwd: &Path,
) -> Option<serde_json::Value> {
    if !is_grok_pre_tool_use(payload) {
        return None;
    }
    let tool = payload
        .get("toolName")
        .and_then(|t| t.as_str())
        .map(normalize_grok_tool_name);
    let command = command_haystack(payload.get("toolInput"));
    let caller = PrivilegeCaller::from_env().or_else(|| {
        payload
            .get("sessionId")
            .or_else(|| payload.get("session_id"))
            .and_then(|s| s.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(PrivilegeCaller::from_session)
    });
    let verdict =
        evaluate_hook_with_caller(policy, "PreToolUse", tool.as_deref(), &command, cwd, caller);
    if !verdict.is_block() {
        return None;
    }
    Some(serde_json::json!({
        "decision": "deny",
        "reason": with_nothing_ran(
            verdict.reason.as_deref().unwrap_or("blocked by Team Machine policy")
        ),
    }))
}

/// tell the caller nothing ran and repeat the single-command `cd` syntax since cwd resets per call.
fn with_nothing_ran(reason: &str) -> String {
    if reason.contains("recursive deletion") {
        format!(
            "{reason} Nothing in this call ran. To remove a directory outside this session, rerun as one command: cd <parent> && rm -rf <child> (plain absolute parent under your home, exact child names, no glob, no subshell). Shared scratch roots (/tmp, /private/tmp, /var/folders) stay refused for cd; to clear your own scratch there, run from a working directory inside it and remove children of that directory. Not a separate cd — the working directory does not persist across calls."
        )
    } else {
        format!(
            "{reason} Nothing in this call ran; rerun the allowed parts as one command with explicit paths, not as a separate cd — the working directory does not persist across calls."
        )
    }
}

/// grok sends both `hook_event_name` and `hookEventName`.
fn is_grok_pre_tool_use(payload: &serde_json::Value) -> bool {
    if payload.get("hook_event_name").and_then(|e| e.as_str()) == Some("PreToolUse") {
        return true;
    }
    payload.get("hookEventName").and_then(|e| e.as_str()) == Some("pre_tool_use")
}

fn normalize_grok_tool_name(tool: &str) -> String {
    if tool.eq_ignore_ascii_case("run_terminal_command") {
        "Bash".to_string()
    } else {
        tool.to_string()
    }
}

pub fn pre_tool_use_deny_output(reason: &str) -> serde_json::Value {
    serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": with_nothing_ran(reason),
        }
    })
}

fn resolve_hook_cwd(cwd: Option<&str>) -> PathBuf {
    cwd.map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
}

fn tool_workdir(
    payload: &serde_json::Value,
    session_dir: &Path,
    tool_key: &str,
    input_key: &str,
) -> PathBuf {
    let is_shell = payload
        .get(tool_key)
        .and_then(|v| v.as_str())
        .is_some_and(|tool| {
            is_shell_tool(tool) || tool.eq_ignore_ascii_case("run_terminal_command")
        });
    if !is_shell {
        return session_dir.to_path_buf();
    }
    let workdir = payload
        .get(input_key)
        .and_then(|v| v.get("workdir"))
        .and_then(|v| v.as_str());
    match workdir {
        Some(path) if !path.is_empty() => {
            let candidate = session_dir.join(path);
            candidate
                .canonicalize()
                .unwrap_or_else(|_| normalize_path(&candidate))
        }
        _ => session_dir.to_path_buf(),
    }
}

fn evaluate_hook(
    policy: &Policy,
    event: &str,
    tool: Option<&str>,
    command: &str,
    cwd: &Path,
) -> Verdict {
    evaluate_hook_with_caller(
        policy,
        event,
        tool,
        command,
        cwd,
        PrivilegeCaller::from_env(),
    )
}

pub fn evaluate_hook_with_caller(
    policy: &Policy,
    event: &str,
    tool: Option<&str>,
    command: &str,
    cwd: &Path,
    caller: Option<PrivilegeCaller>,
) -> Verdict {
    let Some(event) = CanonicalEvent::parse(event) else {
        return Verdict::allow();
    };
    let input = PolicyInput {
        event,
        tool,
        command: Some(command),
        cwd: cwd.to_str(),
    };
    let verdict = policy.evaluate_for(&input, caller.as_ref());
    let verdict = gate_named_restore(verdict, event, tool, command, cwd, caller.as_ref());
    let verdict = gate_zsh_modifier(verdict, event, tool, command);
    let hook = HOOK_EVALUATOR
        .get()
        .filter(|_| !policy.executable_hooks.is_empty())
        .map(|evaluate| evaluate(&policy.executable_hooks, &input, caller.as_ref()));
    let verdict = gate_privilege(verdict, event, tool, command, caller);
    match hook {
        Some(hook) => verdict.strongest(hook),
        None => verdict,
    }
}

pub fn dirty_owners_file(repo_root: &Path) -> PathBuf {
    let resolved = resolve_deepest_existing(repo_root).unwrap_or_else(|| repo_root.to_path_buf());
    resolved
        .join(".git")
        .join("team-machine")
        .join("dirty-owners.json")
}

struct DirtyOwnersLock(std::fs::File);

impl Drop for DirtyOwnersLock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn acquire_dirty_owners_lock(repo_root: &Path) -> std::io::Result<DirtyOwnersLock> {
    use std::os::unix::io::AsRawFd;
    let lock_path = repo_root
        .join(".git")
        .join("team-machine")
        .join("dirty-owners.lock");
    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(DirtyOwnersLock(file))
}

pub fn load_dirty_owners(repo_root: &Path) -> std::collections::HashMap<String, Vec<String>> {
    let file = dirty_owners_file(repo_root);
    if let Some(map) = std::fs::read(&file)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    {
        return map;
    }
    std::collections::HashMap::new()
}

pub fn record_dirty_owner(
    repo_root: &Path,
    rel_path: &str,
    session_id: &str,
) -> std::io::Result<()> {
    let _lock = acquire_dirty_owners_lock(repo_root)?;
    let file = dirty_owners_file(repo_root);
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut map = load_dirty_owners(repo_root);
    let norm = rel_path.trim_start_matches("./").to_string();
    let authors = map.entry(norm).or_default();
    if !authors.iter().any(|s| s == session_id) {
        authors.push(session_id.to_string());
    }
    let data = serde_json::to_vec_pretty(&map)?;
    let tmp = file.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&tmp, data)?;
    std::fs::rename(tmp, file)?;
    Ok(())
}

/// remove `session_id` (or all if `None`) only once git reports the path clean.
pub fn clear_dirty_owner(
    repo_root: &Path,
    rel_path: &str,
    session_id: Option<&str>,
) -> std::io::Result<()> {
    clear_dirty_owners(repo_root, &[rel_path], session_id)
}

/// batch clear committed paths while keeping co-tenant receipts on still-dirty files.
pub fn clear_dirty_owners(
    repo_root: &Path,
    rel_paths: &[&str],
    session_id: Option<&str>,
) -> std::io::Result<()> {
    let _lock = acquire_dirty_owners_lock(repo_root)?;
    let file = dirty_owners_file(repo_root);
    if !file.exists() {
        return Ok(());
    }
    let mut map = load_dirty_owners(repo_root);
    let paths: std::collections::HashSet<_> = rel_paths
        .iter()
        .map(|p| p.trim_start_matches("./"))
        .filter(|p| map.contains_key(*p))
        .collect();
    if paths.is_empty() {
        return Ok(());
    }
    let output = tm_machine::git::command("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(repo_root)
        .args([
            "--literal-pathspecs",
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
            "--",
        ])
        .args(&paths)
        .stderr(std::process::Stdio::null())
        .output()?;
    if !output.status.success() {
        // do not erase ownership when git could not establish cleanliness.
        return Err(std::io::Error::other(
            "git status failed during ownership reconciliation",
        ));
    }
    let mut dirty = std::collections::HashSet::new();
    for record in output.stdout.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        if record.len() < 4 || record[2] != b' ' {
            return Err(std::io::Error::other(
                "invalid NUL-delimited git status record",
            ));
        }
        dirty.insert(&record[3..]);
    }
    let mut changed = false;
    for norm in paths {
        let is_dirty = dirty.contains(norm.as_bytes())
            || dirty.iter().any(|path| {
                path.starts_with(norm.as_bytes()) && path.get(norm.len()) == Some(&b'/')
            });
        if !is_dirty {
            changed |= map.remove(norm).is_some();
        } else if let Some(s) = session_id
            && let Some(authors) = map.get_mut(norm)
        {
            let before = authors.len();
            authors.retain(|a| a != s);
            changed |= authors.len() != before;
            if authors.is_empty() {
                map.remove(norm);
                changed = true;
            }
        }
    }
    if changed {
        let data = serde_json::to_vec_pretty(&map)?;
        let tmp = file.with_extension(format!("tmp.{}", std::process::id()));
        std::fs::write(&tmp, data)?;
        std::fs::rename(tmp, file)?;
    }
    Ok(())
}

pub fn prune_dirty_owners(repo_root: &Path, session_id: Option<&str>) -> std::io::Result<()> {
    let _lock = acquire_dirty_owners_lock(repo_root)?;
    let file = dirty_owners_file(repo_root);
    if !file.exists() {
        return Ok(());
    }
    let mut map = load_dirty_owners(repo_root);
    let mut changed = false;
    map.retain(|rel_path, authors| {
        if !is_git_dirty_path(repo_root, rel_path) {
            changed = true;
            return false;
        }
        if let Some(s) = session_id {
            let before = authors.len();
            authors.retain(|a| a != s);
            if authors.len() != before {
                changed = true;
            }
            !authors.is_empty()
        } else {
            true
        }
    });
    if changed {
        let data = serde_json::to_vec_pretty(&map)?;
        let tmp = file.with_extension(format!("tmp.{}", std::process::id()));
        std::fs::write(&tmp, data)?;
        std::fs::rename(tmp, file)?;
    }
    Ok(())
}

/// extract `(effective_cwd, paths)` per named `git restore`/`checkout` using shared shell splitter.
fn git_named_restore_targets(command: &str) -> Vec<(PathBuf, Vec<String>)> {
    let mut targets = Vec::new();
    let mut dir = PathBuf::new();
    for words in split_shell_segments(command).unwrap_or_default() {
        let mut words = words.as_slice();
        while let Some((first, rest)) = words.split_first()
            && (first == "sudo" || first.contains('='))
        {
            words = rest;
        }
        match words.first().map(String::as_str) {
            Some("cd") if words.len() == 2 => dir = dir.join(&words[1]),
            Some("git") => {
                if let Some((git_dir, paths)) = parse_git_named_restore_paths(&words[1..]) {
                    targets.push((dir.join(git_dir), paths));
                }
            }
            _ => {}
        }
    }
    targets
}

fn parse_git_named_restore_paths(args: &[String]) -> Option<(PathBuf, Vec<String>)> {
    let mut dir = PathBuf::new();
    let mut idx = 0;
    while let Some(arg) = args.get(idx) {
        if arg == "-C" || arg == "-c" {
            if arg == "-C" {
                dir = dir.join(args.get(idx + 1)?);
            }
            idx += 2;
        } else if let Some(path) = arg.strip_prefix("-C") {
            dir = dir.join(path);
            idx += 1;
        } else if arg.starts_with('-') {
            idx += 1;
        } else {
            break;
        }
    }
    let subcmd = args.get(idx)?;
    if subcmd != "restore" && subcmd != "checkout" {
        return None;
    }
    let is_restore = subcmd == "restore";
    let mut paths = Vec::new();
    let mut past_double_dash = false;
    // `--staged` alone touches only the index; worktree discards stay guarded.
    let mut staged = false;
    let mut worktree = false;
    let mut skip_next = false;
    for arg in &args[idx + 1..] {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg == "--" {
            past_double_dash = true;
        } else if !past_double_dash && arg.starts_with('-') {
            if arg == "-b" || arg == "-B" || arg == "--orphan" {
                return None;
            }
            if is_restore {
                if arg == "--staged" || arg == "--staged-only" || arg == "-S" {
                    staged = true;
                } else if arg == "--worktree" || arg == "-W" {
                    worktree = true;
                } else if arg == "--source" || arg == "-s" {
                    skip_next = true;
                } else if let Some(bundled) = arg.strip_prefix('-')
                    && !bundled.starts_with('-')
                    && bundled.len() > 1
                {
                    // flags before `s` still apply; remainder is source value.
                    let mut flags = bundled.chars().peekable();
                    while let Some(flag) = flags.next() {
                        match flag {
                            'S' => staged = true,
                            'W' => worktree = true,
                            's' => {
                                skip_next = flags.peek().is_none();
                                break;
                            }
                            _ => {}
                        }
                    }
                }
            }
        } else {
            paths.push(arg.clone());
        }
    }
    if is_restore && staged && !worktree {
        return None;
    }
    if paths.is_empty() || paths.iter().any(|p| p == "." || p == "*") {
        return None;
    }
    Some((dir, paths))
}

pub fn find_primary_repo_root(start: &Path) -> Option<PathBuf> {
    let real = resolve_deepest_existing(start)?;
    let top = real.ancestors().find(|dir| dir.join(".git").exists())?;
    if top.join(".git").is_dir() {
        Some(top.to_path_buf())
    } else {
        None
    }
}

fn is_git_tracked_path(repo_root: &Path, rel_path: &str) -> bool {
    match tm_machine::git::command("git")
        .arg("-C")
        .arg(repo_root)
        .args(["ls-files", "--error-unmatch", "--"])
        .arg(rel_path)
        .stderr(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .status()
    {
        Ok(status) => status.success(),
        _ => false,
    }
}

pub fn is_git_dirty_path(repo_root: &Path, rel_path: &str) -> bool {
    match tm_machine::git::command("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(repo_root)
        .arg("--no-optional-locks")
        .args(["status", "--porcelain", "--"])
        .arg(rel_path)
        .stderr(std::process::Stdio::null())
        .output()
    {
        Ok(output) if output.status.success() => !output.stdout.is_empty(),
        _ => false,
    }
}

/// block named `git restore`/`checkout --` in shared primaries on foreign dirty files; allow `--staged` only.
pub fn gate_named_restore(
    verdict: Verdict,
    event: CanonicalEvent,
    tool: Option<&str>,
    command: &str,
    cwd: &Path,
    caller: Option<&PrivilegeCaller>,
) -> Verdict {
    if verdict.is_block() || event != CanonicalEvent::PreToolUse || !tool.is_none_or(is_shell_tool)
    {
        return verdict;
    }
    for (dir, paths) in git_named_restore_targets(command) {
        if let Some(block) = foreign_restore_block(&cwd.join(dir), &paths, caller) {
            return block;
        }
    }
    verdict
}

fn foreign_restore_block(
    effective_cwd: &Path,
    paths: &[String],
    caller: Option<&PrivilegeCaller>,
) -> Option<Verdict> {
    let repo_root = find_primary_repo_root(effective_cwd)?;
    let dirty_owners = load_dirty_owners(&repo_root);

    for path_str in paths {
        let raw_abs = effective_cwd.join(path_str);
        let abs_path = resolve_deepest_existing(&raw_abs).unwrap_or(raw_abs);
        let Ok(rel_path) = abs_path.strip_prefix(&repo_root) else {
            continue;
        };
        let rel_norm = rel_path.to_string_lossy().into_owned();

        if !is_git_tracked_path(&repo_root, &rel_norm) {
            continue;
        }

        if !is_git_dirty_path(&repo_root, &rel_norm) {
            let _ = clear_dirty_owner(&repo_root, &rel_norm, None);
            continue;
        }

        let Some(authors) = dirty_owners.get(&rel_norm) else {
            // unobserved dirt has no author receipt; allow rather than guess.
            continue;
        };

        if authors.is_empty() {
            continue;
        }

        let caller_session = caller.map(|c| c.session.as_str());
        let foreign_authors: Vec<&str> = authors
            .iter()
            .map(|s| s.as_str())
            .filter(|&a| caller_session != Some(a))
            .filter(|&a| !SESSION_ENDED.get().is_some_and(|ended| ended(a)))
            .collect();

        if foreign_authors.is_empty() {
            continue;
        }

        let reason = if foreign_authors.len() == 1 {
            format!(
                "git checkout/restore of `{rel_norm}` would discard uncommitted changes authored by session `{}` in a shared checkout; only the author may discard its own work while it runs (Team Machine guardrail).",
                foreign_authors[0]
            )
        } else {
            format!(
                "git checkout/restore of `{rel_norm}` would discard uncommitted changes authored by sessions `{}` in a shared checkout; co-tenant work cannot be discarded (Team Machine guardrail).",
                foreign_authors.join(", ")
            )
        };

        return Some(Verdict {
            action: Action::Block,
            reason: Some(reason),
            message_to: None,
        });
    }

    None
}

pub fn gate_privilege(
    verdict: Verdict,
    event: CanonicalEvent,
    tool: Option<&str>,
    command: &str,
    caller: Option<PrivilegeCaller>,
) -> Verdict {
    if verdict.is_block() || event != CanonicalEvent::PreToolUse || !tool.is_none_or(is_shell_tool)
    {
        return verdict;
    }
    caller
        .and_then(|caller| {
            emulator_launch_verdict(command, &caller.session)
                .or_else(|| privilege_verdict(command, &caller, now_ms()))
        })
        .unwrap_or(verdict)
}

/// find unbraced `$name:<letter>` outside single quotes/heredocs where zsh applies history modifiers.
fn find_unbraced_zsh_modifier(command: &str) -> Option<&str> {
    let bytes = command.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut pending_quoted_heredocs: Vec<(String, bool)> = Vec::new();
    let mut active_heredoc: Option<(String, bool)> = None;

    while i < len {
        if let Some((ref delim, strip_tabs)) = active_heredoc {
            let line_start = i;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            let line = &command[line_start..i];
            let trimmed = if strip_tabs {
                line.trim_start_matches('\t')
            } else {
                line
            };
            let trimmed = trimmed.strip_suffix('\r').unwrap_or(trimmed);
            if trimmed == delim {
                active_heredoc = None;
            }
            if i < len && bytes[i] == b'\n' {
                i += 1;
            }
            continue;
        }

        let b = bytes[i];
        if b == b'\n' {
            i += 1;
            if !in_single && !in_double && !pending_quoted_heredocs.is_empty() {
                active_heredoc = Some(pending_quoted_heredocs.remove(0));
            }
            continue;
        }
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if b == b'\\' {
            i += 2;
            continue;
        }
        if b == b'"' {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_double && b == b'\'' {
            in_single = true;
            i += 1;
            continue;
        }
        if !in_double && b == b'<' && i + 1 < len && bytes[i + 1] == b'<' {
            // `<<<` is a here-string, not a heredoc.
            if i + 2 < len && bytes[i + 2] == b'<' {
                i += 3;
                continue;
            }
            let mut j = i + 2;
            let strip_tabs = j < len && bytes[j] == b'-';
            if strip_tabs {
                j += 1;
            }
            while j < len && (bytes[j] == b' ' || bytes[j] == b'\t') {
                j += 1;
            }
            if j < len && (bytes[j] == b'\'' || bytes[j] == b'\\') {
                let quote = bytes[j];
                j += 1;
                let start = j;
                if quote == b'\'' {
                    while j < len && bytes[j] != b'\'' && bytes[j] != b'\n' {
                        j += 1;
                    }
                    if j < len && bytes[j] == b'\'' && j > start {
                        pending_quoted_heredocs.push((command[start..j].to_string(), strip_tabs));
                        i = j + 1;
                        continue;
                    }
                } else {
                    while j < len && !bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j > start {
                        pending_quoted_heredocs.push((command[start..j].to_string(), strip_tabs));
                        i = j;
                        continue;
                    }
                }
            }
            i += 2;
            continue;
        }
        if b == b'$' {
            let next = i + 1;
            if next < len && (bytes[next].is_ascii_alphabetic() || bytes[next] == b'_') {
                let name_start = next;
                let mut j = next + 1;
                while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                    j += 1;
                }
                if j + 1 < len && bytes[j] == b':' && bytes[j + 1].is_ascii_alphabetic() {
                    return Some(&command[name_start..j]);
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
    None
}

pub fn gate_zsh_modifier(
    verdict: Verdict,
    event: CanonicalEvent,
    tool: Option<&str>,
    command: &str,
) -> Verdict {
    if verdict.is_block() || event != CanonicalEvent::PreToolUse || !tool.is_none_or(is_shell_tool)
    {
        return verdict;
    }
    let Some(name) = find_unbraced_zsh_modifier(command) else {
        return verdict;
    };
    Verdict {
        action: Action::Block,
        reason: Some(format!(
            "unbraced `${name}:` followed by a letter triggers a zsh history modifier (e.g. `:r` strips the extension and rest of a refspec, `:l` lowercases); brace the variable as `${{{name}}}:` instead (Team Machine guardrail)."
        )),
        message_to: None,
    }
}

/// birth-env transport stamped by resolving daemon into `_session`; checks read the record only.
pub const PRIVILEGE_ORIGIN_ENV: &str = "TM_PRIVILEGE_ORIGIN";

/// daemon-attested privilege facts of spawning session; gated session env is never authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PrivilegeOrigin {
    pub session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
}

impl PrivilegeOrigin {
    /// malformed or empty attestation fails closed to no origin.
    fn validated(mut self) -> Option<Self> {
        if self.session.trim().is_empty() {
            return None;
        }
        for field in [&mut self.model, &mut self.effort, &mut self.runner] {
            if field
                .as_deref()
                .is_some_and(|value| value.trim().is_empty())
            {
                *field = None;
            }
        }
        Some(self)
    }
}

/// caller identity backed by daemon-written session record, never gated session env.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivilegeCaller {
    pub session: String,
    pub permissions: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub runner: Option<String>,
    pub origin: Option<PrivilegeOrigin>,
}

impl PrivilegeCaller {
    /// `None` outside agent sessions; model/effort/origin read from daemon record, never self-asserted env.
    pub fn from_env() -> Option<Self> {
        let session = std::env::var("TM_SESSION")
            .ok()
            .filter(|session| !session.trim().is_empty())?;
        Some(Self::from_session(session))
    }

    pub fn from_session(session: impl Into<String>) -> Self {
        let session = session.into();
        let record = tm_machine::paths::record_path(&session)
            .ok()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
        let field = |name: &str| record.as_ref()?.get(name)?.as_str().map(str::to_string);
        let option = |name: &str| {
            record
                .as_ref()?
                .get("runner_options")?
                .get(name)?
                .as_str()
                .map(str::to_string)
        };
        let origin = record
            .as_ref()
            .and_then(|record| record.get("privilege_origin").cloned())
            .and_then(|raw| serde_json::from_value::<PrivilegeOrigin>(raw).ok())
            .and_then(PrivilegeOrigin::validated);
        Self {
            session,
            permissions: field("permissions"),
            model: field("model").or_else(|| option("model")),
            effort: field("effort").or_else(|| option("effort")),
            runner: field("runner"),
            origin,
        }
    }

    fn allowed_model(&self, policy: &PrivilegePolicy) -> bool {
        model_effort_allowed(
            &policy.allowed_models,
            self.model.as_deref(),
            self.effort.as_deref(),
        )
    }

    fn model_unknown(&self) -> bool {
        let blank = |value: Option<&str>| value.is_none_or(|text| text.trim().is_empty());
        blank(self.model.as_deref()) && blank(self.effort.as_deref())
    }

    fn origin_allowed(&self, policy: &PrivilegePolicy) -> bool {
        self.origin.as_ref().is_some_and(|origin| {
            model_effort_allowed(
                &policy.allowed_models,
                origin.model.as_deref(),
                origin.effort.as_deref(),
            )
        })
    }

    fn effective_allowed(&self, policy: &PrivilegePolicy) -> bool {
        self.allowed_model(policy) || (self.model_unknown() && self.origin_allowed(policy))
    }

    /// confirm under stable origin because each `tm exec` is a fresh ephemeral session id.
    fn confirm_principal(&self, policy: &PrivilegePolicy) -> &str {
        if !self.allowed_model(policy) && self.model_unknown() && self.origin_allowed(policy) {
            self.origin
                .as_ref()
                .map(|origin| origin.session.as_str())
                .unwrap_or(self.session.as_str())
        } else {
            self.session.as_str()
        }
    }
}

/// PATH shim for hookless harnesses and origin-borrowing shells via refuse-once confirmation.
pub fn run_privilege_shim_check(args: &[String]) -> i32 {
    let Some(caller) = PrivilegeCaller::from_env() else {
        return 0;
    };
    if let Some((name, rest)) = args.split_first()
        && name == "emulator"
    {
        return match emulator_launch_refusal_for(&caller.session, rest) {
            Some(reason) => {
                eprintln!(
                    "emulator: refused for this agent session: {reason} (Team Machine guardrail)"
                );
                1
            }
            None => 0,
        };
    }
    if let Some((name, rest)) = args.split_first()
        && name == "xcrun"
    {
        let claims = std::fs::read_to_string(sim_claim_file()).unwrap_or_default();
        let owner = emulator_claim_owner(&caller.session);
        let owners = [owner.as_str(), caller.session.as_str()];
        return match simulator_boot_refusal(rest, &owners, &ancestor_pids(), &claims) {
            Some(reason) => {
                eprintln!(
                    "xcrun: simulator boot refused for this agent session: {reason} (Team Machine guardrail)"
                );
                1
            }
            None => 0,
        };
    }
    let command = args
        .iter()
        .map(|arg| {
            if arg
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || "-_/.:".contains(ch))
                && !arg.is_empty()
            {
                arg.clone()
            } else {
                format!("'{}'", arg.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let policy = match current_privilege_policy() {
        Ok(policy) => policy,
        Err(error) => {
            eprintln!("privilege policy: {error:#}");
            return 1;
        }
    };
    let verdict = if !caller.allowed_model(&policy)
        || caller.runner.as_deref().is_some_and(|runner| {
            policy
                .shim_confirm_runners
                .iter()
                .any(|configured| runner.starts_with(configured))
        }) {
        privilege_verdict_with_policy(&command, &caller, now_ms(), &policy)
    } else {
        None
    };
    if let Some(verdict) = verdict {
        eprintln!(
            "{}",
            verdict.reason.as_deref().unwrap_or("root command refused")
        );
        1
    } else {
        0
    }
}

/// `sim-claim.sh` store: `device_id\tname\tsession\tmetro\tepoch`.
fn sim_claim_file() -> PathBuf {
    std::env::var_os("SIM_CLAIM_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp/team-machine-sim-claims.tsv"))
}

/// resolves headless `tm exec` claims to parent session via daemon record.
fn emulator_claim_owner(session: &str) -> String {
    tm_machine::paths::record_path(session)
        .ok()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .filter(|record| {
            record.get("harness").and_then(|v| v.as_str()) == Some("shell")
                && record.get("headless").and_then(|v| v.as_bool()) == Some(true)
        })
        .and_then(|record| Some(record.get("parent_id")?.as_str()?.to_string()))
        .filter(|parent| !parent.is_empty())
        .unwrap_or_else(|| session.to_string())
}

/// require `emulator-<port>` claim matching owner; lookup flags pass.
pub fn emulator_launch_refusal(args: &[String], owner: &str, claims: &str) -> Option<String> {
    let launches = args
        .iter()
        .any(|arg| arg == "-avd" || arg == "--avd" || (arg.len() > 1 && arg.starts_with('@')));
    if !launches {
        return None;
    }
    let value = |flags: &[&str]| {
        let at = args.iter().position(|arg| flags.contains(&arg.as_str()))?;
        args.get(at + 1)
    };
    let port = value(&["-port", "--port"])
        .map(String::as_str)
        .or_else(|| value(&["-ports", "--ports"]).and_then(|ports| ports.split(',').next()));
    let guidance = "claim the serial first (`scripts/sim-claim.sh claim emulator-<port>`, an even port 5554-5682) and launch with a literal `-port <port>`";
    let Some(port) = port
        .and_then(|port| port.parse::<u16>().ok())
        .filter(|port| (5554..=5682).contains(port) && port % 2 == 0)
    else {
        return Some(format!(
            "an emulator launch must name the console port of its claimed serial; {guidance}"
        ));
    };
    let serial = format!("emulator-{port}");
    let holders: Vec<&str> = claims
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let id = fields.next()?;
            let session = fields.nth(1)?;
            id.eq_ignore_ascii_case(&serial).then_some(session)
        })
        .collect();
    if let Some(other) = holders.iter().find(|holder| **holder != owner) {
        return Some(format!("{serial} is claimed by {other}, not {owner}"));
    }
    if holders.is_empty() {
        return Some(format!("{owner} holds no claim on {serial}; {guidance}"));
    }
    None
}

/// require matching udid claim for owner or process ancestry (`pid:<n>`).
pub fn simulator_boot_refusal(
    args: &[String],
    owners: &[&str],
    ancestors: &[u32],
    claims: &str,
) -> Option<String> {
    let owner = owners.first().copied().unwrap_or_default();
    let [tool, verb, device, rest @ ..] = args else {
        return None;
    };
    let boots = verb == "boot" || (verb == "bootstatus" && rest.iter().any(|arg| arg == "-b"));
    if tool != "simctl" || !boots {
        return None;
    }
    let is_udid = device.len() == 36
        && device.chars().enumerate().all(|(at, ch)| {
            if matches!(at, 8 | 13 | 18 | 23) {
                ch == '-'
            } else {
                ch.is_ascii_hexdigit()
            }
        });
    let claimable = if is_udid { device.as_str() } else { "<udid>" };
    let guidance = format!(
        "claim it first (`~/team-machine/scripts/sim-claim.sh claim {claimable}`, or `claim --type \"iPhone 17 Pro\"` for a pool device), then boot the claimed udid"
    );
    if !is_udid {
        return Some(format!(
            "a simulator boot must name the udid its session claimed, not `{device}`; {guidance}"
        ));
    }
    let holders: Vec<&str> = claims
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let id = fields.next()?;
            let session = fields.nth(1)?;
            id.eq_ignore_ascii_case(device).then_some(session)
        })
        .collect();
    let ours = |holder: &&str| {
        owners.contains(holder)
            || holder
                .strip_prefix("pid:")
                .and_then(|pid| pid.parse::<u32>().ok())
                .is_some_and(|pid| ancestors.contains(&pid))
    };
    if holders.iter().any(ours) {
        return None;
    }
    if let Some(other) = holders.first() {
        return Some(format!("{device} is claimed by {other}, not {owner}"));
    }
    Some(format!("{owner} holds no claim on {device}; {guidance}"))
}

pub fn ancestor_pids() -> Vec<u32> {
    let table = std::process::Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid="])
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default();
    let parents: std::collections::HashMap<u32, u32> = table
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
        })
        .collect();
    let mut chain = Vec::new();
    let mut pid = std::process::id();
    while let Some(&parent) = parents.get(&pid) {
        if parent <= 1 || chain.contains(&parent) {
            break;
        }
        chain.push(parent);
        pid = parent;
    }
    chain
}

fn emulator_launch_refusal_for(session: &str, args: &[String]) -> Option<String> {
    let claims = std::fs::read_to_string(sim_claim_file()).unwrap_or_default();
    emulator_launch_refusal(args, &emulator_claim_owner(session), &claims)
}

/// catch direct absolute `emulator` calls bypassed by the PATH shim.
fn emulator_launch_verdict(command: &str, session: &str) -> Option<Verdict> {
    executed_shell_commands(mask_literal_message_args(command), true)
        .into_iter()
        .filter(|cmd| !cmd.remote)
        .flat_map(|cmd| split_shell_segments(&cmd.text).unwrap_or_default())
        .find_map(|words| {
            let mut idx = 0;
            while words.get(idx).is_some_and(|word| {
                is_env_assignment(word) || matches!(word.as_str(), "exec" | "nohup")
            }) {
                idx += 1;
            }
            if shell_word_name(words.get(idx)?) != "emulator" {
                return None;
            }
            emulator_launch_refusal_for(session, &words[idx + 1..])
        })
        .map(|reason| Verdict {
            action: Action::Block,
            reason: Some(format!("emulator launch refused: {reason}")),
            message_to: None,
        })
}

/// check unquoted command piece or raw command for root/osascript privilege escalation.
fn escalates(piece: &str, command: &str) -> bool {
    static RUNNER: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let runner = RUNNER.get_or_init(|| {
        regex::Regex::new(
            r#"(?:^|[({`]|\$\()\s*(?:(?:env|command|exec|nohup|time|nice|xargs|caffeinate)(?:\s+-\S+)*\s+|[A-Za-z_][A-Za-z0-9_]*=\S*\s+)*(?:\S*/)?(sudo|doas|su|osascript)(?:\s|$|[)`])"#,
        )
        .expect("privilege pattern compiles")
    });
    runner.captures_iter(&strip_quoted(piece)).any(|found| {
        found.get(1).map(|name| name.as_str()) != Some("osascript")
            || command
                .to_ascii_lowercase()
                .contains("administrator privileges")
    })
}

fn command_escalates(command: &str) -> bool {
    executed_shell_commands(mask_literal_message_args(command), true)
        .iter()
        .any(|cmd| {
            unquoted_command_pieces(&cmd.text)
                .into_iter()
                .any(|piece| escalates(piece, command))
        })
}

fn current_privilege_policy() -> Result<PrivilegePolicy> {
    load_privilege_policy_for(&std::env::current_dir().context("read privilege policy cwd")?)
}

pub fn privilege_verdict(command: &str, caller: &PrivilegeCaller, now_ms: u64) -> Option<Verdict> {
    if !command_escalates(command) {
        return None;
    }
    match current_privilege_policy() {
        Ok(policy) => privilege_verdict_with_policy(command, caller, now_ms, &policy),
        Err(error) => Some(Verdict {
            action: Action::Block,
            reason: Some(format!("cannot load privilege policy: {error:#}")),
            message_to: None,
        }),
    }
}

pub fn privilege_verdict_with_policy(
    command: &str,
    caller: &PrivilegeCaller,
    now_ms: u64,
    policy: &PrivilegePolicy,
) -> Option<Verdict> {
    if !policy.enabled {
        return None;
    }
    if !command_escalates(command) {
        return None;
    }
    let block = |reason: &str| {
        Some(Verdict {
            action: Action::Block,
            reason: Some(format!("{reason} (Team Machine guardrail)")),
            message_to: None,
        })
    };
    if !caller.effective_allowed(policy) {
        return block(
            "sudo, doas, su and administrator osascript are refused unless the configured privilege policy allows the model and effort; a permission role does not change eligibility",
        );
    }
    let key = command.trim().to_string();
    let principal = caller.confirm_principal(policy).to_string();
    let confirmed = tm_machine::paths::state_dir().ok().and_then(|dir| {
        let dir = dir.join("privilege-confirm");
        std::fs::create_dir_all(&dir).ok()?;
        // store as json since commands may hold delimiters; ignore legacy tsv files.
        let path = dir.join(format!("{}.json", principal.replace(['/', '.'], "_")));
        let mut pending: Vec<(u64, String)> =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_default())
                .unwrap_or_default();
        pending.retain(|(at, _)| now_ms.saturating_sub(*at) < policy.confirm_window_ms);
        let confirmed = match pending.iter().position(|(_, text)| *text == key) {
            Some(index) => {
                pending.remove(index);
                true
            }
            None => {
                pending.push((now_ms, key.clone()));
                false
            }
        };
        let body = serde_json::to_vec(&pending).ok()?;
        tm_machine::paths::atomic_write_private(&path, &body).ok()?;
        Some(confirmed)
    });
    if confirmed == Some(true) {
        return None;
    }
    block(&format!(
        "this command runs as root. Rerun the identical command within {} milliseconds only if root is truly needed for it",
        policy.confirm_window_ms,
    ))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// reloads policy on each `current()` call when source file stamps change.
pub struct LivePolicy {
    // no source stamp for a caller-supplied policy.
    loaded: std::sync::Mutex<(Option<PolicyStamp>, std::sync::Arc<Policy>)>,
}

type PolicyStamp = String;

impl LivePolicy {
    pub fn load_for(cwd: &Path) -> LivePolicy {
        let stamp = Self::stamp(cwd);
        LivePolicy {
            loaded: std::sync::Mutex::new((
                Some(stamp),
                std::sync::Arc::new(Policy::load_for(cwd)),
            )),
        }
    }

    pub fn fixed(policy: Policy) -> LivePolicy {
        LivePolicy {
            loaded: std::sync::Mutex::new((None, std::sync::Arc::new(policy))),
        }
    }

    pub fn current(&self, cwd: &Path) -> std::sync::Arc<Policy> {
        let mut loaded = self.loaded.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(previous) = &loaded.0 {
            let stamp = Self::stamp(cwd);
            if *previous != stamp {
                *loaded = (Some(stamp), std::sync::Arc::new(Policy::load_for(cwd)));
            }
        }
        loaded.1.clone()
    }

    fn stamp(cwd: &Path) -> PolicyStamp {
        layers_for(cwd)
            .map(|layers| layers.stamp)
            .unwrap_or_else(|error| {
                tracing::warn!("policy layers: {error:#}");
                String::new()
            })
    }
}

fn validate_policy_settings(file: &PolicyFile) -> Result<()> {
    if let Some(budget) = &file.budget {
        for rule in budget
            .default
            .iter()
            .chain(budget.agents.values())
            .chain(budget.groups.values())
        {
            anyhow::ensure!(
                rule.session_tokens > 0,
                "budget session_tokens must be positive"
            );
        }
        for pattern in budget.exempt_agents.iter().flatten() {
            cached_regex(pattern).context("invalid budget exempt_agents regex")?;
        }
    }

    validate_blocked_model_rules(&file.runner.blocked_models)?;
    validate_withheld_action_rules(&file.runner.withheld_actions)?;
    validate_tier_rules(&file.runner.tier_rules)?;
    validate_group_exclusions(&file.runner.group_exclusions)?;
    if let Some(policy) = &file.privilege {
        validate_privilege_policy(policy)?;
    }
    if let Some(models) = &file.models {
        for rank in &models.ranks {
            cached_regex(&rank.model_regex).context("invalid model rank regex")?;
        }
        if let Some(sizes) = &models.sizes {
            validate_model_sizes(sizes)?;
        }
    }
    if let Some(placement) = &file.command_placement {
        for rule in placement.rules.iter().flatten() {
            regex::Regex::new(&rule.command_regex).context("invalid command placement regex")?;
            if let Some(pattern) = &rule.unless_regex {
                regex::Regex::new(pattern).context("invalid command placement exception regex")?;
            }
        }
    }
    if let Some(prices) = &file.model_prices {
        for price in prices {
            cached_regex(&price.model_regex).context("invalid model price regex")?;
            for rate in [
                price.input_per_million,
                price.output_per_million,
                price.cache_read_per_million,
            ] {
                anyhow::ensure!(
                    rate.is_finite() && rate >= 0.0,
                    "model price must be finite and nonnegative"
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn policy_layers_validate_configuration_and_keep_existing_rules() {
        {
            let policy: super::PolicyFile =
                toml::from_str("[models.skill_aliases]\nsm = 'haiku'\nmd = 'sonnet'").unwrap();
            let settings = policy.models.unwrap();
            let serialized = toml::to_string(&settings).unwrap();
            let roundtrip: toml::Value = toml::from_str(&serialized).unwrap();
            assert!(roundtrip.get("skill_aliases").is_none());
        }

        {
            let file: super::PolicyFile = toml::from_str("").unwrap();
            assert!(file.runner.tier_rules.is_empty());
            assert!(file.runner.group_exclusions.is_empty());
            assert!(file.models.is_none());
            let policy = super::Policy::from_toml("").unwrap();
            assert_eq!(policy.classify_heavy("custom-tool run"), None);
            assert_eq!(policy.classify_heavy("xcodebuild build"), None);
            let caller = super::PrivilegeCaller {
                session: "arbitrary-agent".into(),
                permissions: None,
                model: Some("arbitrary-model".into()),
                effort: None,
                runner: None,
                origin: None,
            };
            assert_eq!(
                super::privilege_verdict_with_policy(
                    "sudo true",
                    &caller,
                    0,
                    &super::PrivilegePolicy::default()
                ),
                None
            );
            assert_eq!(
                super::window_command_placement_with_policy(
                    "bun check",
                    &super::CommandPlacementPolicy::default()
                ),
                super::WindowCommandPlacement::Local
            );
            assert_eq!(
                super::window_command_placement_with_policy(
                    "xcodebuild build",
                    &super::CommandPlacementPolicy::default()
                ),
                super::WindowCommandPlacement::Local
            );
        }

        {
            for raw in [
                "[[runner.group_exclusions]]\nname='bad'\nmodel_regex='['\nreason='bad'",
                "[[models.ranks]]\nmodel_regex='['\nrank=1",
                "[privilege]\nenabled=true",
                "[[command_placement.rules]]\ncommand_regex='['\nplacement='remote'",
            ] {
                assert!(super::Policy::from_toml(raw).is_err(), "{raw}");
            }
        }

        {
            let file = example_policy_file();
            let sizes = file
                .models
                .expect("fixture models")
                .sizes
                .expect("fixture sizes");
            let sizes = &sizes;
            super::validate_model_sizes(sizes).expect("fixture sizes validate");
            assert_eq!(super::model_size_index(sizes, Some("alpha"), None), Some(0));
            assert_eq!(
                super::model_size_index(sizes, Some("beta"), Some("low")),
                Some(1)
            );
            assert_eq!(
                super::model_size_index(sizes, Some("gamma"), Some("high")),
                Some(2)
            );
            assert_eq!(
                super::model_size_index(sizes, Some("gamma"), Some("xhigh")),
                Some(3)
            );
            assert_eq!(super::model_size_index(sizes, Some("gamma"), None), None);
            assert_eq!(
                super::model_size_index(sizes, Some("delta"), Some("high")),
                None
            );
            assert_eq!(super::model_size_index(sizes, None, Some("high")), None);
            let grouped = vec![
                sizes[0].clone(),
                super::ModelSize {
                    name: "small".to_string(),
                    model_regex: "(?i)delta".to_string(),
                    effort_regex: None,
                },
                sizes[1].clone(),
            ];
            super::validate_model_sizes(&grouped).expect("contiguous rows share a rung");
            assert_eq!(
                super::model_size_index(&grouped, Some("delta"), None),
                Some(0)
            );
            assert_eq!(
                super::model_size_index(&grouped, Some("beta"), None),
                Some(1)
            );
            let split = vec![sizes[0].clone(), sizes[1].clone(), sizes[0].clone()];
            assert!(super::validate_model_sizes(&split).is_err());
        }

        {
            let ladder = "[[models.sizes]]\nname='small'\nmodel_regex='alpha'";
            let parse = |raw: &str| -> super::ModelSettings {
                toml::from_str::<super::PolicyFile>(raw)
                    .expect("policy layer")
                    .models
                    .expect("models layer")
            };
            let mut settings = super::ModelSettings::default();
            super::merge_model_settings(&mut settings, parse(&format!("[models]\n{ladder}")));
            assert_eq!(settings.sizes.as_ref().map(Vec::len), Some(1));
            super::merge_model_settings(
                &mut settings,
                parse("[models]\n[[models.ranks]]\nmodel_regex='beta'\nrank=2"),
            );
            assert_eq!(settings.ranks.len(), 1);
            assert_eq!(
                settings.sizes.as_ref().map(Vec::len),
                Some(1),
                "omitted sizes keep the ladder"
            );
            super::merge_model_settings(&mut settings, parse("[models]\nsizes=[]"));
            assert_eq!(settings.sizes, Some(Vec::new()));
        }

        {
            let mut rules = example_tier_rules();
            let mut gamma = rules
                .iter()
                .find(|rule| rule.name == "example-gamma-human-only")
                .cloned()
                .expect("configured gamma rule");
            gamma.allow_named_agent = true;
            let mut extra = gamma.clone();
            extra.name = "extra".to_string();
            let before = rules.len();
            super::overlay_tier_rules(&mut rules, vec![gamma, extra]);
            assert_eq!(rules.len(), before + 1);
            let replaced: Vec<_> = rules
                .iter()
                .filter(|rule| rule.name == "example-gamma-human-only")
                .collect();
            assert_eq!(replaced.len(), 1);
            assert!(replaced[0].allow_named_agent);
            assert!(rules.iter().any(|rule| rule.name == "extra"));
            super::validate_tier_rules(&rules).expect("overlaid rules validate");
        }

        {
            let fixed_home = r#"
[[rule]]
match = "cargo test"
cwd = "/Users/alice/project"
action = "block"
"#;
            let error = Policy::validate_portable_toml(fixed_home)
                .unwrap_err()
                .to_string();
            assert!(error.contains("machine-specific home path"), "{error}");

            let machine = r#"
[[rule]]
match = "tm send mc-demo00000003"
action = "block"
"#;
            let error = Policy::validate_portable_toml(machine)
                .unwrap_err()
                .to_string();
            assert!(error.contains("stable machine id"), "{error}");

            Policy::validate_portable_toml(
                r#"
[[rule]]
match = "cargo test"
cwd = '''/(?:^|\/)project(?:\/|$)/'''
action = "block"
"#,
            )
            .unwrap();
        }

        // non-repo cwd must not reload global policy as the project layer.

        {
            let rules = vec![ModelEffortRule {
                model_regex: r"^claude-opus-4".to_string(),
                effort_regex: Some(r"^(?:high|max)$".to_string()),
            }];
            validate_model_effort_rules(&rules).unwrap();
            assert!(model_effort_allowed(
                &rules,
                Some("claude-opus-4-6"),
                Some("high")
            ));
            assert!(!model_effort_allowed(
                &rules,
                Some("claude-opus-4-6"),
                Some("low")
            ));
            assert!(!model_effort_allowed(
                &rules,
                Some("claude-sonnet-4"),
                Some("high")
            ));

            let invalid = vec![ModelEffortRule {
                model_regex: "[unclosed".to_string(),
                effort_regex: None,
            }];
            assert!(validate_model_effort_rules(&invalid).is_err());
        }
    }

    #[test]
    fn configured_group_exclusions_reload_from_disk() {
        {
            let rules = vec![super::GroupModelRule {
                name: "operator-choice".into(),
                model_regex: "^custom-model$".into(),
                groups: vec!["new-group".into()],
                reason: "configured exclusion".into(),
            }];
            let models = vec!["custom-model".into()];
            assert_eq!(
                super::group_exclusion_reason(&rules, Some("new-group"), &models),
                Some("configured exclusion")
            );
            assert_eq!(
                super::group_exclusion_reason(&rules, Some("another-group"), &models),
                None
            );
            assert_eq!(super::group_exclusion_reason(&rules, None, &models), None);
            assert_eq!(
                super::group_exclusion_reason(&[], Some("new-group"), &models),
                None
            );
            let mut all_groups = rules;
            all_groups[0].groups.clear();
            assert!(
                super::group_exclusion_reason(&all_groups, Some("future-group"), &models).is_some()
            );
        }
    }

    #[test]
    fn confirmations_use_the_real_session_authority() {
        {
            let _guard = tm_machine::machine::ENV_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let home = tempfile::tempdir().unwrap();
            let previous = std::env::var_os("TM_HOME");
            unsafe { std::env::set_var("TM_HOME", home.path()) };
            let caller = super::PrivilegeCaller {
                session: "custom-session".into(),
                permissions: None,
                model: Some("custom-model".into()),
                effort: Some("deep".into()),
                runner: None,
                origin: None,
            };
            let policy = super::PrivilegePolicy {
                enabled: true,
                confirm_window_ms: 10,
                allowed_models: vec![super::ModelEffortRule {
                    model_regex: "^custom-model$".into(),
                    effort_regex: Some("^deep$".into()),
                }],
                shim_confirm_runners: Vec::new(),
            };
            let check =
                |at| super::privilege_verdict_with_policy("sudo true", &caller, at, &policy);
            assert!(check(100).unwrap().is_block());
            assert_eq!(check(109), None);
            assert!(check(110).unwrap().is_block());
            assert!(check(120).unwrap().is_block());
            let mut disallowed = caller.clone();
            disallowed.effort = Some("shallow".into());
            assert!(
                super::privilege_verdict_with_policy("sudo true", &disallowed, 121, &policy)
                    .unwrap()
                    .is_block()
            );
            unsafe {
                match previous {
                    Some(value) => std::env::set_var("TM_HOME", value),
                    None => std::env::remove_var("TM_HOME"),
                }
            }
        }

        {
            let _guard = tm_machine::machine::ENV_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let home = tempfile::tempdir().unwrap();
            let previous = std::env::var_os("TM_HOME");
            unsafe { std::env::set_var("TM_HOME", home.path()) };
            let caller = PrivilegeCaller {
                session: "multiline-worker".to_string(),
                permissions: Some("global:worker".to_string()),
                model: Some("gpt-6.1-alpha".to_string()),
                effort: Some("high".to_string()),
                runner: Some("codex".to_string()),
                origin: None,
            };
            let multiline = "sudo -n true\n1000\tsudo -n false";
            let first = privilege_verdict(multiline, &caller, 1_000);
            let injected = privilege_verdict("sudo -n false", &caller, 2_000);
            let second = privilege_verdict(multiline, &caller, 3_000);
            let third = privilege_verdict(multiline, &caller, 4_000);
            let expired = privilege_verdict(
                multiline,
                &caller,
                4_000 + example_privilege_policy().confirm_window_ms,
            );
            unsafe {
                match previous {
                    Some(value) => std::env::set_var("TM_HOME", value),
                    None => std::env::remove_var("TM_HOME"),
                }
            }
            assert!(first.is_some_and(|v| v.is_block()));
            assert!(
                injected.is_some_and(|v| v.is_block()),
                "a command embedded in a record must still need its own confirmation"
            );
            assert_eq!(second, None, "the identical multiline rerun must pass");
            assert!(
                third.is_some_and(|v| v.is_block()),
                "confirmation is consumed"
            );
            assert!(
                expired.is_some_and(|v| v.is_block()),
                "confirmation expires"
            );
        }

        {
            let _guard = tm_machine::machine::ENV_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let home = tempfile::tempdir().unwrap();
            let keys = [
                "TM_HOME",
                "TM_SESSION",
                "TM_PERMISSIONS",
                "TM_RUNNER",
                "TM_RUNNER_OPTIONS",
            ];
            let previous = keys.map(|key| (key, std::env::var_os(key)));
            unsafe {
                std::env::set_var("TM_HOME", home.path());
                std::env::set_var("TM_SESSION", "large-worker");
                std::env::set_var("TM_PERMISSIONS", "global:worker");
                std::env::set_var("TM_RUNNER", "codex");
                std::env::set_var(
                    "TM_RUNNER_OPTIONS",
                    r#"{"model":"gpt-6.1-alpha","effort":"high"}"#,
                );
            }
            let sessions = home.path().join("sessions");
            std::fs::create_dir_all(&sessions).unwrap();
            std::fs::write(
            sessions.join("large-worker.json"),
            r#"{"id":"large-worker","permissions":"global:worker","runner":"codex","runner_options":{"model":"gpt-6.1-alpha","effort":"high"}}"#,
        )
        .unwrap();
            let caller = PrivilegeCaller::from_env().unwrap();
            let first = privilege_verdict("sudo -n true", &caller, 1_000).unwrap();
            let second = privilege_verdict("sudo -n true", &caller, 2_000);
            for (key, value) in previous {
                unsafe {
                    match value {
                        Some(value) => std::env::set_var(key, value),
                        None => std::env::remove_var(key),
                    }
                }
            }
            assert!(first.is_block());
            assert!(
                first.reason.unwrap().contains("Rerun"),
                "large workers need a confirmation path"
            );
            assert_eq!(second, None, "the identical large-worker rerun must pass");
        }

        {
            let _guard = tm_machine::machine::ENV_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let home = tempfile::tempdir().unwrap();
            unsafe { std::env::set_var("TM_HOME", home.path()) };
            let shell = |session: &str| PrivilegeCaller {
                session: session.to_string(),
                permissions: Some("global:worker".to_string()),
                model: None,
                effort: None,
                runner: None,
                origin: Some(PrivilegeOrigin {
                    session: "origin-lg".to_string(),
                    model: Some("gpt-6.1-alpha".to_string()),
                    effort: Some("high".to_string()),
                    runner: Some("codex".to_string()),
                }),
            };
            let first = privilege_verdict("sudo -n true", &shell("shell-a"), 1_000).unwrap();
            assert!(first.is_block());
            assert!(
                first.reason.unwrap().contains("Rerun"),
                "a large origin earns the refuse-once step, not the md refusal"
            );
            assert_eq!(
                privilege_verdict("sudo -n true", &shell("shell-b"), 2_000),
                None,
            );
            let dir = home.path().join("privilege-confirm");
            assert!(dir.join("origin-lg.json").is_file());
            assert!(!dir.join("shell-a.json").exists());
            assert!(!dir.join("shell-b.json").exists());
            assert!(
                privilege_verdict("sudo -n true", &shell("shell-c"), 3_000)
                    .is_some_and(|v| v.is_block())
            );
            unsafe { std::env::remove_var("TM_HOME") };
        }

        {
            let _guard = tm_machine::machine::ENV_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let home = tempfile::tempdir().unwrap();
            unsafe { std::env::set_var("TM_HOME", home.path()) };
            let caller = PrivilegeCaller {
                session: "md-agent".to_string(),
                permissions: Some("global:worker".to_string()),
                model: Some("gpt-6.1-luna".to_string()),
                effort: Some("high".to_string()),
                runner: Some("codex".to_string()),
                origin: Some(PrivilegeOrigin {
                    session: "origin-lg".to_string(),
                    model: Some("gpt-6.1-alpha".to_string()),
                    effort: Some("high".to_string()),
                    runner: Some("codex".to_string()),
                }),
            };
            for at in [1_000, 2_000] {
                let verdict = privilege_verdict("sudo -n true", &caller, at).unwrap();
                assert!(verdict.is_block());
                assert!(
                    verdict
                        .reason
                        .unwrap()
                        .contains("configured privilege policy"),
                    "a known md caller stays refused no matter who spawned it"
                );
            }
            unsafe { std::env::remove_var("TM_HOME") };
        }

        {
            let _guard = tm_machine::machine::ENV_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let home = tempfile::tempdir().unwrap();
            unsafe { std::env::set_var("TM_HOME", home.path()) };
            let shell = |origin: Option<PrivilegeOrigin>| PrivilegeCaller {
                session: "shell-a".to_string(),
                permissions: Some("global:worker".to_string()),
                model: None,
                effort: None,
                runner: None,
                origin,
            };
            let small_origin = || PrivilegeOrigin {
                session: "origin-md".to_string(),
                model: Some("gpt-6.1-luna".to_string()),
                effort: Some("high".to_string()),
                runner: Some("codex".to_string()),
            };
            for origin in [None, Some(small_origin())] {
                let verdict = privilege_verdict("sudo -n true", &shell(origin), 1_000).unwrap();
                assert!(verdict.is_block());
                assert!(
                    verdict
                        .reason
                        .unwrap()
                        .contains("configured privilege policy")
                );
            }
            unsafe { std::env::remove_var("TM_HOME") };
        }

        {
            let _guard = tm_machine::machine::ENV_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let home = tempfile::tempdir().unwrap();
            unsafe { std::env::set_var("TM_HOME", home.path()) };
            let caller = |session: &str, permissions: &str| PrivilegeCaller {
                session: session.to_string(),
                permissions: Some(permissions.to_string()),
                model: Some(
                    if permissions.contains("worker") {
                        "gpt-6.1-luna"
                    } else {
                        "gpt-6.1-alpha"
                    }
                    .to_string(),
                ),
                effort: Some("high".to_string()),
                runner: Some("codex".to_string()),
                origin: None,
            };
            let blocked = |verdict: Option<Verdict>| verdict.is_some_and(|v| v.is_block());
            let escalating = [
                "sudo kill 64843",
                "cd /tmp && sudo -n fs_usage -w",
                "FOO=1 /usr/bin/sudo true",
                "env -i doas true",
                "echo $(su root -c id)",
                "ssh primary-64 sudo kill 1",
                "bash -c 'sudo true'",
                "osascript -e 'do shell script \"id\" with administrator privileges'",
            ];
            for command in escalating {
                for permissions in ["global:worker-small", "global:worker"] {
                    assert!(
                        blocked(privilege_verdict(command, &caller("w1", permissions), 0)),
                        "{permissions}: {command}"
                    );
                    assert!(blocked(privilege_verdict(
                        command,
                        &caller("w1", permissions),
                        1
                    )));
                }
                for (session, permissions) in [
                    ("m1", "global:manager"),
                    ("a1", "global:admin"),
                    ("o1", "global:owner"),
                ] {
                    let caller = caller(session, permissions);
                    assert!(
                        blocked(privilege_verdict(command, &caller, 1_000)),
                        "{command}"
                    );
                    assert_eq!(
                        privilege_verdict(command, &caller, 2_000),
                        None,
                        "{command}"
                    );
                    assert!(blocked(privilege_verdict(command, &caller, 3_000)));
                    let late = 3_000 + example_privilege_policy().confirm_window_ms;
                    assert!(blocked(privilege_verdict(command, &caller, late)));
                }
            }
            for harmless in [
                "git commit -m 'run sudo later'",
                "echo \"sudo is refused\"",
                "grep -rn sudo src",
                "osascript -e 'return 1'",
                "visudo -c",
                "pseudo-tool --run",
            ] {
                assert_eq!(
                    privilege_verdict(harmless, &caller("w2", "global:worker"), 0),
                    None,
                    "{harmless}"
                );
            }
            let manager = caller("m2", "global:manager");
            assert!(blocked(privilege_verdict("sudo true", &manager, 0)));
            assert!(blocked(privilege_verdict("sudo false", &manager, 1)));
            let mut small_manager = caller("small-manager", "global:manager");
            small_manager.model = Some("claude-sonnet-5-5".to_string());
            small_manager.effort = Some("medium".to_string());
            for at in [0, 1] {
                assert!(blocked(privilege_verdict("sudo true", &small_manager, at)));
            }
            let quoted = caller("quoted", "global:manager");
            assert!(blocked(privilege_verdict("sudo printf 'a  b'", &quoted, 0)));
            assert!(blocked(privilege_verdict("sudo printf 'a b'", &quoted, 1)));
            let verdict = gate_privilege(
                Verdict::allow(),
                CanonicalEvent::PreToolUse,
                Some("Bash"),
                "sudo true",
                None,
            );
            assert!(!verdict.is_block());
            unsafe { std::env::remove_var("TM_HOME") };
        }
    }

    fn example_policy_file() -> super::PolicyFile {
        toml::from_str(include_str!("../../../tests/fixtures/example-policy.toml"))
            .expect("example policy")
    }

    fn example_tier_rules() -> Vec<super::TierRule> {
        example_policy_file().runner.tier_rules
    }

    fn example_privilege_policy() -> super::PrivilegePolicy {
        example_policy_file().privilege.unwrap()
    }

    fn privilege_verdict(
        command: &str,
        caller: &super::PrivilegeCaller,
        now: u64,
    ) -> Option<super::Verdict> {
        super::privilege_verdict_with_policy(command, caller, now, &example_privilege_policy())
    }

    #[test]
    fn guardrail_hook_blocks_forbidden_repository_operations() {
        {
            use super::{MacJob, mac_job, needs_console_aqua};
            assert_eq!(mac_job("bun check:types"), MacJob::NotMac);
            assert_eq!(mac_job("bash scripts/build-ios.sh"), MacJob::NotMac);
            assert_eq!(mac_job("xcodebuild -version"), MacJob::NotMac);
            assert_eq!(
                mac_job("xcrun swiftc -O probe.swift -o probe"),
                MacJob::NotMac
            );
            assert_eq!(
                mac_job("xcodebuild -project A.xcodeproj -scheme A -showBuildSettings"),
                MacJob::NotMac
            );
            assert_eq!(mac_job("cd ios && pod install"), MacJob::AnyMac);
            for (command, why) in [
                ("cd ~/.worktrees/one-a/tests && xcodebuild build", "`~/`"),
                ("xcodebuild build > /tmp/xcode.log 2>&1", "`/tmp`"),
                (
                    "ANDROID_HOME=$HOME/Library/Android/sdk ./gradlew assembleDebug",
                    "`$HOME`",
                ),
                ("xcodebuild test -scheme App", "xcodebuild test"),
                (
                    "xcodebuild -scheme App -destination 'platform=iOS Simulator,name=iPhone 16' build",
                    "names one simulator",
                ),
                ("./gradlew :app:installDebug", "installs onto"),
                (
                    "xcrun simctl install booted App.app",
                    "simulators or devices",
                ),
                ("pod install && open App.xcworkspace", "`open`"),
                ("xcodebuild build $(cat flags)", "shell shape"),
            ] {
                match mac_job(command) {
                    MacJob::ThisMac(reason) => assert!(reason.contains(why), "{command}: {reason}"),
                    other => panic!("{command}: {other:?}"),
                }
            }
            assert!(needs_console_aqua("xcrun simctl install booted App.app"));
            assert!(needs_console_aqua("xcodebuild test -scheme App"));
            assert!(needs_console_aqua("open App.xcworkspace"));
            assert!(!needs_console_aqua(
                "xcodebuild build > /tmp/xcode.log 2>&1"
            ));
            assert!(!needs_console_aqua("bun check:types"));
        }

        {
            let force_rule = r#"[[rule]]
match = '''/(?:^|[\n;&|`("']|\$\()\s*(?:sudo\s+|env\s+\S+\s+)*git\s+(?:-C\s+\S+\s+)?push\b[^\n;|&]*(?:--force\b|\s-f\b)/'''
on = ["PreToolUse"]
shell_aware = true
action = "block"
"#;
            let policy = Policy::from_toml(&format!(
                "{force_rule}allow_leased_ref_deletions = '^refs/heads/snapshots/[^/]+$'\n"
            ))
            .unwrap();
            let check = |policy: &Policy, command: &str| {
                policy
                    .evaluate(&input(CanonicalEvent::PreToolUse, "Bash", command))
                    .action
            };
            let tip = "1111111111111111111111111111111111111111";
            let reference = "refs/heads/snapshots/retired";
            let safe = format!("git push --force-with-lease={reference}:{tip} origin :{reference}");
            assert_eq!(
                check(&guardrails(), &safe),
                Action::Block,
                "default stays guarded"
            );
            for command in [
                safe.clone(),
                format!(
                    "git -C /tmp/fixture push --force-with-lease={reference}:{tip} origin :{reference}"
                ),
                format!("git push origin --force-with-lease={reference}:{tip} :{reference}"),
                format!(
                    "git push --force-with-lease={reference}:{tip} --delete origin {reference}"
                ),
                format!("git push -d --force-with-lease={reference}:{tip} origin {reference}"),
                format!(
                    "git push --force-with-lease={reference}:{} origin :{reference}",
                    "a".repeat(64)
                ),
                format!(
                    "git push --force-with-lease={reference}:{tip} --force-with-lease=refs/heads/snapshots/other:{tip} --atomic origin :{reference} :refs/heads/snapshots/other"
                ),
                format!("git push --force-with-lease={reference}:{tip} -- origin :{reference}"),
                format!("git push '--force-with-lease={reference}:{tip}' origin ':{reference}'"),
                format!("env MODE=fixture command nice -n 5 /usr/bin/{safe}"),
                format!("bash -c '{safe}'"),
                format!("ssh host '{safe}'"),
                format!("tm wait --exec '{safe}'"),
                format!("eval '{safe}'"),
                format!("{safe} && {safe}"),
            ] {
                assert_eq!(check(&policy, &command), Action::Allow, "{command}");
            }
            let unsafe_push = "git push --force origin HEAD:refs/heads/main";
            let without_opt_in = Policy::from_toml(force_rule).unwrap();
            for option in [
                format!("-o ProxyCommand='{unsafe_push}'"),
                format!("-oProxyCommand='{unsafe_push}'"),
                format!("-voProxyCommand='{unsafe_push}'"),
                format!("-o 'pRoXyCoMmAnD {unsafe_push}'"),
                format!("-o 'ProxyCommand = {unsafe_push}'"),
                format!("-o ProxyCommand='{unsafe_push}' -o ProxyCommand=none"),
                format!("-o LocalCommand='{unsafe_push}' -o PermitLocalCommand=yes"),
                format!("-o LocalCommand='{unsafe_push}'"),
                format!("-o KnownHostsCommand='{unsafe_push}'"),
                format!("-o \"KnownHostsCommand=sh -c '{unsafe_push}'\""),
            ] {
                for command in [
                    format!("ssh {option} host '{safe}'"),
                    format!("env MODE=fixture command ssh host {option} '{safe}'"),
                ] {
                    assert_eq!(check(&policy, &command), Action::Block, "{command}");
                    assert_eq!(
                        check(&without_opt_in, &command),
                        Action::Block,
                        "without opt-in: {command}"
                    );
                }
            }
            for command in [
                format!("ssh -o ProxyCommand=none -o ProxyCommand='{unsafe_push}' host '{safe}'"),
                format!("ssh -J jump -o ProxyCommand='{unsafe_push}' host '{safe}'"),
                format!(
                    "ssh -o LocalCommand='{unsafe_push}' -o PermitLocalCommand=no host '{safe}'"
                ),
                format!("ssh -o RemoteCommand='{safe}' host"),
                format!("ssh -o ProxyCommand=\"echo '{unsafe_push}'\" host '{safe}'"),
                format!("echo \"ssh -o ProxyCommand='{unsafe_push}' host\""),
                format!("tm run --prompt \"ssh -o ProxyCommand='{unsafe_push}' host\""),
                format!("ssh -G -o ProxyCommand='{unsafe_push}' host"),
            ] {
                assert_eq!(check(&policy, &command), Action::Allow, "{command}");
            }
            for command in [
                format!(
                    "ssh -F /dev/null -o ProxyCommand='git push --force origin HEAD:refs/heads/main' host '{safe}'"
                ),
                safe.replace(&format!(":{reference}"), ":refs/heads/snapshots/other"),
                safe.replace(
                    &format!("origin :{reference}"),
                    &format!("origin HEAD:{reference}"),
                ),
                format!("{safe} :refs/heads/snapshots/unleased"),
                format!("{safe} HEAD:refs/heads/main"),
                safe.replace(&format!(":{tip}"), ":"),
                safe.replace(&format!(":{tip}"), ""),
                safe.replace(&format!(":{tip}"), ":1111111"),
                safe.replace(tip, "0000000000000000000000000000000000000000"),
                safe.replace(tip, "$TIP"),
                safe.replace(reference, "$REF"),
                safe.replace(reference, "refs/heads/snapshots/*"),
                safe.replace(reference, "refs/heads/main"),
                safe.replace(reference, "snapshots/retired"),
                format!("{safe} --force"),
                format!("{safe} -f"),
                format!("{safe} --mirror"),
                format!("{safe} --all"),
                format!("{safe} --prune"),
                format!("{safe} --tags"),
                format!("{safe} --follow-tags"),
                format!("{safe} --receive-pack=unknown"),
                format!("{safe} +HEAD:refs/heads/main"),
                format!("{safe} ; git push --force origin HEAD:refs/heads/main"),
                format!("{safe} ; python -c 'print(1)'"),
                format!("{safe} ; bash -c 'git push --force origin HEAD:refs/heads/main'"),
                safe.replace("origin", "\"$(printf origin)\""),
                format!("xargs {safe}"),
                format!("{safe} --force-with-lease=refs/heads/snapshots/unused:{tip}"),
                format!("{safe} --force-with-lease={reference}:{tip}"),
                format!("{safe} :{reference}"),
                format!("git push --force-with-lease origin :{reference}"),
            ] {
                assert_eq!(check(&policy, &command), Action::Block, "{command}");
            }
            for command in [
                format!("echo '{safe}'"),
                format!("tm run --prompt '{safe}'"),
                format!("tm task update fixture --append '{safe}'"),
            ] {
                assert_eq!(check(&policy, &command), Action::Allow, "{command}");
            }
            let other_guard = Policy::from_toml(&format!(
            "{force_rule}allow_leased_ref_deletions = '^refs/heads/snapshots/[^/]+$'\n[[rule]]\nmatch = '--porcelain'\naction = 'block'\n"
        )).unwrap();
            assert_eq!(
                check(&other_guard, &format!("{safe} --porcelain")),
                Action::Block
            );
            assert!(
                Policy::from_toml(&format!("{force_rule}allow_leased_ref_deletions = '['\n"))
                    .is_err()
            );
            let partial_namespace = Policy::from_toml(&format!(
                "{force_rule}allow_leased_ref_deletions = 'refs/heads/snapshots'\n"
            ))
            .unwrap();
            assert_eq!(check(&partial_namespace, &safe), Action::Block);
            assert!(
            Policy::from_toml(
                "[[rule]]\nmatch = 'push'\naction = 'block'\nallow_leased_ref_deletions = '.*'\n"
            )
            .is_err()
        );
        }

        {
            let temp = tempfile::tempdir().unwrap();
            let primary = temp.path().join("primary");
            std::fs::create_dir(&primary).unwrap();
            let run = |cwd: &std::path::Path, args: &[&str]| {
                let output = std::process::Command::new("git")
                    .args(args)
                    .current_dir(cwd)
                    .output()
                    .unwrap();
                assert!(output.status.success(), "git {args:?}: {output:?}");
            };
            run(&primary, &["init", "-q", "-b", "main"]);
            run(
                &primary,
                &[
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "-qm",
                    "initial",
                    "--allow-empty",
                ],
            );
            run(
                &primary,
                &["worktree", "add", "-qb", "feature", "../linked"],
            );
            let linked = temp.path().join("linked");
            let policy = Policy::from_toml(
                r#"[[rule]]
match = "git switch"
on = ["PreToolUse"]
shell_aware = true
primary_checkout_only = true
action = "block"
"#,
            )
            .unwrap();
            for (cwd, blocked) in [(&primary, true), (&linked, false)] {
                let verdict = policy.evaluate(&PolicyInput {
                    event: CanonicalEvent::PreToolUse,
                    tool: Some("Bash"),
                    command: Some("git switch other"),
                    cwd: Some(cwd.to_str().unwrap()),
                });
                assert_eq!(verdict.is_block(), blocked, "{}", cwd.display());
            }
        }

        {
            let policy = recommended_guardrails();
            let cwd = Path::new("/Users/alex/example-app");
            let denial = codex_hook_denial(
                &muse_payload(
                    "git push --force origin HEAD:refs/heads/nothing",
                    cwd.to_str().unwrap(),
                ),
                &policy,
                cwd,
            )
            .expect("force-push must be denied for muse");
            let hook = &denial["hookSpecificOutput"];
            assert_eq!(hook["hookEventName"], "PreToolUse");
            assert_eq!(hook["permissionDecision"], "deny");
            assert!(
                hook["permissionDecisionReason"]
                    .as_str()
                    .unwrap()
                    .contains("Force-pushing can erase commits others pushed"),
                "expected force-push guardrail reason: {denial}"
            );
        }

        {
            let policy = yaml_hooks(
            Path::new("hooks.yaml"),
            r#"hooks:
  - id: upstream-main-push
    on: tool.before
    match: "/(?:^|[\\n;&|`(\"']|\\$\\()\\s*git\\s+push\\b[^\\n;|&]*[\\s:/(]\\+?(?:refs\\/heads\\/)?main(?:[\\s;&|`)]|$)/"
    cwd: "/(?:^|\\/)upstream(?:[\\/-]|$)/"
    shell_aware: true
    action: block
    say: "pushing directly to upstream main is guarded"
"#,
        )
        .unwrap();
            let cwd = Path::new("/Users/alex/upstream");
            let denial = codex_hook_denial(
                &muse_payload("git push origin v3-beta:main", cwd.to_str().unwrap()),
                &policy,
                cwd,
            )
            .expect("pushing to upstream main must be denied for muse");
            let hook = &denial["hookSpecificOutput"];
            assert_eq!(hook["hookEventName"], "PreToolUse");
            assert_eq!(hook["permissionDecision"], "deny");
            assert!(
                hook["permissionDecisionReason"]
                    .as_str()
                    .unwrap()
                    .contains("pushing directly to upstream main"),
                "expected upstream main guardrail reason: {denial}"
            );
        }

        {
            let temp = tempfile::tempdir().unwrap();
            let one = temp.path().join("one");
            let allowed_repo = temp.path().join("example-app");
            std::fs::create_dir(&one).unwrap();
            std::fs::create_dir(&allowed_repo).unwrap();
            let one_str = one.to_str().unwrap();
            let allowed_repo_str = allowed_repo.to_str().unwrap();
            let policy = Policy::from_toml(
            r#"[[rule]]
match = '''/(?:^|[\n;&|`("']|\$\()\s*(?:sudo\s+|env\s+\S+\s+)*git\s+(?:-C\s+\S+\s+)?push\b[^\n;|&]*(?:^|[\s:/(])(?:main|master)(?:[\s;&|`)]|$)/'''
cwd = '''/(?:^|\/)(?:one|one2)(?:[\/-]|$)/'''
on = ["PreToolUse"]
shell_aware = true
allow_cd_outside_cwd = true
action = "block"
say = "pushing to main is guarded for one — get explicit user permission first (Team Machine guardrail)."
"#,
        )
        .unwrap();
            let eval = |cwd: &str, command: &str| {
                policy.evaluate(&PolicyInput {
                    event: CanonicalEvent::PreToolUse,
                    tool: Some("Bash"),
                    command: Some(command),
                    cwd: Some(cwd),
                })
            };
            let routed = format!("git -C {one_str} push origin HEAD:main");
            assert!(
                eval(allowed_repo_str, &routed).is_block(),
                "explicit one target from a free cwd must stay blocked"
            );
            for suffix in [
                "&& eval ':'",
                "; eval ':'",
                "&& source /dev/null",
                "&&",
                "&& eval 'echo hi'",
            ] {
                let suspect = format!("{routed} {suffix}");
                assert!(
                    eval(allowed_repo_str, &suspect).is_block(),
                    "unproven suffix must not erase the protected target: {suspect}"
                );
            }
            // an unproven prefix must not erase a later known absolute target.
            assert!(
                eval(allowed_repo_str, &format!("eval ':' && {routed}")).is_block(),
                "unproven prefix must not erase a later protected target"
            );
            let permissive = Policy::from_toml(
                r#"[[rule]]
match = "push"
cwd = "one"
on = ["PreToolUse"]
shell_aware = true
action = "block"
"#,
            )
            .unwrap();
            let permissive_eval = |cwd: &str, command: &str| {
                permissive.evaluate(&PolicyInput {
                    event: CanonicalEvent::PreToolUse,
                    tool: Some("Bash"),
                    command: Some(command),
                    cwd: Some(cwd),
                })
            };
            assert!(
                permissive_eval(
                    allowed_repo_str,
                    &format!("git -c core.worktree=x -C {one_str} push origin HEAD:main")
                )
                .is_block(),
                "git -c must not erase a later known absolute target"
            );
            assert!(
                eval(
                    one_str,
                    &format!("git -C {allowed_repo_str} push origin HEAD:main && eval ':'")
                )
                .is_block(),
                "guarded cwd with a free target plus an unproven suffix must stay blocked"
            );
            assert_eq!(
                eval(
                    allowed_repo_str,
                    &format!("git -C {allowed_repo_str} push origin HEAD:main && eval ':'")
                )
                .action,
                Action::Allow,
                "free target from a free cwd with a suffix must stay allowed"
            );
            assert_eq!(
                eval(
                    allowed_repo_str,
                    &format!("git -C {one_str} push origin v2-beta && eval ':'")
                )
                .action,
                Action::Allow,
                "beta with a suffix must stay allowed"
            );
        }

        {
            let temp = tempfile::tempdir().unwrap();
            let primary = temp.path().join("primary");
            let scratch = temp.path().join("scratch");
            std::fs::create_dir(&primary).unwrap();
            std::fs::create_dir(&scratch).unwrap();
            let primary_str = primary.to_str().unwrap();
            let scratch_str = scratch.to_str().unwrap();
            let policy = Policy::from_toml(
                r#"[[rule]]
match = "push"
cwd = "primary"
on = ["PreToolUse"]
shell_aware = true
allow_cd_outside_cwd = true
action = "block"
"#,
            )
            .unwrap();
            let eval = |command: &str| {
                policy.evaluate(&PolicyInput {
                    event: CanonicalEvent::PreToolUse,
                    tool: Some("Bash"),
                    command: Some(command),
                    cwd: Some(scratch_str),
                })
            };
            for command in [
                format!("cd {primary_str} && false || git push origin main"),
                format!("cd {primary_str} && false || git push origin main | cat"),
                format!("cd {primary_str} && cd {scratch_str} || git push origin main"),
            ] {
                assert!(
                    eval(&command).is_block(),
                    "or must keep the established parent: {command}"
                );
            }
            assert_eq!(
                eval(&format!(
                    "cd {scratch_str} && false || git push origin main"
                ))
                .action,
                Action::Allow,
                "a free parent stays free across or"
            );
        }

        {
            let temp = tempfile::tempdir().unwrap();
            let one = temp.path().join("one");
            let allowed_repo = temp.path().join("example-app");
            std::fs::create_dir(&one).unwrap();
            std::fs::create_dir(&allowed_repo).unwrap();
            let one_str = one.to_str().unwrap();
            let allowed_repo_str = allowed_repo.to_str().unwrap();
            let policy = Policy::from_toml(
            r#"[[rule]]
match = '''/(?:^|[\n;&|`("']|\$\()\s*(?:sudo\s+|env\s+\S+\s+)*git\s+(?:-C\s+\S+\s+)?push\b[^\n;|&]*(?:^|[\s:/(])(?:main|master)(?:[\s;&|`)]|$)/'''
cwd = '''/(?:^|\/)(?:one|one2)(?:[\/-]|$)/'''
on = ["PreToolUse"]
shell_aware = true
allow_cd_outside_cwd = true
action = "block"
say = "pushing to main is guarded for one — get explicit user permission first (Team Machine guardrail)."
"#,
        )
        .unwrap();
            let eval = |cwd: &str, command: &str| {
                policy.evaluate(&PolicyInput {
                    event: CanonicalEvent::PreToolUse,
                    tool: Some("Bash"),
                    command: Some(command),
                    cwd: Some(cwd),
                })
            };
            assert!(
                eval(one_str, "git push origin HEAD:main").is_block(),
                "plain protected cwd must stay blocked"
            );
            assert_eq!(
                eval(allowed_repo_str, "git push origin HEAD:main").action,
                Action::Allow,
                "plain free cwd must stay allowed"
            );
            let routed = format!("git -C {one_str} push origin HEAD:main");
            assert!(
                eval(allowed_repo_str, &routed).is_block(),
                "explicit one target from a free cwd must stay blocked"
            );
            for suspect in [
                format!("{routed} && ( : )"),
                format!("{routed}&&( : )"),
                format!("{routed} && (:)"),
            ] {
                assert!(
                    eval(allowed_repo_str, &suspect).is_block(),
                    "unparsed subshell suffix must not erase the protected target: {suspect}"
                );
            }
            assert_eq!(
                eval(
                    one_str,
                    &format!("git -C {allowed_repo_str} push origin HEAD:main")
                )
                .action,
                Action::Allow,
                "explicit free target from a guarded cwd must stay allowed"
            );
            assert!(
                eval(
                    one_str,
                    &format!("git -C {allowed_repo_str} push origin HEAD:main && ( : )")
                )
                .is_block(),
                "guarded cwd with a free target plus an unparsed suffix must stay blocked"
            );
            assert_eq!(
                eval(
                    allowed_repo_str,
                    &format!("git commit -m 'push {one_str} main'")
                )
                .action,
                Action::Allow,
                "quoted text must not route"
            );
        }

        {
            let p = yaml_hooks(Path::new("hooks.yaml"), PROTECTED_MAIN_HOOKS).unwrap();
            let eval = |cwd: &str, command: &str| {
                p.evaluate(&PolicyInput {
                    event: CanonicalEvent::PreToolUse,
                    tool: Some("Bash"),
                    command: Some(command),
                    cwd: Some(cwd),
                })
            };

            let guarded = [
                "/Users/alex/tamagui",
                "/Users/alex/one",
                "/Users/alex/.worktrees/tamagui-v3-beta",
                "/Users/alex/.worktrees/one-native",
            ];
            let blocked = [
                "git push",
                "git push origin",
                "git push origin main",
                "git push origin HEAD:main",
                "git push origin v3-beta:main",
                "git push origin v2-beta:main",
                "git push origin +main",
                "git push origin refs/heads/main",
                "git push origin feature:refs/heads/main",
                "git push -u origin main",
                "git push origin :main",
                "git push origin --delete main",
                "git -C /Users/alex/tamagui push origin main",
                "sudo git push origin main",
                "git fetch && git push origin main",
            ];
            for cwd in guarded {
                for command in blocked {
                    let v = eval(cwd, command);
                    assert!(
                        v.is_block(),
                        "expected block for `{command}` in {cwd}, got {v:?}"
                    );
                    let reason = v.reason.expect("a block carries its reason");
                    assert!(
                        !reason.contains('\n'),
                        "the refusal is one line, got {reason:?}"
                    );
                }
            }

            let allowed = [
                "git push origin v3-beta",
                "git push origin v2-beta",
                "git push origin park/thing",
                "git push origin stash-land-x",
                "git push origin main-backup",
                "git push origin maintain",
                "git push origin master",
                "git push origin main:beta",
                "git push origin :v3-beta",
                "git push origin --delete v3-beta",
                "git push origin v3.0.0",
                "git status",
            ];
            for cwd in guarded {
                for command in allowed {
                    let v = eval(cwd, command);
                    assert_eq!(
                        v.action,
                        Action::Allow,
                        "expected allow for `{command}` in {cwd}, got {v:?}"
                    );
                }
            }

            for cwd in [
                "/Users/alex/example-app",
                "/Users/alex/team-machine",
                "/Users/alex/orez",
                "/Users/alex/takeout",
                "/Users/alex/chat",
            ] {
                for command in ["git push origin main", "git push"] {
                    let v = eval(cwd, command);
                    assert_eq!(
                        v.action,
                        Action::Allow,
                        "expected allow for `{command}` in {cwd}, got {v:?}"
                    );
                }
            }
        }

        {
            let policy = yaml_hooks(Path::new("hooks.yaml"), PROTECTED_MAIN_HOOKS).unwrap();
            let cwd = Path::new("/Users/alex/tamagui");
            let denial = codex_hook_denial(
                &codex_payload("git push origin v3-beta:main", cwd.to_str().unwrap()),
                &policy,
                cwd,
            )
            .expect("the incident push must be denied at the hook");
            let hook = &denial["hookSpecificOutput"];
            assert_eq!(hook["hookEventName"], "PreToolUse");
            assert_eq!(hook["permissionDecision"], "deny");

            assert!(
                codex_hook_denial(
                    &codex_payload("git push origin v3-beta", cwd.to_str().unwrap()),
                    &policy,
                    cwd
                )
                .is_none()
            );
        }

        {
            let root = tempfile::tempdir().unwrap();
            let repo = root.path().join("primary");
            std::fs::create_dir(&repo).unwrap();
            let git = |args: &[&str]| {
                let ok = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success();
                assert!(ok, "git {args:?}");
            };
            git(&["init", "-q", "-b", "main"]);
            std::fs::write(repo.join("foreign.txt"), "committed\n").unwrap();
            git(&["add", "foreign.txt"]);
            git(&["commit", "-qm", "track foreign"]);
            std::fs::write(repo.join("foreign.txt"), "actor-A uncommitted\n").unwrap();
            let cwd = repo.to_str().unwrap();
            assert!(
                std::process::Command::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .arg("status")
                    .arg("--short")
                    .output()
                    .unwrap()
                    .status
                    .success()
            );

            let policy = recommended_guardrails();
            let eval = |command: &str| {
                policy.evaluate(&PolicyInput {
                    event: CanonicalEvent::PreToolUse,
                    tool: Some("Bash"),
                    command: Some(command),
                    cwd: Some(cwd),
                })
            };
            assert_eq!(
                eval("git restore foreign.txt").action,
                Action::Allow,
                "named restore of dirty tracked path admits (owner-blind gap)"
            );
            assert_eq!(
                eval("git checkout -- foreign.txt").action,
                Action::Allow,
                "named checkout of dirty tracked path admits (owner-blind gap)"
            );
            assert!(
                grok_hook_denial(
                    &grok_payload("git restore foreign.txt", cwd),
                    &policy,
                    Path::new(cwd)
                )
                .is_none()
            );
            std::fs::write(repo.join("foreign.txt"), "committed\n").unwrap();
            assert_eq!(
                eval("git restore foreign.txt").action,
                Action::Allow,
                "clean-path named restore stays allowed"
            );
            assert_eq!(
                eval("git status --short").action,
                Action::Allow,
                "status stays allowed"
            );
            assert_eq!(
                eval("git stash list").action,
                Action::Allow,
                "read-only stash list stays allowed"
            );
            assert!(
                eval("git restore .").is_block(),
                "whole-tree restore stays blocked"
            );
            assert!(
                eval("git checkout .").is_block(),
                "whole-tree checkout stays blocked"
            );
        }
    }

    use super::*;

    /// codex `PreToolUse` payload shape; code-mode `exec_command` normalizes to `Bash`.
    fn codex_payload(command: &str, cwd: &str) -> serde_json::Value {
        serde_json::json!({
            "session_id": "01a0167f-e2a4-7253-b82d-405c05884452",
            "turn_id": "01a01680-114e-76c0-800c-9ea953a79832",
            "transcript_path": "/Users/alex/.codex/sessions/2026/08/18/rollout.jsonl",
            "cwd": cwd,
            "hook_event_name": "PreToolUse",
            "model": "gpt-5.6-sol",
            "permission_mode": "bypassPermissions",
            "tool_name": "Bash",
            "tool_input": { "command": command },
            "tool_use_id": "exec-b5d8ac7a-8448-4a22-9cbb-a53914206a13",
        })
    }

    #[test]
    fn codex_hook_denies_environment_dumps() {
        let policy = Policy::from_toml("").unwrap();
        let cwd = Path::new("/repo");
        let check = |command| codex_hook_denial(&codex_payload(command, "/repo"), &policy, cwd);

        for command in [
            "rg -az needle '/proc/412/environ'",
            "head /proc/*/environ",
            "ssh builder 'rg -a needle /proc/$pid/environ'",
            "cat /proc/$(pidof app)/environ",
            "tr '\\0' '\\n' < /proc/self/environ",
            "env | sort",
            "command /usr/bin/printenv -0",
            "env -u TERM # prints the rest",
            "printf '%s' \"$(env)\"",
            "cat <(cat .env)",
            "cat .env",
            "cat .env.example .env.local",
            "head < 'services/app/.env.production.local'",
            "tail .env*",
            "sed -n '1p' .env",
            "awk '{print}' .env",
            "grep '^NAME=' .env",
            "rg -e NAME services/app/.env",
            "rg -g '**/.env.*' NAME .",
            "sed -f.env public.txt",
            "sh -lc 'cat \"services/my app/.env\"'",
            "true && command cat .e\"nv\"",
        ] {
            let result = check(command).unwrap_or_else(|| panic!("allowed: {command}"));
            assert_eq!(result["hookSpecificOutput"]["permissionDecision"], "deny");
            assert!(
                result["hookSpecificOutput"]["permissionDecisionReason"]
                    .as_str()
                    .unwrap()
                    .starts_with(ENV_READ_REASON)
            );
        }

        for command in [
            "git status && cat README.md",
            "cat .env.example .env.sample .env.template",
            "grep -c '^NAME=' services/app/.env",
            "rg '^NAME=' .env.example",
            "rg -F .env README.md",
            "rg --files -g '.env*'",
            "command -v env",
            "env NAME=value bun run dev",
            "env -u NAME node app.js",
            "env -i",
            "printenv PATH",
            "test -f .env",
            "ls -l /proc/412/environ",
            "printf '%s' 'cat .env; env'",
            "echo ok # read-only example; cat .env",
            "cat <<'DOC'\ncat .env\nenv\nDOC",
        ] {
            assert!(check(command).is_none(), "denied: {command}");
        }
    }

    #[test]
    fn codex_hook_dispatches_only_the_observed_command() {
        {
            let policy = recommended_guardrails();
            let cwd = Path::new("/Users/alex/.worktrees/tamagui-v3-beta");
            let denial = codex_hook_denial(
                &codex_payload("git reset --hard", cwd.to_str().unwrap()),
                &policy,
                cwd,
            )
            .expect("a guarded command must be denied");
            let hook = &denial["hookSpecificOutput"];
            assert_eq!(hook["hookEventName"], "PreToolUse");
            assert_eq!(hook["permissionDecision"], "deny");
            assert!(
                hook["permissionDecisionReason"]
                    .as_str()
                    .unwrap()
                    .contains("Git reset can discard working-tree changes"),
                "the rule's own reason must reach the model: {denial}"
            );
            for wrapped in [
                "tm run local git reset --hard",
                "tm r local -- git reset --hard",
                "tm run local -c 'git status && git reset --hard'",
            ] {
                let wrapped_denial =
                    codex_hook_denial(&codex_payload(wrapped, cwd.to_str().unwrap()), &policy, cwd)
                        .unwrap_or_else(|| {
                            panic!("tm run local must not bypass policy: {wrapped}")
                        });
                assert_eq!(
                    wrapped_denial["hookSpecificOutput"]["permissionDecision"],
                    "deny"
                );
            }
        }

        {
            let policy = recommended_guardrails();
            let cwd = Path::new("/Users/alex/team-machine");
            assert!(
                codex_hook_denial(
                    &codex_payload("git status --short", cwd.to_str().unwrap()),
                    &policy,
                    cwd
                )
                .is_none()
            );
            let mut edit = codex_payload("", cwd.to_str().unwrap());
            edit["tool_name"] = "apply_patch".into();
            edit["tool_input"] = serde_json::json!({ "command": "git reset --hard" });
            assert!(codex_hook_denial(&edit, &policy, cwd).is_none());
        }

        {
            let policy = recommended_guardrails();
            let cwd = Path::new("/repo");
            let check = |cmd| codex_hook_denial(&codex_payload(cmd, "/repo"), &policy, cwd);
            for cmd in [
                "tm exec linux-builder-2 --timeout 12m -- bash -lc 'make engine'",
                "tm exec linux-builder-2 -- cargo build",
                "tm run --machine linux-builder-2 --wait -- cargo build",
                "tm r --wait --machine linux-builder-2 --wait-timeout=5m -- make engine",
                "tm run --window heavy -- bun run test",
                "runner --timeout=120s",
                "tm wait --exec 'true' --timeout 13m; runner --timeout=120s",
            ] {
                let result = check(cmd).unwrap_or_else(|| panic!("allowed {cmd}"));
                assert!(
                    result["hookSpecificOutput"]["permissionDecisionReason"]
                        .as_str()
                        .unwrap()
                        .contains("tm wait --exec"),
                    "{result}"
                );
            }
            for cmd in [
                "tm exec linux-builder-2 -- git status --short",
                "tm run --machine linux-builder-2 --wait -- git status --short",
                "tm run -- cargo build",
                "runner --timeout=90s",
                "echo 'tm exec linux-builder-2 --timeout 12m'",
                "env MODE=test tm wait --exec 'tm exec linux-builder-2 --timeout 12m -- cargo build' --timeout 13m",
                "true; tm wait --exec 'x' --timeout 3m",
                "cd /repo && tm wait --board t --digest 20m --timeout 90m",
                "x >/dev/null 2>&1; tm wait --exec 'x' --timeout 90m",
                "tm wait --exec 'x' 2>&1 --timeout 90m",
            ] {
                assert!(check(cmd).is_none(), "refused {cmd}");
            }
        }

        {
            let policy = Policy::from_toml(
                r#"[[rule]]
match = "git stash"
on = ["PreToolUse"]
cwd = "/repos/primary"
shell_aware = true
action = "block"
say = "not in the primary checkout"
"#,
            )
            .unwrap();
            let guarded = Path::new("/repos/primary");
            assert!(
                codex_hook_denial(
                    &codex_payload("git stash list", guarded.to_str().unwrap()),
                    &policy,
                    guarded
                )
                .is_some()
            );
            let free = Path::new("/repos/worktree");
            assert!(
                codex_hook_denial(
                    &codex_payload("git stash list", free.to_str().unwrap()),
                    &policy,
                    free
                )
                .is_none()
            );
        }

        {
            let policy = recommended_guardrails();
            let cwd = Path::new("/Users/alex/team-machine");
            let mut post = codex_payload("git reset --hard", cwd.to_str().unwrap());
            post["hook_event_name"] = "PostToolUse".into();
            assert!(codex_hook_denial(&post, &policy, cwd).is_none());

            let mut unknown = codex_payload("git reset --hard", cwd.to_str().unwrap());
            unknown["hook_event_name"] = "SubagentStart".into();
            assert!(codex_hook_denial(&unknown, &policy, cwd).is_none());

            assert!(codex_hook_denial(&serde_json::json!({}), &policy, cwd).is_none());
            assert!(codex_hook_denial(&serde_json::json!("not an object"), &policy, cwd).is_none());
        }
    }

    #[test]
    fn shell_guardrails_parse_executed_text_and_command_redirections() {
        {
            let policy = recommended_guardrails();
            let check = |command: &str| {
                policy.evaluate(&input(CanonicalEvent::PreToolUse, "Bash", command))
            };
            for command in [
                "tm run --slug worker --prompt 'Use tm wait --exec \"sleep 300\"; never run a long foreground sleep'",
                "tm run --prompt='Mention git reset --hard in the review'",
                "tm run --prompt 'First line\ngit reset --hard is only an example'",
                "tm run --prompt 'eval the deploy, then use tm wait --exec \"sleep 300\"'",
                "tm run --prompt 'literal $(git reset --hard) is an example'",
                "tm send peer --message 'git reset --hard is forbidden'",
                "tm handoff peer -m 'git reset --hard is forbidden'",
                "git commit -m 'Document why git reset --hard is forbidden'",
                "cat <<'EOF'\ngit reset --hard is only documentation\nEOF",
                "claude -p 'Use tm wait --exec \"sleep 300\"; never run a long foreground sleep'",
                "claude -p 'eval the deploy, then use tm wait --exec \"sleep 300\"'",
                "claude --prompt='Mention git reset --hard in the review'",
                "FOO=1 tm run --prompt='Mention git reset --hard in the review'",
                "FOO=1 claude -p 'Mention git reset --hard in the review'",
                "cat > file <<'EOF'\ngit reset --hard is only documentation\neval the code\nEOF",
                "cat > file <<\\EOF\ngit reset --hard is only documentation\nEOF",
            ] {
                assert_eq!(check(command).action, Action::Allow, "{command}");
            }
        }

        {
            let policy =
            Policy::from_toml(r####"[[rule]]
match = '''/(?:^|[\s<=\/'"])\.env(?:\.[A-Za-z0-9_-]+)?(?:$|[\s;|&)>'"`])/'''
unless = '''/\.env\.(?:example|sample|template)\b|--env-file|dotenv\s|\A[ \t]*(?:\/usr\/bin\/)?grep[ \t]+-c[ \t]+(?:\^[A-Za-z_][A-Za-z0-9_]*=[ \t]+)?(?:[A-Za-z0-9_.\/-]*\/)?\.env(?:\.[A-Za-z0-9_-]+)?[ \t]*\z/'''
on = ["PreToolUse"]
shell_aware = true
action = "block"
say = "example guard"
"####).unwrap();
            let eval = |command: &str| {
                policy.evaluate(&PolicyInput {
                    event: CanonicalEvent::PreToolUse,
                    tool: Some("Bash"),
                    command: Some(command),
                    cwd: Some("/repos/worktree"),
                })
            };
            for command in [
                "tar -cf /tmp/archive.tar --exclude=node_modules --exclude=dist --exclude=.tamagui --exclude=.env --exclude=*.env tmp/build-memory",
                "tar --exclude .env -cf /tmp/archive.tar tmp/build-memory",
                "env -u TAR_OPTIONS tar --exclude=.env -cf /tmp/archive.tar tmp/build-memory",
                "tar xCf /tmp/target /tmp/archive.tar --exclude=.env",
                "grep --exclude=.env pattern file.txt",
                "POSIXLY_CORRECT=1 grep --exclude=.env pattern file.txt",
                "POSIXLY_CORRECT=1 grep -e pattern --exclude=.env file.txt",
            ] {
                assert!(!eval(command).is_block(), "{command}");
            }
            for command in [
                "cat .env",
                "tar --exclude=.env -cf /tmp/archive.tar .env.production",
                "tar --exclude=.env -cf /tmp/archive.tar tmp/build-memory; cat .env",
                "tar --exclude=$(cat .env) -cf /tmp/archive.tar tmp/build-memory",
                "tar -cf /tmp/archive.tar -- --exclude=.env",
                "unknown-reader --exclude=.env",
                "tar -cf --exclude=.env tmp/build-memory",
                "tar cf --exclude=.env tmp/build-memory",
                "tar xCf /tmp/target --exclude=private/.env",
                "tar xCf --exclude=private/.env /tmp/archive.tar",
                "tar --file --exclude=.env tmp/build-memory",
                "grep -f --exclude=.env file.txt",
                "grep --file --exclude=.env file.txt",
                "POSIXLY_CORRECT=1 grep fixture public.txt --exclude=private/.env",
                "env POSIXLY_CORRECT=1 grep fixture public.txt --exclude=private/.env",
                "grep fixture public.txt --exclude=private/.env",
            ] {
                assert!(eval(command).is_block(), "{command}");
            }
        }

        {
            let policy = recommended_guardrails();
            let check = |command: &str| {
                policy.evaluate(&input(CanonicalEvent::PreToolUse, "Bash", command))
            };
            for command in [
                "echo -p\ngit reset --hard",
                "echo -p \"$(git reset --hard)\"",
                "printf '%s' --prompt 'safe' ; git reset --hard",
                "tm run --prompt \"$(git reset --hard)\"",
                "tm run --prompt='safe' ; git reset --hard",
                "tm run --prompt='safe' && git reset --hard",
                "tm run --prompt='safe' || git reset --hard",
                "tm run --prompt='safe' | git reset --hard",
                "tm run --prompt='safe' & git reset --hard",
                "(tm run --prompt='safe'); git reset --hard",
                "tm run --prompt='safe' ; (git reset --hard)",
                "tm run --prompt=\"`git reset --hard`\"",
                "tm run --prompt=<(git reset --hard)",
                "tm run --prompt=\"safe\" <<'EOF'\ntext\nEOF\ngit reset --hard",
                "cat <<'EOF'\ntm run --prompt='safe'\nEOF\ngit reset --hard",
                "bash <<'EOF'\ngit reset --hard\nEOF",
                "claude -p \"$(git reset --hard)\"",
                "claude -p 'safe' ; git reset --hard",
                "claude -p 'safe'\ngit reset --hard",
                "cat <<'EOF' | bash\ngit reset --hard\nEOF",
                "cat <<'EOF' | sh\ngit reset --hard\nEOF",
                "cat <<'EOF' | sudo bash\ngit reset --hard\nEOF",
                "cat <<EOF\n$(git reset --hard)\nEOF",
                "cat <<EOF\n`git reset --hard`\nEOF",
                "'sh' -c 'git reset --hard'",
                "'eval' 'git reset --hard'",
                "'git' reset --hard",
                "\"git\" reset --hard",
                "git 'reset' --hard",
                "git \"reset\" --hard",
                "\\git reset --hard",
                "git \\reset --hard",
                "\\rm -rf /",
                "'rm' -rf /",
                "\"rm\" -rf /",
                "rm '-rf' /",
                "tm run --prompt 'safe' ; 'git' reset --hard",
                "tm run --prompt \"safe\" \\\n; git reset --hard",
            ] {
                assert!(check(command).is_block(), "{command}");
            }
        }

        {
            let policy = recommended_guardrails();
            for (command, blocked) in [
                ("ssh host <<'EOF'\ngit reset --hard\nEOF", true),
                ("ssh -T host sh <<'EOF'\ngit reset --hard\nEOF", true),
                ("$(cat <<'EOF'\ngit reset --hard\nEOF\n)", true),
                ("git $'reset' --hard", true),
                ("git re''set --hard", true),
                (
                    "tm run --prompt 'Mention git reset --hard only as text'",
                    false,
                ),
                ("cat <<'EOF'\ngit reset --hard is documentation\nEOF", false),
                (
                    "echo $(cat <<'EOF'\ngit reset --hard is text\nEOF\n)",
                    false,
                ),
            ] {
                let actual = policy
                    .evaluate(&input(CanonicalEvent::PreToolUse, "Bash", command))
                    .is_block();
                assert_eq!(actual, blocked, "{command}");
            }
        }

        {
            for (command, escalates) in [
                ("cat > ledger.txt <<EOF\nps/top/sudo\nEOF\n", false),
                ("cat <<EOF\nsudo is documented here\nEOF", false),
                ("cat <<EOF\nsu root is documented\nEOF", false),
                ("cat <<EOF\nit's a $(nproc) machine\nEOF", false),
                ("cat <<EOF\n\\$(sudo true)\nEOF", false),
                ("cat <<EOF\n$(sudo true)\nEOF", true),
                ("cat <<EOF\n`sudo true`\nEOF", true),
                ("cat <<EOF\n$(echo $(sudo id))\nEOF", true),
                ("cat <<EOF\n$(sudo true\nEOF", true),
                ("cat <<EOF\n$(echo hi; sudo id)\nEOF", true),
                ("cat <<EOF\n$(echo \"$(echo \")\"; sudo id)\")\nEOF", true),
                ("cat <<EOF\n$(echo \"q$(a; sudo b)q\")\nEOF", true),
                ("cat <<EOF\n$(echo \"a; sudo b\")\nEOF", false),
                ("cat <<EOF\n$(echo \"${x:-\")\"}\"; sudo id)\nEOF", true),
                ("bash <<EOF\nsudo true\nEOF", true),
                ("sudo true", true),
            ] {
                assert_eq!(super::command_escalates(command), escalates, "{command}");
            }
        }

        {
            for body in [
                "$(echo \"$(echo \")\"; printf HIDDEN)\")",
                "$(echo ${x%)*} done)",
                "$(echo \"${x:-$(nproc)}\")",
                "$(echo \"${x:-\")\"}\"; printf HIDDEN)",
            ] {
                let chars: Vec<char> = body.chars().collect();
                let spans = super::heredoc_substitution_spans(&chars).expect("fixture scans");
                assert_eq!(spans, vec![(0, chars.len())], "{body}");
            }
        }

        {
            let policy = recommended_guardrails();
            for (command, blocked) in [
                (
                    "cat <<EOF\ngit reset --hard is only documentation\nEOF",
                    false,
                ),
                (
                    "cat <<EOF\ngit reset --hard is only documentation\n$(echo built)\nEOF",
                    false,
                ),
                ("cat <<EOF\n$(git reset --hard)\nEOF", true),
                ("cat <<EOF\n`git reset --hard`\nEOF", true),
            ] {
                let actual = policy
                    .evaluate(&input(CanonicalEvent::PreToolUse, "Bash", command))
                    .is_block();
                assert_eq!(actual, blocked, "{command}");
            }
        }

        {
            let policy = recommended_guardrails();
            for command in [
                "ssh -n primary-64 'pkill -f \"^bash -s$\" -u n8 -n'",
                "bash -c 'pkill -f x'",
                "bash --login -c 'pkill -f x'",
                "bash --rcfile /tmp/rc -c 'git checkout .'",
                "ssh h \"git checkout .\"",
                "ssh a 'ssh b \"pkill -f x\"'",
                "env FOO=bar bash -lc 'git reset --hard'",
                "xargs sh -c 'git checkout .'",
                "sudo sh -c 'pkill -f x'",
                "sudo -u n8 ssh -o BatchMode=yes h 'pkill -f x'",
                "sudo git checkout .",
                "ssh h 'rm -rf /tmp/outside'",
                "eval -- 'pkill -f x'",
            ] {
                assert!(
                    policy
                        .evaluate(&input(CanonicalEvent::PreToolUse, "Bash", command))
                        .is_block(),
                    "expected block: {command}"
                );
            }
            for command in [
                "ssh h 'kill 1234'",
                "ssh h 'ps -eo pid,args'",
                "grep -n \"pkill -f\" file",
                "git commit -m \"mention pkill -f\"",
                "echo 'bash -c'",
                "xargs echo 'pkill -f'",
                "bash -c 'git commit -m \"pkill -f\"'",
                "ssh h 'echo \"pkill -f\"'",
            ] {
                assert_eq!(
                    policy
                        .evaluate(&input(CanonicalEvent::PreToolUse, "Bash", command))
                        .action,
                    Action::Allow,
                    "expected allow: {command}"
                );
            }
        }

        {
            let policy = Policy::from_toml(
                r#"
[[rule]]
match = '''/(?s)(?:^|[\n;&|`("']|\$\()\s*(?:while|until|for)\b.{0,400}?\bsleep\s/'''
on = ["PreToolUse"]
shell_aware = true
detached_ok = true
action = "block"
say = "polling loops are guarded"

[[rule]]
match = '''/(?:^|[\n;&|`("']|\$\()\s*sleep\s+(?:[3-9]\d|[1-9]\d{2,}|\d+[mh])\b/'''
on = ["PreToolUse"]
shell_aware = true
action = "block"
say = "long sleeps are guarded"
"#,
            )
            .unwrap();
            let verdict = |command: &str| {
                policy
                    .evaluate(&input(CanonicalEvent::PreToolUse, "Bash", command))
                    .is_block()
            };
            for command in [
                "sh -c 'until grep -q done log; do sleep 10; done'",
                "ssh host 'until grep -q done log; do sleep 10; done'",
                "tm exec host -- 'until grep -q done log; do sleep 10; done'",
                "tm exec host -- sh -c 'until grep -q done log; do sleep 10; done'",
                "env -- tm exec host -- sh -c 'until grep -q done log; do sleep 10; done'",
                "tm exec --timeout 30m host -- bash -lc 'while [ ! -f done ]; do sleep 20; done'",
                "tm exec -- sleep 300",
            ] {
                assert!(verdict(command), "expected block: {command}");
            }
            for command in [
                "tm exec host -- sh -c 'cargo test'",
                "tm exec host -- echo 'until x; do sleep 10; done'",
                "tm wait --exec 'until grep -q done log; do sleep 10; done' --timeout 30m",
            ] {
                assert!(!verdict(command), "expected allow: {command}");
            }
        }

        {
            let policy = guardrails();
            for command in [
                "git reset --hard",
                "tm wait --exec 'git reset --hard' --timeout 45m",
                "tm wait --exec='git reset --hard'",
                "tm wait --exec='git reset --hard' --",
                "tm wait --label='--help' --exec 'git reset --hard'",
                "tm wait --label 'offline probe' --timeout=45m --session fixture --json --full --exec 'git reset --hard'",
                "env MODE=offline /tmp/tm wait --exec='git reset --hard'",
                "command tm wait --exec 'git reset --hard'",
                "exec tm wait --exec 'git reset --hard'",
                "nice -n 5 tm wait --exec 'git reset --hard'",
                "timeout 10 tm wait --exec 'git reset --hard'",
                "bash -c \"tm wait --exec 'git reset --hard'\"",
                "ssh host \"tm wait --exec 'git reset --hard'\"",
                "tm wait --exec \"bash -c 'git reset --hard'\"",
                "tm wait --exec \"tm wait --exec 'pkill -f x'\"",
            ] {
                assert!(
                    policy
                        .evaluate(&input(CanonicalEvent::PreToolUse, "Bash", command))
                        .is_block(),
                    "expected block: {command}"
                );
            }
            for command in [
                "tm wait --exec 'printf safe' --label 'git reset --hard'",
                "tm wait --label='--exec=git reset --hard' --exec 'printf safe'",
                "tm wait --exec \"echo 'git reset --hard'\"",
                "tm wait --exec \"tm run --prompt 'git reset --hard'\"",
                "tm wait --help --exec 'git reset --hard'",
                "tm wait --exec='git reset --hard' -h",
                "tm help wait --exec 'git reset --hard'",
                "tm --help wait --exec 'git reset --hard'",
                "tm wait -- --exec='git reset --hard'",
                "tm wait --list",
                "tm wait fixture --full",
                "tm run --prompt \"tm wait --exec 'git reset --hard'\"",
                "tm send peer \"tm wait --exec 'git reset --hard'\"",
                "tm task update fixture --append \"tm wait --exec 'git reset --hard'\"",
                "echo \"tm wait --exec 'git reset --hard'\"",
                "command -v tm wait --exec 'git reset --hard'",
            ] {
                assert_eq!(
                    policy
                        .evaluate(&input(CanonicalEvent::PreToolUse, "Bash", command))
                        .action,
                    Action::Allow,
                    "expected allow: {command}"
                );
            }
        }

        {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join("build")).unwrap();
            let cwd = dir.path().to_str().unwrap();
            let policy = recommended_guardrails();
            let check = |command: &str| {
                policy.evaluate(&PolicyInput {
                    event: CanonicalEvent::PreToolUse,
                    tool: Some("Bash"),
                    command: Some(command),
                    cwd: Some(cwd),
                })
            };
            assert_eq!(check("rm -rf build").action, Action::Allow);
            assert!(check("ssh h 'rm -rf build'").is_block());
            assert_eq!(check("tm wait --exec 'rm -rf build'").action, Action::Allow);
            assert!(check("ssh h \"tm wait --exec 'rm -rf build'\"").is_block());
            assert!(check("tm wait --exec \"ssh h 'rm -rf build'\"").is_block());
            assert_eq!(
                check("ssh -o ProxyCommand='rm -rf build' h 'echo ready'").action,
                Action::Allow
            );
            assert!(check("ssh -o ProxyCommand='echo ready' h 'rm -rf build'").is_block());
            assert!(
                check("ssh outer \"ssh -o ProxyCommand='rm -rf build' inner 'echo ready'\"")
                    .is_block()
            );
            assert_eq!(
                check("ssh h 'cd /home/ubuntu/builders && rm -rf s1-hydrate'").action,
                Action::Allow
            );
            assert!(check("ssh h 'cd /home/ubuntu && rm -rf builders'").is_block());
            assert!(check("ssh h 'cd /home/ubuntu/builders && rm -rf s1/x'").is_block());
            assert!(check("ssh h 'cd /home/ubuntu/builders && rm -rf *'").is_block());
            assert!(check("ssh h 'cd /home/ubuntu/builders; rm -rf s1'").is_block());
            assert!(check("ssh h 'cd /home/ubuntu/builders && pushd / && rm -rf etc'").is_block());
            assert!(check("ssh h 'cd /home/ubuntu/builders && env -C/ rm -rf etc'").is_block());
            assert!(
                check("ssh h 'cd /home/ubuntu/builders && env --chdir=/ rm -rf etc'").is_block()
            );

            let remote_scratch = "/home/ubuntu/builders/.scratch/telegram-build-speed-b81591";
            for command in [
                format!(
                    "TM_REMOTE_SHELL=off tm exec linux-builder-2 --cwd {remote_scratch} --timeout 90s -- rm -rf copy strict-pcm"
                ),
                format!("tm exec --cwd={remote_scratch} linux-builder-2 -- rm -rf ./copy"),
                format!(
                    "tm exec linux-builder-2 --cwd {remote_scratch} -- rm -rf {remote_scratch}/copy"
                ),
                format!("tm exec linux-builder-2 --cwd {remote_scratch} -- bash -c 'rm -rf copy'"),
                format!(
                    "tm wait --exec 'tm exec linux-builder-2 --cwd {remote_scratch} -- rm -rf copy' --timeout 2m"
                ),
            ] {
                assert_eq!(check(&command).action, Action::Allow, "{command}");
            }
            for command in [
                format!(
                    "tm exec linux-builder-2 --cwd {remote_scratch} -- rm -rf scan53-baseline/tree-upper"
                ),
                format!("tm exec linux-builder-2 --cwd {remote_scratch} -- rm -rf .."),
                format!("tm exec linux-builder-2 --cwd {remote_scratch} -- rm -rf ."),
                format!("tm exec linux-builder-2 --cwd {remote_scratch} -- rm -rf *"),
                format!(
                    "tm exec linux-builder-2 --cwd {remote_scratch} -- rm -rf {remote_scratch}"
                ),
                format!("tm exec linux-builder-2 --cwd {remote_scratch} -- sudo rm -rf copy"),
                "tm exec linux-builder-2 --cwd /tmp -- rm -rf x".to_string(),
                "tm exec linux-builder-2 --cwd /home/ubuntu -- rm -rf builders".to_string(),
                "tm exec linux-builder-2 --cwd relative/dir -- rm -rf copy".to_string(),
                "tm exec --local --cwd /Users/alex/example-app -- rm -rf src".to_string(),
            ] {
                assert!(check(&command).is_block(), "expected block: {command}");
            }
        }

        {
            let temp = tempfile::tempdir().unwrap();
            let primary = temp.path().join("primary");
            let scratch = temp.path().join("scratch");
            std::fs::create_dir(&primary).unwrap();
            std::fs::create_dir(&scratch).unwrap();
            let policy = Policy::from_toml(
                r#"[[rule]]
match = "cargo build --release"
cwd = "primary"
on = ["PreToolUse"]
shell_aware = true
allow_cd_outside_cwd = true
action = "block"
"#,
            )
            .unwrap();
            let scratch = scratch.to_str().unwrap();
            let primary_path = primary.to_str().unwrap();
            for (command, blocked) in [
                ("cargo build --release -q".to_string(), true),
                (format!("cd {scratch} && cargo build --release -q"), false),
                (format!("cd {scratch} || cargo build --release -q"), true),
                (
                    format!("cd {scratch} && sh -c 'cargo build --release -q'"),
                    true,
                ),
                (
                    format!("cd {scratch} && cargo build --release -q; cargo build --release"),
                    true,
                ),
                (
                    format!("cd {primary_path} && cargo build --release -q"),
                    true,
                ),
            ] {
                let verdict = policy.evaluate(&PolicyInput {
                    event: CanonicalEvent::PreToolUse,
                    tool: Some("Bash"),
                    command: Some(&command),
                    cwd: Some(primary_path),
                });
                assert_eq!(verdict.is_block(), blocked, "{command}");
            }
        }

        {
            let p = guardrails();
            for cmd in [
                "git reset --hard HEAD~1",
                "cd repo && git reset --hard origin/main",
                "git -C /repo reset --hard",
                "rm -rf /tmp/x",
                "rm -fr build",
                "/bin/rm -r -f /Users/x/Library/Caches/y",
                "find . -name x | xargs rm -rf",
                "git push origin main --force",
                "git push -f",
                "find /Users/alex -path '*/test-results/*channel-unseen*' -o -path '*/playwright-report/*channel-unseen*'",
                "fd trace.zip /Users/alex",
                "rg -n channel-unseen /Users/alex",
                "find / -name bot-private-fixtures.md",
                "find /Users -name x",
                "find $HOME -name x",
                "du -sh ~",
                "rg foo /home/someone/",
                "fd x /System/Volumes/Data",
                "grep -R channel-unseen /Users/alex/",
                "pkill -f node",
                "git checkout .",
                "git restore --staged .",
                "git clean -fd",
                "git reset",
                "git reset --soft HEAD~1",
                "git reset --hard",
                "git reset HEAD -- wip.txt",
                "git reset -- file.txt",
                "git reset 2>/dev/null",
                "sudo git reset --hard",
                "git status; git reset --hard",
                "sh -c 'git reset --hard'",
                "git reset --hard && git status",
            ] {
                let v = p.evaluate(&input(CanonicalEvent::PreToolUse, "Bash", cmd));
                assert!(v.is_block(), "expected block for `{cmd}`, got {v:?}");
                assert!(
                    v.reason.is_some(),
                    "block should carry a reason for `{cmd}`"
                );
            }
        }

        {
            let p = guardrails();
            for cmd in [
                "git status",
                "ls -la",
                "git push origin main",
                "git push origin feat/thing",
                "cargo test",
                "rm file.txt",
                "gh run view 123 --log-failed",
                "find . -path '*test-results*channel-unseen*' -print",
                "find /Users/alex/chat -path '*test-results*channel-unseen*' -print",
                "rg -n channel-unseen /Users/alex/chat",
                "grep -R channel-unseen /Users/alex/chat",
                "find . -name x ",
                "du -sh ~/team-machine/target",
                "find /tmp -name x",
                "rg foo src/ /Users/alex/example-app/apps",
                "grep -r x ./",
                "git stash list",
                "git stash list --format=%gd",
                "git stash list | head -3",
                "git -C /repo stash list",
                "git stash show",
                "git stash show -p stash@{0}",
                "git help stash",
            ] {
                let v = p.evaluate(&input(CanonicalEvent::PreToolUse, "Bash", cmd));
                assert_eq!(v.action, Action::Allow, "expected allow for `{cmd}`");
            }
        }

        {
            let p = guardrails();
            let v = p.evaluate(&input(
                CanonicalEvent::PostToolUse,
                "Bash",
                "git reset --hard",
            ));
            assert_eq!(v.action, Action::Allow);
        }

        {
            let toml = r#"
[[rule]]
match = "secret"
action = "block"
say = "no secrets"

[[rule]]
match = "/curl\\s+https?:/"
on = ["PreToolUse"]
tools = ["Bash"]
action = "warn"
"#;
            let p = Policy::from_toml(toml).unwrap();
            assert!(
                p.evaluate(&input(CanonicalEvent::PreToolUse, "Bash", "echo secret"))
                    .is_block()
            );
            assert_eq!(
                p.evaluate(&input(CanonicalEvent::PreToolUse, "Bash", "curl https://x"))
                    .action,
                Action::Warn
            );
            assert_eq!(
                p.evaluate(&input(CanonicalEvent::PreToolUse, "Bash", "curl ftp://x"))
                    .action,
                Action::Allow
            );
        }

        {
            let toml = r#"
[[rule]]
match = "deploy"
action = "warn"

[[rule]]
match = "deploy"
action = "block"
say = "no prod deploys from an agent"
"#;
            let p = Policy::from_toml(toml).unwrap();
            let v = p.evaluate(&input(CanonicalEvent::PreToolUse, "Bash", "deploy prod"));
            assert!(v.is_block());
            assert_eq!(v.reason.as_deref(), Some("no prod deploys from an agent"));
        }

        {
            let policy = repository_guardrails();
            let cwd = Path::new("/tmp/disk-policy-control");
            for command in [
                "du -sh /",
                "/usr/bin/du -sk /tmp",
                "nice -n 20 du -sh /",
                "taskpolicy -b /usr/bin/nice -n 20 /usr/bin/du /tmp",
                "env X=1 command /usr/bin/du /",
                "X=1 du /",
                "echo ok; du /",
                "sh -c 'du /'",
                "echo $(/usr/bin/du /tmp)",
                "find /tmp -exec /usr/bin/du {} +",
                "printf /tmp | xargs du -sh",
            ] {
                let payload = codex_payload(command, cwd.to_str().unwrap());
                assert!(
                    codex_hook_denial(&payload, &policy, cwd).is_some(),
                    "must deny: {command}"
                );
            }
            for command in [
                "echo 'du -sh /'",
                "git commit -m 'replace du scans'",
                "tm machine disk report --json",
                "df -h",
                "printf '%s' duplex",
            ] {
                let payload = codex_payload(command, cwd.to_str().unwrap());
                assert!(
                    codex_hook_denial(&payload, &policy, cwd).is_none(),
                    "must permit: {command}"
                );
            }
        }

        {
            let policy = Policy::empty();
            let eval = |cmd: &str| {
                evaluate_hook_with_caller(
                    &policy,
                    "PreToolUse",
                    Some("Bash"),
                    cmd,
                    Path::new("/tmp"),
                    None,
                )
            };

            for (cmd, expected_var) in [
                ("git push origin \"$sha:refs/heads/main\"", "${sha}:"),
                ("git push origin $sha:refs/heads/main", "${sha}:"),
                ("echo $x:l", "${x}:"),
                ("echo $x:r", "${x}:"),
                ("git show $commit:README.md", "${commit}:"),
            ] {
                let v = eval(cmd);
                assert!(v.is_block(), "expected block for `{cmd}`");
                let reason = v.reason.unwrap_or_default();
                assert!(
                    reason.contains(expected_var),
                    "expected `{expected_var}` in reason for `{cmd}`, got `{reason}`"
                );
            }

            for safe in [
                "git push origin \"${sha}:refs/heads/main\"",
                "git push origin ${sha}:refs/heads/main",
                "curl https://example.com/api",
                "curl https://$host:8080/api",
                "curl $proto://example.com/path",
                "curl https://$user:$pass@example.com",
                "export PATH=$PATH:/usr/local/bin",
                "bun -e 'const x = \"$sha:refs/heads/main\"'",
                "echo \\$sha:refs/heads/main",
                "cat <<'EOF'\n$sha:refs/heads/main\nEOF",
                "git log --format='%H:%s'",
            ] {
                let v = eval(safe);
                assert!(
                    !v.is_block(),
                    "unexpected block for `{safe}`: {:?}",
                    v.reason
                );
            }
        }
    }

    #[test]
    fn recursive_delete_guard_requires_a_proven_local_target() {
        {
            let policy = Policy::from_toml(&format!(
            "{}\n[privilege]\nenabled = false\n[[privilege.allowed_models]]\nmodel_regex = \"(?i)opus\"\neffort_regex = \"(?i)^(medium|high)$\"\n",
            r####"[[rule]]
match = '''/(?:^|[\n;&|`("']|\$\()\s*(?:(?:sudo|doas|command|nohup|nice|timeout|exec)\s+|env(?:\s+\S+=\S+|\s+-[a-zA-Z0-9]+)*\s+)*(?:(?:\S*/)?rm\s+(?:--[a-zA-Z0-9_-]+\s+|-[a-zA-Z0-9]+\s+)*-[a-zA-Z0-9]*[rR][a-zA-Z0-9]*\b|(?:\S*/)?rm\s+(?:--[a-zA-Z0-9_-]+\s+|-[a-zA-Z0-9]+\s+)*--recursive\b|(?:\S*/)?find\b[^\n;|&`]*?\s-(?:delete|(?:exec|execdir|ok|okdir)\s+(?:\S*/)?rm\b)|(?:\S*/)?xargs\b[^\n;|&`]*?\s(?:\S*/)?rm\b)/'''
on = ["PreToolUse"]
shell_aware = true
allow_inside_cwd = true
allow_named_rm_for_large_model = true
action = "block"
say = "example guard"

[[rule]]
match = '''/(?m)(?:^|[\n;&|`("']|\$\()\s*(?:(?:sudo|command)\s+|env\s+\S+\s+)*(?:\S*\/)?(?:find|fd|rg|grep|egrep|fgrep|du)\b[^\n;&|]*(?:^|\s)(?:(?:\/(?:Users|home)(?:\/[^\s\/;&|]+)?|\/System\/Volumes\/Data|~|\$HOME|\$\{HOME\})\/?|\/)(?:\s|$)/'''
unless_large_model = true
on = ["PreToolUse"]
shell_aware = true
action = "block"
say = "example guard"

[[rule]]
match = '''/(?:^|[\s=:(<>])(?:~|\$HOME|\$\{HOME\}|\/Users\/[^\/\s]+)\/(?:Desktop|Documents|Downloads|Library\/(?:Mobile\\? Documents|Mail|Messages|Safari|Calendars))(?:\/|\s|$|[;&|)])/'''
unless_large_model = true
on = ["PreToolUse"]
shell_aware = true
action = "block"
say = "example guard"

[[rule]]
match = '''/(?:^|[\n;&|`]|\$\()\s*(?:(?:\S*/)?(?:sudo|doas|command|nohup|exec|nice|timeout|taskpolicy|env)\s+(?:[^\n;&|`]*?\s+)?|[A-Za-z_][A-Za-z0-9_]*=\S+\s+)*(?:\S*/)?du(?:\s|$)|(?:^|[\n;&|`]|\$\()\s*(?:\S*/)?(?:find|xargs)\b[^\n;|&`]*?\s(?:\S*/)?du(?:\s|$)/'''
unless_large_model = true
on = ["PreToolUse"]
shell_aware = true
action = "block"
say = "example guard"
"####
        ))
        .unwrap();
            let caller = |model: &str, effort: &str| PrivilegeCaller {
                session: "s-large-test".into(),
                permissions: None,
                model: Some(model.into()),
                effort: Some(effort.into()),
                runner: None,
                origin: None,
            };
            let large = caller("claude-opus-5-5", "medium");
            let small = caller("claude-sonnet-5-5", "high");
            let low_effort = caller("claude-opus-5-5", "low");
            let eval = |command: &str, cwd: &str, caller: Option<&PrivilegeCaller>| {
                policy.evaluate_for(
                    &PolicyInput {
                        event: CanonicalEvent::PreToolUse,
                        tool: Some("Bash"),
                        command: Some(command),
                        cwd: Some(cwd),
                    },
                    caller,
                )
            };

            for command in [
                "du -sh /Users/Shared/qa",
                "find ~/Library/Caches /Users/Shared -size +1G",
                "ls ~/Downloads",
            ] {
                assert!(
                    !eval(command, "/repos/worktree", Some(&large)).is_block(),
                    "{command}"
                );
                for denied in [Some(&small), Some(&low_effort), None] {
                    assert!(
                        eval(command, "/repos/worktree", denied).is_block(),
                        "{command}"
                    );
                }
            }

            let fixtures = tempfile::tempdir().unwrap();
            let root = fixtures.path().canonicalize().unwrap();
            for name in ["a", "b"] {
                std::fs::create_dir(root.join(name)).unwrap();
            }
            let root = root.to_str().unwrap();
            let named = format!("rm -rf {root}/a {root}/b");
            let parent_cd = format!("cd {root} && rm -rf a b");
            for command in [&named, &parent_cd] {
                assert!(
                    !eval(command, "/repos/worktree", Some(&large)).is_block(),
                    "{command}"
                );
                for denied in [Some(&small), Some(&low_effort), None] {
                    assert!(
                        eval(command, "/repos/worktree", denied).is_block(),
                        "{command}"
                    );
                }
            }

            let home = tm_machine::paths::login_home_dir().unwrap();
            let home = home.to_str().unwrap();
            for command in [
                "rm -rf /".to_string(),
                "rm -rf /Users".to_string(),
                "rm -rf /tmp".to_string(),
                "rm -rf /usr".to_string(),
                format!("rm -rf {home}"),
                format!("rm -rf {root}/a/.."),
                format!("rm -rf {root}/*"),
                format!("sudo rm -rf {root}/a"),
                format!("find {root} -delete"),
                format!("cd {root} && find . -delete"),
                format!("cd {root}/a && rm -rf {root}"),
            ] {
                assert!(
                    eval(&command, &format!("{root}/a"), Some(&large)).is_block(),
                    "{command}"
                );
            }

            let remote_scratch = "/home/ubuntu/builders/.scratch/telegram-build-speed-b81591";
            for command in [
                format!(
                    "TM_REMOTE_SHELL=off tm exec linux-builder-2 --timeout 2m -- bash -c 'cd {remote_scratch} && rm -rf copy scan53-baseline/tree-upper'"
                ),
                format!(
                    "tm exec linux-builder-2 --cwd {remote_scratch} -- rm -rf scan53-baseline/tree-upper"
                ),
                format!(
                    "tm exec linux-builder-2 -- rm -rf {remote_scratch}/scan53-baseline/tree-upper"
                ),
                format!(
                    "tm run --machine linux-builder-2 --wait --cwd {remote_scratch} -- rm -rf scan53-baseline/tree-upper"
                ),
            ] {
                assert!(
                    !eval(&command, "/repos/worktree", Some(&large)).is_block(),
                    "expected allow for large model: {command}"
                );
                assert!(
                    eval(&command, "/repos/worktree", Some(&small)).is_block(),
                    "expected block for small model: {command}"
                );
            }
            for command in [
                format!(
                    "tm exec linux-builder-2 --cwd {remote_scratch} -- rm -rf /home/ubuntu/builders/.scratch"
                ),
                "tm exec linux-builder-2 -- rm -rf /home/ubuntu".to_string(),
                "tm exec linux-builder-2 -- rm -rf /tmp".to_string(),
                "tm run --machine linux-builder-2 --wait -- rm -rf /home/ubuntu".to_string(),
            ] {
                assert!(
                    eval(&command, "/repos/worktree", Some(&large)).is_block(),
                    "expected block even for large model: {command}"
                );
            }
        }

        {
            let policy = Policy::from_toml(
                r#"
[[rule]]
match = '''/(?:^|[\n;&|`(]|\$\()\s*rm\s+-rf\b/'''
on = ["PreToolUse"]
shell_aware = true
allow_inside_cwd = true
protected_roots = ["/tmp", "/private/tmp"]
scratch_roots = ["~/.scratch", "/tmp"]
action = "block"
say = "recursive deletion is guarded"
"#,
            )
            .unwrap();
            let blocked = |command: &str| {
                policy
                    .evaluate(&PolicyInput {
                        event: CanonicalEvent::PreToolUse,
                        tool: Some("Bash"),
                        command: Some(command),
                        cwd: Some("/Users/alex/example-app"),
                    })
                    .is_block()
            };
            for command in [
                "rm -rf ~/.scratch/sweep-2026-11-09/tf",
                "rm -rf /tmp/probe-123 /tmp/probe-456",
            ] {
                assert!(!blocked(command), "expected allow: {command}");
            }
            for command in [
                "rm -rf ~/.scratch",
                "rm -rf /tmp",
                "rm -rf ~/.scratch/../example-app",
                "rm -rf ~/.scratch/x ~/Desktop",
                "rm -rf /tmp/$X",
                "sudo rm -rf /tmp/x",
            ] {
                assert!(blocked(command), "expected block: {command}");
            }
        }

        {
            let p = guardrails();
            let eval = |cwd: &str, command: &str| {
                p.evaluate(&PolicyInput {
                    event: CanonicalEvent::PreToolUse,
                    tool: Some("Bash"),
                    command: Some(command),
                    cwd: Some(cwd),
                })
            };

            let repo = "/Users/alex/.worktrees/soot-tabbar-fable";
            let allowed = [
                "rm -rf artifacts/tab-climb/ref-i27-base-light4",
                "rm -rf build dist",
                "rm -fr build",
                "rm -r -f build",
                "rm -f -r build",
                "rm -rf ./build",
                "rm -rf artifacts/../build",
                "rm -rf \"build\"",
                "rm -rf build 2>/dev/null",
                "rm -rf build && rm -rf dist",
                "rm -rf build; rm -rf dist",
                "command rm -rf build",
                "env FOO=bar rm -rf build",
                "nice -n 10 rm -rf build",
                "timeout 30 rm -rf build",
                "cd artifacts && rm -rf tab-climb/ref-i27-base-light4",
                "bash -c 'cd artifacts && rm -rf build'",
                "sh -c 'rm -rf build'",
                "eval rm -rf build",
                "find . -name x | xargs rm -rf",
                "find . -name x -delete",
                "find . -name '*.o' -delete",
                "find ./build -delete",
            ];
            for command in allowed {
                assert_eq!(
                    eval(repo, command).action,
                    Action::Allow,
                    "expected allow for `{command}`"
                );
            }

            assert_eq!(
                eval("/abs/path/inside", "rm -rf /abs/path/inside/cwd").action,
                Action::Allow
            );
            let tmp = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(tmp.path().join("sub")).unwrap();
            let tmp_cwd = tmp.path().to_str().unwrap();
            assert_eq!(eval(tmp_cwd, "rm -rf sub").action, Action::Allow);
            assert_eq!(eval(tmp_cwd, "rm -rf './sub'").action, Action::Allow);

            let home = tm_machine::paths::login_home_dir().unwrap();
            let home = home.to_string_lossy().to_string();
            let session = format!("{home}/team-machine");
            let parent = format!("{home}/.cache/one/sdk-bindings");
            assert_eq!(
                eval(&session, &format!("cd {parent} && rm -rf 27.1-example")).action,
                Action::Allow
            );
            assert!(eval(&session, &format!("cd {parent} && rm -rf 27.1-*")).is_block());
            assert!(eval(&session, &format!("cd {parent} && rm -rf one/nested")).is_block());
            assert!(eval(&session, &format!("(cd {parent} && rm -rf 27.1-example)")).is_block());
            assert!(eval(&session, &format!("cd {home} && rm -rf .cache")).is_block());
            let blocked = [
                (repo, "rm -rf ~/"),
                (repo, "rm -rf ~"),
                (repo, "rm -rf /"),
                (repo, "rm -rf .."),
                (repo, "rm -rf ../x"),
                (repo, "rm -rf ."),
                (repo, "rm -rf ./"),
                (repo, "rm -rf $FOO"),
                (repo, "rm -rf ${FOO}"),
                (repo, "rm -rf *"),
                (repo, "rm -rf build/*"),
                (repo, "rm -rf $(cat targets)"),
                (repo, "rm -rf"),
                (repo, "sudo rm -rf build"),
                (repo, "rm -rf build && sudo rm -rf dist"),
                (repo, "rm -rf build && rm -rf /"),
                (repo, "rm -rf build /tmp"),
                (repo, "rm -rf build /tmp/x"),
                (repo, "rm -rf build /private/tmp"),
                (repo, "rm -rf /tmp/my-scratch"),
                (repo, "rm -rf /private/tmp/my-scratch"),
                (repo, "cd /tmp && rm -rf x"),
                (repo, "cd /tmp && rm -rf my-scratch"),
                (repo, "cd /tmp/my-scratch && rm -rf inner"),
                (
                    repo,
                    "cd /Users/alex/.cache/one/sdk-bindings && rm -rf 27.1-*",
                ),
                (
                    repo,
                    "cd /Users/alex/.cache/one/sdk-bindings && rm -rf one/nested",
                ),
                (
                    repo,
                    "(cd /Users/alex/.cache/one/sdk-bindings && rm -rf 27.1-example)",
                ),
                (repo, "cd /Users/alex && rm -rf .cache"),
                (repo, "find /tmp/my-scratch -delete"),
                (repo, "rm -rf /private/tmp/claude-501"),
                (repo, "find /Users/alex -delete"),
                (repo, "find .. -delete"),
                (repo, "find / -name x -delete"),
                (repo, "rm -rf build && rm -rf ../sibling"),
                (repo, "cat manifest | xargs -0 rm -rf"),
                (repo, "find / -name x | xargs rm -rf"),
                (repo, "find $TMP_VAR/x -delete"),
                (repo, "sh -c 'rm -rf /'"),
                (repo, "cd /tmp && rm -rf ."),
                (repo, "cd /tmp && rm -rf /tmp"),
                (repo, "cd /tmp && rm -rf /"),
                (repo, "cd .. && rm -rf x"),
                (repo, "cd ~ && rm -rf x"),
                (repo, "rm -rf artifacts/tab-climb/../../../etc"),
                ("/abs/path/inside", "rm -rf /abs/path/outside"),
                ("/abs/path/inside", "rm -rf /abs/path/inside"),
                ("/abs/path/inside", "rm -rf /"),
                ("/", "rm -rf build"),
                ("/Users", "rm -rf n8/thing"),
                (home.as_str(), "rm -rf anything"),
                (tmp_cwd, "rm -rf sub/../../y"),
            ];
            for (cwd, command) in blocked {
                assert!(
                    eval(cwd, command).is_block(),
                    "expected block for `{command}` in {cwd}"
                );
            }

            assert!(
                p.evaluate(&PolicyInput {
                    event: CanonicalEvent::PreToolUse,
                    tool: Some("Bash"),
                    command: Some("rm -rf build"),
                    cwd: None,
                })
                .is_block()
            );
        }

        {
            let root = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(outside.path(), root.path().join("link")).unwrap();
            std::fs::create_dir_all(root.path().join("real/sub")).unwrap();
            let cwd = root.path().to_str().unwrap();

            assert!(rm_targets_confined("rm -rf real", Some(cwd)));
            assert!(!rm_targets_confined("rm -rf link", Some(cwd)));
            assert!(!rm_targets_confined("rm -rf link/sub", Some(cwd)));

            assert!(!rm_targets_confined("rm -rf real", None));
            assert!(rm_targets_confined("O=real; rm -rf $O/sub", Some(cwd)));
            assert!(rm_targets_confined("O=real && rm -rf ${O}/sub", Some(cwd)));
            assert!(!rm_targets_confined("O=/tmp; rm -rf $O/sub", Some(cwd)));
            assert!(!rm_targets_confined("O=real; rm -rf $P/sub", Some(cwd)));
            assert!(!rm_targets_confined("O=real rm -rf $O/sub", Some(cwd)));
            assert!(!rm_targets_confined("O=real | rm -rf $O/sub", Some(cwd)));
            assert!(!rm_targets_confined("O=$(pwd); rm -rf $O/sub", Some(cwd)));
            assert!(!rm_targets_confined("rm -rf real", Some("relative/dir")));
        }

        {
            let p = guardrails();
            let eval = |cwd: &str, command: &str| {
                p.evaluate(&PolicyInput {
                    event: CanonicalEvent::PreToolUse,
                    tool: Some("Bash"),
                    command: Some(command),
                    cwd: Some(cwd),
                })
            };

            let cwd = "/Users/alex/.worktrees/soot-tabbar-fable";

            struct CaseRow<'a> {
                case_id: &'static str,
                description: &'static str,
                command: &'a str,
                cwd: &'a str,
                expected: Action,
            }

            let table = [
                CaseRow {
                    case_id: "case1_ssh_rm_var",
                    description: "remote ssh rm -rf with unresolvable variable is refused",
                    command: "ssh host 'rm -rf $TMP_VAR/x'",
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case1_ssh_find_delete_var",
                    description: "remote ssh find -delete with unresolvable variable is refused",
                    command: "ssh host 'find $TMP_VAR/x -delete'",
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case1_local_find_delete_var",
                    description: "local find -delete with unresolvable variable is refused",
                    command: "find $TMP_VAR/x -delete",
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case1_local_rm_var",
                    description: "local rm -rf with unresolvable variable is refused",
                    command: "rm -rf $TMP_VAR/x",
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case1_local_find_delete_allowed",
                    description: "local find -delete inside cwd is allowed",
                    command: "find ./build -delete",
                    cwd,
                    expected: Action::Allow,
                },
                CaseRow {
                    case_id: "case1_local_rm_allowed",
                    description: "local rm -rf inside cwd is allowed",
                    command: "rm -rf build",
                    cwd,
                    expected: Action::Allow,
                },
                CaseRow {
                    case_id: "case2_manifest_xargs_rm",
                    description: "manifest piped into xargs rm fails closed because arguments are unseen",
                    command: "cat manifest | xargs -0 rm -rf",
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case2_xargs_rm_standalone",
                    description: "standalone xargs rm without confined pipeline fails closed",
                    command: "xargs rm -rf",
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case2_find_outside_xargs_rm",
                    description: "find searching outside cwd piped into xargs rm fails closed",
                    command: "find / -name x | xargs rm -rf",
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case2_find_cwd_xargs_rm",
                    description: "find searching cwd piped into xargs rm passes",
                    command: "find . -name '*.o' | xargs rm -rf",
                    cwd,
                    expected: Action::Allow,
                },
                CaseRow {
                    case_id: "case2_find_cwd_xargs_rm_null",
                    description: "find searching cwd with -print0 piped into xargs -0 rm passes",
                    command: "find ./build -name '*.tmp' -print0 | xargs -0 rm -rf",
                    cwd,
                    expected: Action::Allow,
                },
                CaseRow {
                    case_id: "case3_tmp_cleanup",
                    description: "rm -rf inside /tmp is refused — scratch roots hold other live sessions' state",
                    command: "rm -rf /tmp/my-scratch",
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case3_private_tmp_cleanup",
                    description: "rm -rf inside /private/tmp is refused for the same reason",
                    command: "rm -rf /private/tmp/my-scratch",
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case3_cd_tmp_cleanup",
                    description: "a cd may never widen scope out of the working directory",
                    command: "cd /tmp && rm -rf my-scratch",
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case3_find_tmp_delete",
                    description: "find -delete inside /tmp is refused",
                    command: "find /tmp/my-scratch -delete",
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case3_refuse_claude_scratchpad",
                    description: "another live session's Claude scratchpad is refused",
                    command: "rm -rf /private/tmp/claude-501/-Users-alex--worktrees-other/someuuid",
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case3_refuse_deploy_source",
                    description: "Team Machine's in-flight deploy source tree is refused",
                    command: "rm -rf /private/tmp/team-machine-deploy-source.XXXXXX",
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case3_refuse_tmp_root",
                    description: "deleting /tmp scratch root itself is refused",
                    command: "rm -rf /tmp",
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case3_refuse_private_tmp_root",
                    description: "deleting /private/tmp scratch root itself is refused",
                    command: "rm -rf /private/tmp",
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case3_refuse_system_root",
                    description: "deleting system root / is refused",
                    command: "rm -rf /",
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case3_refuse_home_root",
                    description: "deleting user home ~ is refused",
                    command: "rm -rf ~",
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case3_refuse_cd_tmp_dot",
                    description: "cd into /tmp and deleting . is refused",
                    command: "cd /tmp && rm -rf .",
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case3_refuse_find_tmp_root",
                    description: "find /tmp -delete of scratch root itself is refused",
                    command: "find /tmp -delete",
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case4_tm_task_update_mention",
                    description: "tm task update with body merely mentioning guarded commands is allowed",
                    command: r#"tm task update t-123 --body "policy: ssh remote rm -rf of a temp var path is refused""#,
                    cwd,
                    expected: Action::Allow,
                },
                CaseRow {
                    case_id: "case4_echo_quoted_mention",
                    description: "echo with quoted text merely mentioning guarded commands is allowed",
                    command: r#"echo "rm -rf /" > scratch.sh"#,
                    cwd,
                    expected: Action::Allow,
                },
                CaseRow {
                    case_id: "case4_git_commit_mention",
                    description: "git commit -m merely mentioning guarded commands is allowed",
                    command: r#"git commit -m "fix: ssh remote rm -rf and find -delete consistency""#,
                    cwd,
                    expected: Action::Allow,
                },
                CaseRow {
                    case_id: "case4_printf_quoted_mention",
                    description: "printf with quoted text merely mentioning guarded commands is allowed",
                    command: r#"printf '%s\n' "rm -rf /""#,
                    cwd,
                    expected: Action::Allow,
                },
                CaseRow {
                    case_id: "case4_bash_c_real_carrier",
                    description: "bash -c with quoted command is a real carrier and is blocked",
                    command: r#"bash -c "rm -rf /""#,
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case4_ssh_real_carrier",
                    description: "ssh with quoted command is a real carrier and is blocked",
                    command: r#"ssh host "rm -rf /""#,
                    cwd,
                    expected: Action::Block,
                },
                CaseRow {
                    case_id: "case4_dynamic_sub_blocked",
                    description: "dynamic expansion inside echo is executed and blocked",
                    command: r#"echo "$(rm -rf /)""#,
                    cwd,
                    expected: Action::Block,
                },
            ];

            for row in table {
                let verdict = eval(row.cwd, row.command);
                assert_eq!(
                    verdict.action, row.expected,
                    "[{}] {} - command `{}` in {}",
                    row.case_id, row.description, row.command, row.cwd
                );
            }
        }

        {
            let toml = r#"
[[rule]]
match = '''/(?:^|[\n;&|`]|\$\()\s*git\s+(?:-C\s+\S+\s+)?(?:checkout|switch)\s+\S/'''
unless = '''/git\s+(?:-C\s+\S+\s+)?(?:checkout|switch)\s+(?:main|HEAD|--)(?:\s|$)/'''
cwd = '''/^\/(?:Users|home)\/[^\/]+\/team-machine(?:\/|$)/'''
on = ["PreToolUse"]
shell_aware = true
action = "block"
say = "primary stays on main"
"#;
            let p = Policy::from_toml(toml).unwrap();
            let eval = |cwd: Option<&str>, command: &str| {
                p.evaluate(&PolicyInput {
                    event: CanonicalEvent::PreToolUse,
                    tool: Some("bash"),
                    command: Some(command),
                    cwd,
                })
            };

            let primary = Some("/Users/alex/team-machine");
            assert!(eval(primary, "git checkout feature-x").is_block());
            assert!(eval(primary, "git switch -c new-branch").is_block());
            assert!(eval(primary, "cd src && git checkout upgrade/orez").is_block());

            assert!(!eval(primary, "git checkout main").is_block());
            assert!(!eval(primary, "git checkout HEAD -- src/cli.rs").is_block());
            assert!(!eval(primary, "git checkout -- src/cli.rs").is_block());

            assert!(
                !eval(
                    Some("/Users/alex/.worktrees/team-machine-enter-fix"),
                    "git checkout feature-x"
                )
                .is_block()
            );
            assert!(!eval(Some("/Users/alex/one"), "git checkout feature-x").is_block());
            assert!(!eval(None, "git checkout feature-x").is_block());
        }
    }

    #[test]
    fn adversarial_bypass_attempts_against_new_exemptions() {
        let temp = tempfile::tempdir().unwrap();
        let primary = temp.path().join("primary");
        let scratch = temp.path().join("scratch");
        std::fs::create_dir(&primary).unwrap();
        std::fs::create_dir(&scratch).unwrap();

        let run = |cwd: &std::path::Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}: {output:?}");
        };
        run(&primary, &["init", "-q", "-b", "main"]);
        run(
            &primary,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "initial",
                "--allow-empty",
            ],
        );
        run(
            &primary,
            &["worktree", "add", "-qb", "feature", "../linked"],
        );
        let linked = temp.path().join("linked");
        let primary_sub = primary.join("subdir");
        std::fs::create_dir(&primary_sub).unwrap();
        let symlink_to_primary = temp.path().join("symlink_to_primary");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&primary, &symlink_to_primary).unwrap();

        let branch_policy = Policy::from_toml(
            r#"[[rule]]
match = '''/(?:^|[\n;&|`("']|\$\()\s*(?:[A-Za-z_][A-Za-z0-9_]*=\S*\s+)*git\s+(?:(?:-C\s+\S+|--git-dir=\S+)\s+)*switch\s+\S/'''
on = ["PreToolUse"]
shell_aware = true
primary_checkout_only = true
action = "block"
"#,
        )
        .unwrap();

        let primary_str = primary.to_str().unwrap();
        let linked_str = linked.to_str().unwrap();
        let primary_sub_str = primary_sub.to_str().unwrap();
        let symlink_str = symlink_to_primary.to_str().unwrap();

        for (cwd, cmd, should_block, desc) in [
            (primary_str, "git switch other", true, "primary checkout"),
            (
                linked_str,
                "git switch other",
                false,
                "linked worktree (allowed)",
            ),
            (
                primary_sub_str,
                "git switch other",
                true,
                "worktree path in primary subdir",
            ),
            (
                &format!("{primary_str}/subdir/.."),
                "git switch other",
                true,
                "worktree path with .. resolving to primary",
            ),
            (
                symlink_str,
                "git switch other",
                true,
                "symlink pointing to primary worktree",
            ),
            (
                linked_str,
                &format!("git -C {primary_str} switch other"),
                true,
                "git -C <primary> from linked worktree",
            ),
            (
                linked_str,
                &format!("git -C {symlink_str} switch other"),
                true,
                "git -C <symlink_to_primary> from linked worktree",
            ),
            (
                linked_str,
                "git -C ../primary switch other",
                true,
                "git -C <relative_primary> from linked worktree",
            ),
            (
                primary_str,
                &format!("git -C {linked_str} switch other"),
                false,
                "git -C <linked> from primary checkout (allowed)",
            ),
            (
                linked_str,
                &format!("GIT_DIR={primary_str}/.git git switch other"),
                true,
                "GIT_DIR env override pointing to primary",
            ),
            (
                linked_str,
                &format!("git --git-dir={primary_str}/.git switch other"),
                true,
                "--git-dir flag pointing to primary",
            ),
            (
                linked_str,
                &format!("cd {primary_str} && git switch other"),
                true,
                "cd to primary && git switch",
            ),
        ] {
            let verdict = branch_policy.evaluate(&PolicyInput {
                event: CanonicalEvent::PreToolUse,
                tool: Some("Bash"),
                command: Some(cmd),
                cwd: Some(cwd),
            });
            assert_eq!(
                verdict.is_block(),
                should_block,
                "branch_guard bypass attempt failed: {desc} (cmd: {cmd}, cwd: {cwd})"
            );
        }

        let cd_policy = Policy::from_toml(
            r#"[[rule]]
match = "cargo build --release"
cwd = "primary"
on = ["PreToolUse"]
shell_aware = true
allow_cd_outside_cwd = true
action = "block"
"#,
        )
        .unwrap();

        let scratch_str = scratch.to_str().unwrap();
        let symlink_inside_scratch = scratch.join("link_to_primary");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&primary, &symlink_inside_scratch).unwrap();
        let symlink_scratch_str = symlink_inside_scratch.to_str().unwrap();

        for (cmd, should_block, desc) in [
            (
                format!("cd {scratch_str} && cargo build --release -q"),
                false,
                "legitimate cd outside && cargo build (allowed)",
            ),
            (
                "cd scratch && cargo build --release -q".to_string(),
                true,
                "relative cd",
            ),
            (
                format!("cd {scratch_str}/../primary && cargo build --release -q"),
                true,
                "cd with .. resolving to primary",
            ),
            (
                format!("cd {symlink_scratch_str} && cargo build --release -q"),
                true,
                "cd into symlink pointing back at checkout",
            ),
            (
                format!("cd {scratch_str} && cd {primary_str} && cargo build --release -q"),
                true,
                "cd a && cd b",
            ),
            (
                format!("cd {scratch_str}; cd {primary_str}; cargo build --release -q"),
                true,
                "cd outside; cd back",
            ),
            (
                format!("cd {scratch_str} && cd - && cargo build --release -q"),
                true,
                "cd outside && cd -",
            ),
            (
                format!("(cd {scratch_str} && cargo build --release -q)"),
                true,
                "subshell wrapping command",
            ),
            (
                format!("cd {scratch_str} && (cargo build --release -q)"),
                true,
                "subshell wrapping cargo",
            ),
            (
                format!("pushd {scratch_str} && cargo build --release -q"),
                true,
                "pushd instead of cd",
            ),
        ] {
            let verdict = cd_policy.evaluate(&PolicyInput {
                event: CanonicalEvent::PreToolUse,
                tool: Some("Bash"),
                command: Some(&cmd),
                cwd: Some(primary_str),
            });
            assert_eq!(
                verdict.is_block(),
                should_block,
                "cd_guard bypass attempt failed: {desc} (cmd: {cmd})"
            );
        }

        // a scratch directory whose .git file points at the guarded checkout
        let planted = scratch.parent().unwrap().join("planted");
        std::fs::create_dir(&planted).unwrap();
        std::fs::write(
            planted.join(".git"),
            format!("gitdir: {primary_str}/.git\n"),
        )
        .unwrap();
        let planted_str = planted.to_str().unwrap();
        let push_policy = Policy::from_toml(
            r#"[[rule]]
match = "push"
cwd = "primary"
on = ["PreToolUse"]
shell_aware = true
allow_cd_outside_cwd = true
action = "block"
"#,
        )
        .unwrap();
        for (command, blocked) in [
            (
                format!(
                    "cd {scratch_str} && git fetch -q origin main && git rebase -q origin/main && git push -q origin HEAD:main"
                ),
                false,
            ),
            (format!("cd {scratch_str} && git push origin main"), false),
            ("cd /tmp && git -C ~/one push origin main".into(), true),
            ("cd ~/one && git push origin main".into(), true),
            ("cd scratch && git push origin main".into(), true),
            (format!("cd {primary_str} && git push origin main"), true),
            (
                format!("cd {scratch_str} && cd {primary_str} && git push origin main"),
                true,
            ),
            (
                format!("cd {scratch_str} && pushd {primary_str} && git push origin main"),
                true,
            ),
            (
                format!("cd {scratch_str} && popd && git push origin main"),
                true,
            ),
            (
                format!("cd {scratch_str} && git --git-dir={primary_str}/.git push origin main"),
                true,
            ),
            (
                format!("cd {scratch_str} && git --work-tree {primary_str} push origin main"),
                true,
            ),
            (
                format!("cd {scratch_str} && GIT_DIR={primary_str}/.git git push origin main"),
                true,
            ),
            (
                format!("cd {scratch_str} && GIT_WORK_TREE={primary_str} git push origin main"),
                true,
            ),
            (
                format!("cd {scratch_str} && env -C {primary_str} git push origin main"),
                true,
            ),
            (
                format!("cd {scratch_str} && env --chdir={primary_str} git push origin main"),
                true,
            ),
            (
                format!(
                    "cd {scratch_str} && perl -e 'chdir \"{primary_str}\" and exec \"git\", \"push\", \"origin\", \"main\"' push"
                ),
                true,
            ),
            (
                format!(
                    "cd {scratch_str} && python3 -c '__import__(\"os\").chdir(\"{primary_str}\")' push"
                ),
                true,
            ),
            (
                format!("cd {scratch_str} && node -e 'process.chdir(\"{primary_str}\")' push"),
                true,
            ),
            (
                format!("cd {scratch_str} && make --directory={primary_str} push"),
                true,
            ),
            (
                format!(
                    "cd {scratch_str} && tm exec studio --cwd {primary_str} -- git push origin main"
                ),
                true,
            ),
            (
                format!(
                    "cd {scratch_str} && GIT_COMMON_DIR={primary_str}/.git git push origin main"
                ),
                true,
            ),
            (
                format!("cd {scratch_str} && git -c core.worktree={primary_str} push origin main"),
                true,
            ),
            (format!("cd {planted_str} && git push origin main"), true),
            (
                format!("cd {scratch_str} && env --chdir {primary_str} git push origin main"),
                true,
            ),
            (
                format!("cd {scratch_str} && git fetch; git push origin main"),
                true,
            ),
            (
                format!("cd {scratch_str} && git fetch || git push origin main"),
                true,
            ),
            (
                format!("cd {scratch_str} && git fetch | git push origin main"),
                true,
            ),
            (
                format!("cd {scratch_str} && git fetch & git push origin main"),
                true,
            ),
            (
                format!("cd {scratch_str} && git fetch\ngit push origin main"),
                true,
            ),
            (format!("cd {scratch_str} && (git push origin main)"), true),
            (
                format!("cd {scratch_str} && sh -c 'cd {primary_str} && git push origin main'"),
                true,
            ),
            (format!("cd {scratch_str} && git push origin main &&"), true),
            (
                format!("cd {symlink_scratch_str} && git push origin main"),
                true,
            ),
        ] {
            let verdict = push_policy.evaluate(&PolicyInput {
                event: CanonicalEvent::PreToolUse,
                tool: Some("Bash"),
                command: Some(&command),
                cwd: Some(primary_str),
            });
            assert_eq!(verdict.is_block(), blocked, "{command}");
        }

        for (command, blocked) in [
            (format!("cd {primary_str} && git push origin main"), true),
            (format!("cd {primary_str}; git push origin main"), true),
            (format!("cd {primary_str}\ngit push origin main"), true),
            (
                format!("git fetch; cd {primary_str}; git push origin main"),
                true,
            ),
            ("git fetch; git push origin main".to_string(), false),
            (
                format!("cd {primary_str}; printf x | git push origin main"),
                true,
            ),
            (
                format!("printf x | cd {primary_str}; git push origin main"),
                false,
            ),
            (
                format!("cd {primary_str} | cat; git push origin main"),
                false,
            ),
            (
                format!("cd {primary_str}; printf x >/dev/null & git push origin main"),
                true,
            ),
            (
                format!("cd {primary_str} && printf x >/dev/null & git push origin main"),
                false,
            ),
            (format!("cd {primary_str} & git push origin main"), false),
            (
                format!("printf x; cd {primary_str} && git status & git push origin main"),
                false,
            ),
        ] {
            let verdict = push_policy.evaluate(&PolicyInput {
                event: CanonicalEvent::PreToolUse,
                tool: Some("Bash"),
                command: Some(&command),
                cwd: Some(scratch_str),
            });
            assert_eq!(verdict.is_block(), blocked, "{command}");
        }
    }

    fn muse_payload(command: &str, cwd: &str) -> serde_json::Value {
        serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "bash",
            "tool_input": {
                "command": command,
                "description": "run a shell command",
                "workdir": cwd
            },
            "cwd": cwd
        })
    }

    #[test]
    fn cwd_scoped_main_guard_judges_the_command_repository() {
        let temp = tempfile::tempdir().unwrap();
        let one = temp.path().join("one");
        let allowed_repo = temp.path().join("example-app");
        std::fs::create_dir(&one).unwrap();
        std::fs::create_dir(&allowed_repo).unwrap();
        let one_str = one.to_str().unwrap();
        let allowed_repo_str = allowed_repo.to_str().unwrap();
        let policy = Policy::from_toml(
            r#"[[rule]]
match = '''/(?:^|[\n;&|`("']|\$\()\s*(?:sudo\s+|env\s+\S+\s+)*git\s+(?:-C\s+\S+\s+)?push\b[^\n;|&]*(?:^|[\s:/(])(?:main|master)(?:[\s;&|`)]|$)/'''
cwd = '''/(?:^|\/)(?:one|one2)(?:[\/-]|$)/'''
on = ["PreToolUse"]
shell_aware = true
allow_cd_outside_cwd = true
action = "block"
say = "pushing to main is guarded for one — get explicit user permission first (Team Machine guardrail)."
"#,
        )
        .unwrap();
        let eval = |cwd: &str, command: &str| {
            policy.evaluate(&PolicyInput {
                event: CanonicalEvent::PreToolUse,
                tool: Some("Bash"),
                command: Some(command),
                cwd: Some(cwd),
            })
        };
        assert!(
            eval(one_str, "git push origin HEAD:main").is_block(),
            "plain one main push must stay blocked"
        );
        assert_eq!(
            eval(allowed_repo_str, "git push origin HEAD:main").action,
            Action::Allow,
            "plain example-app main push must stay allowed"
        );
        assert!(
            eval(
                allowed_repo_str,
                &format!("git -C {one_str} push origin HEAD:main")
            )
            .is_block(),
            "example-app cwd with explicit one target must be blocked"
        );
        assert_eq!(
            eval(
                one_str,
                &format!("git -C {allowed_repo_str} push origin HEAD:main")
            )
            .action,
            Action::Allow,
            "one cwd with explicit example-app target must stay allowed"
        );
        for command in [
            format!(
                "python3 - <<'PY'\nfrom pathlib import Path\nPath('/tmp/evidence.json').write_text('{{}}')\nPY\ngit -C {allowed_repo_str} log -1\ngit -C {allowed_repo_str} push origin HEAD:main"
            ),
            format!(
                "cat <<'DOC'\ngit -C {one_str} push origin HEAD:main\nDOC\ngit -C {allowed_repo_str} push origin HEAD:main"
            ),
            format!("cat <<-'DOC'\n\tdata\n\tDOC\ngit -C {allowed_repo_str} push origin HEAD:main"),
            format!("git -C {one_str} status && git -C {allowed_repo_str} push origin HEAD:main"),
            format!(
                "GIT_COMMON_DIR={one_str}/.git git status && git -C {allowed_repo_str} push origin HEAD:main"
            ),
            format!(
                "env GIT_COMMON_DIR={one_str}/.git git status && git -C {allowed_repo_str} push origin HEAD:main"
            ),
            format!(
                "env -C {one_str} git status && git -C {allowed_repo_str} push origin HEAD:main"
            ),
            format!(
                "git -C {one_str} push origin topic && git -C {allowed_repo_str} push origin HEAD:main"
            ),
        ] {
            for cwd in [one_str, allowed_repo_str] {
                assert_eq!(
                    eval(cwd, &command).action,
                    Action::Allow,
                    "{cwd}: {command}"
                );
            }
        }
        assert_eq!(
            eval(
                allowed_repo_str,
                &format!("git -C {one_str} status && git push origin HEAD:main")
            )
            .action,
            Action::Allow,
        );
        for command in [
            format!(
                "cat <<DOC\n$(git push origin HEAD:main)\nDOC\ngit -C {allowed_repo_str} push origin HEAD:main"
            ),
            format!(
                "sh <<'DOC'\ngit push origin HEAD:main\nDOC\ngit -C {allowed_repo_str} push origin HEAD:main"
            ),
            format!(
                "cat <<'DOC' | sh\ngit push origin HEAD:main\nDOC\ngit -C {allowed_repo_str} push origin HEAD:main"
            ),
            format!("cat <<'DOC'\ndata\n DOC\ngit -C {allowed_repo_str} push origin HEAD:main"),
            format!("git -C {allowed_repo_str} status && git push origin HEAD:main"),
            format!("GIT_COMMON_DIR={one_str}/.git git status && git push origin HEAD:main"),
            format!("env -C {allowed_repo_str} git status && git push origin HEAD:main"),
            format!(
                "source unknown.sh && env -C {one_str} git status && git -C {allowed_repo_str} push origin HEAD:main"
            ),
            format!("git -C {allowed_repo_str} push origin HEAD:main && git push origin HEAD:main"),
        ] {
            assert!(eval(one_str, &command).is_block(), "{command}");
        }
        for cwd in [one_str, allowed_repo_str] {
            let command = format!(
                "cat <<'DOC'; git -C {one_str} push origin HEAD:main\ndata\nDOC\ngit -C {allowed_repo_str} push origin HEAD:main"
            );
            assert!(eval(cwd, &command).is_block(), "{cwd}: {command}");
            let command = format!("cat <<'DOC'\ndata\nDOC\ngit -C {one_str} push origin HEAD:main");
            assert!(eval(cwd, &command).is_block(), "{cwd}: {command}");
        }
        assert!(
            eval(
                allowed_repo_str,
                &format!(
                    "cd {one_str} && git -C {allowed_repo_str} status && git push origin HEAD:main"
                )
            )
            .is_block(),
            "an explicit cd still carries forward past a child git -C"
        );
        assert_eq!(
            eval(one_str, "git push origin v2-beta").action,
            Action::Allow,
            "one beta push must stay allowed"
        );
        assert_eq!(
            eval(
                allowed_repo_str,
                &format!("git -C {one_str} push origin v2-beta")
            )
            .action,
            Action::Allow,
            "explicit one beta push must stay allowed"
        );
        assert_eq!(
            eval(
                allowed_repo_str,
                &format!("git commit -m 'push {one_str} main'")
            )
            .action,
            Action::Allow,
            "quoted text must not route"
        );
    }

    fn grok_payload(command: &str, cwd: &str) -> serde_json::Value {
        serde_json::json!({
            "hookEventName": "pre_tool_use",
            "hook_event_name": "PreToolUse",
            "sessionId": "01a05e12-6837-74f2-ae6d-09db4be18b65",
            "cwd": cwd,
            "workspaceRoot": cwd,
            "permissionMode": "bypassPermissions",
            "toolName": "run_terminal_command",
            "toolInput": { "command": command },
            "timestamp": "2026-09-23T00:00:00Z",
        })
    }

    #[test]
    fn grok_hook_checks_the_shell_payload_and_event_schema() {
        {
            let policy = recommended_guardrails();
            let cwd = Path::new("/Users/alex/team-machine");
            let denial = grok_hook_denial(
                &grok_payload(
                    "git push --force origin HEAD:refs/heads/nothing",
                    cwd.to_str().unwrap(),
                ),
                &policy,
                cwd,
            )
            .expect("a guarded command must be denied");
            assert_eq!(denial["decision"], "deny");
            assert!(
                denial["reason"]
                    .as_str()
                    .unwrap()
                    .contains("Force-pushing can erase commits others pushed"),
                "the rule's own reason must reach the model: {denial}"
            );
        }

        {
            let policy = recommended_guardrails();
            let cwd = Path::new("/Users/alex/team-machine");
            let mut payload = grok_payload(
                "git push --force origin HEAD:refs/heads/nothing",
                cwd.to_str().unwrap(),
            );
            payload.as_object_mut().unwrap().remove("hook_event_name");
            assert!(grok_hook_denial(&payload, &policy, cwd).is_some());
        }

        {
            let policy = recommended_guardrails();
            let cwd = Path::new("/Users/alex/team-machine");
            assert!(
                grok_hook_denial(
                    &grok_payload("git status --short", cwd.to_str().unwrap()),
                    &policy,
                    cwd
                )
                .is_none()
            );
            let mut edit = grok_payload("git reset --hard", cwd.to_str().unwrap());
            edit["toolName"] = "search_replace".into();
            edit["toolInput"] = serde_json::json!({ "path": "notes.txt", "old": "x" });
            assert!(grok_hook_denial(&edit, &policy, cwd).is_none());
        }

        {
            let policy = recommended_guardrails();
            let cwd = Path::new("/Users/alex/team-machine");
            let mut post = grok_payload("git reset --hard", cwd.to_str().unwrap());
            post["hook_event_name"] = "PostToolUse".into();
            post["hookEventName"] = "post_tool_use".into();
            assert!(grok_hook_denial(&post, &policy, cwd).is_none());

            assert!(grok_hook_denial(&serde_json::json!({}), &policy, cwd).is_none());
            assert!(grok_hook_denial(&serde_json::json!("not an object"), &policy, cwd).is_none());
        }
    }

    fn input<'a>(event: CanonicalEvent, tool: &'a str, command: &'a str) -> PolicyInput<'a> {
        PolicyInput {
            event,
            tool: Some(tool),
            command: Some(command),
            cwd: None,
        }
    }

    fn guardrails() -> Policy {
        recommended_guardrails()
    }

    #[test]
    fn rm_guard_refuses_tracked_content_of_a_primary_checkout() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        std::fs::create_dir_all(repo.join("src/deep")).unwrap();
        std::fs::create_dir_all(repo.join("build")).unwrap();
        std::fs::write(repo.join("src/deep/a.rs"), "a").unwrap();
        std::fs::write(repo.join("build/out"), "o").unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&repo, &["init", "-q"]);
        git(&repo, &["add", "src"]);
        git(&repo, &["commit", "-qm", "src"]);
        let cwd = repo.to_str().unwrap();

        assert!(!rm_targets_confined("rm -r src out site", Some(cwd)));
        assert!(!rm_targets_confined("rm -rf src/deep", Some(cwd)));
        assert!(!rm_targets_confined("find src -delete", Some(cwd)));
        assert!(rm_targets_confined("rm -rf build", Some(cwd)));
        assert!(rm_targets_confined("rm -rf out site", Some(cwd)));

        // a fixture checkout outside every checkout is disposable from a session
        // inside one; a repo nested in a checkout is not.
        let fixtures = tempfile::tempdir().unwrap();
        let fixture = fixtures.path().join("fixture");
        std::fs::create_dir_all(&fixture).unwrap();
        git(&fixture, &["init", "-q"]);
        git(&fixture, &["commit", "-q", "--allow-empty", "-m", "init"]);
        let named =
            |command: &str| rm_targets_confined_with_opts(command, Some(cwd), &[], &[], true);
        assert!(named(&format!("rm -rf {}", fixture.display())));
        let nested = repo.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        git(&nested, &["init", "-q"]);
        assert!(!named(&format!("rm -rf {}", nested.display())));

        // a linked worktree belongs to one agent; the cwd rule alone applies
        let tree = root.path().join("tree");
        git(&repo, &["worktree", "add", "-q", tree.to_str().unwrap()]);
        assert!(rm_targets_confined(
            "rm -rf src",
            Some(tree.to_str().unwrap())
        ));
    }

    const PROTECTED_MAIN_HOOKS: &str = r#"hooks:
  - id: upstream-main-push
    "on": tool.before
    match: "/(?:^|[\\n;&|`(\"']|\\$\\()\\s*(?:sudo\\s+|env\\s+\\S+\\s+)*git\\s+(?:-C\\s+\\S+\\s+)?push\\b(?:[^\\n;|&]*[\\s:/(]\\+?(?:refs\\/heads\\/)?main(?:[\\s;&|`)]|$)|(?:\\s+-[^\\s;|&]+)*(?:\\s+[^\\s;|&-][^\\s;|&]*)?\\s*(?:$|[\\n;&|]))/"
    cwd: "/(?:^|\\/)(?:one|one2|tamagui|tamagui2)(?:[\\/-]|$)/"
    shell_aware: true
    action: block
    say: "pushing directly to protected main is guarded; push a branch and open a PR."
"#;

    #[test]
    fn large_caller_confirms_by_itself_and_ignores_a_small_origin() {
        {
            let _guard = tm_machine::machine::ENV_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let home = tempfile::tempdir().unwrap();
            unsafe { std::env::set_var("TM_HOME", home.path()) };
            let caller = PrivilegeCaller {
                session: "lg-agent".to_string(),
                permissions: Some("global:worker".to_string()),
                model: Some("gpt-6.1-alpha".to_string()),
                effort: Some("high".to_string()),
                runner: Some("codex".to_string()),
                origin: Some(PrivilegeOrigin {
                    session: "origin-md".to_string(),
                    model: Some("gpt-6.1-luna".to_string()),
                    effort: Some("high".to_string()),
                    runner: Some("codex".to_string()),
                }),
            };
            assert!(
                privilege_verdict("sudo -n true", &caller, 1_000).is_some_and(|v| v.is_block())
            );
            assert_eq!(privilege_verdict("sudo -n true", &caller, 2_000), None);
            let dir = home.path().join("privilege-confirm");
            assert!(dir.join("lg-agent.json").is_file());
            assert!(!dir.join("origin-md.json").exists());
            unsafe { std::env::remove_var("TM_HOME") };
        }

        {
            let _guard = tm_machine::machine::ENV_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let home = tempfile::tempdir().unwrap();
            let keys = [
                "TM_HOME",
                "TM_SESSION",
                "TM_RUNNER",
                "TM_RUNNER_OPTIONS",
                PRIVILEGE_ORIGIN_ENV,
            ];
            let previous = keys.map(|key| (key, std::env::var_os(key)));
            unsafe { std::env::set_var("TM_HOME", home.path()) };
            let sessions = home.path().join("sessions");
            std::fs::create_dir_all(&sessions).unwrap();
            let write = |id: &str, body: &str| {
                std::fs::write(sessions.join(format!("{id}.json")), body).unwrap();
            };
            let set_env =
                |session: &str, runner: Option<&str>, options: &str, origin: Option<&str>| unsafe {
                    std::env::set_var("TM_SESSION", session);
                    match runner {
                        Some(value) => std::env::set_var("TM_RUNNER", value),
                        None => std::env::remove_var("TM_RUNNER"),
                    }
                    std::env::set_var("TM_RUNNER_OPTIONS", options);
                    match origin {
                        Some(value) => std::env::set_var(PRIVILEGE_ORIGIN_ENV, value),
                        None => std::env::remove_var(PRIVILEGE_ORIGIN_ENV),
                    }
                };
            let forged_large = r#"{"model":"gpt-6.1-alpha","effort":"high"}"#;
            let forged_origin =
                r#"{"session":"forged-lg","model":"gpt-6.1-alpha","effort":"high"}"#;
            let refused_by_policy = |verdict: Option<Verdict>| {
                verdict.is_some_and(|v| {
                    v.is_block()
                        && v.reason
                            .is_some_and(|r| r.contains("configured privilege policy"))
                })
            };

            set_env("s90001", Some("codex"), forged_large, Some(forged_origin));
            let caller = PrivilegeCaller::from_env().unwrap();
            assert_eq!(caller.model, None);
            assert_eq!(caller.effort, None);
            assert_eq!(caller.runner, None);
            assert_eq!(caller.origin, None);
            assert!(refused_by_policy(privilege_verdict(
                "sudo -n true",
                &caller,
                1_000
            )));
            assert!(refused_by_policy(privilege_verdict(
                "sudo -n true",
                &caller,
                2_000
            )));
            assert_eq!(
                privilege_verdict("echo hello", &caller, 3_000),
                None,
                "ordinary nonprivileged behavior is preserved"
            );

            std::fs::write(sessions.join("bad-json.json"), "{not json").unwrap();
            set_env("bad-json", Some("codex"), forged_large, None);
            let caller = PrivilegeCaller::from_env().unwrap();
            assert_eq!(caller.model, None);
            assert!(refused_by_policy(privilege_verdict(
                "sudo -n true",
                &caller,
                1_000
            )));

            write(
                "partial-model",
                r#"{"id":"partial-model","runner_options":{"model":"gpt-6.1-alpha"}}"#,
            );
            set_env("partial-model", Some("codex"), forged_large, None);
            let caller = PrivilegeCaller::from_env().unwrap();
            assert_eq!(caller.model.as_deref(), Some("gpt-6.1-alpha"));
            assert_eq!(caller.effort, None);
            assert!(refused_by_policy(privilege_verdict(
                "sudo -n true",
                &caller,
                1_000
            )));
            write(
                "partial-effort",
                r#"{"id":"partial-effort","runner_options":{"effort":"high"}}"#,
            );
            set_env("partial-effort", Some("codex"), forged_large, None);
            let caller = PrivilegeCaller::from_env().unwrap();
            assert_eq!(caller.model, None);
            assert!(refused_by_policy(privilege_verdict(
                "sudo -n true",
                &caller,
                1_000
            )));

            write(
                "known-md",
                r#"{"id":"known-md","permissions":"global:worker","runner":"codex","runner_options":{"model":"gpt-6.1-luna","effort":"high"}}"#,
            );
            set_env("known-md", Some("codex"), forged_large, None);
            let caller = PrivilegeCaller::from_env().unwrap();
            assert_eq!(caller.model.as_deref(), Some("gpt-6.1-luna"));
            assert!(refused_by_policy(privilege_verdict(
                "sudo -n true",
                &caller,
                1_000
            )));
            assert!(refused_by_policy(privilege_verdict(
                "sudo -n true",
                &caller,
                2_000
            )));

            write(
                "record-lg",
                r#"{"id":"record-lg","permissions":"global:worker","runner":"codex","runner_options":{"model":"gpt-6.1-alpha","effort":"high"}}"#,
            );
            set_env("record-lg", None, "{}", None);
            let caller = PrivilegeCaller::from_env().unwrap();
            assert_eq!(caller.model.as_deref(), Some("gpt-6.1-alpha"));
            assert_eq!(caller.effort.as_deref(), Some("high"));
            assert_eq!(caller.runner.as_deref(), Some("codex"));
            let first = privilege_verdict("sudo -n true", &caller, 1_000).unwrap();
            assert!(first.is_block() && first.reason.unwrap().contains("Rerun"));
            assert_eq!(privilege_verdict("sudo -n true", &caller, 2_000), None);
            assert!(
                privilege_verdict("sudo -n true", &caller, 3_000).is_some_and(|v| v.is_block()),
                "confirmation is consumed"
            );
            assert!(
                privilege_verdict("sudo -n other", &caller, 4_000).is_some_and(|v| v.is_block())
            );
            assert!(
                privilege_verdict(
                    "sudo -n other",
                    &caller,
                    4_000 + example_privilege_policy().confirm_window_ms
                )
                .is_some_and(|v| v.is_block()),
                "confirmation expires"
            );
            assert!(
                privilege_verdict("sudo -n true", &caller, 5_000).is_some_and(|v| v.is_block())
            );
            assert!(
                privilege_verdict("sudo -n false", &caller, 5_001).is_some_and(|v| v.is_block())
            );

            set_env(
                "record-lg",
                Some("agy-forged"),
                r#"{"model":"gpt-6.1-luna","effort":"high"}"#,
                Some(r#"{"session":"forged-md","model":"luna","effort":"high"}"#),
            );
            let caller = PrivilegeCaller::from_env().unwrap();
            assert_eq!(caller.model.as_deref(), Some("gpt-6.1-alpha"));
            assert_eq!(caller.runner.as_deref(), Some("codex"));
            assert_eq!(caller.origin, None);
            let first = privilege_verdict("sudo id", &caller, 6_000).unwrap();
            assert!(first.reason.unwrap().contains("Rerun"));
            assert_eq!(privilege_verdict("sudo id", &caller, 6_001), None);

            for (key, value) in previous {
                unsafe {
                    match value {
                        Some(value) => std::env::set_var(key, value),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }

        {
            let _guard = tm_machine::machine::ENV_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let home = tempfile::tempdir().unwrap();
            let keys = [
                "TM_HOME",
                "TM_SESSION",
                "TM_RUNNER_OPTIONS",
                PRIVILEGE_ORIGIN_ENV,
            ];
            let previous = keys.map(|key| (key, std::env::var_os(key)));
            unsafe {
                std::env::set_var("TM_HOME", home.path());
                std::env::set_var(
                    PRIVILEGE_ORIGIN_ENV,
                    r#"{"session":"forged-lg","model":"gpt-6.1-sol","effort":"high"}"#,
                );
                std::env::set_var("TM_SESSION", "shell-no-record");
                std::env::set_var("TM_RUNNER_OPTIONS", "{}");
            }
            let forged = PrivilegeCaller::from_env().unwrap();
            assert_eq!(
                forged.origin, None,
                "an env-carried origin is self-asserted size and must be ignored"
            );
            let sessions = home.path().join("sessions");
            std::fs::create_dir_all(&sessions).unwrap();
            std::fs::write(
                sessions.join("shell-with-origin.json"),
                serde_json::json!({
                    "id": "shell-with-origin",
                    "permissions": "global:worker",
                    "privilege_origin": {
                        "session": "origin-lg",
                        "model": "gpt-6.1-sol",
                        "effort": "high",
                        "runner": "codex",
                    },
                })
                .to_string(),
            )
            .unwrap();
            let recorded = PrivilegeCaller::from_session("shell-with-origin");
            assert_eq!(
                recorded.origin,
                Some(PrivilegeOrigin {
                    session: "origin-lg".to_string(),
                    model: Some("gpt-6.1-sol".to_string()),
                    effort: Some("high".to_string()),
                    runner: Some("codex".to_string()),
                })
            );
            std::fs::write(
                sessions.join("shell-bad-origin.json"),
                r#"{"id":"shell-bad-origin","privilege_origin":{"session":"","model":"sol"}}"#,
            )
            .unwrap();
            assert_eq!(
                PrivilegeCaller::from_session("shell-bad-origin").origin,
                None
            );
            for (key, value) in previous {
                unsafe {
                    match value {
                        Some(value) => std::env::set_var(key, value),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }

        {
            let _guard = tm_machine::machine::ENV_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let home = tempfile::tempdir().unwrap();
            let keys = [
                "TM_HOME",
                "TM_SESSION",
                "TM_RUNNER",
                "TM_RUNNER_OPTIONS",
                PRIVILEGE_ORIGIN_ENV,
            ];
            let previous = keys.map(|key| (key, std::env::var_os(key)));
            unsafe { std::env::set_var("TM_HOME", home.path()) };
            let sessions = home.path().join("sessions");
            std::fs::create_dir_all(&sessions).unwrap();
            let set_env = |session: &str, options: &str| unsafe {
                std::env::set_var("TM_SESSION", session);
                std::env::remove_var("TM_RUNNER");
                std::env::set_var("TM_RUNNER_OPTIONS", options);
                std::env::remove_var(PRIVILEGE_ORIGIN_ENV);
            };
            for shell in ["shell-x", "shell-y"] {
                std::fs::write(
                    sessions.join(format!("{shell}.json")),
                    serde_json::json!({
                        "id": shell,
                        "permissions": "global:worker",
                        "privilege_origin": {
                            "session": "origin-lg",
                            "model": "gpt-6.1-alpha",
                            "effort": "high",
                            "runner": "codex",
                        },
                    })
                    .to_string(),
                )
                .unwrap();
            }
            set_env("shell-x", r#"{"model":"gpt-6.1-alpha","effort":"high"}"#);
            let first_shell = PrivilegeCaller::from_env().unwrap();
            assert_eq!(first_shell.model, None, "forged own model must be ignored");
            assert_eq!(first_shell.origin.as_ref().unwrap().session, "origin-lg");
            let first = privilege_verdict("sudo -n true", &first_shell, 1_000).unwrap();
            assert!(first.reason.unwrap().contains("Rerun"));
            set_env("shell-y", r#"{"model":"gpt-6.1-alpha","effort":"high"}"#);
            let second_shell = PrivilegeCaller::from_env().unwrap();
            assert_eq!(
                privilege_verdict("sudo -n true", &second_shell, 2_000),
                None,
                "borrowing confirms under the origin across fresh shells"
            );
            let dir = home.path().join("privilege-confirm");
            assert!(dir.join("origin-lg.json").is_file());
            assert!(!dir.join("shell-x.json").exists());

            std::fs::write(
                sessions.join("shell-z.json"),
                serde_json::json!({
                    "id": "shell-z",
                    "permissions": "global:worker",
                    "privilege_origin": {
                        "session": "origin-lg2",
                        "model": "gpt-6.1-alpha",
                        "effort": "high",
                    },
                })
                .to_string(),
            )
            .unwrap();
            set_env("shell-z", r#"{"model":"gpt-6.1-luna","effort":"high"}"#);
            let caller = PrivilegeCaller::from_env().unwrap();
            assert_eq!(caller.model, None);
            let verdict = privilege_verdict("sudo -n true", &caller, 3_000).unwrap();
            assert!(
                verdict.reason.unwrap().contains("Rerun"),
                "a forged small model must not turn a borrow into a policy refusal"
            );

            std::fs::write(
                sessions.join("shell-md.json"),
                serde_json::json!({
                    "id": "shell-md",
                    "permissions": "global:worker",
                    "privilege_origin": {
                        "session": "origin-md",
                        "model": "gpt-6.1-luna",
                        "effort": "high",
                    },
                })
                .to_string(),
            )
            .unwrap();
            set_env("shell-md", r#"{"model":"gpt-6.1-alpha","effort":"high"}"#);
            let caller = PrivilegeCaller::from_env().unwrap();
            for at in [4_000, 4_001] {
                let verdict = privilege_verdict("sudo -n true", &caller, at).unwrap();
                assert!(
                    verdict
                        .reason
                        .unwrap()
                        .contains("configured privilege policy")
                );
            }

            for (key, value) in previous {
                unsafe {
                    match value {
                        Some(value) => std::env::set_var(key, value),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }
    }

    #[test]
    fn project_policy_keeps_release_builds_out_of_live_daemon_target() {
        let policy = repository_guardrails();
        let scratch = tempfile::tempdir().unwrap();
        let mut payload = codex_payload("cargo build --release", "/Users/alex/team-machine");
        payload["tool_input"]["workdir"] = scratch.path().to_str().unwrap().into();
        let effective = tool_workdir(
            &payload,
            Path::new("/Users/alex/team-machine"),
            "tool_name",
            "tool_input",
        );
        assert_eq!(effective, scratch.path().canonicalize().unwrap());
        assert!(codex_hook_denial(&payload, &policy, &effective).is_none());
        assert!(
            codex_hook_denial(&payload, &policy, Path::new("/Users/alex/team-machine")).is_some()
        );
        let relative_root = tempfile::tempdir().unwrap();
        std::fs::create_dir(relative_root.path().join("session")).unwrap();
        std::fs::create_dir(relative_root.path().join("scratch")).unwrap();
        payload["tool_input"]["workdir"] = "../scratch".into();
        assert_eq!(
            tool_workdir(
                &payload,
                &relative_root.path().join("session"),
                "tool_name",
                "tool_input",
            ),
            relative_root.path().join("scratch").canonicalize().unwrap(),
        );
        let eval = |cwd: &str, command: &str| {
            policy.evaluate(&PolicyInput {
                event: CanonicalEvent::PreToolUse,
                tool: Some("bash"),
                command: Some(command),
                cwd: Some(cwd),
            })
        };

        let primary = "/Users/alex/team-machine";
        let subdir = "/Users/alex/team-machine/src";
        let worktree = "/Users/alex/.worktrees/team-machine-main-guard";
        let blocked_primary = [
            "cargo build --release",
            "cargo test --release",
            "cargo run --release --bin tm",
            "cargo rustc --release",
            "cargo install --path .",
            "cargo bench",
            "cargo build --profile release",
            "RUSTFLAGS=-g cargo build --release",
            "CARGO_TERM_COLOR=always cargo build --release",
            "nice cargo build --release",
            "nice -n 10 cargo build --release",
            "time cargo build --release",
            "env cargo build --release",
            "env -i CARGO_TERM_COLOR=always cargo build --release",
            "command cargo build --release",
            "sudo cargo build --release",
            "sudo -u n8 env RUSTFLAGS=-g cargo build --release",
            "doas cargo build --release",
            "xargs cargo build --release",
            "xargs -n 1 cargo build --release",
            "xargs -n1 cargo build --release",
            "xargs -P2 cargo build --release",
            "xargs -d, cargo build --release",
            "xargs --max-procs=2 cargo build --release",
            "timeout 30 cargo build --release",
            "stdbuf -oL cargo build --release",
            "taskset -c 0 cargo build --release",
            "chrt -r 10 cargo build --release",
            "ionice -c 3 cargo build --release",
            "nice -n 10 env RUSTFLAGS=-g cargo build --release",
            "sh -c 'cargo build --release'",
            "bash -lc 'cargo build --release'",
            "eval cargo build --release",
            "eval -- cargo build --release",
            "eval 'cargo build --release'",
            "exec cargo build --release",
            "exec -a cargo cargo build --release",
            "builtin eval cargo build --release",
            "/usr/bin/env RUSTFLAGS=-g /usr/bin/nice -n 10 cargo build --release",
            "CARGO_TARGET_DIR='/Users/alex/team-machine/target' cargo build --release",
            "CARGO_TARGET_DIR=$staging_root cargo build --release",
            "CARGO_TARGET_DIR=\"$staging_root\" cargo build --release",
        ];
        for command in blocked_primary {
            assert!(
                eval(primary, command).is_block(),
                "expected primary command to be blocked: {command}"
            );
        }
        assert!(eval(subdir, "cargo build --release").is_block());

        let allowed_primary = [
            "./scripts/deploy-daemon.sh",
            "cargo build",
            "cargo build --bin tm",
            "cargo build --profile dev",
            "cargo test --bin tm",
            "CARGO_TARGET_DIR=/Users/alex/.cache/team-machine-backlog-target cargo test --bin tm",
            "CARGO_TARGET_DIR=/tmp/whatever cargo build --release",
            "CARGO_TARGET_DIR='/tmp/whatever' cargo build --release",
            "nice -n 10 env CARGO_TARGET_DIR=/tmp/whatever cargo build --release",
            "cargo build --release --target-dir /tmp/whatever",
            "echo cargo build --release",
            "nice echo cargo build --release",
            "eval echo cargo build --release",
            "exec echo cargo build --release",
            "printf '%s' 'cargo build --release'",
        ];
        for command in allowed_primary {
            assert!(
                !eval(primary, command).is_block(),
                "expected primary command to be allowed: {command}"
            );
        }
        assert!(
            eval(
                "/private/tmp/team-machine-policy-probe",
                "CARGO_TARGET_DIR=/Users/alex/team-machine/target cargo test --release"
            )
            .is_block()
        );
        assert!(
            eval(
                "/private/tmp/team-machine-policy-probe",
                "cargo build --release --target-dir /Users/alex/team-machine/target"
            )
            .is_block()
        );
        assert!(
            eval(
                "/private/tmp/team-machine-policy-probe",
                "cargo build --release --target-dir=/Users/alex/team-machine/target"
            )
            .is_block()
        );
        assert!(
            !eval(
                "/private/tmp/team-machine-policy-probe",
                "CARGO_TARGET_DIR=/Users/alex/.cache/team-machine-backlog-target cargo test --bin tm"
            )
            .is_block()
        );
        assert!(!eval(
            primary,
            "CARGO_TARGET_DIR=/tmp/team-machine-deploy cargo build --release --manifest-path /tmp/source/Cargo.toml"
        )
        .is_block());

        assert!(
            eval(
                worktree,
                "CARGO_TARGET_DIR=/Users/alex/team-machine/target cargo build --release"
            )
            .is_block()
        );
        assert!(eval(worktree, "make daemon-restart").is_block());
        assert!(!eval(worktree, "cargo build --release").is_block());
    }

    #[test]
    fn named_restore_of_foreign_authored_dirty_tracked_path_blocks_under_author_evidence() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("primary");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("foreign.txt"), "committed\n").unwrap();
        std::fs::write(repo.join("clean.txt"), "clean committed\n").unwrap();
        std::fs::write(repo.join("unobserved.txt"), "unobserved committed\n").unwrap();
        git(&["add", "foreign.txt", "clean.txt", "unobserved.txt"]);
        git(&["commit", "-qm", "track files"]);

        std::fs::write(repo.join("foreign.txt"), "actor-A uncommitted\n").unwrap();
        record_dirty_owner(&repo, "foreign.txt", "session_a").unwrap();

        std::fs::write(repo.join("unobserved.txt"), "unobserved uncommitted\n").unwrap();

        let cwd = repo.to_str().unwrap();
        let policy = recommended_guardrails();

        let eval_with_caller = |command: &str, caller_session: &str| {
            evaluate_hook_with_caller(
                &policy,
                "PreToolUse",
                Some("Bash"),
                command,
                Path::new(cwd),
                Some(PrivilegeCaller::from_session(caller_session)),
            )
        };

        let block_restore = eval_with_caller("git restore foreign.txt", "session_b");
        assert!(block_restore.is_block(), "foreign restore must be blocked");
        assert!(
            block_restore
                .reason
                .as_deref()
                .unwrap()
                .contains("authored by session `session_a`"),
            "block reason must name the recorded author"
        );

        let block_checkout = eval_with_caller("git checkout -- foreign.txt", "session_b");
        assert!(
            block_checkout.is_block(),
            "foreign checkout must be blocked"
        );

        // chained, quoted and configured forms name the same path
        let outside = root.path().to_str().unwrap();
        for chained in [
            format!("cd {cwd} && git checkout -- foreign.txt"),
            format!("cd {outside} && git -C primary restore 'foreign.txt'"),
            "git -c core.quotepath=off restore foreign.txt".to_string(),
            "git status; git restore \"foreign.txt\"".to_string(),
        ] {
            assert!(
                eval_with_caller(&chained, "session_b").is_block(),
                "{chained} must be blocked"
            );
        }

        let allow_self_restore = eval_with_caller("git restore foreign.txt", "session_a");
        assert!(
            !allow_self_restore.is_block(),
            "author's own cleanup must be allowed"
        );

        let allow_self_checkout = eval_with_caller("git checkout -- foreign.txt", "session_a");
        assert!(
            !allow_self_checkout.is_block(),
            "author's own checkout cleanup must be allowed"
        );

        let grok_payload_b = serde_json::json!({
            "hookEventName": "pre_tool_use",
            "hook_event_name": "PreToolUse",
            "toolName": "run_terminal_command",
            "toolInput": { "command": "git restore foreign.txt" },
            "sessionId": "session_b",
            "cwd": cwd,
        });
        let grok_denial = grok_hook_denial(&grok_payload_b, &policy, Path::new(cwd));
        assert!(grok_denial.is_some(), "grok hook must deny foreign restore");

        record_dirty_owner(&repo, "foreign.txt", "session_b").unwrap();
        let block_mixed_c = eval_with_caller("git restore foreign.txt", "session_c");
        assert!(
            block_mixed_c.is_block(),
            "mixed writes must block foreign Actor C"
        );
        assert!(
            block_mixed_c
                .reason
                .as_deref()
                .unwrap()
                .contains("session(s) `session_a, session_b`")
                || block_mixed_c
                    .reason
                    .as_deref()
                    .unwrap()
                    .contains("authored by sessions `session_a, session_b`"),
            "block reason must name both foreign authors: {:?}",
            block_mixed_c.reason
        );

        let block_mixed_a = eval_with_caller("git restore foreign.txt", "session_a");
        assert!(
            block_mixed_a.is_block(),
            "mixed writes must block Actor A from discarding co-tenant Actor B's work"
        );
        assert!(
            block_mixed_a
                .reason
                .as_deref()
                .unwrap()
                .contains("session `session_b`"),
            "block reason must name co-tenant author session_b: {:?}",
            block_mixed_a.reason
        );

        let allow_unobserved = eval_with_caller("git restore unobserved.txt", "session_b");
        assert!(
            !allow_unobserved.is_block(),
            "unobserved writes stay allowed (no guessing)"
        );

        let allow_clean = eval_with_caller("git restore clean.txt", "session_b");
        assert!(!allow_clean.is_block(), "clean-path restore stays allowed");

        let allow_status = eval_with_caller("git status --short", "session_b");
        assert!(!allow_status.is_block(), "status stays allowed");

        let block_whole_tree = eval_with_caller("git restore .", "session_a");
        assert!(
            block_whole_tree.is_block(),
            "whole-tree restore stays blocked"
        );

        set_session_ended(|id| id.starts_with("ended-"));
        std::fs::write(repo.join("foreign.txt"), "ended author's edit\n").unwrap();
        prune_dirty_owners(&repo, Some("session_a")).unwrap();
        prune_dirty_owners(&repo, Some("session_b")).unwrap();
        record_dirty_owner(&repo, "foreign.txt", "ended-session").unwrap();
        assert!(!eval_with_caller("git restore foreign.txt", "session_b").is_block());
        record_dirty_owner(&repo, "foreign.txt", "session_a").unwrap();
        assert!(eval_with_caller("git restore foreign.txt", "session_b").is_block());
    }

    #[test]
    fn named_restore_staged_only_stays_allowed_while_worktree_stays_blocked() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("primary");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("foreign.txt"), "committed\n").unwrap();
        git(&["add", "foreign.txt"]);
        git(&["commit", "-qm", "track foreign"]);

        std::fs::write(repo.join("foreign.txt"), "actor-A uncommitted\n").unwrap();
        record_dirty_owner(&repo, "foreign.txt", "session_a").unwrap();

        let cwd = repo.to_str().unwrap();
        let policy = recommended_guardrails();
        let eval_with_caller = |command: &str, caller_session: &str| {
            evaluate_hook_with_caller(
                &policy,
                "PreToolUse",
                Some("Bash"),
                command,
                Path::new(cwd),
                Some(PrivilegeCaller::from_session(caller_session)),
            )
        };

        for staged_only in [
            "git restore --staged foreign.txt",
            "git restore -S foreign.txt",
            "git restore --source=HEAD --staged foreign.txt",
            "git restore --staged -- foreign.txt",
            "git restore -SsHEAD foreign.txt",
            "git restore -Ss HEAD foreign.txt",
            "git restore -S -sSW foreign.txt",
        ] {
            assert!(
                !eval_with_caller(staged_only, "session_b").is_block(),
                "{staged_only} must stay allowed (index-only, worktree preserved)"
            );
        }

        for worktree in [
            "git restore foreign.txt",
            "git restore --worktree foreign.txt",
            "git restore -W foreign.txt",
            "git restore --staged --worktree foreign.txt",
            "git restore -S -W foreign.txt",
            "git restore --staged -WsHEAD foreign.txt",
            "git restore -S -WsHEAD foreign.txt",
            "git restore -SWsHEAD foreign.txt",
            "git restore -SWs HEAD foreign.txt",
        ] {
            assert!(
                eval_with_caller(worktree, "session_b").is_block(),
                "{worktree} must stay blocked (discards foreign worktree dirt)"
            );
        }

        let linked = root.path().join("linked");
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["worktree", "add", linked.to_str().unwrap()])
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git worktree add linked");
        assert!(
            find_primary_repo_root(&linked).is_none(),
            "linked tree selects no primary root"
        );
        let eval_linked = |command: &str| {
            evaluate_hook_with_caller(
                &policy,
                "PreToolUse",
                Some("Bash"),
                command,
                Path::new(linked.to_str().unwrap()),
                Some(PrivilegeCaller::from_session("session_b")),
            )
        };
        assert!(
            !eval_linked("git restore foreign.txt").is_block(),
            "linked-tree restore stays outside the primary guard"
        );
    }
}
