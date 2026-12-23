//! `tm account usage`: the fresh-token scoreboard. counts what each session spent in a window from per-session event logs: fresh input (input minus cached replay), cached input and output, by account, session, lane, agent and runner group.
//! cumulative provider counters and resumed native threads inflate sums, so rows are deduplicated first:
//! - a row with a provider message id is one model invocation however often it repeats; repeats keep the largest figure per field because streamed partial rows understate output.
//! - a row without one (codex token counts, muse) is keyed by native thread and exact figures; codex re-emits the same count several times and a resumed thread shares one native id.
//!
//! the first session in start order owns a deduplicated row.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader};
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::activity::ModelUsage;
use crate::session::{self, ScopeFilter, SessionRecord};

pub(crate) const OWNER_BUDGET: std::time::Duration = std::time::Duration::from_secs(90);

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum UsageGroup {
    Account,
    Session,
    Lane,
    Agent,
    Group,
}

#[derive(clap::Args, Debug, Clone, PartialEq, Eq)]
pub struct UsageRequest {
    #[arg(long, default_value = "24h", help = "Window to count, e.g. 24h or 7d")]
    pub since: String,
    #[arg(long, default_value_t = 8, help = "Rows to show per table")]
    pub top: usize,
    #[arg(long, value_enum, help = "Show one table")]
    pub by: Option<crate::commands::usage::UsageGroup>,
    #[arg(long, help = "Output the full data as JSON")]
    pub json: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tally {
    pub fresh_input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
}

impl Tally {
    fn from_usage(usage: ModelUsage) -> Self {
        Tally {
            fresh_input_tokens: usage.input_tokens.saturating_sub(usage.cached_input_tokens),
            cached_input_tokens: usage.cached_input_tokens,
            output_tokens: usage.output_tokens,
        }
    }

    fn add(&mut self, other: Tally) {
        self.fresh_input_tokens += other.fresh_input_tokens;
        self.cached_input_tokens += other.cached_input_tokens;
        self.output_tokens += other.output_tokens;
    }

