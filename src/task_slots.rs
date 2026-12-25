use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::authorization::{self, Actor, ActorKind};
use crate::commands::federated::DaemonClient;
use crate::config_engine::OptionValue;
use crate::launch_attempt::{self, Attempt};
use crate::session::{self, SessionRecord};
use crate::tasks::{self, TaskRecord, TaskStatus};

pub(crate) const SERIES_FENCE_ENV: &str = "TM_TASK_SERIES_FENCE";

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Placement {
    #[default]
    Fleet,
    Machine,
    Workspace,
    Named(String),
}

impl Placement {
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Fleet => "fleet",
            Self::Machine => "machine",
            Self::Workspace => "workspace",
            Self::Named(name) => name,
        }
    }
}

impl std::fmt::Display for Placement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<Placement> for String {
    fn from(placement: Placement) -> Self {
        match placement {
            Placement::Named(name) => name,
            placement => placement.as_str().into(),
        }
    }
}

impl TryFrom<String> for Placement {
    type Error = anyhow::Error;

    fn try_from(value: String) -> Result<Self> {
        value.parse()
    }
}

impl std::str::FromStr for Placement {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        let value = value.trim();
        match value {
            "fleet" => Ok(Self::Fleet),
            "machine" | "lead" => Ok(Self::Machine),
            "workspace" => Ok(Self::Workspace),
            _ => {
                ensure!(
                    value != "inherit" && !value.is_empty() && !value.contains(char::is_control),
                    "placement must be fleet, machine, workspace, or a machine or group name"
                );
                Ok(Self::Named(value.into()))
            }
        }
    }
}

pub(crate) fn parse_task_placement(value: Option<&str>) -> Result<Option<Option<Placement>>> {
    value
        .map(|value| {
            if value.trim() == "inherit" {
                Ok(None)
            } else {
                value.parse().map(Some)
            }
        })
        .transpose()
}

#[derive(Debug, Clone, PartialEq, Eq, clap::Args)]
pub struct SlotsArgs {
    /// Lane task whose immediate children are series. Omit to list all slot rules.
    lane: Option<String>,
    /// Number of workers. Zero pauses new launches.
    #[arg(long)]
    limit: Option<usize>,
    /// Remove the saved rule.
    #[arg(long, requires = "lane", conflicts_with_all = ["limit", "compact_at", "preview"])]
    remove: bool,
    /// Runner group for each worker.
    #[arg(long, requires = "limit")]
    group: Option<String>,
    /// Ordered launch selectors for each worker.
    #[arg(
        long,
        value_name = "SELECTOR",
        value_delimiter = ',',
        requires = "limit",
        conflicts_with = "group"
    )]
    who: Vec<crate::launch_shorthand::LaunchSelector>,
    /// Only draw models good for this word, such as `video` (repeatable).
    #[arg(long, value_name = "WORD", requires = "limit")]
    need: Vec<String>,
    /// General effort level for each worker (`light`, `standard`, `hard`, `max`), mapped per model.
    #[arg(long, short, requires = "limit")]
    effort: Option<String>,
    /// Default compaction threshold in tokens. Use 0 or none to clear it.
    #[arg(long, requires = "lane", value_name = "TOKENS", value_parser = parse_slot_compact_at)]
    compact_at: Option<u64>,
    /// Explicit permission set to delegate to each worker.
    #[arg(long, requires = "limit")]
    permissions: Option<String>,
    /// Documented owner authority for a model tier when launch policy requires it.
    #[arg(long, requires = "limit")]
    tier_authority: Option<String>,
    /// Lane's default shell execution target, or local.
    #[arg(long, requires = "limit")]
    execution_target: Option<String>,
    /// Default worker placement (fleet, machine, workspace, or a machine or group). A series inherits its nearest task setting first.
    #[arg(long, requires = "limit")]
    placement: Option<Placement>,
    /// Staff this lane with `rules/<name>.ts` instead of `rules/staffing.ts`.
    #[arg(long, requires = "limit")]
    staffing: Option<String>,
    /// Upper bound on the staffing rule's limit.
    #[arg(long, requires_all = ["limit", "staffing"])]
    max: Option<usize>,
    /// Lead's slug, session ID or qualified profile. Defaults to the calling agent.
    #[arg(long, requires = "limit")]
    lead: Option<String>,
    /// Release one or more series for first staffing. With --preview, show the result without saving.
    #[arg(long, requires = "lane", value_name = "ID", value_delimiter = ',', conflicts_with_all = ["remove", "limit", "compact_at"])]
    release_series: Vec<String>,
    /// Show which series the rule could launch without saving changes.
    #[arg(long)]
    preview: bool,
}

fn parse_slot_compact_at(value: &str) -> Result<u64, std::num::ParseIntError> {
    match value {
        "none" => Ok(0),
        value => value.parse(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Rule {
    pub(crate) lane: String,
    lead: String,
    dir: PathBuf,
    limit: usize,
    group: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    who: Vec<crate::launch_shorthand::LaunchSelector>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    need: Vec<String>,
    effort: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compact_at: Option<NonZeroU64>,
    #[serde(default)]
    permissions: Option<String>,
    #[serde(default)]
    tier_authority: Option<String>,
    execution_target: Option<String>,
    #[serde(flatten)]
    placement: RulePlacement,
    #[serde(alias = "workflow")]
    staffing: Option<String>,
    max: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PublishedRule {
    lead: String,
    limit: usize,
    group: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    who: Vec<crate::launch_shorthand::LaunchSelector>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    need: Vec<String>,
    effort: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compact_at: Option<NonZeroU64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    permissions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tier_authority: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    execution_target: Option<String>,
    #[serde(flatten)]
    placement: RulePlacement,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "workflow")]
    staffing: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max: Option<usize>,
    #[serde(default)]
    updated_at: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct RulePlacement {
    #[serde(default)]
    placement: Option<Placement>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    in_place: bool,
}

impl RulePlacement {
    fn value(&self) -> &Placement {
        self.placement.as_ref().unwrap_or(if self.in_place {
            &Placement::Workspace
        } else {
            &Placement::Fleet
        })
    }
}

impl Rule {
    fn worker_permissions<'a>(
        &'a self,
        snapshot: &'a crate::config_engine::EffectiveConfigSnapshot,
    ) -> Result<&'a str> {
        self.permissions
            .as_deref()
            .or_else(|| snapshot.default_launch_permissions())
            .context("task slots require explicit permissions or authorization.default_permissions")
    }

    pub(crate) fn max_launches(&self) -> usize {
        self.max.unwrap_or(self.limit).max(1)
    }

    fn permits_pending_launch(&self, other: &Self, required_slots: usize, same_lead: bool) -> bool {
        self.lane == other.lane
            && (self.lead == other.lead || same_lead)
            && self.dir == other.dir
            && self.limit > 0
            && self.limit >= other.limit.min(required_slots)
            && self.max.unwrap_or(self.limit) >= required_slots
            && self.group == other.group
            && self.who == other.who
            && self.need == other.need
            && self.effort == other.effort
            && self.compact_at == other.compact_at
            && self.permissions == other.permissions
            && self.tier_authority == other.tier_authority
            && self.execution_target == other.execution_target
            && self.placement.value() == other.placement.value()
            && self.staffing == other.staffing
    }

    fn names_lead(&self, id: &str, slug: Option<&str>, agent: Option<&str>) -> bool {
        let selector = self.lead.as_str();
        if selector.contains(':') {
            agent == Some(selector)
        } else if crate::session_id::is_canonical(selector) {
            id == selector
        } else {
            slug == Some(selector)
        }
    }

    fn to_published_value(&self) -> Result<serde_json::Value> {
        Ok(serde_json::to_value(PublishedRule {
            lead: self.lead.clone(),
            limit: self.limit,
            group: self.group.clone(),
            who: self.who.clone(),
            need: self.need.clone(),
            effort: self.effort.clone(),
            compact_at: self.compact_at,
            permissions: self.permissions.clone(),
            tier_authority: self.tier_authority.clone(),
            execution_target: self.execution_target.clone(),
            placement: RulePlacement {
                placement: Some(self.placement.value().clone()),
                in_place: false,
            },
            staffing: self.staffing.clone(),
            max: self.max,
            updated_at: 0,
        })?)
    }

    fn from_task(dir: &Path, task: &TaskRecord) -> Option<Self> {
        let value = task.slot_rule()?;
        let published: PublishedRule = serde_json::from_value(value.clone()).ok()?;
        Some(Self {
            lane: task.id.clone(),
            lead: published.lead,
            dir: dir.to_path_buf(),
            limit: published.limit,
            group: published.group,
            who: published.who,
            need: published.need,
            effort: published.effort,
            compact_at: published.compact_at,
            permissions: published.permissions,
            tier_authority: published.tier_authority,
            execution_target: published.execution_target,
            placement: RulePlacement {
                placement: Some(published.placement.value().clone()),
                in_place: false,
            },
            staffing: published.staffing,
            max: published.max,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Pending {
    series: String,
    token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    machine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reserved_at_ms: Option<u64>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RuntimeState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<Pending>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    in_flight: Vec<Pending>,
    #[serde(default)]
    settled_at: BTreeMap<String, u64>,
    #[serde(default)]
    last_error: Option<LaunchError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct LaunchError {
    series: Option<String>,
    message: String,
    at_ms: u64,
}

impl LaunchError {
    fn new(series: Option<&str>, message: &str, at_ms: u64) -> Self {
        Self {
            series: series.map(str::to_owned),
            message: sanitize_slot_preview_reason(message),
            at_ms,
        }
    }

    fn resolved_by(&self, series: &str) -> bool {
        self.series.as_deref().is_none_or(|failed| failed == series)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub(crate) struct SeriesFence {
    #[schema(value_type = Object)]
    rule: Rule,
    children: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    required_slots: Option<usize>,
    #[serde(default)]
    lead_machine: Option<String>,
    #[serde(default)]
    #[schema(value_type = String)]
    placement: Placement,
}

pub(crate) type Snapshot = (PathBuf, Arc<Vec<Arc<TaskRecord>>>);

#[derive(Default, Serialize)]
pub(crate) struct LivePreview {
    lead_session_id: String,
    rule_updated_at: Option<u64>,
    limit: usize,
    occupied: usize,
    in_flight: Vec<String>,
    ready: Vec<serde_json::Value>,
    pub(crate) last_launch_error: Option<LaunchError>,
}

impl LivePreview {
    pub(crate) fn accept_launch(&mut self, series: &str, pending: bool) {
        self.ready
            .retain(|item| item["task"].as_str() != Some(series));
        self.occupied += 1;
        if pending {
            self.in_flight.push(series.into());
        } else if self
            .last_launch_error
            .as_ref()
            .is_some_and(|error| error.resolved_by(series))
        {
            self.last_launch_error = None;
        }
    }
}

pub(crate) struct Launch {
    pub lane: String,
    pub cwd: String,
    pub fence: SeriesFence,
    pub actor: Actor,
    pub slug: String,
    pub series: String,
    pub launch: crate::commands::spawn::LaunchSpec,
    pub placement: Placement,
    pub shared_lane: bool,
    pub vacancies: usize,
    pub prior_sessions: Vec<(String, Option<u64>)>,
    pub task_record: String,
    pub prompt: String,
}

fn dir() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join("task-slots"))
}

fn rule_path(lane: &str) -> Result<PathBuf> {
    crate::paths::validate_task_id(lane)?;
    Ok(dir()?.join(format!("{lane}.json")))
}

fn write(path: &Path, value: &impl Serialize) -> Result<()> {
    crate::paths::atomic_write_private(path, &serde_json::to_vec_pretty(value)?)
}

fn load_rule(task_dir: &Path, lane: &str) -> Result<Option<Rule>> {
    match tasks::load_record_for_read(task_dir, lane) {
        Ok(task) => stored_rule(task_dir, &task),
        Err(_) => crate::paths::read_json_opt(&rule_path(lane)?),
    }
}

fn stored_rule(task_dir: &Path, task: &TaskRecord) -> Result<Option<Rule>> {
    if task.extra.contains_key(tasks::TASK_SLOTS_EXTRA_KEY) {
        return Ok(Rule::from_task(task_dir, task));
    }
    crate::paths::read_json_opt(&rule_path(&task.id)?)
}

fn local_file_rules() -> Result<Vec<(Rule, u64)>> {
    let entries = match fs::read_dir(dir()?) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut rules = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            let mtime_ms = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
                .unwrap_or_else(session::now_ms);
            match crate::paths::read_json_opt::<Rule>(&path) {
                Ok(Some(rule)) => rules.push((rule, mtime_ms)),
                Err(error) => tracing::warn!("{error:#}"),
                Ok(None) => {}
            }
        }
    }
    Ok(rules)
}

pub(crate) fn local_rule_lanes() -> BTreeSet<(PathBuf, String)> {
    local_file_rules()
        .unwrap_or_default()
        .into_iter()
        .map(|(rule, _)| (rule.dir, rule.lane))
        .collect()
}

fn valid_slug(slug: &str) -> bool {
    !crate::session_id::is_canonical(slug)
        && crate::title::slugify_explicit(slug).as_deref() == Some(slug)
        && crate::names::validate_explicit_slug(slug).is_ok()
}

fn task_id_slug_suffix(task_id: &str) -> String {
    let stripped = task_id.strip_prefix("t-").unwrap_or(task_id);
    let tail = stripped
        .rsplit('-')
        .find(|part| !part.is_empty())
        .unwrap_or(stripped);
    let raw = if stripped.len() <= 12 || tail.len() < 3 {
        stripped
    } else {
        tail
    };
    let cleaned = crate::title::slugify_explicit(raw).unwrap_or_else(|| "task".into());
    const MAX_SUFFIX: usize = 12;
    if cleaned.len() <= MAX_SUFFIX {
        cleaned
    } else {
        let start = cleaned.len() - MAX_SUFFIX;
        let trimmed = cleaned[start..].trim_start_matches('-');
        if trimmed.is_empty() {
            "task".into()
        } else {
            trimmed.to_string()
        }
    }
}

fn fit_slug_head(words: &[&str], budget: usize) -> String {
    if budget == 0 {
        return String::new();
    }
    let mut end = words.len();
    while end > 1 {
        let len = words[..end].iter().map(|w| w.len()).sum::<usize>() + (end - 1);
        if len <= budget {
            return words[..end].join("-");
        }
        end -= 1;
    }
    let first = words[0];
    first[..first.len().min(budget)]
        .trim_end_matches('-')
        .to_string()
}

fn derived_series_slug(title: &str, task_id: &str) -> String {
    let suffix = task_id_slug_suffix(task_id);
    let base = crate::title::slugify_explicit(title).unwrap_or_else(|| "series".into());
    let words: Vec<&str> = base.split('-').filter(|w| !w.is_empty()).collect();
    let words = if words.is_empty() {
        vec!["series"]
    } else {
        words
    };
    let max_chars = crate::title::SESSION_SLUG_MAX_CHARS;
    let build = |prefix_words: &[&str]| -> String {
        let budget = max_chars.saturating_sub(suffix.len() + 1);
        let head = fit_slug_head(prefix_words, budget);
        if head.is_empty() {
            suffix.chars().take(max_chars).collect()
        } else {
            format!("{head}-{suffix}")
        }
    };
    let candidate = build(&words);
    if valid_slug(&candidate) {
        return candidate;
    }
    let mut prefixed = Vec::with_capacity(words.len() + 1);
    prefixed.push("s");
    prefixed.extend_from_slice(&words);
    let candidate = build(&prefixed);
    if valid_slug(&candidate) {
        return candidate;
    }
    build(&["series"])
}

fn series_slug<'a>(task: &'a TaskRecord, has_pieces: bool) -> Option<Cow<'a, str>> {
    match task.assignees.as_slice() {
        [slug] if valid_slug(slug) => Some(Cow::Borrowed(slug.as_str())),
        [] if has_pieces => Some(Cow::Owned(derived_series_slug(&task.title, &task.id))),
        _ => None,
    }
}

fn series_matches_slug(series: &TaskRecord, slug: &str) -> bool {
    match series.assignees.as_slice() {
        [assigned] => assigned == slug,
        [] => derived_series_slug(&series.title, &series.id) == slug,
        _ => false,
    }
}

fn local_live_sessions() -> Result<Vec<SessionRecord>> {
    session::list_stored_live_records(session::ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })
}

const LEAD_RESOLUTION_ERROR_PREFIXES: &[&str] =
    &["no live lead for lane `", "ambiguous live leads for lane `"];

fn default_live_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct LiveSessionRef {
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) slug: Option<String>,
    pub(crate) agent: Option<String>,
    #[serde(default)]
    pub(crate) machine_id: Option<String>,
    #[serde(default)]
    pub(crate) parent_id: Option<String>,
    launch_receipt: Option<SlotLaunchReceipt>,
    #[serde(default = "default_live_true")]
    pub(crate) live: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct SlotLaunchReceipt {
    task_id: Option<String>,
}

struct LaneWorker<'a> {
    id: &'a str,
    slug: Option<&'a str>,
    parent_id: Option<&'a str>,
    launch_task: Option<&'a str>,
    local: Option<&'a SessionRecord>,
}

fn lane_workers<'a>(
    lead: &str,
    local: &'a [SessionRecord],
    fleet: &'a [LiveSessionRef],
) -> Vec<LaneWorker<'a>> {
    let mut workers: HashMap<_, _> = fleet
        .iter()
        .filter(|record| record.live)
        .map(|record| {
            let id = record.id.as_str();
            let worker = LaneWorker {
                id,
                slug: record.slug.as_deref(),
                parent_id: record.parent_id.as_deref(),
                launch_task: record
                    .launch_receipt
                    .as_ref()
                    .and_then(|r| r.task_id.as_deref()),
                local: None,
            };
            (id, worker)
        })
        .collect();
    for record in local {
        let id = record.id.as_str();
        workers.insert(
            id,
            LaneWorker {
                id,
                slug: record.slug.as_deref(),
                parent_id: record.parent_id.as_deref(),
                launch_task: record
                    .launch_receipt
                    .as_ref()
                    .and_then(|r| r.task_id.as_deref()),
                local: Some(record),
            },
        );
    }
    let edges: Vec<_> = workers
        .values()
        .map(|worker| (worker.id, worker.parent_id))
        .collect();
    session::descendant_depths(lead, &edges)
        .into_iter()
        .filter_map(|(id, _)| workers.remove(id.as_str()))
        .collect()
}

#[derive(Clone)]
pub(crate) struct FleetLiveSessions {
    sessions: Vec<LiveSessionRef>,
    complete: bool,
}

pub(crate) fn read_fleet_live_sessions() -> Option<FleetLiveSessions> {
    let (sessions, complete) = crate::fleet_state::read_live_sessions::<LiveSessionRef>()?;
    Some(FleetLiveSessions {
        sessions: sessions
            .into_iter()
            .filter(|session| session.live)
            .collect(),
        complete,
    })
}

fn live_slugs<'a>(local: &'a [SessionRecord], fleet: &'a [LiveSessionRef]) -> BTreeSet<&'a str> {
    local
        .iter()
        .filter(|record| session::is_record_live(record))
        .filter_map(|record| record.slug.as_deref())
        .chain(
            fleet
                .iter()
                .filter(|record| record.live)
                .filter_map(|record| record.slug.as_deref()),
        )
        .collect()
}

fn owns_ref(lane: &TaskRecord, session_id: &str, slug: Option<&str>) -> bool {
    lane.claimed_by.as_deref() == Some(session_id)
        || lane
            .assignees
            .iter()
            .any(|assignee| assignee == session_id || slug == Some(assignee.as_str()))
}

fn assignee_matches(lane: &TaskRecord, session_id: &str, slug: Option<&str>) -> bool {
    lane.assignees
        .iter()
        .any(|assignee| assignee == session_id || slug == Some(assignee.as_str()))
}

#[derive(Debug)]
enum LeadResolution<'a> {
    Local {
        lead: &'a SessionRecord,
        rebound: bool,
    },
    Remote {
        lead_machine: Option<String>,
        lead_id: String,
        lead_slug: Option<String>,
        lead_agent: Option<String>,
        rebound: bool,
    },
    Ambiguous(Vec<String>),
    Missing,
    NotLocal,
}

impl<'a> LeadResolution<'a> {
    fn status_label(&self) -> &'static str {
        match self {
            Self::Local { rebound: false, .. } => "live",
            Self::Local { rebound: true, .. } => "rebound",
            Self::Remote { rebound: false, .. } => "remote",
            Self::Remote { rebound: true, .. } => "remote_rebound",
            Self::Ambiguous(_) => "ambiguous",
            Self::Missing => "missing",
            Self::NotLocal => "not_local",
        }
    }

    fn resolved_lead_label(&self) -> Option<String> {
        match self {
            Self::Local { lead, .. } => Some(lead.slug.clone().unwrap_or_else(|| lead.id.clone())),
            Self::Remote {
                lead_id, lead_slug, ..
            } => Some(lead_slug.clone().unwrap_or_else(|| lead_id.clone())),
            Self::Ambiguous(_) | Self::Missing | Self::NotLocal => None,
        }
    }

    fn selected_identity(&self) -> Option<(&str, Option<&str>)> {
        match self {
            Self::Local { lead, .. } => Some((&lead.id, lead.agent.as_deref())),
            Self::Remote {
                lead_id,
                lead_agent,
                ..
            } => Some((lead_id, lead_agent.as_deref())),
            Self::Missing | Self::Ambiguous(_) | Self::NotLocal => None,
        }
    }

    fn error_message(&self, rule: &Rule) -> Option<String> {
        match self {
            Self::Missing => Some(format!(
                "no live lead for lane `{}`: configured lead `{}` is not live and the lane has no live claim holder or assignee",
                rule.lane, rule.lead
            )),
            Self::Ambiguous(ids) => Some(format!(
                "ambiguous live leads for lane `{}` with configured lead `{}` ({})",
                rule.lane,
                rule.lead,
                ids.join(", ")
            )),
            Self::Local { .. } | Self::Remote { .. } | Self::NotLocal => None,
        }
    }
}

fn is_lead_resolution_error(message: &str) -> bool {
    LEAD_RESOLUTION_ERROR_PREFIXES
        .iter()
        .any(|prefix| message.starts_with(prefix))
}

fn resolve_lane_lead<'a>(
    rule: &Rule,
    lane: &TaskRecord,
    local_sessions: &'a [SessionRecord],
    fleet_sessions: &impl Fn() -> Option<FleetLiveSessions>,
    local_machine_id: &str,
) -> LeadResolution<'a> {
    let local_live: Vec<&SessionRecord> = local_sessions
        .iter()
        .filter(|record| session::is_record_live(record))
        .collect();
    let local_ids: HashSet<&str> = local_live.iter().map(|r| r.id.as_str()).collect();
    let fleet = fleet_sessions();
    let remote = || {
        fleet
            .iter()
            .flat_map(|census| &census.sessions)
            .filter(|r| {
                r.live
                    && r.machine_id.as_deref() != Some(local_machine_id)
                    && !local_ids.contains(r.id.as_str())
            })
    };
    let configured_local = local_live
        .iter()
        .copied()
        .filter(|r| rule.names_lead(&r.id, r.slug.as_deref(), r.agent.as_deref()))
        .map(|lead| {
            (
                lead.id.as_str(),
                LeadResolution::Local {
                    lead,
                    rebound: false,
                },
            )
        });
    let configured_remote = remote()
        .filter(|r| rule.names_lead(&r.id, r.slug.as_deref(), r.agent.as_deref()))
        .map(|lead| {
            (
                lead.id.as_str(),
                LeadResolution::Remote {
                    lead_machine: lead.machine_id.clone(),
                    lead_id: lead.id.clone(),
                    lead_slug: lead.slug.clone(),
                    lead_agent: lead.agent.clone(),
                    rebound: false,
                },
            )
        });
    let mut configured: Vec<_> = configured_local.chain(configured_remote).collect();
    configured.sort_unstable_by_key(|(id, _)| *id);
    configured.dedup_by_key(|(id, _)| *id);
    if configured.len() > 1 && !rule.lead.contains(':') {
        let has_owner = configured
            .iter()
            .any(|(id, _)| owns_ref(lane, id, Some(&rule.lead)));
        if has_owner {
            configured.retain(|(id, _)| owns_ref(lane, id, Some(&rule.lead)));
        }
    }
    match configured.len() {
        0 => {}
        1 => return configured.pop().unwrap().1,
        _ => {
            return LeadResolution::Ambiguous(
                configured
                    .into_iter()
                    .map(|(id, _)| id.to_owned())
                    .collect(),
            );
        }
    }

    if let Some(holder) = lane.claimed_by.as_deref() {
        if let Some(lead) = local_live.iter().copied().find(|r| r.id == holder) {
            return LeadResolution::Local {
                lead,
                rebound: true,
            };
        }
        if let Some(remote) = remote().find(|r| r.id == holder) {
            return LeadResolution::Remote {
                lead_machine: remote.machine_id.clone(),
                lead_id: remote.id.clone(),
                lead_slug: remote.slug.clone(),
                lead_agent: remote.agent.clone(),
                rebound: true,
            };
        }
        if fleet.as_ref().is_none_or(|census| !census.complete) {
            return LeadResolution::NotLocal;
        }
    }

    if rule.lead.contains(':') || crate::session_id::is_canonical(&rule.lead) {
        return if fleet.as_ref().is_some_and(|census| census.complete) {
            LeadResolution::Missing
        } else {
            LeadResolution::NotLocal
        };
    }

    let mut seen_local = HashSet::new();
    let mut local_owners = Vec::new();
    for &record in &local_live {
        if assignee_matches(lane, &record.id, record.slug.as_deref())
            && seen_local.insert(record.id.as_str())
        {
            local_owners.push(record);
        }
    }

    let mut seen_remote = HashSet::new();
    let mut remote_owners = Vec::new();
    for record in remote() {
        if assignee_matches(lane, &record.id, record.slug.as_deref())
            && seen_remote.insert(record.id.as_str())
        {
            remote_owners.push(record);
        }
    }

    match (local_owners.len(), remote_owners.len()) {
        (1, 0) => {
            let lead = local_owners[0];
            LeadResolution::Local {
                lead,
                rebound: true,
            }
        }
        (0, 1) => {
            let remote = remote_owners[0];
            LeadResolution::Remote {
                lead_machine: remote.machine_id.clone(),
                lead_id: remote.id.clone(),
                lead_slug: remote.slug.clone(),
                lead_agent: remote.agent.clone(),
                rebound: true,
            }
        }
        (0, 0) if fleet.as_ref().is_none_or(|census| !census.complete) => LeadResolution::NotLocal,
        (0, 0) => LeadResolution::Missing,
        _ => {
            let mut ids: Vec<String> = local_owners
                .iter()
                .map(|r| r.id.clone())
                .chain(remote_owners.iter().map(|r| r.id.clone()))
                .collect();
            ids.sort();
            ids.dedup();
            LeadResolution::Ambiguous(ids)
        }
    }
}