    fn fresh_total(self) -> u64 {
        self.fresh_input_tokens + self.output_tokens
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum DedupKey {
    Message(String),
    Counted {
        thread: String,
        usage: (u64, u64, u64, u64),
    },
}

struct UsageRow {
    ts_ms: u64,
    provider_message_id: Option<String>,
    usage: ModelUsage,
}

struct SessionRows {
    id: String,
    started_at_ms: u64,
    label: String,
    account: String,
    lane: String,
    thread: String,
    agent: String,
    runner_group: Option<String>,
    runner_member: Option<String>,
    rows: Vec<UsageRow>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SessionTally {
    agent: String,
    session: String,
    label: String,
    account: String,
    lane: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    runner_group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    runner_member: Option<String>,
    #[serde(flatten)]
    tally: Tally,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct MachineUsageError {
    pub machine_id: String,
    pub label: String,
    pub error: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct FleetUsage {
    pub machines: Vec<String>,
    pub errors: Vec<MachineUsageError>,
    pub sessions: Vec<SessionTally>,
}

/// this machine's tallies. rows stay here: a long window holds hundreds of megabytes of them.
pub(crate) fn machine_sessions(cutoff_ms: u64) -> Result<Vec<SessionTally>> {
    Ok(meter(&collect(cutoff_ms)?, cutoff_ms))
}

/// a session that moved left a copy of its log behind; the longer log includes the shorter one.
pub(crate) fn merge_machines(tallies: Vec<SessionTally>) -> Vec<SessionTally> {
    let size = |tally: Tally| tally.fresh_total() + tally.cached_input_tokens;
    let mut sessions: BTreeMap<String, SessionTally> = BTreeMap::new();
    for tally in tallies {
        match sessions.get(&tally.session) {
            Some(held) if size(held.tally) >= size(tally.tally) => {}
            _ => {
                sessions.insert(tally.session.clone(), tally);
            }
        }
    }
    sessions.into_values().collect()
}

fn meter(sessions: &[SessionRows], cutoff_ms: u64) -> Vec<SessionTally> {
    let mut sessions: Vec<_> = sessions.iter().collect();
    sessions.sort_by(|a, b| (a.started_at_ms, &a.id).cmp(&(b.started_at_ms, &b.id)));
    let mut seen: HashMap<DedupKey, (usize, ModelUsage)> = HashMap::new();
    let mut owners = HashMap::new();
    let mut tallies = vec![Tally::default(); sessions.len()];
    for (index, session) in sessions.iter().enumerate() {
        let index = *owners.entry(&session.id).or_insert(index);
        for row in session.rows.iter().filter(|row| row.ts_ms >= cutoff_ms) {
            let key = match &row.provider_message_id {
                Some(id) => DedupKey::Message(id.clone()),
                None => DedupKey::Counted {
                    thread: session.thread.clone(),
                    usage: (
                        row.usage.input_tokens,
                        row.usage.cached_input_tokens,
                        row.usage.output_tokens,
                        row.usage.reasoning_output_tokens,
                    ),
                },
            };
            match seen.get_mut(&key) {
                None => {
                    tallies[index].add(Tally::from_usage(row.usage));
                    seen.insert(key, (index, row.usage));
                }
                Some((owner, held)) => {
                    let merged = ModelUsage {
                        input_tokens: held.input_tokens.max(row.usage.input_tokens),
                        cached_input_tokens: held
                            .cached_input_tokens
                            .max(row.usage.cached_input_tokens),
                        output_tokens: held.output_tokens.max(row.usage.output_tokens),
                        reasoning_output_tokens: held
                            .reasoning_output_tokens
                            .max(row.usage.reasoning_output_tokens),
                    };
                    let before = Tally::from_usage(*held);
                    let after = Tally::from_usage(merged);
                    let owned = &mut tallies[*owner];
                    owned.fresh_input_tokens = owned
                        .fresh_input_tokens
                        .saturating_sub(before.fresh_input_tokens)
                        .saturating_add(after.fresh_input_tokens);
                    owned.cached_input_tokens +=
                        after.cached_input_tokens - before.cached_input_tokens;
                    owned.output_tokens += after.output_tokens - before.output_tokens;
                    *held = merged;
                }
            }
        }
    }
    sessions
        .iter()
        .zip(tallies)
        .filter(|(_, tally)| *tally != Tally::default())
        .map(|(session, tally)| SessionTally {
            agent: session.agent.clone(),
            session: session.id.clone(),
            label: session.label.clone(),
            account: session.account.clone(),
            lane: session.lane.clone(),
            runner_group: session.runner_group.clone(),
            runner_member: session.runner_member.clone(),
            tally,
        })
        .collect()
}

#[derive(Debug, Serialize)]
struct GroupRow {
    name: String,
    sessions: usize,
    #[serde(flatten)]
    tally: Tally,
}

fn group(sessions: &[SessionTally], key: impl Fn(&SessionTally) -> String) -> Vec<GroupRow> {
    let mut groups: BTreeMap<String, GroupRow> = BTreeMap::new();
    for session in sessions {
        let name = key(session);
        let row = groups.entry(name.clone()).or_insert(GroupRow {
            name,
            sessions: 0,
            tally: Tally::default(),
        });
        row.sessions += 1;
        row.tally.add(session.tally);
    }
    let mut rows: Vec<_> = groups.into_values().collect();
    rows.sort_by(|a, b| {
        b.tally
            .fresh_total()
            .cmp(&a.tally.fresh_total())
            .then_with(|| a.name.cmp(&b.name))
    });
    rows
}

fn read_rows(path: &Path, cutoff_ms: u64) -> Result<(Vec<UsageRow>, Option<String>)> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Vec::new(), None));
        }
        Err(error) => return Err(error).with_context(|| format!("open {}", path.display())),
    };
    let mut rows = Vec::new();
    let mut thread = None;
    let mut reader = BufReader::new(file);
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        if reader.read_until(b'\n', &mut bytes)? == 0 {
            break;
        }
        let Ok(line) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let is_usage = line.contains("\"model_usage\"");
        let wants_thread = thread.is_none() && line.contains("\"session_id\":\"");
        if !is_usage && !wants_thread {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value.get("kind").and_then(Value::as_str) != Some("activity") {
            continue;
        }
        if is_usage && value.get("type").and_then(Value::as_str) == Some("model_usage") {
            let field = |name: &str| value.get(name).and_then(Value::as_u64).unwrap_or(0);
            let ts_ms = field("ts_ms");
            if ts_ms < cutoff_ms {
                continue;
            }
            rows.push(UsageRow {
                ts_ms,
                provider_message_id: value
                    .get("provider_message_id")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                usage: ModelUsage {
                    input_tokens: field("input_tokens"),
                    cached_input_tokens: field("cached_input_tokens"),
                    output_tokens: field("output_tokens"),
                    reasoning_output_tokens: field("reasoning_output_tokens"),
                },
            });
        } else if wants_thread {
            thread = value
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_string);
        }
    }
    Ok((rows, thread))
}