fn validate_rule_effort(rule: &Rule, cwd: &Path) -> Option<String> {
    if rule.limit == 0 {
        return None;
    }
    let snapshot = crate::config_engine::runtime_snapshot(cwd).ok()?;
    let engine = snapshot.engine.as_ref()?;
    if engine.value.effort_levels.is_empty() {
        return None;
    }
    if crate::config_engine::is_legacy_raw_effort(&rule.effort) {
        return None;
    }
    engine.value.validate_effort_level(&rule.effort).err()
}

/// a live session other than `id` that answers to `slug`.
pub(crate) fn slug_held_by_other(id: &str, slug: &str) -> Result<bool> {
    let other = |r_id: &str, r_slug: Option<&str>| r_id != id && r_slug == Some(slug);
    Ok(local_live_sessions()?
        .iter()
        .any(|r| session::is_record_live(r) && other(&r.id, r.slug.as_deref()))
        || read_fleet_live_sessions().is_some_and(|census| {
            census
                .sessions
                .iter()
                .any(|r| other(&r.id, r.slug.as_deref()))
        }))
}

pub(crate) fn rebind_renamed_lead(
    record: &SessionRecord,
    old_slug: Option<&str>,
    new_slug: &str,
) -> Result<usize> {
    if !valid_slug(new_slug) {
        return Ok(0);
    }
    let Some(old_slug) = old_slug.filter(|s| *s != new_slug) else {
        return Ok(0);
    };
    let mut updated = 0usize;
    let mut dirs = tasks::lookup_dirs_for_cwd(Path::new(&record.cwd));
    for (dir, _) in tasks::configured_project_lanes().unwrap_or_default() {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    let active = tasks::TaskFilter {
        include_terminal: false,
        bodies: false,
        ..tasks::TaskFilter::everything()
    };
    for dir in dirs {
        let Ok(rows) = tasks::scan_dir_indexed(&dir, None, &active) else {
            continue;
        };
        for task in rows {
            if task.status.is_terminal() {
                continue;
            }
            let Some(mut rule) = Rule::from_task(&dir, &task) else {
                continue;
            };
            if rule.lead != old_slug {
                continue;
            }
            rule.lead = new_slug.to_string();
            if let Err(error) =
                tasks::write_slot_rule_for_task(&dir, &task, rule.to_published_value()?)
            {
                tracing::warn!("rebind renamed slot rule {}: {error:#}", rule.lane);
                continue;
            }
            if task.assignees.iter().any(|a| a == old_slug) {
                let _ = tasks::apply_patch(
                    &dir,
                    &task.id,
                    tasks::TaskPatch {
                        add_assignees: vec![new_slug.to_string()],
                        remove_assignees: vec![old_slug.to_string()],
                        ..Default::default()
                    },
                );
            }
            if let Ok(path) = rule_path(&rule.lane) {
                let _ = write(&path, &rule);
            }
            updated += 1;
        }
    }
    Ok(updated)
}

pub(crate) fn summary_for_task_show(task: &TaskRecord) -> Option<String> {
    let value = task.slot_rule()?;
    let published: PublishedRule = serde_json::from_value(value.clone()).ok()?;
    if published.limit == 0 {
        return Some(format!("paused (limit 0, lead {})", published.lead));
    }
    let mut line = format!(
        "limit {} ({} / {}), lead {}",
        published.limit, published.group, published.effort, published.lead
    );
    let last_error = rule_path(&task.id)
        .ok()
        .and_then(|path| {
            crate::paths::read_json_opt::<RuntimeState>(&path.with_extension("state"))
                .ok()
                .flatten()
        })
        .and_then(|state| state.last_error);
    if let Some(error) = last_error {
        line.push_str(&format!(" [{}]", error.message));
    }
    Some(line)
}

fn owns(lane: &TaskRecord, lead: &SessionRecord) -> bool {
    owns_ref(lane, &lead.id, lead.slug.as_deref())
}

fn launch_cwd(dir: &Path, lead: &SessionRecord) -> Result<PathBuf> {
    let cwd = Path::new(&lead.cwd);
    if tasks::lookup_dirs_for_cwd(cwd).contains(&dir.to_path_buf()) {
        return Ok(cwd.to_path_buf());
    }
    crate::projects::configured_projects_present(None)?
        .into_iter()
        .map(|project| PathBuf::from(project.git_root.unwrap_or(project.cwd)))
        .find(|root| tasks::project_cache_dir_for_root(root) == dir)
        .with_context(|| {
            format!(
                "no configured project on this machine owns task lane {}",
                dir.display()
            )
        })
}

fn launch_config_cwd<'a>(cwd: &'a Path, lead: &'a SessionRecord) -> &'a Path {
    if cwd == Path::new(&lead.cwd) {
        session::config_resolution_cwd(lead)
    } else {
        cwd
    }
}

pub(crate) fn is_open_lane(dir: &Path, task: &TaskRecord) -> bool {
    !task.status.is_terminal() && Rule::from_task(dir, task).is_some()
}

pub(crate) fn lane_for_launch(
    cwd: &Path,
    id: &str,
    slug: Option<&str>,
    agent: Option<&str>,
) -> Option<String> {
    let mut active = Vec::new();
    let mut paused = Vec::new();
    let mut seen = HashSet::new();
    for (dir, rows) in active_task_rows(cwd) {
        for task in rows {
            if !seen.insert(task.id.clone()) {
                continue;
            }
            let Some(rule) = Rule::from_task(&dir, &task) else {
                continue;
            };
            if !rule.names_lead(id, slug, agent) {
                continue;
            }
            if rule.limit > 0 {
                active.push((rule.limit, task.priority, task.id));
            } else {
                paused.push(task.id);
            }
        }
    }
    active
        .into_iter()
        .min_by(|(a_limit, a_priority, a_id), (b_limit, b_priority, b_id)| {
            b_limit
                .cmp(a_limit)
                .then_with(|| b_priority.cmp(a_priority))
                .then_with(|| a_id.cmp(b_id))
        })
        .map(|(_, _, id)| id)
        .or_else(|| (paused.len() == 1).then(|| paused.remove(0)))
}

fn active_task_rows(cwd: &Path) -> Vec<(PathBuf, Vec<TaskRecord>)> {
    let active = tasks::TaskFilter {
        include_terminal: false,
        bodies: false,
        ..tasks::TaskFilter::everything()
    };
    let mut rows = Vec::new();
    match tasks::project_records_for_read(cwd, None, &active) {
        Ok(project) => rows.push(project),
        Err(error) => tracing::warn!(cwd = %cwd.display(), "read project task slots: {error:#}"),
    }
    if let Ok(global) = tasks::global_cache_dir()
        && !rows.iter().any(|(dir, _)| *dir == global)
    {
        match tasks::scan_dir_indexed(&global, None, &active) {
            Ok(tasks) => rows.push((global, tasks)),
            Err(error) => tracing::warn!("read global task slots: {error:#}"),
        }
    }
    rows
}

fn list_all_rules(cwd: &Path) -> Result<i32> {
    let sessions = local_live_sessions()?;
    let machine = crate::machine::Machine::load_or_init()?;
    let fleet_cache = std::sync::OnceLock::new();
    let get_fleet = || fleet_cache.get_or_init(read_fleet_live_sessions).clone();
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    for (dir, rows) in active_task_rows(cwd) {
        for task in &rows {
            if task.status.is_terminal() {
                continue;
            }
            let Some(rule) = Rule::from_task(&dir, task) else {
                continue;
            };
            if !seen.insert(rule.lane.clone()) {
                continue;
            }
            let resolution = resolve_lane_lead(&rule, task, &sessions, &get_fleet, machine.id());
            let mut state: RuntimeState =
                crate::paths::read_json_opt(&rule_path(&rule.lane)?.with_extension("state"))?
                    .unwrap_or_default();
            let _ = reconcile_state(&mut state, session::now_ms(), &HashSet::new(), false);
            let launch_dir = match &resolution {
                LeadResolution::Local { lead, .. } => launch_cwd(&rule.dir, lead).ok(),
                _ => None,
            };
            let effort_cwd = match (&resolution, launch_dir.as_deref()) {
                (LeadResolution::Local { lead, .. }, Some(dir)) => launch_config_cwd(dir, lead),
                _ => cwd,
            };
            let effort_error = validate_rule_effort(&rule, effort_cwd);
            let mut item = serde_json::json!({
                "lane": rule.lane,
                "title": task.title,
                "status": task.status.as_str(),
                "limit": rule.limit,
                "group": rule.group,
                "need": rule.need,
                "effort": rule.effort,
                "compact_at": rule.compact_at,
                "configured_lead": rule.lead,
                "lead": resolution.resolved_lead_label(),
                "lead_id": match &resolution {
                    LeadResolution::Local { lead, .. } => Some(&lead.id),
                    LeadResolution::Remote { lead_id, .. } => Some(lead_id),
                    _ => None,
                },
                "lead_status": resolution.status_label(),
                "last_launch_error": state.last_error,
            });
            if let Some(error) = resolution.error_message(&rule) {
                item["lead_error"] = serde_json::json!(error);
            }
            if let Some(error) = effort_error {
                item["effort_error"] = serde_json::json!(error);
            }
            entries.push(item);
        }
    }
    println!("{}", serde_json::to_string_pretty(&entries)?);
    tasks::flush_task_sync_notices();
    Ok(0)
}

fn slot_rule_stamp(task: &TaskRecord) -> Option<u64> {
    task.extra
        .get(tasks::TASK_SLOTS_EXTRA_KEY)
        .map(|value| value["updated_at"].as_u64().unwrap_or_default())
}

/// a lane task materialized in two project stores carries its slot rule in each copy and the copies never merge, so converge every copy on the newest published rule by `updated_at`.
fn converge_slot_rule_copies(primary: &Path, lane: &str) -> Result<()> {
    let dirs = tasks::lanes_holding_task(primary, lane)?;
    if dirs.len() < 2 {
        return Ok(());
    }
    let mut copies = Vec::new();
    for dir in dirs {
        match tasks::load_record_for_read(&dir, lane) {
            Ok(record) => copies.push((dir, record)),
            Err(error) => {
                tracing::warn!("slot rule copy in {}: {error:#}", dir.display());
            }
        }
    }
    let Some(newest) = copies
        .iter()
        .filter(|(_, record)| record.extra.contains_key(tasks::TASK_SLOTS_EXTRA_KEY))
        .max_by_key(|(_, record)| slot_rule_stamp(record))
        .and_then(|(_, record)| record.extra.get(tasks::TASK_SLOTS_EXTRA_KEY).cloned())
    else {
        return Ok(());
    };
    for (dir, record) in &copies {
        if record.extra.get(tasks::TASK_SLOTS_EXTRA_KEY) != Some(&newest) {
            // not the expected-record write: a cloud-backed copy reads through the cloud row while the mutate reloads the local fold, so their ownership fields legitimately differ and the strict check would refuse. the rule is the newest by stamp, the whole precondition.
            tasks::write_slot_rule(dir, lane, newest.clone(), None)?;
        }
    }
    Ok(())
}

fn propagate_slot_rule(primary: &Path, lane: &str, value: &serde_json::Value) -> Result<()> {
    for dir in tasks::lanes_holding_task(primary, lane)? {
        if dir == primary {
            continue;
        }
        tasks::write_slot_rule(&dir, lane, value.clone(), None)?;
    }
    Ok(())
}

pub(crate) fn run(args: SlotsArgs) -> Result<i32> {
    let cwd = std::env::current_dir()?;
    let Some(lane_arg) = args.lane.as_deref() else {
        ensure!(args.limit.is_none(), "pass a lane task ID with --limit");
        return list_all_rules(&cwd);
    };
    let (mut task_dir, lane) = tasks::locate_for_read(&cwd, lane_arg)?;
    converge_slot_rule_copies(&task_dir, &lane)?;
    // converging a cloud-backed copy drops the duplicate here, so the located copy may be gone: locate again.
    let task = match tasks::load_record_for_read(&task_dir, &lane) {
        Ok(task) => task,
        Err(_) => {
            let (dir, _) = tasks::locate_for_read(&cwd, lane_arg)?;
            task_dir = dir;
            tasks::load_record_for_read(&task_dir, &lane)?
        }
    };
    let previous = stored_rule(&task_dir, &task)?;
    if !args.release_series.is_empty() && !args.preview {
        let rule = previous.context("no slot rule configured for this lane")?;
        let actor = authorize_lane_write(&cwd, &task_dir, &task, &lane)?;
        let session = (actor.kind == ActorKind::AgentSession)
            .then(|| session::load_record_readonly(&actor.id))
            .transpose()?;
        ensure!(
            actor.kind.is_human()
                || session.as_ref().is_some_and(|session| {
                    rule.names_lead(
                        &session.id,
                        session.slug.as_deref(),
                        session.agent.as_deref(),
                    ) || owns(&task, session)
                }),
            "release series from the lane lead's session",
        );
        if let Some(hook) = crate::hooks::task::TaskDecision::load(
            tm_policy::hooks::HookEvent::TaskSlotsBefore,
            Some(&cwd),
            &actor,
        )? {
            hook.check(
                &actor,
                &[(&task_dir, &task)],
                None,
                serde_json::json!({
                    "release_series": args.release_series,
                }),
            )?;
        }
        tasks::release_slot_series(&task_dir, &lane, &args.release_series)?;
        println!("released {} for staffing", args.release_series.join(", "));
        tasks::flush_task_sync_notices();
        return Ok(0);
    }
    if args.limit.is_none() && args.compact_at.is_none() && !args.remove && !args.preview {
        println!("{}", serde_json::to_string_pretty(&previous)?);
        tasks::flush_task_sync_notices();
        return Ok(0);
    }
    let rule = if args.limit.is_some() || args.compact_at.is_some() || args.remove {
        let limit = args
            .limit
            .or(args.remove.then_some(0))
            .or_else(|| previous.as_ref().map(|rule| rule.limit))
            .context("pass --limit when creating a slot rule")?;
        let actor = authorize_lane_write(&cwd, &task_dir, &task, &lane)?;
        let input = RuleInput {
            limit,
            group: args.group,
            who: args.who,
            need: args.need,
            effort: args.effort,
            compact_at: args.compact_at,
            permissions: args.permissions,
            tier_authority: args.tier_authority,
            execution_target: args.execution_target,
            placement: args.placement.map(|placement| placement.to_string()),
            staffing: args.staffing,
            max: args.max,
            lead: args.lead,
            remove: args.remove,
        };
        configure_rule(
            Some(&cwd),
            &task_dir,
            &task,
            previous,
            &actor,
            input,
            args.preview,
        )?
    } else {
        Some(previous.context("no slot rule configured for this lane")?)
    };
    if args.preview
        && let Some(rule) = &rule
    {
        let payload = preview_rule(
            rule,
            &local_live_sessions()?,
            &cwd,
            true,
            &args.release_series,
        )?;
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        println!("{}", serde_json::to_string_pretty(&rule)?);
    }
    tasks::flush_task_sync_notices();
    Ok(0)
}

fn authorize_lane_write(
    cwd: &Path,
    task_dir: &Path,
    task: &TaskRecord,
    lane: &str,
) -> Result<Actor> {
    authorization::verify_send_process_identity(authorization::current_session().is_none())?;
    let now = session::now_ms();
    let actor = authorization::local_actor_for_cwd(now, cwd)?;
    let machine = crate::machine::Machine::load_or_init()?;
    let project = tasks::configured_project_lanes()?
        .into_iter()
        .find_map(|(dir, project)| (dir == *task_dir).then_some(project))
        .flatten()
        .or(task.project.clone())
        .or_else(|| {
            let project =
                crate::projects::ProjectRecord::derive_for_inventory(cwd, Some(machine.id()));
            project.git_root.as_deref().and_then(|root| {
                (tasks::project_cache_dir_for_root(Path::new(root)) == *task_dir)
                    .then_some(project.project_id)
            })
        });
    authorization::enforce(
        &actor,
        authorization::Action::TaskWrite,
        &authorization::Resource::task(lane, project, Some(machine.id().to_string())),
        now,
    )
    .map_err(|denied| anyhow::anyhow!("{}", denied.reason))?;
    Ok(actor)
}

pub(crate) fn preview_lane_rule(
    task_dir: &Path,
    lane: &str,
    candidate: Option<serde_json::Value>,
    release_series: &[String],
) -> Result<serde_json::Value> {
    let rule = match candidate {
        Some(value) => {
            let mut rule: Rule = serde_json::from_value(value).context("parse slot rule")?;
            ensure!(rule.lane == lane, "slot rule is for lane `{}`", rule.lane);
            rule.dir = task_dir.to_path_buf();
            rule
        }
        None => load_rule(task_dir, lane)?.context("no slot rule configured for this lane")?,
    };
    preview_rule(
        &rule,
        &local_live_sessions()?,
        task_dir,
        false,
        release_series,
    )
}

fn preview_rule(
    rule: &Rule,
    sessions: &[SessionRecord],
    cwd: &Path,
    route_remote: bool,
    release_series: &[String],
) -> Result<serde_json::Value> {
    let (mut subtree, terminal) = tasks::scan_subtree_indexed(&rule.dir, &rule.lane, true, false)?;
    for id in release_series {
        let series = subtree
            .iter_mut()
            .find(|record| &record.id == id)
            .with_context(|| format!("no open series `{id}` in lane `{}`", rule.lane))?;
        series.release_for_slots(&rule.lane)?;
    }
    let rows: Vec<_> = subtree.into_iter().map(Arc::new).collect();
    let machine = crate::machine::Machine::load_or_init()?;
    let fleet_cache = std::sync::OnceLock::new();
    let get_fleet = || fleet_cache.get_or_init(read_fleet_live_sessions).clone();
    let lane_task = rows.iter().find(|row| row.id == rule.lane).map(Arc::as_ref);
    let resolution =
        lane_task.map(|task| resolve_lane_lead(rule, task, sessions, &get_fleet, machine.id()));
    if let Some(LeadResolution::Remote { lead_machine, .. }) = &resolution {
        ensure!(route_remote, "the lane lead moved to another machine");
        let lead_machine = lead_machine
            .as_deref()
            .context("lane lead machine is unknown")?;
        crate::paths::validate_machine_id(lead_machine)?;
        let client = DaemonClient::load_fleet_with_timeout(Some(Duration::from_secs(3)))?;
        let mut query = reqwest::Url::parse("http://query.invalid/")?;
        query
            .query_pairs_mut()
            .append_pair("machine", lead_machine)
            .append_pair("rule", &serde_json::to_string(rule)?);
        if !release_series.is_empty() {
            query
                .query_pairs_mut()
                .append_pair("release_series", &release_series.join(","));
        }
        let mut payload: serde_json::Value = client.get_json_once_with_timeout(
            &format!(
                "/api/tasks/{}/slot-preview?{}",
                rule.lane,
                query.query().unwrap_or_default()
            ),
            Duration::from_secs(40),
        )?;
        if let Some(status) = match payload["lead_status"].as_str() {
            Some("live") => Some("remote"),
            Some("rebound") => Some("remote_rebound"),
            _ => None,
        } {
            payload["lead_status"] = serde_json::json!(status);
        }
        return Ok(payload);
    }
    let mut state: RuntimeState =
        crate::paths::read_json_opt(&rule_path(&rule.lane)?.with_extension("state"))?
            .unwrap_or_default();
    reconcile_state(&mut state, session::now_ms(), &HashSet::new(), false)?;
    let lead = match &resolution {
        Some(LeadResolution::Local { lead, .. }) => Some(*lead),
        _ => None,
    };
    let selection = lead
        .map(|lead| {
            select_with_terminal(
                rule,
                &rows,
                lead,
                sessions,
                &state,
                machine.id(),
                &|| get_fleet().map(|census| census.sessions),
                &terminal,
            )
        })
        .transpose()?
        .unwrap_or_default();
    let preview_actor = lead
        .map(|lead| {
            authorization::current_owned_session_actor(&lead.id, machine.id(), session::now_ms())
        })
        .transpose()?;
    let mut ready = Vec::with_capacity(selection.ready.len());
    for series in &selection.ready {
        ready.push(preview_series_json(
            rule,
            lead,
            preview_actor.as_ref(),
            series,
        ));
    }
    let launch_dir = lead.and_then(|lead| launch_cwd(&rule.dir, lead).ok());
    let effort_cwd = match (lead, launch_dir.as_deref()) {
        (Some(lead), Some(dir)) => launch_config_cwd(dir, lead),
        _ => cwd,
    };
    let effort_error = validate_rule_effort(rule, effort_cwd);
    let fleet = get_fleet();
    let now = session::now_ms();
    // a claim is stale only when the holder's own record says it exited; missing from a census proves nothing.
    let unseen: BTreeSet<&str> = rows
        .iter()
        .filter_map(|task| task.claimed_by.as_deref())
        .filter(|id| {
            !sessions
                .iter()
                .any(|record| record.id == *id && session::is_record_live(record))
                && !fleet
                    .as_ref()
                    .is_some_and(|census| census.sessions.iter().any(|record| record.id == *id))
        })
        .collect();
    let exited: HashMap<String, String> = std::thread::scope(|scope| {
        let lookups: Vec<_> = unseen
            .iter()
            .map(|id| {
                scope.spawn(move || {
                    let record = crate::commands::federated::resolve_session_record(id).ok()?;
                    let exited_at = record
                        .exited_at_ms
                        .filter(|_| record.state == crate::state::State::Exited)?;
                    Some((
                        id.to_string(),
                        format!(
                            "exited {} ago",
                            crate::commands::format_age(now.saturating_sub(exited_at))
                        ),
                    ))
                })
            })
            .collect();
        lookups
            .into_iter()
            .filter_map(|lookup| lookup.join().ok().flatten())
            .collect()
    });
    let tree = tree_findings(rule, &rows, &terminal, &exited, &selection);
    let parked: Vec<_> = rows
        .iter()
        .filter_map(|series| {
            let park = series.slot_park()?;
            (series.parent_id.as_deref() == Some(&rule.lane)).then(|| {
                serde_json::json!({
                    "task": series.id,
                    "by": park["by"],
                    "reason": park["reason"],
                })
            })
        })
        .collect();
    let next_launch = (selection.occupied < selection.limit)
        .then(|| {
            selection
                .ready
                .iter()
                .find(|series| series.decision.execution_target.is_some())
                .map(|series| &series.task.id)
        })
        .flatten();
    let mut payload = serde_json::json!({
        "configured_lead": rule.lead,
        "lead": resolution.as_ref().and_then(LeadResolution::resolved_lead_label),
        "lead_status": resolution.as_ref().map_or("missing", LeadResolution::status_label),
        "limit": selection.limit,
        "need": rule.need,
        "compact_at": rule.compact_at,
        "occupied": selection.occupied,
        "counted": selection.counted,
        "free": selection.limit.saturating_sub(selection.occupied),
        "in_flight": selection.in_flight,
        "ready": ready,
        "held": selection.held,
        "parked": parked,
        "next_launch": next_launch,
        "lane_hold": selection.lane_hold,
        "tree": tree,
        "last_launch_error": state.last_error,
    });
    if let Some(error) = resolution.as_ref().and_then(|res| res.error_message(rule)) {
        payload["lead_error"] = serde_json::json!(error);
    }
    if let Some(error) = effort_error {
        payload["effort_error"] = serde_json::json!(error);
    }
    Ok(payload)
}

fn tree_findings(
    rule: &Rule,
    rows: &[Arc<TaskRecord>],
    terminal: &BTreeSet<String>,
    exited: &HashMap<String, String>,
    selection: &Selection<'_>,
) -> Vec<String> {
    let tasks: HashMap<&str, &TaskRecord> = rows
        .iter()
        .map(|task| (task.id.as_str(), task.as_ref()))
        .collect();
    let mut children: HashMap<&str, Vec<&TaskRecord>> = HashMap::new();
    for row in rows {
        if let Some(parent) = row.parent_id.as_deref() {
            children.entry(parent).or_default().push(row);
        }
    }
    let kids = |id: &str| children.get(id).map(Vec::as_slice).unwrap_or_default();
    let done = |id: &str| {
        terminal.contains(id) || tasks.get(id).is_some_and(|task| task.status.is_terminal())
    };
    let mut out = Vec::new();
    let lane_children: Vec<&TaskRecord> = kids(&rule.lane)
        .iter()
        .copied()
        .filter(|task| task.slot_rule().is_none())
        .collect();
    let loose: Vec<&str> = lane_children
        .iter()
        .filter(|task| kids(&task.id).is_empty())
        .map(|task| task.id.as_str())
        .collect();
    if !loose.is_empty() {
        out.push(format!(
            "{} lane children have no open pieces, so slots cannot staff them: {}. put loose tasks under a series and close finished series",
            loose.len(),
            loose.join(", ")
        ));
    }
    let mut outside: HashMap<String, Option<TaskRecord>> = HashMap::new();
    for task in rows.iter().filter(|task| task.id != rule.lane) {
        if let Some(holder) = task.claimed_by.as_deref()
            && let Some(exited) = exited.get(holder)
        {
            out.push(format!(
                "{} is claimed by {holder}, which {exited}: release it with tm task update {} --release",
                task.id, task.id
            ));
        }
        for id in task.blockers().iter().filter(|id| !done(id)) {
            if tasks.contains_key(id.as_str()) {
                if !kids(id).is_empty() {
                    out.push(format!(
                        "{} waits on all of series {id}: block it on the piece it needs",
                        task.id
                    ));
                }
                continue;
            }
            let blocker = outside
                .entry(id.clone())
                .or_insert_with(|| tasks::load_record_for_read(&rule.dir, id).ok());
            if let Some(blocker) = blocker
                && blocker.claimed_by.is_none()
                && blocker.assignees.is_empty()
            {
                out.push(format!(
                    "{} waits on {id} ({}), which nobody claims or is assigned",
                    task.id,
                    blocker.status.as_str()
                ));
            }
        }
    }
    let free = selection.limit.saturating_sub(selection.occupied);
    if selection.lane_hold.is_none() && selection.ready.is_empty() && free > 0 {
        let stuck: Vec<String> = selection
            .counted
            .iter()
            .filter_map(|(series, holders)| {
                let ready: Vec<&str> = kids(series)
                    .iter()
                    .filter(|piece| {
                        piece.claimed_by.is_none()
                            && piece.status != TaskStatus::Blocked
                            && piece.blockers().iter().all(|id| done(id))
                    })
                    .map(|piece| piece.id.as_str())
                    .collect();
                (!ready.is_empty())
                    .then(|| format!("{} in {series} ({})", ready.join(", "), holders.join(", ")))
            })
            .collect();
        out.push(if stuck.is_empty() {
            format!("{free} free slot(s) and no ready series: every series is held (see held)")
        } else {
            format!(
                "{free} free slot(s) and no ready series, while ready pieces wait inside occupied series: {}. move the ones that can start now into their own series",
                stuck.join("; ")
            )
        });
    }
    out
}

fn resolve_rule_selection(
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
    group: &str,
    who: &[crate::launch_shorthand::LaunchSelector],
    effort: Option<&str>,
) -> Result<String> {
    if who.is_empty() {
        ensure!(
            !group.is_empty(),
            "select a runner group or an ordered who list"
        );
        ensure!(
            snapshot.runner_group(group).is_some(),
            "unknown runner group `{group}`"
        );
    }
    for selector in who {
        selector.resolve(snapshot)?;
    }
    let effort = effort.filter(|effort| !effort.is_empty());
    if who.is_empty() {
        ensure!(effort.is_some(), "select an effort level");
    }
    effort
        .map(|level| {
            snapshot
                .engine
                .as_ref()
                .context("no runner configuration")?
                .value
                .validate_effort_level(level)
                .map_err(anyhow::Error::msg)
        })
        .transpose()
        .map(Option::unwrap_or_default)
}

#[derive(Default, Serialize)]
pub(crate) struct RuleInput {
    pub limit: usize,
    pub group: Option<String>,
    pub who: Vec<crate::launch_shorthand::LaunchSelector>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub need: Vec<String>,
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compact_at: Option<u64>,
    pub permissions: Option<String>,
    pub tier_authority: Option<String>,
    pub execution_target: Option<String>,
    pub placement: Option<String>,
    pub staffing: Option<String>,
    pub max: Option<usize>,
    pub lead: Option<String>,
    pub remove: bool,
}

pub(crate) fn set_rule(
    cwd: Option<&Path>,
    dir: &Path,
    lane_id: &str,
    actor: &Actor,
    input: RuleInput,
) -> Result<()> {
    let lane = tasks::load_record_for_read(dir, lane_id)?;
    let previous = stored_rule(dir, &lane)?;
    configure_rule(cwd, dir, &lane, previous, actor, input, false)?;
    Ok(())
}

fn configure_rule(
    cwd: Option<&Path>,
    dir: &Path,
    lane: &TaskRecord,
    previous: Option<Rule>,
    actor: &Actor,
    input: RuleInput,
    preview: bool,
) -> Result<Option<Rule>> {
    use crate::hooks::task::TaskDecision;
    use tm_policy::hooks::HookEvent;

    if let Some(hook) = TaskDecision::load(HookEvent::TaskSlotsBefore, cwd, actor)? {
        hook.check(actor, &[(dir, lane)], None, serde_json::to_value(&input)?)?;
    }
    let has_previous = previous.is_some();
    let mut rule = match previous {
        Some(rule) => rule,
        None => {
            ensure!(!input.remove, "no slot rule configured for this lane");
            Rule {
                lane: lane.id.clone(),
                lead: String::new(),
                dir: dir.to_path_buf(),
                limit: 0,
                group: String::new(),
                who: Vec::new(),
                need: Vec::new(),
                effort: String::new(),
                compact_at: None,
                permissions: None,
                tier_authority: None,
                execution_target: None,
                placement: RulePlacement::default(),
                staffing: None,
                max: None,
            }
        }
    };
    rule.dir = dir.to_path_buf();
    rule.limit = input.limit;
    if let Some(tokens) = input.compact_at {
        rule.compact_at = NonZeroU64::new(tokens);
    }

    let mut local_lead = None;
    let sessions;
    let settings_given = input.group.is_some()
        || !input.who.is_empty()
        || !input.need.is_empty()
        || input.effort.is_some()
        || input.permissions.is_some()
        || input.tier_authority.is_some()
        || input.execution_target.is_some()
        || input.placement.is_some()
        || input.staffing.is_some()
        || input.max.is_some();
    let edit_settings = !has_previous || settings_given || input.lead.is_some();
    // settings passed with --limit 0 are saved and validated, so a paused lane opens later with what was asked for.
    let apply_settings = (input.limit > 0 && edit_settings) || settings_given;
    if apply_settings || rule.lead.is_empty() {
        sessions = local_live_sessions()?;
        let machine = crate::machine::Machine::load_or_init()?;
        if let Some(selector) = input.lead.as_deref() {
            ensure!(
                valid_slug(selector)
                    || selector.contains(':')
                    || crate::session_id::is_canonical(selector),
                "the lead needs a session slug, session ID or qualified profile"
            );
            rule.lead = selector.to_string();
        }
        let fleet_cache = std::sync::OnceLock::new();
        let get_fleet = || fleet_cache.get_or_init(read_fleet_live_sessions).clone();
        let resolution = resolve_lane_lead(&rule, lane, &sessions, &get_fleet, machine.id());
        let resolved_slug = resolution.resolved_lead_label();
        if let LeadResolution::Local { lead, .. } = &resolution {
            local_lead = Some(*lead);
        }
        ensure!(
            input.lead.as_deref().map_or_else(
                || !rule.lead.is_empty() || resolved_slug.as_deref().is_some_and(valid_slug),
                |_| {
                    resolution.selected_identity().is_some_and(|(id, profile)| {
                        rule.names_lead(id, resolved_slug.as_deref(), profile)
                    })
                }
            ),
            "{}",
            resolution.error_message(&rule).unwrap_or_else(|| format!(
                "no live lead for lane `{}`: assign or claim the lane from a live lead session",
                lane.id,
            ))
        );
        if input.lead.is_none()
            && (rule.lead.is_empty() || valid_slug(&rule.lead))
            && let Some(slug) = resolved_slug.filter(|slug| valid_slug(slug))
        {
            rule.lead = slug;
        }
        if apply_settings {
            let clean = |value: Option<String>| value.filter(|v| !v.trim().is_empty());
            let group = clean(input.group);
            let explicit_selection = group.is_some() || !input.who.is_empty();
            if explicit_selection || !input.need.is_empty() {
                rule.need = input.need;
            }
            if explicit_selection {
                rule.group = group.unwrap_or_default();
                rule.who = input.who;
            }
            let effort = clean(input.effort).or_else(|| {
                (!explicit_selection && !rule.effort.is_empty()).then(|| rule.effort.clone())
            });
            let lead_cwd = local_lead.map(|lead| launch_cwd(dir, lead)).transpose()?;
            let snapshot_cwd = match (local_lead, lead_cwd.as_deref()) {
                (Some(lead), Some(cwd)) => Some(launch_config_cwd(cwd, lead)),
                _ => cwd,
            };
            let snapshot = match snapshot_cwd {
                Some(cwd) => crate::config_engine::runtime_snapshot(cwd)?,
                None => crate::config_engine::runtime_global_snapshot()?,
            };
            let engine = snapshot
                .engine
                .as_ref()
                .context("no runner configuration")?;
            rule.effort =
                resolve_rule_selection(&snapshot, &rule.group, &rule.who, effort.as_deref())?;
            if input.execution_target.is_some() {
                rule.execution_target = clean(input.execution_target);
            }
            if let Some(target) = &rule.execution_target {
                ensure!(
                    target == "local" || engine.value.execution_targets.contains_key(target),
                    "unknown execution target `{target}`"
                );
            }
            if input.staffing.is_some() {
                rule.staffing = clean(input.staffing);
            }
            if let Some(name) = &rule.staffing {
                crate::tree::rule(name)?;
            }
            if let Some(placement) = clean(input.placement) {
                rule.placement = RulePlacement {
                    placement: Some(placement.parse()?),
                    in_place: false,
                };
            }
            if input.permissions.is_some() {
                rule.permissions = clean(input.permissions);
            }
            rule.tier_authority = clean(input.tier_authority).or(rule.tier_authority);
            rule.max = input.max.or(rule.max);
            let permissions = rule.worker_permissions(&snapshot)?;
            if let Some(lead) = local_lead {
                let binding =
                    authorization::resolve_session_binding(&snapshot, None, Some(permissions))?;
                let lead_actor = authorization::current_owned_session_actor(
                    &lead.id,
                    machine.id(),
                    session::now_ms(),
                )?;
                ensure!(
                    authorization::can_delegate(&lead_actor, &binding.permissions.value.grants),
                    "workers would get `{}`, which lead `{}` cannot delegate",
                    binding.permissions.qualified_id,
                    rule.lead,
                );
            }
        }
    }
    ensure!(
        rule.max.is_none_or(|max| max >= input.limit),
        "--max must be at least --limit"
    );
    if !preview {
        let mut value = rule.to_published_value()?;
        if input.remove {
            value["removed"] = true.into();
        }
        tasks::write_slot_rule_for_task(dir, lane, value.clone())?;
        propagate_slot_rule(dir, &lane.id, &value)?;
        let path = rule_path(&rule.lane)?;
        if !input.remove && (local_lead.is_some() || path.is_file()) {
            write(&path, &rule)?;
            record_error(&rule.lane, None)?;
        }
    }
    Ok((!input.remove).then_some(rule))
}

fn preview_series_json(
    rule: &Rule,
    lead: Option<&SessionRecord>,
    actor: Option<&Actor>,
    series: &Series<'_>,
) -> serde_json::Value {
    let mut item = series_decision_json(series);
    item["model_choice"] = serde_json::json!(model_choice(rule, series));
    item["children"] = serde_json::json!(
        series
            .children
            .iter()
            .map(|task| &task.id)
            .collect::<Vec<_>>()
    );
    let Some(target) = series.decision.execution_target.as_deref() else {
        return item;
    };
    let (Some(lead), Some(actor)) = (lead, actor) else {
        return item;
    };
    let execution_target =
        (target != "local" && series.placement != Placement::Workspace).then_some(target);
    let preferred = &series.decision.preferred_options;
    let preview = |options| preview_slot(rule, lead, actor, series, execution_target, options);
    let preferred_plan = (!preferred.is_empty()).then(|| preview(preferred.clone()));
    let selected = match preferred_plan {
        Some(Ok(plan @ (_, _, None))) => {
            item["applied_options"] = serde_json::json!(preferred);
            Ok(plan)
        }
        Some(unavailable) => {
            item["option_fallback"] =
                serde_json::json!(sanitize_slot_preview_reason(&match unavailable {
                    Ok((_, _, Some(refusal))) => refusal,
                    Err(error) => format!("{error:#}"),
                    Ok((_, _, None)) => unreachable!(),
                }));
            preview(BTreeMap::new())
        }
        None => preview(BTreeMap::new()),
    };
    match selected {
        Ok((resolved, trace, refusal)) => {
            let receipt = resolved.env.get("TM_LAUNCH_RECEIPT").and_then(|raw| {
                serde_json::from_str::<crate::config_engine::LaunchReceipt>(raw).ok()
            });
            item["runner"] = serde_json::json!(resolved.runner);
            item["model"] = serde_json::json!(receipt.as_ref().and_then(|r| r.model.as_deref()));
            item["effort"] = serde_json::json!(receipt.as_ref().and_then(|r| r.effort.as_deref()));
            item["applied_compact_at"] =
                serde_json::json!(receipt.as_ref().and_then(|r| r.compact_at));
            if let Some(options) = resolved.env.get("TM_RUNNER_OPTIONS")
                && let Ok(options) = serde_json::from_str::<BTreeMap<String, OptionValue>>(options)
                && let Some(tier) = options.get("service-tier")
            {
                item["service_tier"] = serde_json::json!(tier);
            }
            item["group"] =
                serde_json::json!(receipt.as_ref().and_then(|r| r.runner_group.as_deref()));
            if let Some(report) = trace.report
                && !report.fallback_from.is_empty()
            {
                let fallbacks: Vec<_> = report
                    .fallback_from
                    .into_iter()
                    .map(|(runner, reason)| {
                        serde_json::json!({
                            "preferred": runner,
                            "reason": sanitize_slot_preview_reason(&reason),
                        })
                    })
                    .collect();
                item["fallback_from"] = serde_json::json!(fallbacks);
            }
            if let Some(refusal) = refusal {
                item["launch_error"] = serde_json::json!(sanitize_slot_preview_reason(&refusal));
            }
        }
        Err(error) => {
            item["launch_error"] =
                serde_json::json!(sanitize_slot_preview_reason(&format!("{error:#}")));
        }
    }
    item
}

fn model_choice(rule: &Rule, series: &Series<'_>) -> String {
    let labeled = |prefix: &str| {
        series
            .task
            .labels
            .iter()
            .any(|label| label.starts_with(prefix))
    };
    let selectors = |who: &[crate::launch_shorthand::LaunchSelector]| {
        who.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",")
    };
    let over_lane = if rule.who.is_empty() {
        String::new()
    } else {
        format!(" over the lane's who {}", selectors(&rule.who))
    };
    if let Some(model) = &series.preferred_model {
        let source = if labeled("model:") {
            "series label"
        } else {
            "staffing rule"
        };
        return format!("{source} model:{model}{over_lane}");
    }
    if !series.who.is_empty() {
        let source = if labeled("who:") {
            "series label"
        } else {
            "staffing rule"
        };
        return format!("{source} who {}{over_lane}", selectors(&series.who));
    }
    if !rule.who.is_empty() {
        return format!("lane who {}", selectors(&rule.who));
    }
    format!("lane group {}", rule.group)
}