/// session id to lane from tasks labelled `lane:<x>`; the most recently
/// updated task wins when a session appears on several.
fn session_lanes() -> Result<HashMap<String, String>> {
    let mut dirs = vec![(crate::tasks::global_tasks_dir()?, None)];
    dirs.extend(crate::tasks::configured_project_lanes()?);
    let no_bodies = crate::tasks::TaskFilter {
        bodies: false,
        ..crate::tasks::TaskFilter::everything()
    };
    let mut tasks = Vec::new();
    for (dir, _) in &dirs {
        tasks.extend(crate::tasks::scan_dir_indexed(dir, None, &no_bodies)?);
    }
    tasks.sort_by_key(|task| task.updated_at);
    let mut lanes = HashMap::new();
    for task in tasks {
        let Some(lane) = task
            .labels
            .iter()
            .filter_map(|label| label.strip_prefix("lane:"))
            .filter(|name| !name.is_empty())
            .min()
        else {
            continue;
        };
        for id in task
            .sessions
            .iter()
            .chain(task.claimed_by.iter())
            .chain(task.assignees.iter())
        {
            lanes.insert(id.clone(), lane.to_string());
        }
    }
    Ok(lanes)
}

/// the caller names lanes once: tasks are the same on every machine and slow to read on a busy one.
pub(crate) fn name_lanes(mut sessions: Vec<SessionTally>) -> Result<Vec<SessionTally>> {
    let mut lanes = session_lanes()?;
    for session in &mut sessions {
        if let Some(lane) = lanes.remove(&session.session) {
            session.lane = lane;
        }
    }
    Ok(sessions)
}

fn account_name(record: &SessionRecord) -> String {
    match record.launch_account.as_ref() {
        Some(account) => format!(
            "{}:{}",
            account.provider,
            account.name.as_deref().unwrap_or("unnamed")
        ),
        None => format!("{}:unrecorded", record.harness.as_str()),
    }
}

fn collect(cutoff_ms: u64) -> Result<Vec<SessionRows>> {
    let mut records = session::list_stored_live_records(ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })?;
    records.extend(session::list_recent_exited_records(
        ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: true,
        },
        usize::MAX,
        Some(cutoff_ms),
    )?);
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for record in records {
        if !seen.insert(record.id.clone()) {
            continue;
        }
        let (rows, thread) = read_rows(&record.events_path, cutoff_ms)?;
        if rows.is_empty() {
            continue;
        }
        let label = record.slug.clone().unwrap_or_else(|| record.id.clone());
        let receipt = record.launch_receipt.as_ref();
        out.push(SessionRows {
            lane: label.clone(),
            agent: record
                .agent
                .clone()
                .unwrap_or_else(|| record.harness.as_str().to_string()),
            runner_group: receipt.and_then(|receipt| receipt.runner_group.clone()),
            runner_member: receipt
                .filter(|receipt| receipt.runner_group.is_some())
                .and_then(|receipt| receipt.selection.as_ref())
                .map(|selection| selection.runner.clone()),
            account: account_name(&record),
            thread: thread
                .or_else(|| record.harness_session_id.clone())
                .unwrap_or_else(|| record.id.clone()),
            label,
            started_at_ms: record.started_at_ms,
            id: record.id,
            rows,
        });
    }
    Ok(out)
}

fn compact(value: u64) -> String {
    match value {
        0..=9_999 => value.to_string(),
        10_000..=999_999 => format!("{}k", value / 1_000),
        1_000_000..=9_999_999 => format!("{:.2}M", value as f64 / 1e6),
        10_000_000..=999_999_999 => format!("{:.1}M", value as f64 / 1e6),
        _ => format!("{:.2}B", value as f64 / 1e9),
    }
}

fn render_table(title: &str, rows: &[GroupRow], top: usize, with_sessions: bool) -> String {
    let mut out = String::new();
    let width = rows
        .iter()
        .take(top)
        .map(|row| row.name.chars().count())
        .chain([title.len()])
        .max()
        .unwrap_or(0)
        .min(48);
    let count = |sessions: String| {
        if with_sessions {
            format!("{sessions:>8}  ")
        } else {
            String::new()
        }
    };
    let _ = writeln!(
        out,
        "{title:<width$}  {}{:>9}  {:>9}  {:>9}",
        count("sessions".into()),
        "fresh in",
        "cached in",
        "output"
    );
    for row in rows.iter().take(top) {
        let name: String = row.name.chars().take(width).collect();
        let _ = writeln!(
            out,
            "{name:<width$}  {}{:>9}  {:>9}  {:>9}",
            count(row.sessions.to_string()),
            compact(row.tally.fresh_input_tokens),
            compact(row.tally.cached_input_tokens),
            compact(row.tally.output_tokens)
        );
    }
    if rows.len() > top {
        let _ = writeln!(out, "... {} more (--json for all)", rows.len() - top);
    }
    out
}

#[derive(Serialize)]
pub(crate) struct LinkedUsage {
    #[serde(flatten)]
    pub total: Tally,
    pub metered_sessions: usize,
    pub unmetered_sessions: Vec<String>,
}

pub(crate) fn linked_sessions(ids: &[String]) -> LinkedUsage {
    let mut result = LinkedUsage {
        total: Tally::default(),
        metered_sessions: 0,
        unmetered_sessions: Vec::new(),
    };
    let ids: std::collections::BTreeSet<_> = ids.iter().collect();
    for id in ids {
        let usage = match session::load_record(id) {
            Ok(record) => crate::activity::usage::for_path(&record.events_path)
                .ok()
                .flatten(),
            Err(_) => crate::commands::federated::get_session_view(id, None)
                .ok()
                .and_then(|view| {
                    serde_json::from_value::<Option<ModelUsage>>(
                        view["launch_receipt"]["usage"].clone(),
                    )
                    .ok()
                    .flatten()
                }),
        };
        if let Some(usage) = usage {
            result.total.add(Tally::from_usage(usage));
            result.metered_sessions += 1;
        } else {
            result.unmetered_sessions.push(id.clone());
        }
    }
    result
}

#[derive(Serialize)]
struct AgentEfficiency {
    #[serde(flatten)]
    usage: GroupRow,
    landed_commits: usize,
    fresh_tokens_per_landed_commit: Option<u64>,
}

fn agent_efficiency(sessions: &[SessionTally], cutoff_ms: u64) -> Result<Vec<AgentEfficiency>> {
    let owners: HashMap<_, _> = sessions
        .iter()
        .map(|s| (s.session.as_str(), s.agent.as_str()))
        .collect();
    let mut roots = std::collections::BTreeSet::from([std::env::current_dir()?]);
    for project in crate::projects::configured_projects_present(None)? {
        roots.insert(std::path::PathBuf::from(
            project.git_root.as_deref().unwrap_or(&project.cwd),
        ));
    }
    let mut commits = std::collections::BTreeSet::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for root in roots {
        let output = std::process::Command::new("git")
            .args([
                "log",
                "origin/main",
                &format!("--since=@{}", cutoff_ms / 1000),
                "--format=%H%x09%(trailers:key=Team-Machine-Session,valueonly)",
            ])
            .current_dir(root)
            .env("GIT_NO_LAZY_FETCH", "1")
            .output()?;
        if !output.status.success() {
            continue;
        }
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let Some((commit, session)) = line.split_once('\t') else {
                continue;
            };
            if commits.insert(commit.to_string())
                && let Some(agent) = owners.get(session.trim())
            {
                *counts.entry((*agent).to_string()).or_default() += 1;
            }
        }
    }
    Ok(group(sessions, |s| s.agent.clone())
        .into_iter()
        .map(|usage| {
            let landed_commits = counts.get(&usage.name).copied().unwrap_or(0);
            AgentEfficiency {
                fresh_tokens_per_landed_commit: (landed_commits > 0)
                    .then(|| usage.tally.fresh_total() / landed_commits as u64),
                usage,
                landed_commits,
            }
        })
        .collect())
}