fn series_decision_json(series: &Series<'_>) -> serde_json::Value {
    serde_json::json!({
        "task": series.task.id,
        "slug": series.slug,
        "decision": if series.decision.execution_target.is_some() { "launch" } else { "hold" },
        "execution_target": series.decision.execution_target,
        "placement": series.placement,
        "preferred_model": series.preferred_model,
        "who": series.who,
        "effort_level": series.effort_level,
        "compact_at": series.compact_at,
        "reason": series.decision.reason.as_deref().map(sanitize_slot_preview_reason),
    })
}

fn preview_slot(
    rule: &Rule,
    lead: &SessionRecord,
    actor: &Actor,
    series: &Series<'_>,
    execution_target: Option<&str>,
    options: BTreeMap<String, OptionValue>,
) -> Result<(
    crate::commands::spawn::SpawnRequest,
    crate::launch_plan::SelectionTrace,
    Option<String>,
)> {
    let cwd = launch_cwd(&rule.dir, lead)?;
    let snapshot = crate::config_engine::runtime_snapshot(launch_config_cwd(&cwd, lead))?;
    let permissions = rule.worker_permissions(&snapshot)?;
    crate::commands::spawn::preview_slot_launch(
        &cwd,
        &lead.id,
        actor,
        series.launch_spec(
            rule,
            options,
            execution_target.map(str::to_string),
            Some(permissions),
        ),
    )
}

fn sanitize_slot_preview_reason(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let segments = split_slot_refusal_segments(trimmed);
    let mut non_capacity = Vec::new();
    let mut capacity_summaries = Vec::new();
    let mut capacity_entries = Vec::new();
    let mut machine_local = false;

    for segment in segments {
        if segment == "the task lane is machine-local" {
            machine_local = true;
            continue;
        }
        if let Some(idx) = segment.find("has no available runner: ") {
            let prefix = &segment[..idx + "has no available runner: ".len()];
            let skips_str = &segment[idx + "has no available runner: ".len()..];
            match sanitize_runner_skip_list(prefix, skips_str) {
                Ok(rendered) => non_capacity.push(rendered),
                Err(summary) => {
                    capacity_summaries.push(summary);
                    match runner_group_host_prefix(&segment[..idx]) {
                        Some(host) => capacity_entries.push(format!("{host}: {summary}")),
                        None => capacity_entries.push(summary.to_string()),
                    }
                }
            }
        } else if let Some((head, reason)) = parse_runner_skip_header(segment)
            && let Some(summary) = classify_capacity_reason(reason)
        {
            capacity_summaries.push(summary);
            capacity_entries.push(format!("{head}: {summary}"));
        } else if let Some(summary) = classify_capacity_reason(segment) {
            capacity_summaries.push(summary);
            capacity_entries.push(summary.to_string());
        } else {
            non_capacity.push(redact_account_names(segment));
        }
    }

    if non_capacity.is_empty() {
        return best_capacity_summary(&capacity_summaries)
            .unwrap_or("")
            .to_string();
    }

    non_capacity.extend(capacity_entries);
    if machine_local {
        non_capacity.push("the task lane is machine-local".to_string());
    }
    non_capacity.join("; ")
}

fn classify_capacity_reason(text: &str) -> Option<&'static str> {
    if text.contains("no unpaused account can replace it") {
        return Some("no available capacity (paused)");
    }
    if text.contains("no pool account is signed in") {
        return Some("no signed-in capacity");
    }
    if text.contains("is out of quota") || text.trim() == "out of quota" {
        return Some("out of quota");
    }
    if text.contains("has no active/default account")
        || text.contains("has no account or pool")
        || text.contains("has no resolvable account")
    {
        return Some("no available capacity");
    }
    None
}

fn best_capacity_summary(summaries: &[&'static str]) -> Option<&'static str> {
    const ORDER: [&str; 4] = [
        "no available capacity (paused)",
        "no signed-in capacity",
        "out of quota",
        "no available capacity",
    ];
    ORDER
        .into_iter()
        .find(|candidate| summaries.contains(candidate))
}

fn runner_group_host_prefix(before_has_no: &str) -> Option<&str> {
    let (host, rest) = parse_runner_skip_header(before_has_no)?;
    (rest.starts_with("runner group ") || rest.starts_with("agent ")).then_some(host)
}

fn split_slot_refusal_segments(text: &str) -> Vec<&str> {
    let has_runner_list = text.contains("has no available runner: ");
    let mut segments = Vec::new();
    let mut start = 0usize;
    let mut search_from = 0usize;
    while let Some(rel) = text[search_from..].find("; ") {
        let sep = search_from + rel;
        let after = &text[sep + 2..];
        let is_boundary = after == "the task lane is machine-local"
            || after.starts_with("local admission: ")
            || if has_runner_list {
                parse_runner_skip_header(after).is_some_and(|(_, rest)| {
                    rest.starts_with("runner group ") || rest.starts_with("agent ")
                })
            } else {
                parse_runner_skip_header(after).is_some()
            };
        if is_boundary {
            segments.push(&text[start..sep]);
            start = sep + 2;
        }
        search_from = sep + 2;
    }
    segments.push(&text[start..]);
    segments
}

fn sanitize_runner_skip_list(
    prefix: &str,
    skips: &str,
) -> std::result::Result<String, &'static str> {
    let mut non_capacity = Vec::new();
    let mut capacity_summaries = Vec::new();
    let mut capacity_entries = Vec::new();

    for chunk in split_runner_skips(skips) {
        if let Some((runner, reason)) = parse_runner_skip_header(chunk) {
            if let Some(summary) = classify_capacity_reason(reason) {
                capacity_summaries.push(summary);
                capacity_entries.push(format!("{runner}: {summary}"));
            } else {
                non_capacity.push(redact_account_names(chunk));
            }
        } else if let Some(summary) = classify_capacity_reason(chunk) {
            capacity_summaries.push(summary);
            capacity_entries.push(summary.to_string());
        } else {
            non_capacity.push(redact_account_names(chunk));
        }
    }

    if non_capacity.is_empty()
        && let Some(summary) = best_capacity_summary(&capacity_summaries)
    {
        return Err(summary);
    }

    non_capacity.extend(capacity_entries);
    Ok(format!("{prefix}{}", non_capacity.join("; ")))
}

fn split_runner_skips(skips: &str) -> Vec<&str> {
    let mut entries = Vec::new();
    let mut start = 0usize;
    let mut search_from = 0usize;
    while let Some(rel) = skips[search_from..].find("; ") {
        let sep = search_from + rel;
        if parse_runner_skip_header(&skips[sep + 2..]).is_some() {
            entries.push(&skips[start..sep]);
            start = sep + 2;
        }
        search_from = sep + 2;
    }
    entries.push(&skips[start..]);
    entries
}

fn parse_runner_skip_header(segment: &str) -> Option<(&str, &str)> {
    let id_end = segment
        .char_indices()
        .find(|&(_, ch)| ch.is_whitespace() || matches!(ch, ':' | ';' | '(' | '`'))
        .map_or(segment.len(), |(idx, _)| idx);
    if id_end == 0 {
        return None;
    }
    let id = &segment[..id_end];
    let rest = &segment[id_end..];
    if let Some(after) = rest.strip_prefix(": ") {
        return Some((id, after));
    }
    let after_open = rest.strip_prefix(" (")?;
    let mut depth = 1usize;
    for (idx, ch) in after_open.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return after_open[idx + 1..]
                        .strip_prefix(": ")
                        .map(|reason| (id, reason));
                }
            }
            ';' | '\n' | '\r' => return None,
            _ => {}
        }
    }
    None
}

fn redact_account_names(text: &str) -> String {
    redact_backticked_label(&redact_backticked_label(text, "account `"), "login `")
}

fn redact_backticked_label(text: &str, prefix: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find(prefix) {
        if pos > 0 && rest.as_bytes()[pos - 1].is_ascii_alphanumeric() {
            out.push_str(&rest[..pos + prefix.len()]);
            rest = &rest[pos + prefix.len()..];
            continue;
        }
        out.push_str(&rest[..pos]);
        let after = &rest[pos + prefix.len()..];
        if let Some(end) = after.find('`') {
            out.push_str("capacity");
            rest = &after[end + 1..];
        } else {
            out.push_str("capacity");
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

#[derive(Debug)]
struct Series<'a> {
    task: &'a TaskRecord,
    placement: Placement,
    slug: Cow<'a, str>,
    children: Vec<&'a TaskRecord>,
    preferred_model: Option<String>,
    who: Vec<crate::launch_shorthand::LaunchSelector>,
    effort_level: String,
    effort_from_rule: bool,
    compact_at: Option<NonZeroU64>,
    decision: Decision,
}

impl Series<'_> {
    fn resolve_lane_shell(
        &mut self,
        rule: &Rule,
        snapshot: &crate::config_engine::EffectiveConfigSnapshot,
    ) {
        if !self.decision.automatic_shell || self.decision.execution_target.is_some() {
            return;
        }
        let Some(default) = rule.execution_target.as_deref() else {
            return;
        };
        let target = if default != "local"
            && self.placement != Placement::Workspace
            && self
                .launch_spec(rule, BTreeMap::new(), None, None)
                .requires_local_shell(snapshot)
        {
            "local"
        } else {
            default
        };
        self.decision.execution_target = Some(target.into());
        self.decision.automatic_shell = false;
    }

    fn launch_spec(
        &self,
        rule: &Rule,
        options: BTreeMap<String, OptionValue>,
        execution_target: Option<String>,
        permissions: Option<&str>,
    ) -> crate::commands::spawn::LaunchSpec {
        let who = if self.who.is_empty() {
            rule.who.clone()
        } else {
            self.who.clone()
        };
        crate::commands::spawn::LaunchSpec {
            group: (who.is_empty() && !rule.group.is_empty()).then(|| rule.group.clone()),
            who,
            effort_level: (!self.effort_level.is_empty()
                && (self.who.is_empty()
                    || self.preferred_model.is_some()
                    || !self.effort_from_rule))
                .then(|| self.effort_level.clone()),
            compact_at: self.compact_at.map(NonZeroU64::get),
            selection: crate::model_selection::SelectionHints {
                need: if self.who.is_empty() {
                    rule.need.clone()
                } else {
                    Vec::new()
                },
                ..Default::default()
            },
            permissions: permissions.map(str::to_owned),
            tier_authority: rule.tier_authority.clone(),
            options,
            execution_target,
            in_place: self.placement == Placement::Workspace,
            ..Default::default()
        }
    }
}

#[derive(Debug, Default)]
struct Decision {
    execution_target: Option<String>,
    automatic_shell: bool,
    preferred_options: BTreeMap<String, OptionValue>,
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    limit: usize,
    #[serde(default)]
    occupied: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    ready: Vec<PlannedSeries>,
    #[serde(default)]
    held: Vec<serde_json::Value>,
    lane_hold: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlannedSeries {
    id: String,
    slug: String,
    children: Vec<String>,
    model: Option<String>,
    #[serde(default)]
    who: Vec<String>,
    effort: Option<String>,
    compact_at: Option<u64>,
    execution_target: Option<String>,
    #[serde(default)]
    automatic_shell: bool,
    #[serde(default)]
    preferred_options: BTreeMap<String, OptionValue>,
    reason: Option<String>,
}

fn planned_pieces<'a>(
    tasks: &HashMap<&str, &'a TaskRecord>,
    series: &str,
    children: &[String],
) -> Result<Vec<&'a TaskRecord>> {
    ensure!(
        !children.is_empty(),
        "staffing rule returned series `{series}` with no pieces"
    );
    children
        .iter()
        .map(|id| {
            tasks
                .get(id.as_str())
                .copied()
                .filter(|piece| {
                    piece.parent_id.as_deref() == Some(series) && !piece.status.is_terminal()
                })
                .with_context(|| {
                    format!("staffing rule listed `{id}`, which is not an unfinished piece of `{series}`")
                })
        })
        .collect()
}

fn staffing_rule(rule: &Rule) -> &str {
    rule.staffing.as_deref().unwrap_or("staffing")
}

fn staff<T: serde::de::DeserializeOwned>(rule: &Rule, input: &serde_json::Value) -> Result<T> {
    crate::tree::decide(
        staffing_rule(rule),
        &serde_json::json!({}),
        input,
        std::time::Duration::from_secs(5),
    )
    .with_context(|| format!("staffing lane `{}`", rule.lane))
}

fn staffing_task(
    task: &TaskRecord,
    lane: &str,
    placement: Option<&Placement>,
    slug: Option<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "id": task.id, "title": task.title, "status": task.status,
        "priority": task.priority, "parent_id": task.parent_id, "labels": task.labels,
        "assignees": task.assignees, "claimed_by": task.claimed_by,
        "blocked_by": task.blockers(), "resumed": !task.sessions.is_empty(),
        "created_at": task.created_at, "queue_order": task.queue_order(),
        "body_bytes": task.body.len(), "released": task.slot_released(lane),
        "parked": task.slot_park().is_some(), "placement": placement, "slug": slug,
    })
}

fn choose_series_shell(
    series: &Series<'_>,
    rule: &Rule,
    cwd: &Path,
    machine_id: &str,
    shared_target: Option<&str>,
    state: &crate::fleet_state::FleetState,
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
) -> Result<(String, String)> {
    use crate::placement::PlacementRequest;

    let engine = &snapshot
        .engine
        .as_ref()
        .context("missing slot engine configuration")?
        .value;
    let target = series
        .decision
        .execution_target
        .clone()
        .or_else(|| rule.execution_target.clone());
    let launch = series.launch_spec(rule, BTreeMap::new(), target, None);
    let requires_local_shell = launch.requires_local_shell(snapshot);
    let explicit_machine = match &series.placement {
        Placement::Fleet => None,
        Placement::Workspace | Placement::Machine => Some(machine_id.to_owned()),
        Placement::Named(target) => Some(target.clone()),
    };
    let execution_target = if launch.in_place {
        Some(shared_target.unwrap_or("local").into())
    } else {
        launch.execution_target.clone()
    };
    let request = PlacementRequest {
        cwd: cwd.to_string_lossy().into_owned(),
        project: crate::projects::ProjectIdentity::for_launch(cwd, !launch.in_place),
        repository: crate::execution_target::repo_name(cwd),
        explicit_machine,
        source_machine_id: machine_id.into(),
        group: launch.group,
        runner: launch.runner,
        who: launch.who,
        selection: launch.selection,
        worktree: (!launch.in_place).then(|| series.slug.to_string()),
        in_place: launch.in_place,
        execution_target,
        staffing: true,
        requires_local_shell,
        ..PlacementRequest::default()
    };
    let choices = crate::launch_policy::LaunchDecisions::evaluate(state, &request)?;
    let named_machine = request.explicit_machine.as_ref().is_some_and(|target| {
        state.machines.iter().any(|machine| {
            machine.machine_id.eq_ignore_ascii_case(target)
                || machine.label.eq_ignore_ascii_case(target)
        })
    });
    let mut refusal = None;
    let best = state
        .machines
        .iter()
        .filter(|machine| {
            request.explicit_machine.as_ref().is_none_or(|target| {
                machine.machine_id.eq_ignore_ascii_case(target)
                    || machine.label.eq_ignore_ascii_case(target)
                    || !named_machine
                        && matches!(series.placement, Placement::Named(_))
                        && engine.machine_in_group(&machine.machine_id, &machine.label, target)
            })
        })
        .filter_map(|machine| {
            let eligible = crate::placement::verify_launch_safety(
                machine.online,
                machine.load.as_ref(),
                machine.last_seen_ms,
                &state.policies[&machine.machine_id].machine,
                request.needs(),
                state.observed_at_ms,
            );
            match eligible
                .and_then(|()| choices.choose_shell(&machine.machine_id, &request, |_| Ok(())))
            {
                Ok((shell, verdict, ())) => Some((machine, shell, verdict)),
                Err(reason) => {
                    refusal.get_or_insert(reason);
                    None
                }
            }
        })
        .max_by(|(left, _, left_verdict), (right, _, right_verdict)| {
            let last_resort = |machine: &crate::commands::network::MachineInfo| {
                state.policies[&machine.machine_id].machine.placement
                    == crate::config_engine::MachinePlacement::LastResort
            };
            last_resort(right)
                .cmp(&last_resort(left))
                .then_with(|| left_verdict.score.total_cmp(&right_verdict.score))
                .then_with(|| right.machine_id.cmp(&left.machine_id))
        });
    let (_, shell, verdict) = best.with_context(|| {
        refusal.unwrap_or_else(|| "no machine has a launch verdict for this series".into())
    })?;
    Ok((shell.into(), verdict.reason.clone()))
}

#[derive(Debug, Default)]
struct Selection<'a> {
    limit: usize,
    occupied: usize,
    counted: BTreeMap<String, Vec<String>>,
    in_flight: Vec<String>,
    ready: Vec<Series<'a>>,
    held: Vec<serde_json::Value>,
    lane_hold: Option<String>,
}

fn inherited_placement(
    task: &TaskRecord,
    rule: &Rule,
    mut parent_task: impl FnMut(&str) -> Result<Option<(Option<Placement>, Option<String>)>>,
) -> Result<Placement> {
    if let Some(placement) = &task.placement {
        return Ok(placement.clone());
    }
    let mut parent = task.parent_id.clone();
    let mut seen = HashSet::new();
    while let Some(id) = parent {
        ensure!(
            seen.insert(id.clone()),
            "cycle in task placement ancestry at `{id}`"
        );
        let Some((placement, next)) = parent_task(&id)? else {
            break;
        };
        if let Some(placement) = placement {
            return Ok(placement);
        }
        parent = next;
    }
    Ok(rule.placement.value().clone())
}

fn select<'a>(
    rule: &Rule,
    rows: &'a [Arc<TaskRecord>],
    lead: &SessionRecord,
    sessions: &[SessionRecord],
    state: &RuntimeState,
    machine: &str,
    fleet_sessions: &dyn Fn() -> Option<Vec<LiveSessionRef>>,
) -> Result<Selection<'a>> {
    select_with_terminal(
        rule,
        rows,
        lead,
        sessions,
        state,
        machine,
        fleet_sessions,
        &BTreeSet::new(),
    )
}

#[allow(clippy::too_many_arguments)]
fn select_with_terminal<'a>(
    rule: &Rule,
    rows: &'a [Arc<TaskRecord>],
    lead: &SessionRecord,
    sessions: &[SessionRecord],
    state: &RuntimeState,
    machine: &str,
    fleet_sessions: &dyn Fn() -> Option<Vec<LiveSessionRef>>,
    extra_terminal: &BTreeSet<String>,
) -> Result<Selection<'a>> {
    if crate::pause::is_paused(lead)? {
        return Ok(Selection {
            lane_hold: Some("lane lead is paused".into()),
            ..Selection::default()
        });
    }
    let tasks: HashMap<_, _> = rows
        .iter()
        .map(|task| (task.id.as_str(), task.as_ref()))
        .collect();
    let Some(lane) = tasks.get(rule.lane.as_str()).filter(|task| {
        !task.status.is_terminal()
            && (rule.names_lead(&lead.id, lead.slug.as_deref(), lead.agent.as_deref())
                || owns(task, lead))
    }) else {
        return Ok(Selection::default());
    };
    let cwd = launch_cwd(&rule.dir, lead)?;
    let snapshot = crate::config_engine::runtime_snapshot(launch_config_cwd(&cwd, lead))?;
    let engine = snapshot.engine.as_ref().map(|engine| &engine.value);
    let mut children: HashMap<&str, Vec<&TaskRecord>> = HashMap::new();
    for row in rows {
        if let Some(parent) = row.parent_id.as_deref() {
            children.entry(parent).or_default().push(row);
        }
    }
    let kids = |id: &str| children.get(id).map(Vec::as_slice).unwrap_or_default();
    let series: Vec<&TaskRecord> = kids(&lane.id)
        .iter()
        .copied()
        .filter(|task| !task.status.is_terminal() && task.slot_rule().is_none())
        .collect();
    let placement_of = |task: &TaskRecord| {
        inherited_placement(task, rule, |id| {
            Ok(tasks
                .get(id)
                .map(|task| (task.placement.clone(), task.parent_id.clone())))
        })
    };
    let lane_placement = placement_of(lane)?;
    let mut starting: BTreeSet<&str> = state
        .in_flight
        .iter()
        .map(|entry| entry.series.as_str())
        .collect();
    let mut placements = HashMap::new();
    let mut slugs = HashMap::new();
    for task in &series {
        let slug = series_slug(task, !kids(&task.id).is_empty());
        if slot_worker_is_starting(&lead.id, slug.as_deref(), &task.id)? {
            starting.insert(task.id.as_str());
        }
        placements.insert(task.id.as_str(), placement_of(task)?);
        slugs.insert(task.id.as_str(), slug);
    }
    let fleet = if series.is_empty() {
        Vec::new()
    } else {
        fleet_sessions().context("cannot verify fleet slot workers")?
    };
    let workers: Vec<_> = lane_workers(&lead.id, sessions, &fleet)
        .into_iter()
        .filter(|worker| worker.local.is_none_or(session::is_record_live))
        .map(|worker| {
            serde_json::json!({
                "id": worker.id, "slug": worker.slug, "parent_id": worker.parent_id,
                "launch_task": worker.launch_task,
            })
        })
        .collect();
    let shared_target = (lane_placement == Placement::Workspace
        || placements
            .values()
            .any(|placement| *placement == Placement::Workspace))
    .then(|| crate::execution_target::shared_target(&cwd))
    .flatten();
    let facts: Vec<_> = std::iter::once(*lane)
        .chain(
            series
                .iter()
                .flat_map(|task| std::iter::once(*task).chain(kids(&task.id).iter().copied())),
        )
        .map(|task| {
            staffing_task(
                task,
                &lane.id,
                placements.get(task.id.as_str()),
                slugs.get(task.id.as_str()).and_then(|slug| slug.as_deref()),
            )
        })
        .collect();
    let statuses: BTreeMap<&str, TaskStatus> = tasks
        .iter()
        .map(|(id, task)| (*id, task.status))
        .chain(
            extra_terminal
                .iter()
                .map(|id| (id.as_str(), TaskStatus::Done)),
        )
        .collect();
    let targets: Vec<_> = engine
        .into_iter()
        .flat_map(|engine| engine.execution_targets.keys())
        .collect();
    // the lead's machine can drop out of the census for a moment, so its slug always counts as taken.
    let mut taken_slugs = live_slugs(sessions, &fleet);
    taken_slugs.insert(rule.lead.as_str());
    let input = serde_json::json!({
        "lane": rule.lane, "limit": rule.limit, "max": rule.max, "group": rule.group,
        "effort": rule.effort, "who": rule.who, "compact_at": rule.compact_at,
        "machine": machine, "lead": {"id": lead.id, "slug": lead.slug},
        "execution_target": rule.execution_target, "execution_targets": targets,
        "placement": lane_placement, "in_place": lane_placement == Placement::Workspace,
        "shared_execution_target": shared_target,
        "now_ms": session::now_ms(), "status": statuses, "tasks": facts,
        "workers": workers, "live_slugs": taken_slugs, "starting": starting,
        "launches": state.settled_at, "last_error": state.last_error,
    });
    let plan: Plan = staff(rule, &input)?;
    if let Some(lane_hold) = plan.lane_hold {
        return Ok(Selection {
            lane_hold: Some(lane_hold),
            ..Selection::default()
        });
    }
    let max = rule.max.unwrap_or(rule.limit);
    ensure!(
        plan.limit <= max,
        "staffing rule returned limit {} above the configured maximum of {max}",
        plan.limit
    );
    let mut held = plan.held;
    let mut ready = Vec::with_capacity(plan.ready.len());
    for planned in plan.ready {
        let task = series
            .iter()
            .copied()
            .find(|task| task.id == planned.id)
            .with_context(|| {
                format!(
                    "staffing rule returned `{}`, which is not an open series of the lane",
                    planned.id
                )
            })?;
        ensure!(
            slugs[task.id.as_str()].as_deref() == Some(planned.slug.as_str()),
            "staffing rule gave series `{}` the slug `{}`, which its claim would refuse",
            task.id,
            planned.slug
        );
        let pieces = planned_pieces(&tasks, &task.id, &planned.children)?;
        let choices = (|| -> Result<_> {
            let mut who = planned
                .who
                .iter()
                .map(|selector| selector.parse())
                .collect::<Result<Vec<crate::launch_shorthand::LaunchSelector>>>()?;
            ensure!(
                who.is_empty() || planned.model.is_none(),
                "series `{}` cannot combine who and model",
                task.id
            );
            let trimmed = |value: &Option<String>, what: &str| {
                value
                    .as_deref()
                    .map(|value| {
                        let value = value.trim();
                        ensure!(
                            !value.is_empty(),
                            "empty {what} for slot series `{}`",
                            task.id
                        );
                        Ok(value.to_owned())
                    })
                    .transpose()
            };
            let model = trimmed(&planned.model, "model")?;
            if let Some(model) = &model {
                who.push(format!("model:{model}").parse()?);
                if !snapshot.runners.is_empty() {
                    validate_slot_model(&snapshot, &task.id, model)?;
                }
            }
            let effort = trimmed(&planned.effort, "effort level")?;
            let compact_at = planned
                .compact_at
                .map(|tokens| {
                    NonZeroU64::new(tokens)
                        .context("the `compact:` label requires a positive token count")
                })
                .transpose()?;
            if let Some(target) = &planned.execution_target {
                ensure!(
                    target == "local"
                        || engine
                            .is_some_and(|engine| engine.execution_targets.contains_key(target)),
                    "invalid execution target `{target}` for slot series `{}`",
                    task.id
                );
            }
            Ok((who, model, effort, compact_at))
        })();
        let (who, preferred_model, effort, compact_at) = match choices {
            Ok(choices) => choices,
            Err(error) => {
                held.push(serde_json::json!({"task": task.id, "reason": format!("{error:#}")}));
                continue;
            }
        };
        ready.push(Series {
            task,
            placement: placements[task.id.as_str()].clone(),
            slug: Cow::Owned(planned.slug),
            children: pieces,
            preferred_model,
            who,
            effort_from_rule: effort.is_none(),
            effort_level: effort.unwrap_or_else(|| rule.effort.clone()),
            compact_at: compact_at.or(rule.compact_at),
            decision: Decision {
                execution_target: planned.execution_target,
                automatic_shell: planned.automatic_shell,
                preferred_options: planned.preferred_options,
                reason: planned.reason,
            },
        });
    }
    for series in &mut ready {
        series.resolve_lane_shell(rule, &snapshot);
    }
    if ready
        .iter()
        .any(|series| series.decision.automatic_shell || series.decision.execution_target.is_some())
    {
        let observation = crate::commands::network::daemon_fleet_state()?;
        for series in ready.iter_mut().filter(|series| {
            series.decision.automatic_shell || series.decision.execution_target.is_some()
        }) {
            match choose_series_shell(
                series,
                rule,
                &cwd,
                machine,
                shared_target.as_deref(),
                &observation,
                &snapshot,
            ) {
                Ok((shell, reason)) => {
                    series.decision.execution_target = Some(shell);
                    series.decision.reason.get_or_insert(reason);
                }
                Err(error) => {
                    series.decision.execution_target = None;
                    series.decision.reason = Some(format!("{error:#}"));
                }
            }
        }
    }
    let mut checked = Vec::with_capacity(ready.len());
    for mut series in ready {
        let result = (|| -> Result<()> {
            if let Some(engine) = engine
                && !engine.effort_levels.is_empty()
                && !series.effort_level.is_empty()
            {
                if series.effort_from_rule
                    && engine.validate_effort_level(&series.effort_level).is_err()
                    && crate::config_engine::is_legacy_raw_effort(&series.effort_level)
                {
                    series.effort_level = series.effort_level.trim().to_ascii_lowercase();
                } else {
                    series.effort_level = engine
                        .validate_effort_level(&series.effort_level)
                        .map_err(|err| {
                            anyhow::anyhow!("slot series `{}`: {err}", series.task.id)
                        })?;
                }
            }
            Ok(())
        })();
        match result {
            Ok(()) => checked.push(series),
            Err(error) => held
                .push(serde_json::json!({"task": series.task.id, "reason": format!("{error:#}")})),
        }
    }
    let mut ready = checked;
    for series in &mut ready {
        if let Some(stopped) = session::person_stop_holding(
            &crate::events::ActionActor::agent_session(&lead.id),
            &series.slug,
        ) {
            series.decision.execution_target = None;
            series.decision.reason = Some(format!("worker {} was stopped by a person", stopped.id));
        }
        if series.placement == Placement::Workspace && series.decision.execution_target.is_some() {
            series.decision.execution_target =
                Some(shared_target.as_deref().unwrap_or("local").into());
        }
    }
    let in_flight = plan
        .occupied
        .iter()
        .filter(|(_, holders)| holders.iter().any(|holder| holder == "in-flight"))
        .map(|(series, _)| series.clone())
        .collect();
    Ok(Selection {
        limit: plan.limit,
        occupied: plan.occupied.len(),
        counted: plan.occupied,
        in_flight,
        ready,
        held,
        lane_hold: (rule.limit == 0).then(|| "slot limit is zero".to_string()),
    })
}

fn validate_slot_model(
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
    series_id: &str,
    model: &str,
) -> Result<()> {
    if snapshot.runners.contains_key(model)
        || snapshot
            .runners
            .values()
            .any(|runner| runner.qualified_id == model)
    {
        return Ok(());
    }
    let parsed =
        crate::launch_shorthand::resolve_runner_spec(model, snapshot).with_context(|| {
            format!("series `{series_id}` has unknown model selector `model:{model}`")
        })?;
    ensure!(
        parsed.group.is_none() && parsed.runner.is_some(),
        "series `{series_id}` selector `model:{model}` requires a model or runner"
    );
    ensure!(
        !parsed.options.contains_key("effort"),
        "series `{series_id}` selector `model:{model}` includes raw effort. Use `effort:<level>` for a series override"
    );
    Ok(())
}

fn series_ready(series: &TaskRecord, lane: &str, slug: &str) -> bool {
    series.parent_id.as_deref() == Some(lane)
        && !series.status.is_terminal()
        && series.slot_rule().is_none()
        && series.slot_park().is_none()
        && series.slot_released(lane)
        && (series.status != TaskStatus::Blocked || !series.blockers().is_empty())
        && series.claimed_by.is_none()
        && series_matches_slug(series, slug)
}

fn piece_available(task: &TaskRecord, slug: &str, live_slugs: &BTreeSet<String>) -> bool {
    (task.status != TaskStatus::Blocked || !task.blockers().is_empty())
        && task.claimed_by.is_none()
        && task
            .assignees
            .iter()
            .all(|assignee| assignee == slug || !live_slugs.contains(assignee.as_str()))
}

impl SeriesFence {
    pub(crate) fn explicitly_placed(&self) -> bool {
        matches!(self.placement, Placement::Named(_))
    }

    pub(crate) fn validate_source(&self, actor: &Actor, parent: Option<&str>) -> Result<()> {
        ensure!(
            actor.kind == ActorKind::AgentSession
                && Some(actor.id.as_str()) == parent
                && actor.machine_id.is_some()
                && actor.machine_id == self.lead_machine,
            "task slot launch must come from its lead's owning daemon"
        );
        Ok(())
    }

    pub(crate) fn check_at_claim(
        &self,
        dir: &Path,
        series: &TaskRecord,
        worker: &SessionRecord,
        requested_slug: &str,
    ) -> Result<()> {
        let rule = &self.rule;
        ensure!(
            series_ready(series, &rule.lane, requested_slug),
            "series is no longer ready for `{requested_slug}`"
        );
        let lead_id = worker
            .parent_id
            .as_deref()
            .context("slot worker needs a lead")?;
        let remote = self
            .lead_machine
            .as_deref()
            .is_some_and(|machine| worker.machine_id.as_deref() != Some(machine));
        ensure!(
            (!remote
                || self.placement != Placement::Workspace && self.placement != Placement::Machine)
                && (remote || dir == rule.dir)
                && worker.slug.as_deref() == Some(requested_slug),
            "slot worker did not acquire its assigned slug in the lane"
        );
        if remote {
            tasks::refresh_active_task_refs(dir)?;
        }
        let lane = tasks::load_record_for_read(dir, &rule.lane)?;
        let mut expected = rule.clone();
        expected.dir = dir.to_path_buf();
        let current_rule = if remote {
            Rule::from_task(dir, &lane)
        } else {
            load_rule(dir, &rule.lane)?
        }
        .context("slot rule changed during launch")?;
        let effective = inherited_placement(series, rule, |id| {
            let task = tasks::load_record_for_read(dir, id)?;
            Ok(Some((task.placement, task.parent_id)))
        })?;
        ensure!(
            effective == self.placement,
            "task placement changed during launch"
        );
        ensure!(
            !lane.status.is_terminal() && lane.status != TaskStatus::Blocked,
            "task slot lane changed during launch"
        );
        let (named_lead, lead_slug) = if remote {
            let lead = read_slot_session(lead_id)?.context("remote task slot lead is missing")?;
            let named =
                current_rule.names_lead(lead_id, lead.slug.as_deref(), lead.agent.as_deref());
            ensure!(
                lead.live
                    && lead.paused == Some(false)
                    && lead.machine_id == self.lead_machine
                    && (named || owns_ref(&lane, lead_id, lead.slug.as_deref())),
                "remote task slot lead changed or paused during launch"
            );
            (named, lead.slug)
        } else {
            let lead = session::load_record_readonly(lead_id)?;
            let named =
                current_rule.names_lead(lead_id, lead.slug.as_deref(), lead.agent.as_deref());
            ensure!(
                session::is_record_live_fresh(&lead)
                    && (named || owns(&lane, &lead))
                    && !crate::pause::is_paused(&lead)?,
                "task slot lead changed or paused during launch"
            );
            (named, lead.slug)
        };
        ensure!(
            current_rule.permits_pending_launch(
                &expected,
                self.required_slots.unwrap_or(expected.limit),
                named_lead,
            ),
            "slot rule changed during launch"
        );
        let children = self
            .children
            .iter()
            .map(|id| tasks::load_record_for_read(dir, id))
            .collect::<Result<Vec<_>>>()?;
        let piece_ids: HashSet<_> = children.iter().map(|piece| piece.id.as_str()).collect();
        let mut live_slugs_cache: Option<BTreeSet<String>> = None;
        let mut checked = HashSet::new();
        for task in std::iter::once(&lane)
            .chain(std::iter::once(series))
            .chain(&children)
        {
            let is_piece = piece_ids.contains(task.id.as_str());
            if is_piece {
                let available = if task.status.is_terminal() {
                    true
                } else if task.assignees.is_empty() || task.assignees.as_slice() == [requested_slug]
                {
                    (task.status != TaskStatus::Blocked || !task.blockers().is_empty())
                        && task.claimed_by.is_none()
                } else {
                    let live = match &live_slugs_cache {
                        Some(live) => live,
                        None => {
                            let sessions = local_live_sessions()?;
                            let fleet = read_fleet_live_sessions()
                                .filter(|census| census.complete)
                                .context("cannot verify fleet slot workers for piece assignee")?;
                            let mut slugs: BTreeSet<String> =
                                live_slugs(&sessions, &fleet.sessions)
                                    .into_iter()
                                    .map(str::to_owned)
                                    .collect();
                            if let Some(slug) = lead_slug.as_deref() {
                                slugs.insert(slug.to_owned());
                            }
                            live_slugs_cache.insert(slugs)
                        }
                    };
                    piece_available(task, requested_slug, live)
                };
                ensure!(
                    task.parent_id.as_deref() == Some(&series.id) && available,
                    "series piece `{}` changed during launch",
                    task.id
                );
            }
            for blocker in task.blockers() {
                if !(is_piece && piece_ids.contains(blocker.as_str()))
                    && checked.insert(blocker.clone())
                {
                    ensure!(
                        tasks::load_record_for_read(dir, &blocker)?
                            .status
                            .is_terminal(),
                        "prerequisite `{blocker}` reopened during launch"
                    );
                }
            }
        }
        ensure!(
            children.iter().any(|piece| !piece.status.is_terminal()),
            "series has no unfinished pieces"
        );
        Ok(())
    }
}

pub(crate) fn record_error(
    lane: &str,
    error: Option<(Option<&str>, &str)>,
) -> Result<Option<LaunchError>> {
    let path = rule_path(lane)?.with_extension("state");
    let mut state: RuntimeState = crate::paths::read_json_opt(&path)?.unwrap_or_default();
    let next = error.map(|(series, message)| LaunchError::new(series, message, session::now_ms()));
    if let Some(next) = &next
        && state.last_error.as_ref().is_none_or(|previous| {
            previous.series != next.series || previous.message != next.message
        })
    {
        tracing::warn!(lane, series = ?next.series, "task slot launch refused: {}", next.message);
    }
    state.last_error = next;
    write(&path, &state)?;
    Ok(state.last_error)
}

pub(crate) fn clear_prepare_error(lane: &str) -> Result<()> {
    let path = rule_path(lane)?.with_extension("state");
    let mut state: RuntimeState = crate::paths::read_json_opt(&path)?.unwrap_or_default();
    if state
        .last_error
        .as_ref()
        .is_some_and(|error| error.series.is_none() && !is_lead_resolution_error(&error.message))
    {
        state.last_error = None;
        write(&path, &state)?;
    }
    Ok(())
}