pub fn run(request: UsageRequest) -> Result<i32> {
    let now = session::now_ms();
    let cutoff_ms = crate::timeutil::parse_since_cutoff_ms(&request.since, now)?;
    let client = if crate::cloud_outbox::reads_fleet_projection() {
        Some(crate::commands::federated::DaemonClient::load()?)
    } else if crate::federation::Network::load()?.is_some()
        || !crate::federation::PeerRecord::load_all()?.is_empty()
    {
        Some(crate::commands::federated::DaemonClient::load_fleet()?)
    } else {
        None
    };
    let FleetUsage {
        machines,
        errors,
        sessions,
    } = match client {
        Some(client) => client.get_json_with_timeout(
            &format!("/api/usage?cutoff_ms={cutoff_ms}"),
            // the daemon runs one fleet scan at a time, so allow for a few ahead of this one.
            OWNER_BUDGET * 5,
        )?,
        None => FleetUsage {
            machines: vec![crate::machine::Machine::load_or_init()?.current_label()],
            errors: Vec::new(),
            sessions: name_lanes(machine_sessions(cutoff_ms)?)?,
        },
    };
    let complete = errors.is_empty();
    let wanted = |group| request.by.is_none_or(|by| by == group);
    let agents = if request.json || wanted(UsageGroup::Agent) {
        agent_efficiency(&sessions, cutoff_ms)?
    } else {
        Vec::new()
    };
    let accounts = group(&sessions, |s| s.account.clone());
    let lanes = group(&sessions, |s| s.lane.clone());
    let groups = group(&sessions, |s| {
        s.runner_group
            .as_deref()
            .unwrap_or("(unrecorded)")
            .to_string()
    });
    let by_session = group(&sessions, |s| format!("{} ({})", s.label, s.session));
    let mut total = Tally::default();
    for session in &sessions {
        total.add(session.tally);
    }
    if request.json {
        let mut sessions_json = sessions;
        sessions_json.sort_by_key(|s| std::cmp::Reverse(s.tally.fresh_total()));
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "since": request.since,
                "cutoff_ms": cutoff_ms,
                "complete": complete,
                "machines": machines,
                "errors": errors,
                "total": total,
                "sessions": sessions_json.len(),
                "by_agent": agents,
                "by_account": accounts,
                "by_lane": lanes,
                "by_group": groups,
                "by_session": sessions_json,
            }))?
        );
        return Ok(i32::from(!complete));
    }
    println!(
        "fresh tokens since {} across {} machines (cached replay excluded, deduplicated by message id)\n",
        request.since,
        machines.len(),
    );
    for error in errors {
        eprintln!("usage incomplete on {}: {}", error.label, error.error);
    }
    if wanted(UsageGroup::Agent) {
        println!("agent  sessions  fresh+output  landed commits  tokens/commit");
        for row in agents.iter().take(request.top) {
            println!(
                "{}  {}  {}  {}  {}",
                row.usage.name,
                row.usage.sessions,
                compact(row.usage.tally.fresh_total()),
                row.landed_commits,
                row.fresh_tokens_per_landed_commit
                    .map(compact)
                    .unwrap_or_else(|| "unavailable".into())
            );
        }
    }
    if wanted(UsageGroup::Account) {
        println!("{}", render_table("account", &accounts, request.top, true));
    }
    if wanted(UsageGroup::Lane) {
        println!("{}", render_table("lane", &lanes, request.top, true));
    }
    if wanted(UsageGroup::Group) {
        println!("{}", render_table("group", &groups, request.top, true));
    }
    if wanted(UsageGroup::Session) {
        println!(
            "{}",
            render_table("session", &by_session, request.top, false)
        );
    }
    println!(
        "total: {} sessions, fresh in {}, cached in {}, output {}, fresh+output {}",
        by_session.len(),
        compact(total.fresh_input_tokens),
        compact(total.cached_input_tokens),
        compact(total.output_tokens),
        compact(total.fresh_total())
    );
    Ok(i32::from(!complete))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(input: u64, cached: u64, output: u64) -> ModelUsage {
        ModelUsage {
            input_tokens: input,
            cached_input_tokens: cached,
            output_tokens: output,
            reasoning_output_tokens: 0,
        }
    }

    fn row(ts_ms: u64, id: Option<&str>, usage: ModelUsage) -> UsageRow {
        UsageRow {
            ts_ms,
            provider_message_id: id.map(str::to_string),
            usage,
        }
    }

    fn session(id: &str, thread: &str, rows: Vec<UsageRow>) -> SessionRows {
        SessionRows {
            id: id.into(),
            started_at_ms: 0,
            label: id.into(),
            agent: "worker".into(),
            runner_group: None,
            runner_member: None,
            account: "codex:work".into(),
            lane: "lane".into(),
            thread: thread.into(),
            rows,
        }
    }

    fn tally_of(tallies: &[SessionTally], id: &str) -> Tally {
        tallies
            .iter()
            .find(|t| t.session == id)
            .map(|t| t.tally)
            .unwrap_or_default()
    }

    #[test]
    fn usage_totals_deduplicate_native_counts_and_separate_cached_input() {
        {
            let sessions = [session(
                "a",
                "t1",
                vec![
                    row(5, None, usage(1_000, 900, 10)),
                    row(50, None, usage(2_000, 1_500, 20)),
                ],
            )];
            let tallies = meter(&sessions, 10);
            assert_eq!(
                tally_of(&tallies, "a"),
                Tally {
                    fresh_input_tokens: 500,
                    cached_input_tokens: 1_500,
                    output_tokens: 20
                }
            );
        }

        {
            let mut first = session(
                "a",
                "t1",
                vec![row(20, Some("msg-1"), usage(1_000, 400, 50))],
            );
            first.runner_group = Some("standard".into());
            first.runner_member = Some("selected-runner".into());
            let resumed = session(
                "b",
                "t1",
                vec![
                    row(30, Some("msg-1"), usage(1_000, 400, 50)),
                    row(31, Some("msg-2"), usage(1_200, 1_000, 30)),
                ],
            );
            let tallies = meter(&[first, resumed], 10);
            assert_eq!(tally_of(&tallies, "a").fresh_total(), 600 + 50);
            assert_eq!(tally_of(&tallies, "b").fresh_total(), 200 + 30);
            let groups = group(&tallies, |s| s.runner_group.clone().unwrap_or_default());
            assert_eq!(groups[0].name, "standard");
            assert_eq!(groups[0].tally.fresh_total(), 600 + 50);
            assert_eq!(tallies[0].runner_member.as_deref(), Some("selected-runner"));
        }

        {
            let first = session(
                "a",
                "thread",
                vec![
                    row(20, None, usage(1_000, 400, 50)),
                    row(21, None, usage(1_000, 400, 50)),
                    row(22, None, usage(1_500, 1_000, 40)),
                    row(23, None, usage(1_000, 400, 50)),
                ],
            );
            let resumed = session("b", "thread", vec![row(40, None, usage(1_500, 1_000, 40))]);
            let other_thread = session("c", "other", vec![row(41, None, usage(1_500, 1_000, 40))]);
            let tallies = meter(&[first, resumed, other_thread], 10);
            assert_eq!(tally_of(&tallies, "a").fresh_total(), 600 + 50 + 500 + 40);
            assert_eq!(tally_of(&tallies, "b"), Tally::default());
            assert_eq!(tally_of(&tallies, "c").fresh_total(), 540);
        }
    }
}