pub(crate) fn clear_launch_error(lane: &str, series: &str) -> Result<()> {
    let path = rule_path(lane)?.with_extension("state");
    let mut state: RuntimeState = crate::paths::read_json_opt(&path)?.unwrap_or_default();
    if state
        .last_error
        .as_ref()
        .is_some_and(|error| error.resolved_by(series))
    {
        state.last_error = None;
        write(&path, &state)?;
    }
    Ok(())
}

pub(crate) fn enabled_rules(scans: &[Snapshot]) -> Result<Vec<Rule>> {
    // a removed or paused copy still supersedes older published and local rules.
    let mut newest: HashMap<&str, u64> = HashMap::new();
    for (_, rows) in scans {
        for task in rows.iter() {
            if let Some(stamp) = slot_rule_stamp(task) {
                newest
                    .entry(&task.id)
                    .and_modify(|seen| *seen = (*seen).max(stamp))
                    .or_insert(stamp);
            }
        }
    }
    let mut rules = Vec::new();
    let mut included = HashSet::new();
    for (dir, rows) in scans {
        for task in rows.iter() {
            let Some(&stamp) = newest.get(task.id.as_str()) else {
                continue;
            };
            if slot_rule_stamp(task).unwrap_or_default() < stamp || !included.insert(&task.id) {
                continue;
            }
            if let Some(rule) = Rule::from_task(dir, task)
                && rule.limit > 0
                && !task.status.is_terminal()
            {
                rules.push(rule);
            }
        }
    }
    for (rule, mtime_ms) in local_file_rules()? {
        if newest.contains_key(rule.lane.as_str()) {
            continue;
        }
        if let Some((dir, rows)) = scans.iter().find(|(dir, _)| *dir == rule.dir)
            && let Some(task) = rows.iter().find(|task| task.id == rule.lane)
        {
            if let Ok(value) = rule.to_published_value()
                && let Err(error) = tasks::write_slot_rule(dir, &rule.lane, value, Some(mtime_ms))
            {
                tracing::warn!("migrate local slot rule {}: {error:#}", rule.lane);
            }
            if rule.limit > 0 && !task.status.is_terminal() {
                rules.push(rule);
            }
        } else if rule.limit > 0 {
            rules.push(rule);
        }
    }
    Ok(rules)
}

enum SlotAttempt {
    Pending,
    Started,
    Absent,
    Failed(String),
}

fn reconcile_state(
    state: &mut RuntimeState,
    now: u64,
    resolved: &HashSet<&str>,
    settle: bool,
) -> Result<bool> {
    let mut dirty = false;
    if let Some(legacy) = state.pending.take() {
        state.in_flight.push(legacy);
        dirty = true;
    }
    let mut active = Vec::with_capacity(state.in_flight.len());
    for mut entry in std::mem::take(&mut state.in_flight) {
        let reserved_at = *entry.reserved_at_ms.get_or_insert_with(|| {
            dirty = true;
            now
        });
        let outcome = if let Some(machine) = &entry.machine {
            if resolved.contains(entry.series.as_str()) {
                SlotAttempt::Started
            } else {
                let attempt = remote_slot_attempt(machine, &entry.token, settle);
                let attempt = if !settle && matches!(attempt, SlotAttempt::Absent) {
                    SlotAttempt::Pending
                } else {
                    attempt
                };
                match attempt {
                    SlotAttempt::Pending
                        if now.saturating_sub(reserved_at)
                            >= crate::launch_receipt::SLOT_LAUNCH_DEADLINE.as_millis() as u64 =>
                    {
                        SlotAttempt::Failed(format!(
                            "remote launch on {machine} started no session within {}m",
                            crate::launch_receipt::SLOT_LAUNCH_DEADLINE.as_secs() / 60
                        ))
                    }
                    outcome => outcome,
                }
            }
        } else {
            let attempt = if settle {
                launch_attempt::repair(&entry.token)?
            } else {
                launch_attempt::peek(&entry.token)?
            };
            match attempt {
                Some(Attempt::Pending { .. }) => SlotAttempt::Pending,
                Some(Attempt::Failed { error, .. }) => SlotAttempt::Failed(error),
                Some(Attempt::Started { session_id }) => {
                    match session::load_record_readonly(&session_id) {
                        Ok(record) if record.failed_to_start() => SlotAttempt::Failed(
                            record
                                .exit_reason
                                .unwrap_or_else(|| "worker failed to start".into()),
                        ),
                        _ => SlotAttempt::Started,
                    }
                }
                Some(Attempt::Abandoned) | None => SlotAttempt::Absent,
            }
        };
        match outcome {
            SlotAttempt::Pending => {
                active.push(entry);
                continue;
            }
            SlotAttempt::Failed(error) => {
                state.last_error = Some(LaunchError::new(Some(&entry.series), &error, now));
            }
            SlotAttempt::Started
                if state
                    .last_error
                    .as_ref()
                    .is_some_and(|error| error.resolved_by(&entry.series)) =>
            {
                state.last_error = None;
            }
            SlotAttempt::Started | SlotAttempt::Absent => {}
        }
        // the scan can predate the claim even after its launch receipt settles.
        state.settled_at.insert(entry.series, now);
        dirty = true;
    }
    state.in_flight = active;
    Ok(dirty)
}

#[derive(Deserialize)]
struct SlotSession {
    id: String,
    slug: Option<String>,
    agent: Option<String>,
    machine_id: Option<String>,
    started_at_ms: u64,
    live: bool,
    paused: Option<bool>,
    termination: Option<crate::events::TerminationAttribution>,
}

fn read_slot_session(id: &str) -> Result<Option<SlotSession>> {
    use crate::commands::federated::{daemon_rejection_status, owner_busy_refusal};

    let timeout = Duration::from_secs(8);
    let client = DaemonClient::load_coordinator_for_spawn(Some(timeout))?;
    let path = format!("/api/sessions/{id}");
    let deadline = Instant::now() + timeout;
    let mut delays = [Duration::from_millis(400), Duration::from_millis(800)].into_iter();
    loop {
        let error = match client
            .get_json_once_with_timeout(&path, deadline.saturating_duration_since(Instant::now()))
        {
            Ok(session) => return Ok(Some(session)),
            Err(error) if daemon_rejection_status(&error) == Some(404) => return Ok(None),
            Err(error) => error,
        };
        let Some(delay) = delays
            .next()
            .filter(|delay| owner_busy_refusal(&error) && Instant::now() + *delay < deadline)
        else {
            return Err(error);
        };
        std::thread::sleep(delay);
    }
}

pub(crate) fn check_previous_workers(
    ids: &[(String, Option<u64>)],
    slug: &str,
) -> Result<Option<String>> {
    let mut newest = None;
    let mut confirmed_release = None;
    let mut missing = Vec::new();
    for (id, release) in ids {
        let prior = if let Ok(record) = session::load_record_readonly(id) {
            if record.slug.as_deref() != Some(slug) {
                continue;
            }
            SlotSession {
                live: session::is_record_live_fresh(&record),
                id: record.id,
                slug: record.slug,
                agent: record.agent,
                machine_id: record.machine_id,
                started_at_ms: record.started_at_ms,
                paused: None,
                termination: crate::events::read_stop_attribution(&record.events_path)?,
            }
        } else {
            match read_slot_session(id).with_context(|| format!("check prior slot worker {id}")) {
                Ok(Some(prior)) => prior,
                Ok(None) => continue,
                Err(error)
                    if crate::commands::federated::fleet_error_code(&error)
                        == Some(crate::fleet::FleetErrorCode::UnknownTarget) =>
                {
                    let complete = error
                        .downcast_ref::<crate::fleet::FleetError>()
                        .and_then(|e| e.data.as_ref()?.get("projection_complete")?.as_bool());
                    if complete != Some(true) {
                        missing.push((*release, error));
                    }
                    continue;
                }
                Err(error) => return Err(error),
            }
        };
        if prior.slug.as_deref() != Some(slug) {
            continue;
        }
        ensure!(
            !prior.live,
            "previous slot worker {} is still live",
            prior.id
        );
        confirmed_release = confirmed_release.max(*release);
        if newest
            .as_ref()
            .is_none_or(|worker: &SlotSession| worker.started_at_ms < prior.started_at_ms)
        {
            newest = Some(prior);
        }
    }
    if let Some(prior) = &newest {
        ensure!(
            !prior
                .termination
                .as_ref()
                .is_some_and(|stop| stop.is_person_stop()),
            "previous slot worker {} was stopped by a person",
            prior.id
        );
    }
    // a missing projection is safe only behind a later, verified exit for this slug.
    for (release, error) in missing {
        if release.is_none() || release >= confirmed_release {
            return Err(error);
        }
    }
    Ok(newest.map(|prior| prior.id))
}

fn slot_worker_is_starting(parent: &str, slug: Option<&str>, series: &str) -> Result<bool> {
    let Some(slug) = slug else { return Ok(false) };
    Ok(crate::names::launch_slug_is_reserved(slug)?
        || crate::launch_receipt::slot_has_remote_worker(
            parent,
            slug,
            series,
            |machine, token| {
                matches!(
                    remote_slot_attempt(machine, token, false),
                    SlotAttempt::Pending
                )
            },
        )?)
}

fn remote_slot_attempt(machine: &str, token: &str, settle: bool) -> SlotAttempt {
    let timeout = Duration::from_secs(5);
    #[derive(Deserialize)]
    struct Receipt {
        #[serde(default)]
        pending: bool,
        #[serde(default)]
        settled_absent: bool,
        #[serde(default)]
        live: bool,
        session_id: Option<String>,
        failed: Option<String>,
        #[serde(default)]
        startup_failed: bool,
        exit_reason: Option<String>,
    }
    let result = crate::commands::federated::DaemonClient::load_fleet_for_spawn(Some(timeout))
        .and_then(|client| {
            client.post_json_with_timeout::<_, Receipt>(
                &format!("/api/machines/{machine}/launch-lookup"),
                &serde_json::json!({"launch_token": token, "settle": settle}),
                timeout,
            )
        });
    match result {
        Ok(receipt) if receipt.pending || receipt.live => SlotAttempt::Pending,
        Ok(receipt) => {
            if let Some(error) = receipt.failed {
                SlotAttempt::Failed(error)
            } else if receipt.startup_failed {
                SlotAttempt::Failed(
                    receipt
                        .exit_reason
                        .unwrap_or_else(|| "worker failed to start".into()),
                )
            } else if receipt.session_id.is_some() {
                SlotAttempt::Started
            } else if settle && !receipt.settled_absent {
                SlotAttempt::Pending
            } else {
                SlotAttempt::Absent
            }
        }
        Err(error) => {
            tracing::debug!(machine, "reconcile task slot launch {token}: {error:#}");
            SlotAttempt::Pending
        }
    }
}

pub(crate) fn reserve_launch(lane: &str, series: &str, machine: Option<&str>) -> Result<String> {
    let path = rule_path(lane)?.with_extension("state");
    let mut state: RuntimeState = crate::paths::read_json_opt(&path)?.unwrap_or_default();
    ensure!(
        !state.in_flight.iter().any(|entry| entry.series == series),
        "task slot launch already reserved for {series}"
    );
    let token = session::mint_launch_token();
    state.in_flight.push(Pending {
        series: series.to_owned(),
        token: token.clone(),
        machine: machine.map(str::to_owned),
        reserved_at_ms: Some(session::now_ms()),
    });
    write(&path, &state)?;
    Ok(token)
}

pub(crate) fn settle_launch(lane: &str, token: &str, cooldown: bool) -> Result<()> {
    let path = rule_path(lane)?.with_extension("state");
    let mut state: RuntimeState = crate::paths::read_json_opt(&path)?.unwrap_or_default();
    if let Some(index) = state
        .in_flight
        .iter()
        .position(|entry| entry.token == token)
    {
        let entry = state.in_flight.remove(index);
        if cooldown {
            state.settled_at.insert(entry.series, session::now_ms());
        }
        write(&path, &state)?;
    }
    Ok(())
}

fn record_lead_error_if_changed(
    state_path: &Path,
    state: &mut RuntimeState,
    lane: &str,
    message: &str,
) -> Result<()> {
    if state
        .last_error
        .as_ref()
        .is_some_and(|existing| existing.series.is_none() && existing.message == message)
    {
        return Ok(());
    }
    tracing::warn!(lane = %lane, "{message}");
    state.last_error = Some(LaunchError {
        series: None,
        message: message.to_owned(),
        at_ms: session::now_ms(),
    });
    write(state_path, state)
}

fn clear_lead_error_if_present(state_path: &Path, state: &mut RuntimeState) -> Result<()> {
    if state
        .last_error
        .as_ref()
        .is_some_and(|existing| is_lead_resolution_error(&existing.message))
    {
        state.last_error = None;
        write(state_path, state)?;
    }
    Ok(())
}

pub(crate) fn prepare(
    rule: Rule,
    scans: &[Snapshot],
    machine: &str,
    fleet_sessions: &impl Fn() -> Option<FleetLiveSessions>,
    skipped: &HashSet<String>,
    preview: &mut Option<LivePreview>,
) -> Result<Option<Launch>> {
    let state_path = rule_path(&rule.lane)?.with_extension("state");
    let mut state: RuntimeState = crate::paths::read_json_opt(&state_path)?.unwrap_or_default();
    let now = session::now_ms();
    let Some((_, rows)) = scans.iter().find(|(dir, _)| *dir == rule.dir) else {
        return Ok(None);
    };
    let Some(lane_task) = rows
        .iter()
        .find(|task| task.id == rule.lane && !task.status.is_terminal())
    else {
        return Ok(None);
    };
    let sessions = local_live_sessions()?;
    let lead = match resolve_lane_lead(&rule, lane_task, &sessions, fleet_sessions, machine) {
        LeadResolution::Local { lead, .. } => lead,
        LeadResolution::Remote { .. } => {
            clear_lead_error_if_present(&state_path, &mut state)?;
            return Ok(None);
        }
        res @ (LeadResolution::Missing | LeadResolution::Ambiguous(_)) => {
            if let Some(message) = res.error_message(&rule) {
                record_lead_error_if_changed(&state_path, &mut state, &rule.lane, &message)?;
            }
            return Ok(None);
        }
        LeadResolution::NotLocal => return Ok(None),
    };
    let preview = preview.insert(LivePreview {
        lead_session_id: lead.id.clone(),
        rule_updated_at: lane_task
            .extra
            .get("slots")
            .and_then(|value| value.get("updated_at"))
            .and_then(serde_json::Value::as_u64),
        ..LivePreview::default()
    });
    let fleet = fleet_sessions();
    let resolved = rows
        .iter()
        .filter(|task| task.parent_id.as_deref() == Some(&rule.lane))
        .filter(|task| {
            fleet.as_ref().is_some_and(|census| {
                census.sessions.iter().any(|worker| {
                    worker.live
                        && worker.parent_id.as_deref() == Some(&lead.id)
                        && task.claimed_by.as_deref() == Some(&worker.id)
                })
            })
        })
        .map(|task| task.id.as_str())
        .collect();
    let settled = state.settled_at.len();
    state.settled_at.retain(|series, _| {
        rows.iter().any(|task| {
            task.id == *series
                && task.parent_id.as_deref() == Some(&rule.lane)
                && !task.status.is_terminal()
        })
    });
    if reconcile_state(&mut state, now, &resolved, true)? || state.settled_at.len() != settled {
        write(&state_path, &state)?;
    }
    clear_lead_error_if_present(&state_path, &mut state)?;
    preview.last_launch_error = state.last_error.clone();
    let cwd = launch_cwd(&rule.dir, lead)?;
    let selection = select(&rule, rows, lead, &sessions, &state, machine, &|| {
        fleet.clone().map(|census| census.sessions)
    })?;
    preview.limit = selection.limit;
    preview.occupied = selection.occupied;
    preview.in_flight = selection.in_flight.clone();
    preview.ready = selection.ready.iter().map(series_decision_json).collect();
    if selection.occupied >= selection.limit {
        return Ok(None);
    }
    let actor = authorization::current_owned_session_actor(&lead.id, machine, session::now_ms())?;
    let requester = crate::events::ActionActor::from(&actor);
    let Some(series) = selection.ready.into_iter().find(|series| {
        series.decision.execution_target.is_some()
            && !skipped.contains(&series.task.id)
            && session::person_stop_holding(&requester, &series.slug).is_none()
    }) else {
        return Ok(None);
    };
    let target = series
        .decision
        .execution_target
        .as_deref()
        .unwrap_or("local");
    let execution_target =
        (target == "local" || series.placement != Placement::Workspace).then(|| target.to_owned());
    let preferred = &series.decision.preferred_options;
    let options = if !preferred.is_empty()
        && matches!(
            preview_slot(
                &rule,
                lead,
                &actor,
                &series,
                execution_target.as_deref(),
                preferred.clone(),
            ),
            Ok((_, _, None))
        ) {
        preferred.clone()
    } else {
        BTreeMap::new()
    };
    let prompt = series_brief(&rule.dir, rows, series.task, &series.children)?;
    let required_slots = selection.occupied + 1;
    if !load_rule(&rule.dir, &rule.lane)?
        .as_ref()
        .is_some_and(|loaded| {
            let named = loaded.names_lead(&lead.id, lead.slug.as_deref(), lead.agent.as_deref());
            loaded.permits_pending_launch(&rule, required_slots, named)
        })
    {
        return Ok(None);
    }
    let execution_target = if series.decision.automatic_shell {
        rule.execution_target.clone()
    } else {
        execution_target
    };
    let snapshot = crate::config_engine::runtime_snapshot(launch_config_cwd(&cwd, lead))?;
    let prompt = worker_brief(
        snapshot
            .engine
            .as_ref()
            .is_some_and(|engine| engine.value.tasks.slot_workers_finish),
        &prompt,
    );
    let spec = series.launch_spec(
        &rule,
        options,
        execution_target,
        Some(rule.worker_permissions(&snapshot)?),
    );
    Ok(Some(Launch {
        lane: rule.lane.clone(),
        cwd: cwd.to_string_lossy().into_owned(),
        actor,
        slug: series.slug.into_owned(),
        series: series.task.id.clone(),
        launch: spec,
        shared_lane: tasks::task_lane_is_shared(&rule.dir),
        vacancies: selection.limit - selection.occupied,
        prior_sessions: {
            let mut releases: HashMap<_, _> = tasks::released_claims(series.task).collect();
            series
                .task
                .sessions
                .iter()
                .map(|id| (id.clone(), releases.remove(id)))
                .collect()
        },
        task_record: tasks::to_file_string(series.task)?,
        placement: series.placement.clone(),
        fence: SeriesFence {
            rule,
            children: series.children.iter().map(|task| task.id.clone()).collect(),
            required_slots: Some(required_slots),
            lead_machine: Some(machine.to_owned()),
            placement: series.placement,
        },
        prompt,
    }))
}

fn series_brief(
    dir: &Path,
    rows: &[Arc<TaskRecord>],
    series: &TaskRecord,
    children: &[&TaskRecord],
) -> Result<String> {
    let mut prompt = std::iter::once(series)
        .chain(children.iter().copied())
        .map(|task| format!("## {} — {}\n\n{}", task.id, task.title, task.body.trim()))
        .collect::<Vec<_>>()
        .join("\n\n");
    if !series.sessions.is_empty() {
        let mut recent = Vec::new();
        for task in rows
            .iter()
            .filter(|task| task.id == series.id || task.parent_id.as_deref() == Some(&series.id))
        {
            let notes = tasks::task_notes(dir, task)?;
            recent.extend(
                notes
                    .entries
                    .into_iter()
                    .map(|(key, text)| (key, &task.id, text)),
            );
            if let Some(missing) = notes.missing {
                prompt.push_str(&format!(
                    "\n\nNotes for {} are unavailable: {missing}.",
                    task.id
                ));
            }
        }
        recent.sort_by(|a, b| a.0.cmp(&b.0));
        if !recent.is_empty() {
            prompt.push_str("\n\nRecent notes:\n");
            for (_, id, text) in recent.iter().rev().take(5).rev() {
                prompt.push_str(&format!("\n{id}: {text}\n"));
            }
        }
    }
    Ok(prompt)
}

fn worker_brief(finish: bool, series: &str) -> String {
    let next = if finish {
        ""
    } else {
        " If the lead queued more work behind you or the lane has a ready series, finish hands it to you instead of ending; continue on it, and end with tm finish --force only when your context has compacted more than once or you hit a quota stop."
    };
    format!(
        "Take this series in the order below. Claim each child before starting it. Record progress and results on the tasks. Message the lead only for a blocker. Keep the series while waiting for a dependency. Mark the series done after all its children are complete, then run tm finish.{next}\n\n{series}"
    )
}

pub(crate) fn continue_slot_worker(worker: &SessionRecord) -> Result<Option<String>> {
    let (Some(parent), Some(slug)) = (worker.parent_id.as_deref(), worker.slug.as_deref()) else {
        return Ok(None);
    };
    let cwd = Path::new(&worker.cwd);
    if crate::config_engine::runtime_snapshot(cwd)?
        .engine
        .as_ref()
        .is_some_and(|engine| engine.value.tasks.slot_workers_finish)
    {
        return Ok(None);
    }
    let lead = crate::commands::federated::resolve_session_record(parent)?;
    if crate::pause::is_paused(&lead)? {
        return Ok(None);
    }
    for (dir, rows) in active_task_rows(cwd) {
        for rule in rows
            .iter()
            .filter_map(|task| Rule::from_task(&dir, task))
            .filter(|rule| {
                rule.limit > 0
                    && rule.names_lead(&lead.id, lead.slug.as_deref(), lead.agent.as_deref())
            })
        {
            let (subtree, _) = tasks::scan_subtree_indexed(&dir, &rule.lane, false, true)?;
            if !subtree.iter().any(|series| {
                series.parent_id.as_deref() == Some(rule.lane.as_str())
                    && (series.claimed_by.as_deref() == Some(worker.id.as_str())
                        || series.assignees.iter().any(|assignee| assignee == slug))
            }) {
                continue;
            }
            if let Some(next) = next_work(&rule, &lead, &worker.id, slug)? {
                return Ok(Some(next));
            }
        }
    }
    Ok(None)
}

#[derive(Deserialize)]
struct ContinuationSeries {
    id: String,
    children: Vec<String>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Continuation {
    Current(ContinuationSeries),
    Next {
        ready: Vec<ContinuationSeries>,
        close: Vec<String>,
    },
}

fn next_work(
    rule: &Rule,
    lead: &SessionRecord,
    worker_id: &str,
    slug: &str,
) -> Result<Option<String>> {
    let dir = &rule.dir;
    let lane = rule.lane.as_str();
    let (subtree, terminal) = tasks::scan_subtree_indexed(dir, lane, true, false)?;
    let rows: Vec<_> = subtree.into_iter().map(Arc::new).collect();
    let tasks: HashMap<_, _> = rows
        .iter()
        .map(|task| (task.id.as_str(), task.as_ref()))
        .collect();
    let lane_task = tasks.get(lane).context("staffing lane disappeared")?;
    let lane_placement = lane_task
        .placement
        .as_ref()
        .unwrap_or(rule.placement.value());
    let has_pieces: HashSet<_> = rows
        .iter()
        .filter_map(|task| task.parent_id.as_deref())
        .collect();
    let mut nested_lanes = Vec::new();
    let facts: Vec<_> = rows
        .iter()
        .map(|task| {
            if task.id == lane {
                return staffing_task(task, lane, Some(lane_placement), None);
            }
            if task.parent_id.as_deref() == Some(lane) {
                if task.slot_rule().is_some() {
                    nested_lanes.push(&task.id);
                }
                let placement = task.placement.as_ref().unwrap_or(lane_placement);
                let series_slug = series_slug(task, has_pieces.contains(task.id.as_str()));
                return staffing_task(task, lane, Some(placement), series_slug.as_deref());
            }
            staffing_task(task, lane, None, None)
        })
        .collect();
    let status: BTreeMap<_, _> = tasks
        .iter()
        .map(|(id, task)| (*id, task.status))
        .chain(terminal.iter().map(|id| (id.as_str(), TaskStatus::Done)))
        .collect();
    let sessions = local_live_sessions()?;
    let fleet_census = read_fleet_live_sessions();
    let fleet_complete = fleet_census.as_ref().is_some_and(|census| census.complete);
    let fleet = fleet_census
        .as_ref()
        .map_or(&[][..], |census| census.sessions.as_slice());
    let mut live: BTreeSet<String> = live_slugs(&sessions, fleet)
        .into_iter()
        .map(str::to_owned)
        .collect();
    if let Some(lead_slug) = lead.slug.as_deref() {
        live.insert(lead_slug.to_owned());
    }
    let plan: Option<Continuation> = staff(
        rule,
        &serde_json::json!({
            "lane": lane, "limit": 1, "max": 1, "group": rule.group, "effort": rule.effort,
            "who": rule.who, "compact_at": rule.compact_at, "placement": lane_placement,
            "in_place": lane_placement == &Placement::Workspace,
            "machine": lead.machine_id, "lead": {"id": lead.id, "slug": lead.slug},
            "execution_target": rule.execution_target, "execution_targets": [],
            "shared_execution_target": null, "now_ms": session::now_ms(), "status": status,
            "tasks": facts, "workers": [], "live_slugs": live_slugs(&sessions, fleet),
            "fleet_complete": fleet_complete,
            "starting": [], "launches": {}, "last_error": null,
            "finishing": {"id": worker_id, "slug": slug, "nested_lanes": nested_lanes},
        }),
    )?;
    let brief = |work: &ContinuationSeries| -> Result<(&TaskRecord, String)> {
        let series = tasks
            .get(work.id.as_str())
            .copied()
            .filter(|task| task.parent_id.as_deref() == Some(lane))
            .context("staffing rule returned work outside the lane")?;
        let pieces = planned_pieces(&tasks, &series.id, &work.children)?;
        Ok((series, series_brief(dir, &rows, series, &pieces)?))
    };
    let (ready, close) = match plan {
        None => return Ok(None),
        Some(Continuation::Current(work)) => {
            let (series, brief) = brief(&work)?;
            return Ok(Some(format!(
                "{} still has ready pieces; continue on it.\n\n{brief}",
                series.id
            )));
        }
        Some(Continuation::Next { ready, close }) => (ready, close),
    };
    for work in ready {
        let (series, brief) = brief(&work)?;
        let stale_assignees: Vec<String> = if fleet_complete
            && series
                .assignees
                .iter()
                .all(|assignee| assignee == slug || !live.contains(assignee.as_str()))
        {
            series
                .assignees
                .iter()
                .filter(|assignee| assignee.as_str() != slug)
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let claimed = tasks::claim_with_patch_when(
            dir,
            &series.id,
            worker_id,
            None,
            tasks::TaskPatch {
                add_assignees: vec![slug.to_string()],
                remove_assignees: stale_assignees.clone(),
                ..Default::default()
            },
            false,
            &|current| {
                let assignees_ok = current.assignees.is_empty()
                    || current.assignees.as_slice() == [slug]
                    || (!stale_assignees.is_empty() && current.assignees == series.assignees);
                ensure!(
                    assignees_ok
                        && current.labels == series.labels
                        && current.blockers() == series.blockers()
                        && series_ready(
                            current,
                            lane,
                            &series_slug(current, true).unwrap_or_default()
                        ),
                    "series is no longer ready for staffing",
                );
                Ok(())
            },
        );
        if let Err(error) = claimed {
            tracing::debug!("next series {}: {error:#}", series.id);
            continue;
        }
        // close the old series after claiming its successor so the slot stays occupied.
        for id in close {
            tasks::apply_patch_when(
                dir,
                &id,
                tasks::TaskPatch {
                    status: Some(TaskStatus::Done),
                    ..Default::default()
                },
                |current| {
                    ensure!(
                        current.parent_id.as_deref() == Some(lane)
                            && current.claimed_by.as_deref() == Some(worker_id),
                        "series {id} changed hands during continuation",
                    );
                    Ok(())
                },
            )?;
        }
        return Ok(Some(format!(
            "took {}; continue on it.\n\n{}",
            series.id,
            worker_brief(false, &brief)
        )));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control_responder(socket: &Path) -> std::thread::JoinHandle<()> {
        let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
        std::thread::spawn(move || {
            use std::io::{BufRead, Write};
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut line = String::new();
                if std::io::BufReader::new(&stream)
                    .read_line(&mut line)
                    .unwrap()
                    == 0
                {
                    break;
                }
                stream.write_all(b"ok\n").unwrap();
            }
        })
    }

    #[test]
    fn global_lead_launches_in_project_owning_its_lane() {
        if crate::test_env::run_in_isolated_process() {
            return;
        }
        let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
        let repo = home.path().join("repo");
        let global_agent = home.path().join("agent");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&global_agent).unwrap();
        let repo = fs::canonicalize(repo).unwrap();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .current_dir(&repo)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        };
        git(&["init", "-q"]);
        git(&["commit", "--allow-empty", "-qm", "fixture"]);
        fs::write(
            home.path().join("config/engine.yaml"),
            format!("schema: 1\nprojects:\n  roots: [{}]\n", repo.display()),
        )
        .unwrap();
        let dir = tasks::project_dir_for_cwd(&repo);
        let series = tasks::create(
            &dir,
            None,
            tasks::TaskPatch {
                title: Some("Series".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let mut lead: SessionRecord = serde_json::from_value(serde_json::json!({
            "id": "s1", "slug": "lead", "pid": 1, "command": [],
            "cwd": global_agent, "scope": "global", "started_at_ms": 1,
            "socket_path": "/tmp/unused.sock", "pty_log_path": "/tmp/unused.pty",
            "events_path": "/tmp/unused.events", "summary_path": "/tmp/unused.md"
        }))
        .unwrap();
        let cwd = launch_cwd(&dir, &lead).unwrap();
        assert_eq!(cwd, repo);
        assert_eq!(
            tasks::locate_for_read(&cwd, &series.id).unwrap(),
            (dir.clone(), series.id)
        );
        lead.cwd = repo.to_string_lossy().into_owned();
        assert_eq!(launch_cwd(&dir, &lead).unwrap(), repo);
    }

    #[test]
    fn refill_honors_pause_and_keeps_series_order_and_dependencies() {
        let _home = crate::machine::TempStateHome::new();
        let lead: SessionRecord = serde_json::from_value(serde_json::json!({
            "id": "s1", "slug": "lead", "pid": 1, "command": [],
            "cwd": "/tmp", "scope": "project", "started_at_ms": 1,
            "socket_path": "/tmp/unused.sock",
            "pty_log_path": "/tmp/unused.pty", "events_path": "/tmp/unused.events",
            "summary_path": "/tmp/unused.md"
        }))
        .unwrap();
        let rule = Rule {
            lane: "t-lane".into(),
            lead: "lead".into(),
            dir: tasks::project_dir_for_cwd(Path::new("/tmp")),
            limit: 1,
            group: "workers".into(),
            who: Vec::new(),
            need: Vec::new(),
            effort: "standard".into(),
            compact_at: None,
            permissions: None,
            tier_authority: None,
            execution_target: None,
            placement: RulePlacement::default(),
            staffing: None,
            max: None,
        };
        let row = |fields: &str| Arc::new(tasks::parse(&format!("---\n{fields}\n---\n")).unwrap());
        let released = |fields: &str| {
            let mut series = row(fields);
            Arc::make_mut(&mut series)
                .release_for_slots("t-lane")
                .unwrap();
            series
        };
        let mut rows = vec![
            row("id: t-lane\ntitle: Lane\nassignees: [lead]"),
            row(
                "id: t-busy\ntitle: Active series\nparent_id: t-lane\nassignees: [busy-worker]\nclaimed_by: s2\nstatus: in_progress",
            ),
            row("id: t-busy-piece\ntitle: Active piece\nparent_id: t-busy\nclaimed_by: s2"),
            released("id: t-series\ntitle: Ready series\nparent_id: t-lane\nassignees: [worker]"),
            row(
                "id: t-a\ntitle: Second piece\nparent_id: t-series\nfield_marks: { 'blocker_added:t-z': 1 }",
            ),
            row("id: t-z\ntitle: First piece\nparent_id: t-series"),
            row(
                "id: t-blocked\ntitle: Blocked series\nparent_id: t-lane\nassignees: [blocked-worker]",
            ),
            row(
                "id: t-blocked-piece\ntitle: Blocked piece\nparent_id: t-blocked\nfield_marks: { 'blocker_added:t-external': 1 }",
            ),
            row("id: t-external\ntitle: External prerequisite"),
        ];
        crate::test_loopback::serve_idle_fleet();
        let full = select(
            &rule,
            &rows,
            &lead,
            &[],
            &RuntimeState::default(),
            "machine",
            &|| {
                Some(vec![LiveSessionRef {
                    id: "s2".into(),
                    slug: Some("busy-worker".into()),
                    agent: None,
                    machine_id: Some("remote".into()),
                    parent_id: Some("s1".into()),
                    launch_receipt: None,
                    live: true,
                }])
            },
        )
        .unwrap();
        assert_eq!(full.limit, full.occupied);
        assert_eq!(full.ready.len(), 1);
        rows[1] = row("id: t-busy\ntitle: Completed series\nparent_id: t-lane\nstatus: done");
        rows[2] = row("id: t-busy-piece\ntitle: Completed piece\nparent_id: t-busy\nstatus: done");
        crate::pause::pause(&lead).unwrap();
        let paused = select(
            &rule,
            &rows,
            &lead,
            &[],
            &RuntimeState::default(),
            "machine",
            &|| Some(vec![]),
        )
        .unwrap();
        assert_eq!(paused.limit, 0);
        assert!(paused.ready.is_empty());

        crate::pause::resume(&lead).unwrap();
        let refill = select(
            &rule,
            &rows,
            &lead,
            &[],
            &RuntimeState::default(),
            "machine",
            &|| Some(vec![]),
        )
        .unwrap();

        let preparing = RuntimeState {
            in_flight: vec![Pending {
                series: "t-series".into(),
                token: "token".into(),
                machine: None,
                reserved_at_ms: None,
            }],
            ..RuntimeState::default()
        };
        let while_preparing = select(&rule, &rows, &lead, &[], &preparing, "machine", &|| {
            Some(vec![])
        })
        .unwrap();
        assert_eq!(while_preparing.occupied, 1);
        assert_eq!(while_preparing.in_flight, ["t-series"]);
        assert!(while_preparing.ready.is_empty());
        assert_eq!(refill.occupied, 0);
        let [series] = refill.ready.as_slice() else {
            panic!("expected one ready series")
        };
        assert_eq!(
            (series.task.id.as_str(), series.slug.as_ref()),
            ("t-series", "worker")
        );
        assert_eq!(
            series
                .children
                .iter()
                .map(|piece| piece.id.as_str())
                .collect::<Vec<_>>(),
            ["t-z", "t-a"]
        );

        Arc::make_mut(&mut rows[5]).commits.push("piece-sha".into());
        let with_piece_commit = select(
            &rule,
            &rows,
            &lead,
            &[],
            &RuntimeState::default(),
            "machine",
            &|| Some(vec![]),
        )
        .unwrap();
        assert_eq!(
            preview_series_json(&rule, None, None, &with_piece_commit.ready[0])["decision"],
            "launch"
        );

        Arc::make_mut(&mut rows[3])
            .commits
            .push("series-sha".into());
        rows.push(released(
            "id: t-next\ntitle: Next series\nparent_id: t-lane\nassignees: [next-worker]",
        ));
        rows.push(row(
            "id: t-next-piece\ntitle: Next piece\nparent_id: t-next",
        ));
        let with_series_commit = select(
            &rule,
            &rows,
            &lead,
            &[],
            &RuntimeState::default(),
            "machine",
            &|| Some(vec![]),
        )
        .unwrap();
        let resumed = with_series_commit
            .ready
            .iter()
            .find(|s| s.task.id == "t-series")
            .unwrap();
        let preview = preview_series_json(&rule, None, None, resumed);
        assert_eq!(preview["decision"], "launch");
        assert!(
            with_series_commit
                .ready
                .iter()
                .any(|s| s.task.id == "t-next" && s.decision.execution_target.is_some())
        );
        let retrying = RuntimeState {
            last_error: Some(LaunchError::new(
                Some("t-series"),
                "worktree is already held",
                1,
            )),
            settled_at: BTreeMap::from([("t-series".into(), session::now_ms())]),
            ..RuntimeState::default()
        };
        let retried = select(&rule, &rows, &lead, &[], &retrying, "machine", &|| {
            Some(vec![])
        })
        .unwrap();
        for series in &retried.ready {
            let preview = preview_series_json(&rule, None, None, series);
            if series.task.id == "t-series" {
                assert_eq!(preview["decision"], "hold");
                assert_eq!(preview["reason"], "worktree is already held");
            } else {
                assert_eq!(preview["decision"], "launch");
            }
        }

        rows[5] = row(
            "id: t-z\ntitle: First piece\nparent_id: t-series\nfield_marks: { 'blocker_added:t-external': 1 }",
        );
        rows.push(row(
            "id: t-free\ntitle: Independent piece\nparent_id: t-series",
        ));
        let partially_blocked = select(
            &rule,
            &rows,
            &lead,
            &[],
            &RuntimeState::default(),
            "machine",
            &|| Some(vec![]),
        )
        .unwrap();
        let series = partially_blocked
            .ready
            .iter()
            .find(|s| s.task.id == "t-series")
            .unwrap();
        assert_eq!(
            series
                .children
                .iter()
                .map(|piece| piece.id.as_str())
                .collect::<Vec<_>>(),
            ["t-free"]
        );
        rows[5] =
            row("id: t-z\ntitle: Manually blocked piece\nparent_id: t-series\nstatus: blocked");
        let manually_blocked = select(
            &rule,
            &rows,
            &lead,
            &[],
            &RuntimeState::default(),
            "machine",
            &|| Some(vec![]),
        )
        .unwrap();
        let series = manually_blocked
            .ready
            .iter()
            .find(|s| s.task.id == "t-series")
            .unwrap();
        assert_eq!(
            series
                .children
                .iter()
                .map(|piece| piece.id.as_str())
                .collect::<Vec<_>>(),
            ["t-free"]
        );
        rows.pop();
        let all_blocked = select(
            &rule,
            &rows,
            &lead,
            &[],
            &RuntimeState::default(),
            "machine",
            &|| Some(vec![]),
        )
        .unwrap();
        assert!(!all_blocked.ready.iter().any(|s| s.task.id == "t-series"));

        rows[3] = released(
            "id: t-series\ntitle: Abandoned series\nparent_id: t-lane\nassignees: [worker]\nstatus: in_progress\nsessions: [old-worker]\nowner_status: { state: needs, text: review, updated_at: 1 }",
        );
        rows[5] = row("id: t-z\ntitle: Abandoned piece\nparent_id: t-series\nstatus: in_progress");
        let abandoned = select(
            &rule,
            &rows,
            &lead,
            &[],
            &RuntimeState::default(),
            "machine",
            &|| Some(vec![]),
        )
        .unwrap();
        let resumed = abandoned
            .ready
            .iter()
            .find(|s| s.task.id == "t-series")
            .unwrap();
        assert!(series_ready(resumed.task, "t-lane", "worker"));
        assert!(
            resumed.children.iter().any(
                |piece| piece.id == "t-z" && piece_available(piece, "worker", &BTreeSet::new())
            )
        );

        rows[3] = row(
            "id: t-series\ntitle: Held series\nparent_id: t-lane\nassignees: [worker]\nstatus: blocked\nsessions: [old-worker]",
        );
        let held = select(
            &rule,
            &rows,
            &lead,
            &[],
            &RuntimeState::default(),
            "machine",
            &|| Some(vec![]),
        )
        .unwrap();
        assert!(!series_ready(&rows[3], "t-lane", "worker"));
        assert!(held.held.iter().any(
            |item| item["task"] == "t-series" && item["reason"] == "series is manually blocked"
        ));

        rows[3] =
            released("id: t-series\ntitle: Missing assignee\nparent_id: t-lane\nstatus: open");
        let derived = select(
            &rule,
            &rows,
            &lead,
            &[],
            &RuntimeState::default(),
            "machine",
            &|| Some(vec![]),
        )
        .unwrap();
        let derived_series = derived
            .ready
            .iter()
            .find(|s| s.task.id == "t-series")
            .expect("unassigned series with unfinished pieces should derive a slug");
        assert_eq!(derived_series.slug.as_ref(), "missing-assignee-series");

        rows[3] = row(
            "id: t-series\ntitle: Invalid assignee\nparent_id: t-lane\nassignees: [r344740]\nstatus: open",
        );
        let missing = select(
            &rule,
            &rows,
            &lead,
            &[],
            &RuntimeState::default(),
            "machine",
            &|| Some(vec![]),
        )
        .unwrap();
        assert!(missing.held.iter().any(|item| item["task"] == "t-series"
            && item["reason"] == "series needs exactly one valid worker slug as assignee"));

        rows[3] =
            row("id: t-series\ntitle: Blocked unassigned\nparent_id: t-lane\nstatus: blocked");
        let blocked_unassigned = select(
            &rule,
            &rows,
            &lead,
            &[],
            &RuntimeState::default(),
            "machine",
            &|| Some(vec![]),
        )
        .unwrap();
        assert!(
            !blocked_unassigned
                .ready
                .iter()
                .any(|s| s.task.id == "t-series")
        );
        assert!(blocked_unassigned.held.iter().any(
            |item| item["task"] == "t-series" && item["reason"] == "series is manually blocked"
        ));

        rows[3] = row(
            "id: t-series\ntitle: Claimed series\nparent_id: t-lane\nassignees: [worker]\nstatus: in_progress\nclaimed_by: live-worker",
        );
        let claimed = select(
            &rule,
            &rows,
            &lead,
            &[],
            &RuntimeState::default(),
            "machine",
            &|| Some(vec![]),
        )
        .unwrap();
        assert!(!series_ready(&rows[3], "t-lane", "worker"));
        assert!(claimed.held.iter().any(|item| item["task"] == "t-series"
            && item["reason"] == "series is claimed by live-worker"));
    }

    #[test]
    fn finish_closes_the_finished_series_and_claims_the_next_unlabeled_one() {
        let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
        let dir = home.path().join("tasks");
        fs::create_dir_all(&dir).unwrap();
        let create = |title: &str, parent: Option<&str>, labels: &[&str]| {
            tasks::create(
                &dir,
                None,
                tasks::TaskPatch {
                    title: Some(title.into()),
                    parent_id: parent.map(str::to_owned),
                    add_labels: labels.iter().map(|label| label.to_string()).collect(),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let lane = create("Lane", None, &[]);
        let finished = create("Finished series", Some(&lane.id), &[]);
        let done_piece = create("Done piece", Some(&finished.id), &[]);
        let labeled = create("Labeled series", Some(&lane.id), &["model:sol"]);
        create("Labeled piece", Some(&labeled.id), &[]);
        let next = create("Next series", Some(&lane.id), &[]);
        let next_piece = create("Next piece", Some(&next.id), &[]);
        let lead: SessionRecord = serde_json::from_value(serde_json::json!({
            "id": "s1", "slug": "lead", "pid": 1, "command": [],
            "cwd": home.path(), "scope": "global", "started_at_ms": 1,
            "socket_path": "/tmp/unused.sock", "pty_log_path": "/tmp/unused.pty",
            "events_path": "/tmp/unused.events", "summary_path": "/tmp/unused.md"
        }))
        .unwrap();
        let rule = Rule {
            lane: lane.id.clone(),
            lead: "lead".into(),
            dir: dir.clone(),
            limit: 1,
            group: "workers".into(),
            who: Vec::new(),
            need: Vec::new(),
            effort: "standard".into(),
            compact_at: None,
            permissions: None,
            tier_authority: None,
            execution_target: None,
            placement: RulePlacement::default(),
            staffing: None,
            max: None,
        };
        tasks::claim_unheld(&dir, &finished.id, "w1", None).unwrap();
        let brief = next_work(&rule, &lead, "w1", "worker").unwrap().unwrap();
        assert!(brief.starts_with(&format!("{} still has ready pieces", finished.id)));
        assert!(brief.contains(&done_piece.id));
        tasks::apply_patch(
            &dir,
            &done_piece.id,
            tasks::TaskPatch {
                status: Some(TaskStatus::Done),
                ..Default::default()
            },
        )
        .unwrap();

        tasks::release_slot_series(&dir, &lane.id, std::slice::from_ref(&labeled.id)).unwrap();
        assert!(next_work(&rule, &lead, "w1", "worker").unwrap().is_none());
        tasks::release_slot_series(&dir, &lane.id, std::slice::from_ref(&next.id)).unwrap();
        let brief = next_work(&rule, &lead, "w1", "worker").unwrap().unwrap();
        assert!(brief.starts_with(&format!("took {}", next.id)), "{brief}");

        let load = |id: &str| tasks::load_record_for_read(&dir, id).unwrap();
        assert_eq!(load(&finished.id).status, TaskStatus::Done);
        let taken = load(&next.id);
        assert_eq!(taken.claimed_by.as_deref(), Some("w1"));
        assert_eq!(taken.assignees, vec!["worker".to_string()]);
        assert!(load(&next_piece.id).claimed_by.is_none());
        assert!(load(&labeled.id).claimed_by.is_none());
    }

    #[test]
    fn ended_assignees_are_treated_as_empty_when_staffing_and_continuing() {
        let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
        crate::test_loopback::serve_idle_fleet();
        let dir = home.path().join("tasks");
        fs::create_dir_all(&dir).unwrap();
        let create = |title: &str, parent: Option<&str>, assignees: &[&str]| {
            tasks::create(
                &dir,
                None,
                tasks::TaskPatch {
                    title: Some(title.into()),
                    parent_id: parent.map(str::to_owned),
                    add_assignees: assignees.iter().map(|slug| slug.to_string()).collect(),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let lane = create("Lane", None, &["lead"]);
        let live_pid = std::process::id();
        let lead_sock = crate::paths::socket_path("s-lead").unwrap();
        let _lead_responder = control_responder(&lead_sock);
        let lead: SessionRecord = serde_json::from_value(serde_json::json!({
            "id": "s-lead", "slug": "lead", "machine_id": "m1", "pid": live_pid, "command": [],
            "cwd": home.path(), "scope": "global", "started_at_ms": 1,
            "socket_path": lead_sock, "pty_log_path": "/tmp/unused.pty",
            "events_path": "/tmp/unused.events", "summary_path": "/tmp/unused.md"
        }))
        .unwrap();
        session::write_record(&lead).unwrap();

        let other_sock = crate::paths::socket_path("s-live-other").unwrap();
        let _other_responder = control_responder(&other_sock);
        let live_other: SessionRecord = serde_json::from_value(serde_json::json!({
            "id": "s-live-other", "slug": "live-other", "machine_id": "m1", "pid": live_pid, "command": [],
            "cwd": home.path(), "scope": "global", "started_at_ms": 1,
            "socket_path": other_sock, "pty_log_path": "/tmp/unused.pty",
            "events_path": "/tmp/unused.events", "summary_path": "/tmp/unused.md"
        }))
        .unwrap();
        session::write_record(&live_other).unwrap();

        let rule = Rule {
            lane: lane.id.clone(),
            lead: "lead".into(),
            dir: dir.clone(),
            limit: 2,
            group: "workers".into(),
            who: Vec::new(),
            need: Vec::new(),
            effort: "standard".into(),
            compact_at: None,
            permissions: None,
            tier_authority: None,
            execution_target: None,
            placement: RulePlacement::default(),
            staffing: None,
            max: None,
        };
        tasks::write_slot_rule(&dir, &lane.id, rule.to_published_value().unwrap(), None).unwrap();

        // Series with a piece carrying an ended worker's assignee is selectable and passes claim fence.
        let ended_piece_series = create("Reshaped series", Some(&lane.id), &["new-worker"]);
        let stale_piece = create(
            "Moved piece",
            Some(&ended_piece_series.id),
            &["ended-worker"],
        );
        let live_piece_series = create("Live piece series", Some(&lane.id), &["other-series"]);
        let live_piece = create("Live piece", Some(&live_piece_series.id), &["live-other"]);
        tasks::release_slot_series(
            &dir,
            &lane.id,
            &[ended_piece_series.id.clone(), live_piece_series.id.clone()],
        )
        .unwrap();

        let rows: Vec<Arc<TaskRecord>> = tasks::scan_subtree_indexed(&dir, &lane.id, true, false)
            .unwrap()
            .0
            .into_iter()
            .map(Arc::new)
            .collect();
        let sel = select(
            &rule,
            &rows,
            &lead,
            &[lead.clone(), live_other.clone()],
            &RuntimeState::default(),
            "m1",
            &|| Some(vec![]),
        )
        .unwrap();
        assert!(sel.ready.iter().any(|s| s.task.id == ended_piece_series.id));
        assert!(sel.held.iter().any(|item| {
            item["task"] == live_piece_series.id
                && item["reason"]
                    .as_str()
                    .is_some_and(|r| r.contains("assigned to another worker"))
        }));

        crate::test_loopback::serve_empty_fleet();
        let worker_sock = crate::paths::socket_path("w-new").unwrap();
        let _worker_responder = control_responder(&worker_sock);
        let new_worker: SessionRecord = serde_json::from_value(serde_json::json!({
            "id": "w-new", "slug": "new-worker", "machine_id": "m1", "parent_id": lead.id,
            "pid": live_pid, "command": [], "cwd": home.path(), "scope": "global", "started_at_ms": 1,
            "socket_path": worker_sock, "pty_log_path": "/tmp/unused.pty",
            "events_path": "/tmp/unused.events", "summary_path": "/tmp/unused.md"
        }))
        .unwrap();
        let fence_ended = SeriesFence {
            rule: rule.clone(),
            children: vec![stale_piece.id.clone()],
            required_slots: Some(2),
            lead_machine: Some("m1".into()),
            placement: Placement::Fleet,
        };
        let series_rec = tasks::load_record_for_read(&dir, &ended_piece_series.id).unwrap();
        fence_ended
            .check_at_claim(&dir, &series_rec, &new_worker, "new-worker")
            .expect("ended piece assignee should pass claim fence");

        let fence_live = SeriesFence {
            rule: rule.clone(),
            children: vec![live_piece.id.clone()],
            required_slots: Some(2),
            lead_machine: Some("m1".into()),
            placement: Placement::Fleet,
        };
        let mut live_worker = new_worker.clone();
        live_worker.slug = Some("other-series".into());
        let live_series_rec = tasks::load_record_for_read(&dir, &live_piece_series.id).unwrap();
        assert!(
            fence_live
                .check_at_claim(&dir, &live_series_rec, &live_worker, "other-series")
                .is_err(),
            "live piece assignee must still be refused at claim fence"
        );

        // Worker finishing its own series sees a stale piece assigned to an ended worker instead of parking.
        tasks::claim_unheld(&dir, &ended_piece_series.id, "w-new", None).unwrap();
        let brief = next_work(&rule, &lead, "w-new", "new-worker")
            .unwrap()
            .expect("stale ended-worker piece should remain ready on current series");
        assert!(brief.starts_with(&format!("{} still has ready pieces", ended_piece_series.id)));
        assert!(brief.contains(&stale_piece.id));

        // Once current series finishes, worker continues onto a reshaped series assigned to an ended worker.
        tasks::apply_patch(
            &dir,
            &stale_piece.id,
            tasks::TaskPatch {
                status: Some(TaskStatus::Done),
                ..Default::default()
            },
        )
        .unwrap();
        let reshaped = create("Ended series", Some(&lane.id), &["ended-worker"]);
        let reshaped_piece = create("Ended series piece", Some(&reshaped.id), &["other-ended"]);
        tasks::release_slot_series(&dir, &lane.id, std::slice::from_ref(&reshaped.id)).unwrap();
        let brief = next_work(&rule, &lead, "w-new", "new-worker")
            .unwrap()
            .expect("worker should take reshaped series from ended assignee");
        assert!(
            brief.starts_with(&format!("took {}", reshaped.id)),
            "{brief}"
        );
        assert!(brief.contains(&reshaped_piece.id));
        let taken = tasks::load_record_for_read(&dir, &reshaped.id).unwrap();
        assert_eq!(taken.claimed_by.as_deref(), Some("w-new"));
        assert_eq!(taken.assignees, vec!["new-worker".to_string()]);
    }

    #[test]
    fn slot_selection_preserves_permissions_and_current_options() {
        {
            let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
            let live_pid = std::process::id();
            let make_session = |id: &str, slug: &str, parent: Option<&str>| -> SessionRecord {
                let sock = crate::paths::socket_path(id).unwrap();
                let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
                std::thread::spawn(move || {
                    for mut stream in listener.incoming().flatten() {
                        let mut probe = [0u8; 256];
                        let _ = std::io::Read::read(&mut stream, &mut probe);
                        let _ = std::io::Write::write_all(&mut stream, b"ok\n");
                    }
                });
                let record: SessionRecord = serde_json::from_value(serde_json::json!({
                    "id": id,
                    "slug": slug,
                    "machine_id": "m1",
                    "parent_id": parent,
                    "pid": live_pid,
                    "command": [],
                    "cwd": home.path(),
                    "scope": "project",
                    "started_at_ms": 1,
                    "socket_path": sock,
                    "pty_log_path": "/tmp/unused.pty",
                    "events_path": "/tmp/unused.events",
                    "summary_path": "/tmp/unused.md"
                }))
                .unwrap();
                crate::session::write_record(&record).unwrap();
                record
            };
            let lead = make_session("s1", "lead", None);

            for (title, id) in [
                ("ab test", "t-mwgrir7o-1sn30"),
                ("!!!", "t-123"),
                ("coordinator", "t-1"),
                (
                    "Implement full parity for Settings screen and modals",
                    "t-mwgrir7o-1sn30",
                ),
            ] {
                let slug = derived_series_slug(title, id);
                assert!(
                    valid_slug(&slug),
                    "invalid derived slug `{slug}` for `{title}` / `{id}`"
                );
            }
            assert_ne!(
                derived_series_slug("Same", "t-a-1"),
                derived_series_slug("Same", "t-b-1")
            );

            let dir = home.path().join("tasks");
            fs::create_dir_all(&dir).unwrap();
            let lane = tasks::create(
                &dir,
                None,
                tasks::TaskPatch {
                    title: Some("Lane".into()),
                    add_assignees: vec!["lead".into()],
                    ..Default::default()
                },
            )
            .unwrap();
            let series = tasks::create(
                &dir,
                None,
                tasks::TaskPatch {
                    title: Some("Runtime crash fix".into()),
                    parent_id: Some(lane.id.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
            let piece = tasks::create(
                &dir,
                None,
                tasks::TaskPatch {
                    title: Some("Piece 1".into()),
                    parent_id: Some(series.id.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
            let empty_child = tasks::create(
                &dir,
                None,
                tasks::TaskPatch {
                    title: Some("No pieces yet".into()),
                    parent_id: Some(lane.id.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
            let claimed_piece_series = tasks::create(
                &dir,
                None,
                tasks::TaskPatch {
                    title: Some("Live author series".into()),
                    parent_id: Some(lane.id.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
            let claimed_piece = tasks::create(
                &dir,
                None,
                tasks::TaskPatch {
                    title: Some("Author piece".into()),
                    parent_id: Some(claimed_piece_series.id.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
            tasks::claim_unheld(&dir, &claimed_piece.id, "live-author", None).unwrap();

            let rule = Rule {
                lane: lane.id.clone(),
                lead: "retired-lead".into(),
                dir: dir.clone(),
                limit: 4,
                group: "lg".into(),
                who: Vec::new(),
                need: Vec::new(),
                effort: "standard".into(),
                compact_at: None,
                permissions: None,
                tier_authority: None,
                execution_target: None,
                placement: RulePlacement::default(),
                staffing: None,
                max: None,
            };
            tasks::write_slot_rule(&dir, &lane.id, rule.to_published_value().unwrap(), None)
                .unwrap();

            tasks::release_slot_series(&dir, &lane.id, std::slice::from_ref(&series.id)).unwrap();
            let rows: Vec<_> = tasks::scan_complete(&dir, None)
                .unwrap()
                .into_iter()
                .map(Arc::new)
                .collect();
            crate::test_loopback::serve_idle_fleet();
            let sel = select(
                &rule,
                &rows,
                &lead,
                std::slice::from_ref(&lead),
                &RuntimeState::default(),
                "m1",
                &|| Some(vec![]),
            )
            .unwrap();
            assert_eq!(sel.ready.len(), 1);
            assert_eq!(sel.ready[0].task.id, series.id);
            let expected_slug = derived_series_slug(&series.title, &series.id);
            assert_eq!(sel.ready[0].slug.as_ref(), expected_slug);
            assert!(sel.held.iter().any(|item| {
                item["task"] == empty_child.id
                    && item["reason"]
                        == "loose task with no pieces; slots staff series, so group it under one"
            }));
            assert!(sel.held.iter().any(|item| {
                item["task"] == claimed_piece_series.id
                    && item["reason"]
                        .as_str()
                        .is_some_and(|r| r.contains("claimed by live-author"))
            }));

            // the census misses the configured lead here, and its slug still launches nobody.
            let lead_series: Vec<_> = rows
                .iter()
                .map(|row| {
                    let mut row = row.as_ref().clone();
                    if row.id == series.id {
                        row.assignees = vec![rule.lead.clone()];
                    }
                    Arc::new(row)
                })
                .collect();
            let sel = select(
                &rule,
                &lead_series,
                &lead,
                std::slice::from_ref(&lead),
                &RuntimeState::default(),
                "m1",
                &|| Some(vec![]),
            )
            .unwrap();
            assert!(sel.ready.is_empty());

            let fence = SeriesFence {
                rule: rule.clone(),
                children: vec![piece.id.clone()],
                required_slots: Some(1),
                lead_machine: Some("m1".into()),
                placement: Placement::Fleet,
            };
            let worker = make_session("w1", &expected_slug, Some(&lead.id));
            let mut overridden = tasks::load_record_for_read(&dir, &series.id).unwrap();
            overridden.assignees = vec!["manual-worker".into()];
            assert!(
                fence
                    .check_at_claim(&dir, &overridden, &worker, &expected_slug)
                    .is_err()
            );

            let occupied_pre = select(
                &rule,
                &rows,
                &lead,
                &[lead.clone(), worker.clone()],
                &RuntimeState::default(),
                "m1",
                &|| Some(vec![]),
            )
            .unwrap();
            assert_eq!(occupied_pre.occupied, 1);
            assert_eq!(occupied_pre.counted[&series.id], ["w1"]);

            let mut saved_rule = rule;
            saved_rule.lead = "lead".into();
            saved_rule.limit = 1;
            tasks::write_slot_rule(
                &dir,
                &lane.id,
                saved_rule.to_published_value().unwrap(),
                None,
            )
            .unwrap();

            let claimed =
                tasks::claim_series(&dir, &series.id, &fence, &worker, &expected_slug).unwrap();
            assert_eq!(claimed.claimed_by.as_deref(), Some("w1"));
            assert_eq!(claimed.assignees, vec![expected_slug.clone()]);
        }

        {
            let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
            for (path, contents) in [
                (
                    "config/permissions/worker.yaml",
                    "schema: 1\ngrants:\n- action: session.spawn\n  scope: network\n",
                ),
                (
                    "config/runners/worker.yaml",
                    "schema: 1\nadapter: claude\ncommand: [sh]\nmode: terminal\ncapture_provider_raw: false\ncompaction:\n  context_window: 600000\n  compact_at: 300000\npresentation:\n  label: Worker\n",
                ),
            ] {
                let path = home.path().join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, contents).unwrap();
            }
            let cwd = home.path();
            let dir = tasks::project_dir_for_cwd(cwd);
            let lead: SessionRecord = serde_json::from_value(serde_json::json!({
                "id": "s1", "slug": "lead", "pid": 1, "command": [],
                "cwd": cwd, "scope": "project", "started_at_ms": 1,
                "socket_path": cwd.join("unused.sock"), "pty_log_path": cwd.join("unused.pty"),
                "events_path": cwd.join("unused.events"), "summary_path": cwd.join("unused.md"),
            }))
            .unwrap();
            session::write_record(&lead).unwrap();
            let mut actor =
                Actor::unprivileged(ActorKind::AgentSession, &lead.id, session::now_ms());
            actor.grants.push(crate::authorization::ActorGrant {
                action: "session.spawn".into(),
                scope: crate::config_engine::PermissionScope::Relationship(
                    crate::config_engine::RelationshipScope::Network,
                ),
            });
            let row = |fields: &str| tasks::parse(&format!("---\n{fields}\n---\n")).unwrap();
            let mut lane = row(
                "id: t-lane\ntitle: Lane\nassignees: [lead]\nextra:\n  slots: {lead: lead, limit: 2, group: '', who: [worker], effort: '', permissions: 'global:worker'}",
            );
            let configure = |lane: &TaskRecord, tokens| {
                configure_rule(
                    Some(cwd),
                    &dir,
                    lane,
                    Rule::from_task(&dir, lane),
                    &actor,
                    RuleInput {
                        limit: 2,
                        compact_at: Some(tokens),
                        ..Default::default()
                    },
                    true,
                )
                .unwrap()
                .unwrap()
            };
            lane.extra.insert(
                tasks::TASK_SLOTS_EXTRA_KEY.into(),
                configure(&lane, 500_000).to_published_value().unwrap(),
            );
            let mut rule = Rule::from_task(&dir, &lane).unwrap();
            rule.staffing = None;
            let cleared = configure(&lane, parse_slot_compact_at("none").unwrap());
            assert!(
                cleared
                    .to_published_value()
                    .unwrap()
                    .get("compact_at")
                    .is_none()
            );
            assert_eq!(cleared.permissions, rule.permissions);

            let rows = [
            lane,
            row("id: t-default\ntitle: Default\nparent_id: t-lane"),
            row("id: t-default-piece\ntitle: Piece\nparent_id: t-default"),
            row("id: t-override\ntitle: Override\nparent_id: t-lane\nlabels: ['compact:700000']"),
            row("id: t-override-piece\ntitle: Piece\nparent_id: t-override"),
            row("id: t-invalid\ntitle: Invalid\nparent_id: t-lane\nlabels: ['compact:0']"),
            row("id: t-invalid-piece\ntitle: Piece\nparent_id: t-invalid"),
            row("id: t-conflict\ntitle: Conflict\nparent_id: t-lane\nlabels: ['compact:200000', 'compact:500000']"),
            row("id: t-conflict-piece\ntitle: Piece\nparent_id: t-conflict"),
        ]
        .map(|mut task| {
            if task.parent_id.as_deref() == Some("t-lane") {
                task.release_for_slots("t-lane").unwrap();
            }
            Arc::new(task)
        });
            crate::test_loopback::serve_idle_fleet();
            let selection = select(
                &rule,
                &rows,
                &lead,
                &[],
                &RuntimeState::default(),
                "m1",
                &|| Some(vec![]),
            )
            .unwrap();
            assert_eq!(selection.ready.len(), 2);
            assert_eq!(selection.held.len(), 2);
            for (id, reason) in [
                ("t-invalid", "positive token count"),
                ("t-conflict", "conflicting `compact:` labels"),
            ] {
                assert!(selection.held.iter().any(|item| {
                    item["task"] == id
                        && item["reason"]
                            .as_str()
                            .is_some_and(|text| text.contains(reason))
                }));
            }
            for (id, requested, applied) in [
                ("t-default", 500_000, 500_000),
                ("t-override", 700_000, 599_999),
            ] {
                let series = selection.ready.iter().find(|s| s.task.id == id).unwrap();
                let spec = series.launch_spec(&rule, BTreeMap::new(), Some("local".into()), None);
                let payload = serde_json::to_value(spec).unwrap();
                assert_eq!(payload["compact_at"], requested);
                let preview = preview_series_json(&rule, Some(&lead), Some(&actor), series);
                assert_eq!(preview["compact_at"], requested);
                assert_eq!(preview["applied_compact_at"], applied, "{preview}");
                assert!(preview.get("launch_error").is_none(), "{preview}");
            }
        }

        {
            assert_eq!(
                sanitize_slot_preview_reason(
                    "runner group `lg` has no available runner: agy-orchestrator (agy account `secret@example.com` (quota_exceeded)): agy login `secret@example.com` is out of quota until 2026-11-21T12:00:00Z; choose another runner or group"
                ),
                "out of quota"
            );
            assert_eq!(
                sanitize_slot_preview_reason(
                    "codex account `secret` is paused and no unpaused account can replace it (round_robin pool for `active`: secret (paused)); unpause one with `tm account unpause codex <account>`"
                ),
                "no available capacity (paused)"
            );

            let mixed = "spare-mac: runner group `lg` has no available runner: \
            codex-sol-xhigh: spawn blocked by policy runner.tier_rules rule `fleet-large-sol-brain-only`: use claude-opus or smaller instead; effective model `gpt-6.2-sol` effort `xhigh` (xl-tier needs --tier-authority <owner quote or approved plan path>); \
            claude-opus-high: spawn blocked by policy runner.tier_rules rule `fleet-large-brain-only`: use claude-sonnet or smaller instead; effective model `claude-opus-4-6` effort `high` (xl-tier needs --tier-authority <owner quote or approved plan path>); \
            agy-orchestrator (agy account `secret@example.com` (quota_exceeded)): agy login `secret@example.com` is out of quota until 2026-11-21T12:00:00Z; choose another runner or group; \
            the task lane is machine-local";
            let sanitized = sanitize_slot_preview_reason(mixed);
            assert!(
                sanitized.contains("fleet-large-sol-brain-only"),
                "{sanitized}"
            );
            assert!(sanitized.contains("fleet-large-brain-only"), "{sanitized}");
            assert!(
                sanitized
                    .ends_with("; agy-orchestrator: out of quota; the task lane is machine-local"),
                "{sanitized}"
            );
            assert!(!sanitized.contains("secret@example.com"), "{sanitized}");
            assert_eq!(sanitize_slot_preview_reason(&sanitized), sanitized);

            let reversed = "runner group `lg` has no available runner: \
            agy-orchestrator: every agy account in `active` is out of quota until a known reset (secret-a until 12:00); choose another runner or group; \
            codex-sol-xhigh: spawn blocked by policy runner.tier_rules rule `fleet-large-sol-brain-only`: use claude-opus or smaller instead; effective model `gpt-6.2-sol` effort `xhigh`";
            let sanitized_reversed = sanitize_slot_preview_reason(reversed);
            let policy_pos = sanitized_reversed
                .find("fleet-large-sol-brain-only")
                .expect("policy");
            let quota_pos = sanitized_reversed
                .find("agy-orchestrator: out of quota")
                .expect("quota");
            assert!(policy_pos < quota_pos, "{sanitized_reversed}");
            assert!(
                !sanitized_reversed.contains("secret-a"),
                "{sanitized_reversed}"
            );

            assert_eq!(
                sanitize_slot_preview_reason(
                    "runner group `empty` has no available runner: no candidate runners were configured for this group"
                ),
                "runner group `empty` has no available runner: no candidate runners were configured for this group"
            );
        }
    }

    #[test]
    fn slot_refill_honors_lane_ownership_and_pending_successors() {
        {
            let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
            let machine = crate::machine::this_machine_id().unwrap();
            let cwd = home.path();
            let dir = tasks::project_dir_for_cwd(cwd);
            let socket = crate::paths::socket_path("p001").unwrap();
            let responder = control_responder(&socket);
            let lead: SessionRecord = serde_json::from_value(serde_json::json!({
            "id": "p001", "slug": "lead", "machine_id": machine, "pid": std::process::id(),
            "authorization_token_hash": "test-grant",
            "command": [], "cwd": cwd, "started_at_ms": 1, "state": "idle", "socket_path": socket,
            "pty_log_path": "/tmp/unused.pty", "events_path": "/tmp/unused.events",
            "summary_path": "/tmp/unused.md"
        }))
        .unwrap();
            session::write_record(&lead).unwrap();
            let create = |title: &str, parent: Option<&str>| {
                tasks::create(
                    &dir,
                    None,
                    tasks::TaskPatch {
                        title: Some(title.into()),
                        parent_id: parent.map(str::to_owned),
                        ..Default::default()
                    },
                )
                .unwrap()
            };
            let lane = create("Lane", None);
            let series = create("Current series", Some(&lane.id));
            let piece = create("Current piece", Some(&series.id));
            let waiting = create("Waiting series", Some(&lane.id));
            create("Waiting piece", Some(&waiting.id));
            let rule = Rule {
                lane: lane.id.clone(),
                dir: dir.clone(),
                lead: "lead".into(),
                limit: 1,
                group: "workers".into(),
                who: Vec::new(),
                need: Vec::new(),
                effort: "standard".into(),
                compact_at: None,
                permissions: Some("test-worker".into()),
                tier_authority: None,
                execution_target: None,
                placement: RulePlacement::default(),
                staffing: None,
                max: None,
            };
            tasks::write_slot_rule(&dir, &lane.id, rule.to_published_value().unwrap(), None)
                .unwrap();
            tasks::release_slot_series(&dir, &lane.id, &[series.id.clone(), waiting.id.clone()])
                .unwrap();
            tasks::claim_unheld(&dir, &piece.id, "successor", None).unwrap();
            let scan = || {
                let rows = tasks::scan_complete(&dir, None)
                    .unwrap()
                    .into_iter()
                    .map(Arc::new)
                    .collect();
                [(dir.clone(), Arc::new(rows))]
            };
            let mut fleet = FleetLiveSessions {
                sessions: vec![
                    LiveSessionRef {
                        id: "outgoing-lead".into(),
                        slug: Some("outgoing-lead".into()),
                        agent: None,
                        machine_id: Some("m2".into()),
                        parent_id: Some(lead.id.clone()),
                        launch_receipt: None,
                        live: true,
                    },
                    LiveSessionRef {
                        id: "successor".into(),
                        slug: Some("manual-worker".into()),
                        agent: None,
                        machine_id: Some("m2".into()),
                        parent_id: Some("outgoing-lead".into()),
                        launch_receipt: None,
                        live: true,
                    },
                ],
                complete: true,
            };
            let refill = |fleet: &FleetLiveSessions, scans: &[Snapshot]| {
                prepare(
                    rule.clone(),
                    scans,
                    &machine,
                    &|| Some(fleet.clone()),
                    &HashSet::new(),
                    &mut None,
                )
            };
            crate::test_loopback::serve_idle_fleet();
            let scans = scan();
            let during_claim = refill(&fleet, &scans);
            fleet.sessions[1].live = false;
            let after_exit = refill(&fleet, &scans);
            tasks::release(&dir, &piece.id).unwrap();
            fleet.sessions[1].live = true;
            fleet.sessions[1].launch_receipt = Some(SlotLaunchReceipt {
                task_id: Some(series.id),
            });
            let after_release = refill(&fleet, &scan());

            drop(std::os::unix::net::UnixStream::connect(socket).unwrap());
            responder.join().unwrap();
            assert!(during_claim.unwrap().is_none());
            assert_eq!(after_exit.unwrap().unwrap().series, waiting.id);
            assert!(after_release.unwrap().is_none());
        }

        {
            let _home = crate::machine::TempStateHome::new();
            let lead: SessionRecord = serde_json::from_value(serde_json::json!({
                "id": "s1", "slug": "lead", "pid": 1, "command": [],
                "cwd": "/tmp", "scope": "project", "started_at_ms": 1,
                "socket_path": "/tmp/unused.sock",
                "pty_log_path": "/tmp/unused.pty", "events_path": "/tmp/unused.events",
                "summary_path": "/tmp/unused.md"
            }))
            .unwrap();
            let rule = Rule {
                lane: "t-lane".into(),
                lead: "lead".into(),
                dir: tasks::project_dir_for_cwd(Path::new("/tmp")),
                limit: 5,
                group: "workers".into(),
                who: Vec::new(),
                need: Vec::new(),
                effort: "standard".into(),
                compact_at: None,
                permissions: None,
                tier_authority: None,
                execution_target: None,
                placement: RulePlacement::default(),
                staffing: None,
                max: None,
            };
            let row =
                |fields: &str| Arc::new(tasks::parse(&format!("---\n{fields}\n---\n")).unwrap());
            let socket_dir = tempfile::tempdir().unwrap();
            let socket = socket_dir.path().join("worker.sock");
            let responder = control_responder(&socket);
            let local_worker: SessionRecord = serde_json::from_value(serde_json::json!({
                "id": "local-worker-id", "slug": "local-worker", "parent_id": "s1",
                "pid": 1, "command": [], "cwd": "/tmp", "scope": "project", "started_at_ms": 1,
                "socket_path": socket, "pty_log_path": "/tmp/unused.pty",
                "events_path": "/tmp/unused.events", "summary_path": "/tmp/unused.md"
            }))
            .unwrap();
            let rows = vec![
                row("id: t-lane\ntitle: Lane\nassignees: [lead]"),
                row(
                    "id: t-child-lane\ntitle: Telegram\nparent_id: t-lane\nassignees: [r344740]\nstatus: in_progress\nsessions: [old-child]",
                ),
                row(
                    "id: t-child-worker\ntitle: Child worker\nparent_id: t-child-lane\nclaimed_by: child-worker\nsessions: [child-worker]",
                ),
                row(
                    "id: t-helper-only\ntitle: Series\nparent_id: t-lane\nassignees: [absent-worker]",
                ),
                row(
                    "id: t-helper-piece\ntitle: Piece\nparent_id: t-helper-only\nclaimed_by: helper\nsessions: [helper]",
                ),
                row(
                    "id: t-active\ntitle: Series\nparent_id: t-lane\nassignees: [series-worker]\nclaimed_by: actual-worker\nstatus: in_progress",
                ),
                row(
                    "id: t-active-piece\ntitle: Piece\nparent_id: t-active\nclaimed_by: helper\nsessions: [helper]",
                ),
                row(
                    "id: t-canceled\ntitle: Old series\nparent_id: t-lane\nassignees: [series-worker]\nstatus: canceled",
                ),
                row(
                    "id: t-done\ntitle: Old local series\nparent_id: t-lane\nassignees: [local-worker]\nstatus: done",
                ),
                row("id: t-pending\ntitle: Series\nparent_id: t-lane\nassignees: [pending-worker]"),
                row("id: t-pending-piece\ntitle: Piece\nparent_id: t-pending\nclaimed_by: helper"),
                row(
                    "id: t-local\ntitle: Local series\nparent_id: t-lane\nassignees: [local-worker]",
                ),
                row("id: t-local-piece\ntitle: Piece\nparent_id: t-local"),
            ];
            let remote = vec![
                LiveSessionRef {
                    id: "local-worker-id".into(),
                    slug: Some("local-worker".into()),
                    agent: None,
                    machine_id: Some("machine".into()),
                    parent_id: Some("s1".into()),
                    launch_receipt: None,
                    live: true,
                },
                LiveSessionRef {
                    id: "actual-worker".into(),
                    slug: Some("renamed-successor".into()),
                    agent: None,
                    machine_id: Some("remote".into()),
                    parent_id: Some("s1".into()),
                    launch_receipt: None,
                    live: true,
                },
                LiveSessionRef {
                    id: "predecessor".into(),
                    slug: Some("series-worker".into()),
                    agent: None,
                    machine_id: Some("remote".into()),
                    parent_id: Some("s1".into()),
                    launch_receipt: None,
                    live: true,
                },
                LiveSessionRef {
                    id: "helper".into(),
                    slug: Some("helper".into()),
                    agent: None,
                    machine_id: Some("remote".into()),
                    parent_id: Some("another-lead".into()),
                    launch_receipt: None,
                    live: true,
                },
                LiveSessionRef {
                    id: "child-worker".into(),
                    slug: Some("absent-worker".into()),
                    agent: None,
                    machine_id: Some("remote".into()),
                    parent_id: Some("r344740".into()),
                    launch_receipt: None,
                    live: true,
                },
            ];
            let selection = select(
                &rule,
                &rows,
                &lead,
                std::slice::from_ref(&local_worker),
                &RuntimeState {
                    in_flight: ["t-pending", "t-not-in-snapshot", "t-done"]
                        .map(|series| Pending {
                            series: series.into(),
                            token: format!("token-{series}"),
                            machine: None,
                            reserved_at_ms: None,
                        })
                        .into(),
                    ..RuntimeState::default()
                },
                "machine",
                &|| Some(remote.clone()),
            )
            .unwrap();
            drop(std::os::unix::net::UnixStream::connect(socket).unwrap());
            responder.join().unwrap();
            assert_eq!(selection.occupied, 4);
            assert_eq!(selection.counted["t-active"], ["actual-worker"]);
            assert_eq!(selection.counted["t-local"], ["local-worker-id"]);
            assert_eq!(selection.counted["t-pending"], ["in-flight"]);
            assert!(!selection.counted.contains_key("t-child-lane"));
            assert!(!selection.counted.contains_key("t-helper-only"));
            assert!(!selection.counted.contains_key("t-canceled"));
            assert!(!selection.counted.contains_key("t-done"));
            assert_eq!(selection.counted["t-not-in-snapshot"], ["in-flight"]);
            assert_eq!(selection.in_flight, ["t-not-in-snapshot", "t-pending"]);
            assert!(
                select(
                    &rule,
                    &rows,
                    &lead,
                    &[],
                    &RuntimeState::default(),
                    "machine",
                    &|| None
                )
                .is_err()
            );
        }

        {
            let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
            for (path, contents) in [
                (
                    "config/engine.yaml",
                    "schema: 1\nauthorization: {default_permissions: 'global:worker'}\nrunner_groups: {lg: [worker]}\ngroup_permissions: {lg: 'global:manager'}\neffort_levels: {worker: {hard: high}}\n",
                ),
                ("config/permissions/worker.yaml", "schema: 1\ngrants: []\n"),
                ("config/permissions/custom.yaml", "schema: 1\ngrants: []\n"),
                (
                    "config/permissions/manager.yaml",
                    "schema: 1\ngrants: [{action: session.spawn, scope: network}]\n",
                ),
                (
                    "config/runners/worker.yaml",
                    "schema: 1\nadapter: claude\ncommand: [sh]\nmode: terminal\ncapture_provider_raw: false\npresentation: {label: Worker}\n",
                ),
            ] {
                let path = home.path().join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, contents).unwrap();
            }
            let cwd = home.path();
            let dir = tasks::project_dir_for_cwd(cwd);
            let machine = crate::machine::Machine::load_or_init().unwrap();
            let lead_id = "r123456";
            let socket = crate::paths::socket_path(lead_id).unwrap();
            let responder = control_responder(&socket);
            let lead: SessionRecord = serde_json::from_value(serde_json::json!({
            "id": lead_id, "slug": "lead", "pid": std::process::id(), "command": [],
            "cwd": cwd, "scope": "project", "started_at_ms": 1, "state": "idle",
            "machine_id": machine.id(), "permissions": "global:worker", "authorization_token_hash": "test",
            "socket_path": socket, "pty_log_path": "unused.pty",
            "events_path": "unused.events", "summary_path": "unused.md",
        }))
        .unwrap();
            session::write_record(&lead).unwrap();
            let actor = Actor::unprivileged(ActorKind::AgentSession, &lead.id, session::now_ms());
            let lane =
                tasks::parse("---\nid: t-lane\ntitle: Lane\nassignees: [lead]\n---\n").unwrap();
            let configure = |previous, permissions: Option<&str>| {
                configure_rule(
                    Some(cwd),
                    &dir,
                    &lane,
                    previous,
                    &actor,
                    RuleInput {
                        limit: 2,
                        group: Some("lg".into()),
                        effort: Some("hard".into()),
                        lead: Some("lead".into()),
                        permissions: permissions.map(str::to_owned),
                        ..Default::default()
                    },
                    true,
                )
            };
            let rule = configure(None, None).unwrap().unwrap();
            let series = Series {
                task: &lane,
                placement: Placement::Fleet,
                slug: Cow::Borrowed("worker"),
                children: Vec::new(),
                preferred_model: None,
                who: Vec::new(),
                effort_level: String::new(),
                effort_from_rule: true,
                compact_at: None,
                decision: Decision::default(),
            };
            let snapshot = crate::config_engine::runtime_snapshot(cwd).unwrap();
            let permissions = |rule: &Rule| {
                series
                    .launch_spec(
                        rule,
                        BTreeMap::new(),
                        None,
                        Some(rule.worker_permissions(&snapshot).unwrap()),
                    )
                    .permissions
            };
            assert_eq!(permissions(&rule).as_deref(), Some("global:worker"));
            let custom = configure(Some(rule), Some("global:custom"))
                .unwrap()
                .unwrap();
            let mut custom = custom;
            custom.execution_target = Some("local".into());
            custom.max = Some(4);
            let updated = configure(Some(custom.clone()), None).unwrap().unwrap();
            assert_eq!(permissions(&updated).as_deref(), Some("global:custom"));
            assert_eq!(updated.execution_target.as_deref(), Some("local"));
            assert_eq!(updated.max, Some(4));
            assert!(updated.permits_pending_launch(&custom, 2, true));
            let denied = configure(None, Some("global:manager"));
            drop(std::os::unix::net::UnixStream::connect(socket).unwrap());
            responder.join().unwrap();
            assert!(denied.unwrap_err().to_string().contains("global:manager"));
        }

        {
            let _home = crate::machine::TempStateHome::new();
            let live_token = "lt-11111111111111111111111111111111";
            let settled_token = "lt-22222222222222222222222222222222";
            let failed_token = "lt-33333333333333333333333333333333";
            let _live_guard = launch_attempt::begin(live_token).unwrap();
            let settled_guard = launch_attempt::begin(settled_token).unwrap();
            settled_guard.finish(&Ok("s-started".into()));
            let failed_guard = launch_attempt::begin(failed_token).unwrap();
            failed_guard.finish(&Err(anyhow::anyhow!("worktree is already held")));

            let mut state = RuntimeState {
                pending: Some(Pending {
                    series: "t-legacy".into(),
                    token: settled_token.into(),
                    machine: None,
                    reserved_at_ms: None,
                }),
                in_flight: vec![
                    Pending {
                        series: "t-preparing".into(),
                        token: live_token.into(),
                        machine: None,
                        reserved_at_ms: None,
                    },
                    Pending {
                        series: "t-failed".into(),
                        token: failed_token.into(),
                        machine: None,
                        reserved_at_ms: None,
                    },
                ],
                settled_at: BTreeMap::new(),
                last_error: None,
            };
            assert!(reconcile_state(&mut state, 1_000, &HashSet::new(), true).unwrap());
            assert!(state.pending.is_none());
            assert_eq!(
                state.in_flight,
                vec![Pending {
                    series: "t-preparing".into(),
                    token: live_token.into(),
                    machine: None,
                    reserved_at_ms: Some(1_000),
                }]
            );
            assert_eq!(state.settled_at.get("t-legacy").copied(), Some(1_000));
            assert_eq!(state.settled_at["t-failed"], 1_000);
            let error = state.last_error.unwrap();
            assert_eq!(error.series.as_deref(), Some("t-failed"));
            assert_eq!(error.message, "worktree is already held");
        }
    }

    #[test]
    fn published_slot_rule_syncs_across_replicas_and_survives_unrelated_edits() {
        if crate::test_env::run_in_isolated_process() {
            return;
        }
        let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
        std::fs::write(
            home.join("config/engine.yaml"),
            "schema: 1\ntasks: {store: git}\n",
        )
        .unwrap();
        let remote = home.path().join("remote.git");
        let repo_a = home.path().join("repo-a");
        let repo_b = home.path().join("repo-b");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&repo_b).unwrap();
        let git = |cwd: &Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(cwd)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(
            home.path(),
            &["init", "-q", "--bare", remote.to_str().unwrap()],
        );
        for repo in [&repo_a, &repo_b] {
            git(repo, &["init", "-q"]);
            git(repo, &["commit", "--allow-empty", "-qm", "fixture"]);
            git(repo, &["remote", "add", "origin", remote.to_str().unwrap()]);
        }

        let dir_a = tasks::project_dir_for_cwd(&repo_a);
        let dir_b = tasks::project_dir_for_cwd(&repo_b);
        let lane = tasks::create(
            &dir_a,
            None,
            tasks::TaskPatch {
                title: Some("Swift apps".into()),
                add_assignees: vec!["swift-apps-lead".into()],
                ..Default::default()
            },
        )
        .unwrap();
        tasks::publish_acked(&dir_a, std::slice::from_ref(&lane.id)).unwrap();

        let rule_v1 = Rule {
            lane: lane.id.clone(),
            lead: "swift-apps-lead".into(),
            dir: dir_a.clone(),
            limit: 9,
            group: "lg-codex".into(),
            who: Vec::new(),
            need: Vec::new(),
            effort: "xhigh".into(),
            compact_at: None,
            permissions: Some("global:worker".into()),
            tier_authority: None,
            execution_target: Some("linux-builder-2".into()),
            placement: RulePlacement::default(),
            staffing: None,
            max: None,
        };
        write(&rule_path(&lane.id).unwrap(), &rule_v1).unwrap();
        let migrated =
            enabled_rules(&[(dir_a.clone(), Arc::new(vec![Arc::new(lane.clone())]))]).unwrap();
        assert_eq!(migrated.len(), 1);
        fs::remove_file(rule_path(&lane.id).unwrap()).unwrap();

        git(
            &repo_b,
            &[
                "fetch",
                "-q",
                "origin",
                "+refs/team-machine/tasks/*:refs/team-machine/remotes/origin/tasks/*",
            ],
        );
        let (located_b, _) = tasks::locate_for_read(&repo_b, &lane.id).unwrap();
        assert_eq!(located_b, dir_b);
        let loaded_b = load_rule(&dir_b, &lane.id)
            .unwrap()
            .expect("published rule");
        assert_eq!(loaded_b.limit, 9);
        assert_eq!(loaded_b.group, "lg-codex");
        assert_eq!(loaded_b.effort, "xhigh");
        assert_eq!(
            loaded_b.execution_target.as_deref(),
            Some("linux-builder-2")
        );
        assert_eq!(loaded_b.dir, dir_b);

        std::thread::sleep(Duration::from_millis(5));
        let mut rule_v2 = rule_v1.clone();
        rule_v2.limit = 10;
        tasks::write_slot_rule(
            &dir_a,
            &lane.id,
            rule_v2.to_published_value().unwrap(),
            None,
        )
        .unwrap();

        std::thread::sleep(Duration::from_millis(5));
        tasks::apply_patch(
            &dir_b,
            &lane.id,
            tasks::TaskPatch {
                title: Some("Swift apps (updated)".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let fresh_b = tasks::load_record_fresh(&dir_b, &lane.id).unwrap();
        assert_eq!(fresh_b.title, "Swift apps (updated)");
        let merged_rule_b = Rule::from_task(&dir_b, &fresh_b).expect("merged slot rule");
        assert_eq!(merged_rule_b.limit, 10);
        assert!(merged_rule_b.permits_pending_launch(&loaded_b, 2, false));
        let mut lowered = merged_rule_b.clone();
        lowered.limit = 2;
        assert!(lowered.permits_pending_launch(&loaded_b, 2, false));
        assert!(!lowered.permits_pending_launch(&loaded_b, 3, false));
        lowered.effort = "max".into();
        assert!(!lowered.permits_pending_launch(&loaded_b, 2, false));

        write(&rule_path(&lane.id).unwrap(), &rule_v2).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        let mut paused = rule_v2.clone();
        paused.limit = 0;
        tasks::write_slot_rule(&dir_a, &lane.id, paused.to_published_value().unwrap(), None)
            .unwrap();
        let paused_record = tasks::load_record_fresh(&dir_b, &lane.id).unwrap();
        git(
            &repo_b,
            &[
                "fetch",
                "-q",
                "origin",
                "+refs/team-machine/tasks/*:refs/team-machine/remotes/origin/tasks/*",
            ],
        );
        let paused_rule = load_rule(&dir_b, &lane.id).unwrap().unwrap();
        assert_eq!(paused_rule.limit, 0);
        assert!(!paused_rule.permits_pending_launch(&loaded_b, 2, false));
        let active = enabled_rules(&[(
            dir_b.clone(),
            Arc::new(vec![Arc::new(paused_record.clone())]),
        )])
        .unwrap();
        assert!(active.is_empty());

        let mut removed = paused.to_published_value().unwrap();
        removed["removed"] = true.into();
        assert!(tasks::write_slot_rule_for_task(&dir_a, &fresh_b, removed.clone()).is_err());
        tasks::write_slot_rule_for_task(&dir_a, &paused_record, removed).unwrap();
        tasks::refresh_active_task_refs(&dir_b).unwrap();
        let removed_record = tasks::load_record_fresh(&dir_b, &lane.id).unwrap();
        assert!(removed_record.slot_rule().is_none());
        assert!(load_rule(&dir_b, &lane.id).unwrap().is_none());
        assert!(
            enabled_rules(&[(dir_b.clone(), Arc::new(vec![Arc::new(removed_record)]))])
                .unwrap()
                .is_empty()
        );
        tasks::write_slot_rule(
            &dir_b,
            &lane.id,
            rule_v2.to_published_value().unwrap(),
            Some(1),
        )
        .unwrap();
        assert!(load_rule(&dir_b, &lane.id).unwrap().is_none());
    }

    #[test]
    fn resolve_lane_lead_follows_live_owner_and_surfaces_missing_or_ambiguous() {
        let _home = crate::machine::TempStateHome::new();
        let sock_dir = tempfile::tempdir().unwrap();
        let live_pid = std::process::id();
        let mut listeners = Vec::new();
        let mut make_session = |id: &str, slug: &str| -> SessionRecord {
            let sock = sock_dir.path().join(format!("{id}.sock"));
            listeners.push(std::os::unix::net::UnixListener::bind(&sock).unwrap());
            serde_json::from_value(serde_json::json!({
                "id": id,
                "slug": slug,
                "pid": live_pid,
                "command": [],
                "cwd": "/tmp",
                "scope": "project",
                "started_at_ms": 1,
                "socket_path": sock,
                "pty_log_path": "/tmp/unused.pty",
                "events_path": "/tmp/unused.events",
                "summary_path": "/tmp/unused.md"
            }))
            .unwrap()
        };
        let row = |fields: &str| tasks::parse(&format!("---\n{fields}\n---\n")).unwrap();
        let rule = Rule {
            lane: "t-lane".into(),
            lead: "old-lead-slug".into(),
            dir: "/tmp".into(),
            limit: 2,
            group: "lg".into(),
            who: Vec::new(),
            need: Vec::new(),
            effort: "standard".into(),
            compact_at: None,
            permissions: None,
            tier_authority: None,
            execution_target: None,
            placement: RulePlacement::default(),
            staffing: None,
            max: None,
        };
        let empty_fleet = || {
            Some(FleetLiveSessions {
                sessions: Vec::new(),
                complete: true,
            })
        };

        let new_lead = make_session("r326393", "fable-showcase");
        let claimed_lane =
            row("id: t-lane\ntitle: Lane\nclaimed_by: r326393\nassignees: [r326393]");
        for selector in ["old-lead-slug", "r326390", "global:old-lead"] {
            let configured = Rule {
                lead: selector.into(),
                ..rule.clone()
            };
            let resolution = resolve_lane_lead(
                &configured,
                &claimed_lane,
                std::slice::from_ref(&new_lead),
                &empty_fleet,
                "m-local",
            );
            assert!(
                matches!(
                    resolution,
                    LeadResolution::Local { lead, rebound: true } if lead.id == new_lead.id
                ),
                "{selector}: {resolution:?}"
            );
        }

        let assigned_lane = row("id: t-lane\ntitle: Lane\nassignees: [r326393, dead-old-slug]");
        match resolve_lane_lead(
            &rule,
            &assigned_lane,
            std::slice::from_ref(&new_lead),
            &empty_fleet,
            "m-local",
        ) {
            LeadResolution::Local { lead, rebound } => {
                assert_eq!(lead.id, "r326393");
                assert!(rebound);
            }
            other => panic!("expected Local rebound via assignee, got {other:?}"),
        }

        let both_lane = row("id: t-lane\ntitle: Lane\nclaimed_by: r326393\nassignees: [s-remote]");
        let remote_configured = LiveSessionRef {
            id: "s-remote".into(),
            slug: Some("old-lead-slug".into()),
            agent: None,
            machine_id: Some("m-remote".into()),
            parent_id: None,
            launch_receipt: None,
            live: true,
        };
        match resolve_lane_lead(
            &rule,
            &both_lane,
            std::slice::from_ref(&new_lead),
            &|| {
                Some(FleetLiveSessions {
                    sessions: vec![remote_configured.clone()],
                    complete: false,
                })
            },
            "m-local",
        ) {
            LeadResolution::Remote {
                lead_id, rebound, ..
            } => {
                assert_eq!(lead_id, "s-remote");
                assert!(!rebound);
            }
            other => panic!("expected Remote for live remote configured lead, got {other:?}"),
        }
        assert!(matches!(
            resolve_lane_lead(
                &rule,
                &both_lane,
                std::slice::from_ref(&new_lead),
                &|| None,
                "m-local",
            ),
            LeadResolution::Local { lead, rebound: true } if lead.id == new_lead.id
        ));

        let orphan_lane = row("id: t-lane\ntitle: Orphan lane");
        let nominated = resolve_lane_lead(
            &rule,
            &orphan_lane,
            std::slice::from_ref(&new_lead),
            &|| {
                Some(FleetLiveSessions {
                    sessions: vec![LiveSessionRef {
                        parent_id: Some("organizer".into()),
                        ..remote_configured.clone()
                    }],
                    complete: true,
                })
            },
            "m-local",
        );
        assert!(
            matches!(nominated, LeadResolution::Remote { ref lead_id, rebound: false, .. } if lead_id == "s-remote"),
            "expected nominated remote child without a lane claim, got {nominated:?}"
        );
        let mut renamed_rule = rule.clone();
        renamed_rule.lead = "fable-showcase".into();
        assert!(matches!(
            resolve_lane_lead(
                &renamed_rule,
                &orphan_lane,
                std::slice::from_ref(&new_lead),
                &empty_fleet,
                "m-local",
            ),
            LeadResolution::Local { lead, rebound: false } if lead.id == new_lead.id
        ));
        assert!(matches!(
            resolve_lane_lead(
                &rule,
                &orphan_lane,
                &[],
                &|| Some(FleetLiveSessions {
                    sessions: Vec::new(),
                    complete: false,
                }),
                "m-local",
            ),
            LeadResolution::NotLocal
        ));
        let missing = resolve_lane_lead(
            &rule,
            &orphan_lane,
            std::slice::from_ref(&new_lead),
            &empty_fleet,
            "m-local",
        );
        assert!(matches!(missing, LeadResolution::Missing));
        let err = missing.error_message(&rule).expect("missing error message");
        assert!(
            err.contains("old-lead-slug") && err.contains("t-lane"),
            "{err}"
        );

        let second_lead = make_session("r326385", "fable-one-v3");
        let multi_lane = row("id: t-lane\ntitle: Lane\nassignees: [r326393, r326385]");
        let two_leads = [new_lead, second_lead];
        let ambiguous = resolve_lane_lead(&rule, &multi_lane, &two_leads, &empty_fleet, "m-local");
        assert!(
            matches!(ambiguous, LeadResolution::Ambiguous(ref ids) if ids == &["r326385", "r326393"]),
            "expected Ambiguous, got {ambiguous:?}"
        );
    }

    #[test]
    fn rebind_renamed_lead_updates_rule_and_slug_only_assignee_preserving_config() {
        if crate::test_env::run_in_isolated_process() {
            return;
        }
        let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
        let repo = home.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(&repo)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        git(&["commit", "--allow-empty", "-qm", "fixture"]);

        let dir = tasks::project_dir_for_cwd(&repo);
        let lane = tasks::create(
            &dir,
            None,
            tasks::TaskPatch {
                title: Some("Showcase".into()),
                add_assignees: vec!["demo-app-showcase-perf".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let rule = Rule {
            lane: lane.id.clone(),
            lead: "demo-app-showcase-perf".into(),
            dir: dir.clone(),
            limit: 2,
            group: "lg".into(),
            who: Vec::new(),
            need: Vec::new(),
            effort: "hard".into(),
            compact_at: None,
            permissions: Some("global:worker".into()),
            tier_authority: Some("approved".into()),
            execution_target: Some("linux-builder-2".into()),
            placement: RulePlacement::default(),
            staffing: None,
            max: Some(4),
        };
        tasks::write_slot_rule(&dir, &lane.id, rule.to_published_value().unwrap(), None).unwrap();
        let unclaimed = tasks::create(
            &dir,
            None,
            tasks::TaskPatch {
                title: Some("Unclaimed lane".into()),
                ..Default::default()
            },
        )
        .unwrap();
        tasks::write_slot_rule(
            &dir,
            &unclaimed.id,
            rule.to_published_value().unwrap(),
            None,
        )
        .unwrap();

        let renamed: SessionRecord = serde_json::from_value(serde_json::json!({
            "id": "r326393",
            "slug": "fable-showcase",
            "pid": std::process::id(),
            "command": [],
            "cwd": repo,
            "scope": "project",
            "started_at_ms": 1,
            "socket_path": "/tmp/unused.sock",
            "pty_log_path": "/tmp/unused.pty",
            "events_path": "/tmp/unused.events",
            "summary_path": "/tmp/unused.md"
        }))
        .unwrap();

        let count = rebind_renamed_lead(&renamed, Some("demo-app-showcase-perf"), "fable-showcase")
            .unwrap();
        assert_eq!(count, 2);
        assert_eq!(
            load_rule(&dir, &unclaimed.id).unwrap().unwrap().lead,
            "fable-showcase"
        );

        let updated_task = tasks::load_record_for_read(&dir, &lane.id).unwrap();
        assert!(
            updated_task
                .assignees
                .contains(&"fable-showcase".to_string())
        );
        assert!(
            !updated_task
                .assignees
                .contains(&"demo-app-showcase-perf".to_string())
        );
        let updated_rule = load_rule(&dir, &lane.id).unwrap().expect("rebound rule");
        assert_eq!(updated_rule.lead, "fable-showcase");
        let mut expected = rule;
        expected.lead = "fable-showcase".into();
        expected.placement.placement = Some(Placement::Fleet);
        assert_eq!(updated_rule, expected);
    }

    #[test]
    fn lane_shell_default_respects_runner_and_workspace_requirements() {
        let dir = tempfile::tempdir().unwrap();
        let scripts = dir.path().join("scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        let script_path = scripts.join("decide.sh");
        std::fs::write(
            &script_path,
            r#"#!/bin/sh
cat >/dev/null
echo '{"machines":{"m1":{"local":{"decision":"allow","reason":"local ok","score":10},"builder-2":{"decision":"prefer","reason":"remote ok","score":20}}}}'
"#,
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script_path, PermissionsExt::from_mode(0o755)).unwrap();
        }
        let mut state: crate::fleet_state::FleetState = serde_json::from_value(serde_json::json!({
            "observed_at_ms": 1_000_000,
            "machines": [{
                "machine_id": "m1",
                "label": "m1",
                "online": true,
                "last_seen_ms": 1_000_000,
                "role": "peer",
                "load": {
                    "sampled_at_ms": 1_000_000,
                    "cores": 8,
                    "load_1m": 1.0,
                    "load_5m": 0.0,
                    "load_15m": 0.0,
                    "cpu_idle_percent": 90.0
                }
            }],
            "policies": {},
            "pools": [],
            "execution_targets": {"builder-2": {"label": "Remote shell", "health": "reachable", "hosts": null}}
        }))
        .unwrap();
        let engine = crate::config_engine::EngineFile::default();
        state.policies.insert(
            "m1".into(),
            crate::fleet_state::FleetMachinePolicy::new(engine.machine_policy("m1", "m1"), None),
        );

        let _home = crate::machine::TempStateHome::new();
        let mut snapshot = (*crate::config_engine::runtime_snapshot(dir.path()).unwrap()).clone();
        snapshot.engine = Some(crate::config_engine::Sourced {
            id: "engine".into(),
            qualified_id: "engine".into(),
            scope: crate::config_engine::ConfigScope::Global,
            path: dir.path().join("engine.yaml"),
            value: engine,
        });
        snapshot.runners.insert(
            "grok".into(),
            crate::config_engine::Sourced {
                id: "grok".into(),
                qualified_id: "grok".into(),
                scope: crate::config_engine::ConfigScope::Global,
                path: dir.path().join("grok.yaml"),
                value: serde_json::from_value(serde_json::json!({
                    "schema": 1,
                    "adapter": "grok",
                    "command": ["grok"],
                    "mode": "terminal",
                    "capture_provider_raw": false,
                    "presentation": {"label": "Grok"}
                }))
                .unwrap(),
            },
        );

        let rule = Rule {
            lane: "t-lane".into(),
            lead: "lead".into(),
            dir: tasks::project_dir_for_cwd(dir.path()),
            limit: 1,
            group: "lg".into(),
            who: Vec::new(),
            need: Vec::new(),
            effort: "standard".into(),
            compact_at: None,
            permissions: None,
            tier_authority: None,
            execution_target: Some("builder-2".into()),
            placement: RulePlacement::default(),
            staffing: None,
            max: None,
        };
        let task = Arc::new(
            tasks::parse(
                "---\nid: t-series\ntitle: Series\nparent_id: t-lane\nlabels: [model:grok]\n---\n",
            )
            .unwrap(),
        );
        let mut series = Series {
            task: &task,
            children: Vec::new(),
            slug: std::borrow::Cow::Borrowed("t-series"),
            placement: Placement::Fleet,
            preferred_model: Some("grok".into()),
            effort_level: "standard".into(),
            effort_from_rule: true,
            compact_at: None,
            who: vec!["model:grok".parse().unwrap()],
            decision: Decision {
                automatic_shell: true,
                ..Decision::default()
            },
        };
        let spec = series.launch_spec(&rule, BTreeMap::new(), None, None);
        assert!(spec.requires_local_shell(&snapshot));
        assert!(spec.group.is_none());
        assert_eq!(spec.effort_level.as_deref(), Some("standard"));
        series.resolve_lane_shell(&rule, &snapshot);
        assert_eq!(series.decision.execution_target.as_deref(), Some("local"));
        assert!(!series.decision.automatic_shell);
        let (shell, _) =
            choose_series_shell(&series, &rule, dir.path(), "m1", None, &state, &snapshot)
                .expect("inherited remote target should resolve to local for grok");
        assert_eq!(shell, "local");

        series.decision = Decision {
            execution_target: Some("builder-2".into()),
            ..Decision::default()
        };
        series.resolve_lane_shell(&rule, &snapshot);
        let err = choose_series_shell(&series, &rule, dir.path(), "m1", None, &state, &snapshot)
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("local shell"),
            "explicit remote target should still refuse: {err:#}"
        );

        series.placement = Placement::Workspace;
        series.decision = Decision {
            automatic_shell: true,
            ..Decision::default()
        };
        series.resolve_lane_shell(&rule, &snapshot);
        let err = choose_series_shell(
            &series,
            &rule,
            dir.path(),
            "m1",
            Some("builder-2"),
            &state,
            &snapshot,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("local shell"));

        snapshot.runners.get_mut("grok").unwrap().value.command = vec!["codex".into()];
        series.placement = Placement::Fleet;
        series.decision = Decision {
            automatic_shell: true,
            ..Decision::default()
        };
        series.resolve_lane_shell(&rule, &snapshot);
        let (shell, _) =
            choose_series_shell(&series, &rule, dir.path(), "m1", None, &state, &snapshot).unwrap();
        assert_eq!(shell, "builder-2");
    }
}
