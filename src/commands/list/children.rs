//! `tm list --children`: one session's children across the fleet, the tasks
//! each holds, and optionally the output of their last few turns.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use serde::Serialize;

use super::{ListEntry, format_age};
use crate::activity::{Activity, ToolStatus};
use crate::cli::ChildrenRequest;

/// output text kept per child across all of its listed turns.
const OUTPUT_CHARS_PER_CHILD: usize = 2_400;

#[derive(Serialize)]
struct Child<'a> {
    #[serde(flatten)]
    entry: &'a ListEntry,
    depth: usize,
    holds: Vec<Held>,
    #[serde(skip_serializing_if = "Option::is_none")]
    turns: Option<Turns>,
}

#[derive(Serialize)]
struct Held {
    id: String,
    status: String,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_id: Option<String>,
    claimed: bool,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Turns {
    Read(Vec<TurnOutput>),
    Unavailable { error: String },
}

#[derive(Serialize)]
struct TurnOutput {
    #[serde(skip_serializing_if = "Option::is_none")]
    turn_id: Option<String>,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    started_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ended_ms: Option<u64>,
    output: String,
    /// a running turn's latest tool call: what it is doing now, for a harness
    /// that writes no prose until it replies.
    #[serde(skip_serializing_if = "Option::is_none")]
    now: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<BTreeMap<String, usize>>,
}

#[derive(Serialize)]
struct ChildrenResponse<'a> {
    complete: bool,
    parent: String,
    sessions: Vec<Child<'a>>,
}

pub(super) fn print(
    entries: &[ListEntry],
    request: &ChildrenRequest,
    complete: bool,
    json: bool,
) -> Result<()> {
    let (parent, tree) =
        if request.parent.starts_with("global:") || request.parent.starts_with("project:") {
            let cwd = std::env::current_dir()?;
            let snapshot = crate::config_engine::runtime_snapshot(&cwd)?;
            let root = snapshot
                .resolve_agent(&request.parent)
                .ok_or_else(|| anyhow::anyhow!("unknown profile `{}`", request.parent))?;
            let project = crate::projects::ProjectRecord::derive(
                &cwd,
                crate::machine::this_machine_id().as_deref(),
            );
            (
                root.qualified_id.clone(),
                profile_descendants(
                    entries,
                    &snapshot,
                    &root.qualified_id,
                    &project.project_id,
                    request.subtree,
                ),
            )
        } else {
            let parent = resolve_parent(entries, &request.parent);
            let tree = descendants(entries, &parent, request.subtree);
            (parent, tree)
        };
    let holds = holds_by_child(&tree)?;
    let turns: Vec<Option<Turns>> = std::thread::scope(|scope| {
        let reads: Vec<_> = tree
            .iter()
            .map(|(entry, _)| {
                scope.spawn(|| {
                    (request.turns > 0).then(|| read_turns(&entry.id, request.turns, request.tools))
                })
            })
            .collect();
        reads
            .into_iter()
            .map(|read| {
                read.join().unwrap_or_else(|_| {
                    Some(Turns::Unavailable {
                        error: "the turn read panicked".to_string(),
                    })
                })
            })
            .collect()
    });
    let mut holds = holds;
    let children: Vec<Child<'_>> = tree
        .into_iter()
        .zip(turns)
        .map(|((entry, depth), turns)| Child {
            entry,
            depth,
            holds: holds.remove(&entry.id).unwrap_or_default(),
            turns,
        })
        .collect();
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&ChildrenResponse {
                complete,
                parent,
                sessions: children,
            })?
        );
        return Ok(());
    }
    let live = children
        .iter()
        .filter(|child| child.entry.live == Some(true))
        .count();
    println!(
        "{} {} of {parent}: {live} live, {} ended",
        children.len(),
        if request.subtree {
            "descendants"
        } else {
            "children"
        },
        children.len() - live
    );
    if !complete {
        println!(
            "fleet view incomplete: a machine did not answer, so a child there may be missing"
        );
    }
    for child in &children {
        print_child(child);
    }
    Ok(())
}

fn profile_descendants<'a>(
    entries: &'a [ListEntry],
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
    root: &str,
    project_id: &str,
    subtree: bool,
) -> Vec<(&'a ListEntry, usize)> {
    let mut profiles: HashMap<String, Vec<&str>> = HashMap::new();
    for agent in snapshot.agents.values() {
        if let Some(parent) = snapshot.parent_profile_id(agent) {
            profiles
                .entry(parent)
                .or_default()
                .push(&agent.qualified_id);
        }
    }
    let mut sessions: HashMap<&str, Vec<&ListEntry>> = HashMap::new();
    let mut physical: HashMap<&str, Vec<&ListEntry>> = HashMap::new();
    for entry in entries {
        let profile = entry.agent.as_deref().filter(|profile| {
            !profile.starts_with("project:") || entry.project_id.as_deref() == Some(project_id)
        });
        if let Some(profile) = profile {
            sessions.entry(profile).or_default().push(entry);
        }
        if let Some(parent) = entry.parent_id.as_deref()
            && profile
                .and_then(|id| snapshot.resolve_agent(id))
                .and_then(|agent| snapshot.parent_profile_id(agent))
                .is_none()
        {
            physical.entry(parent).or_default().push(entry);
        }
    }
    for rows in sessions.values_mut().chain(physical.values_mut()) {
        rows.sort_by_key(|entry| entry.started_at_ms);
    }
    let mut out = Vec::new();
    let mut seen_profiles = HashSet::new();
    let mut seen_sessions = HashSet::new();
    let mut stack = vec![(root, 0)];
    while let Some((profile, depth)) = stack.pop() {
        if !seen_profiles.insert(profile) {
            continue;
        }
        if let Some(rows) = sessions.get(profile) {
            for entry in rows {
                if depth > 0 && seen_sessions.insert(entry.id.as_str()) {
                    out.push((*entry, depth - 1));
                }
                if depth == 0 || subtree {
                    append_descendants(
                        &physical,
                        &entry.id,
                        subtree,
                        depth,
                        &mut seen_sessions,
                        &mut out,
                    );
                }
            }
        }
        if depth == 0 || subtree {
            for child in profiles.get(profile).into_iter().flatten().rev() {
                stack.push((child, depth + 1));
            }
        }
    }
    out
}

pub(super) fn live_worker_ids(entries: &[ListEntry], request: &ChildrenRequest) -> Vec<String> {
    let parent = resolve_parent(entries, &request.parent);
    descendants(entries, &parent, request.subtree)
        .into_iter()
        .filter(|(entry, _)| {
            entry.live == Some(true) && entry.harness != crate::harness::Harness::Shell.as_str()
        })
        .map(|(entry, _)| entry.id.clone())
        .collect()
}

fn resolve_parent(entries: &[ListEntry], parent: &str) -> String {
    entries
        .iter()
        .find(|entry| entry.id == parent || entry.slug.as_deref() == Some(parent))
        .map(|entry| entry.id.clone())
        .unwrap_or_else(|| crate::session::resolve_id(parent).unwrap_or_else(|_| parent.to_owned()))
}

/// `parent`'s children in start order, each followed by its own subtree when
/// `subtree` is set.
fn descendants<'a>(
    entries: &'a [ListEntry],
    parent: &str,
    subtree: bool,
) -> Vec<(&'a ListEntry, usize)> {
    let mut by_parent: HashMap<&str, Vec<&ListEntry>> = HashMap::new();
    for entry in entries {
        if let Some(parent) = entry.parent_id.as_deref() {
            by_parent.entry(parent).or_default().push(entry);
        }
    }
    for children in by_parent.values_mut() {
        children.sort_by_key(|entry| entry.started_at_ms);
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    append_descendants(&by_parent, parent, subtree, 0, &mut seen, &mut out);
    out
}

fn append_descendants<'a>(
    by_parent: &HashMap<&str, Vec<&'a ListEntry>>,
    parent: &str,
    subtree: bool,
    depth: usize,
    seen: &mut HashSet<&'a str>,
    out: &mut Vec<(&'a ListEntry, usize)>,
) {
    let mut stack: Vec<(&ListEntry, usize)> = by_parent
        .get(parent)
        .into_iter()
        .flatten()
        .rev()
        .map(|entry| (*entry, depth))
        .collect();
    while let Some((entry, depth)) = stack.pop() {
        if entry.id == parent || !seen.insert(entry.id.as_str()) {
            continue;
        }
        out.push((entry, depth));
        if subtree {
            for child in by_parent.get(entry.id.as_str()).into_iter().flatten().rev() {
                stack.push((child, depth + 1));
            }
        }
    }
}

fn holds_by_child(tree: &[(&ListEntry, usize)]) -> Result<HashMap<String, Vec<Held>>> {
    if tree.is_empty() {
        return Ok(HashMap::new());
    }
    let mut names: HashMap<String, String> = HashMap::new();
    for (entry, _) in tree {
        names.insert(entry.id.clone(), entry.id.clone());
        if let Some(slug) = &entry.slug {
            names.insert(slug.clone(), entry.id.clone());
        }
    }
    let cwd = std::env::current_dir()?;
    let tasks =
        crate::commands::tasks::open_tasks_held_by_any(names.keys().cloned().collect(), &cwd)?;
    let mut out: HashMap<String, Vec<Held>> = HashMap::new();
    for task in tasks {
        let claimant = task
            .claimed_by
            .as_ref()
            .and_then(|holder| names.get(holder));
        let Some(holder) = claimant.or_else(|| {
            task.assignees
                .iter()
                .find_map(|assignee| names.get(assignee))
        }) else {
            continue;
        };
        let held = out.entry(holder.clone()).or_default();
        if held.iter().any(|existing| existing.id == task.id) {
            continue;
        }
        held.push(Held {
            status: task.status.as_str().to_string(),
            title: task.title,
            parent_id: task.parent_id,
            claimed: claimant.is_some(),
            id: task.id,
        });
    }
    for held in out.values_mut() {
        held.sort_by_key(|task| !task.claimed);
    }
    Ok(out)
}

fn read_turns(session: &str, last: usize, tools: bool) -> Turns {
    let turns = match crate::commands::turns::recent(session, last) {
        Ok(turns) => turns,
        Err(error) => {
            return Turns::Unavailable {
                error: format!("{error:#}"),
            };
        }
    };
    let budget = OUTPUT_CHARS_PER_CHILD / turns.len().max(1);
    Turns::Read(
        turns
            .into_iter()
            .map(|turn| {
                let text = turn
                    .activities
                    .iter()
                    .filter_map(|row| match &row.activity {
                        Activity::AssistantMessage { text, .. } => Some(text.trim()),
                        _ => None,
                    })
                    .filter(|text| !text.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                let now = turn
                    .status
                    .is_none()
                    .then(|| {
                        turn.activities
                            .iter()
                            .rev()
                            .find_map(|row| match &row.activity {
                                Activity::ToolCall {
                                    tool, args_preview, ..
                                } => Some(keep_start(&format!("{tool} {args_preview}"), 200)),
                                _ => None,
                            })
                    })
                    .flatten();
                TurnOutput {
                    now,
                    status: turn
                        .status
                        .map(|status| format!("{status:?}").to_ascii_lowercase())
                        .unwrap_or_else(|| "running".to_string()),
                    turn_id: turn.turn_id,
                    started_ms: turn.started_ms,
                    ended_ms: turn.ended_ms,
                    output: keep_end(&text, budget),
                    tools: tools.then(|| tool_counts(&turn.activities)),
                }
            })
            .collect(),
    )
}

/// each call is reported once when it opens and once when it closes, and some
/// harnesses report only one edge, so a tool's count is the larger edge count.
fn tool_counts(rows: &[crate::turns::TurnActivity]) -> BTreeMap<String, usize> {
    let mut edges: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for row in rows {
        if let Activity::ToolCall { tool, status, .. } = &row.activity {
            let counts = edges.entry(tool.clone()).or_default();
            match status {
                ToolStatus::Running => counts.0 += 1,
                ToolStatus::Done => counts.1 += 1,
            }
        }
    }
    edges
        .into_iter()
        .map(|(tool, (running, done))| (tool, running.max(done)))
        .collect()
}

fn keep_start(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max.saturating_sub(1)).collect();
    format!("{head}…")
}

/// the end of a turn says what it concluded or is doing now, so a long one
/// keeps its tail.
fn keep_end(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let tail: String = text.chars().skip(count - max.saturating_sub(1)).collect();
    format!("…{tail}")
}

fn print_child(child: &Child<'_>) {
    let entry = child.entry;
    let indent = "  ".repeat(child.depth);
    let mut facts = vec![entry.model.clone().unwrap_or_else(|| entry.harness.clone())];
    facts.extend(entry.machine.clone());
    facts.extend(
        entry
            .execution_target
            .as_ref()
            .map(|target| format!("shell {target}")),
    );
    facts.push(if entry.live == Some(true) {
        entry.state.clone()
    } else if entry.live == Some(false) {
        match entry.exited_at_ms {
            Some(exited) => format!(
                "ended {} ago",
                format_age(crate::session::now_ms().saturating_sub(exited))
            ),
            None => "ended".to_string(),
        }
    } else {
        format!("{} (liveness unknown)", entry.state)
    });
    facts.push(format!("last output {} ago", format_age(entry.active_ms)));
    println!(
        "{indent}{}  {}  {}",
        entry.id,
        entry.slug.as_deref().unwrap_or("-"),
        facts.join(" · ")
    );
    if child.holds.is_empty() {
        println!("{indent}  holds no open task");
    }
    for task in &child.holds {
        let series = task
            .parent_id
            .as_deref()
            .map(|parent| format!(" (under {parent})"))
            .unwrap_or_default();
        let verb = if task.claimed { "holds" } else { "assigned" };
        println!(
            "{indent}  {verb} {} [{}] {}{series}",
            task.id, task.status, task.title
        );
    }
    match &child.turns {
        None => {}
        Some(Turns::Unavailable { error }) => {
            println!("{indent}  turns unavailable: {error}");
        }
        Some(Turns::Read(turns)) if turns.is_empty() => {
            println!("{indent}  no turns yet");
        }
        Some(Turns::Read(turns)) => {
            for turn in turns {
                let age = turn
                    .ended_ms
                    .map(|ts| ("ended", ts))
                    .or(turn.started_ms.map(|ts| ("started", ts)))
                    .map(|(verb, ts)| {
                        format!(
                            ", {verb} {} ago",
                            format_age(crate::session::now_ms().saturating_sub(ts))
                        )
                    })
                    .unwrap_or_default();
                println!("{indent}  turn ({}{age}):", turn.status);
                if turn.output.is_empty() {
                    println!("{indent}    (no output text yet)");
                }
                for line in turn.output.lines() {
                    println!("{indent}    {line}");
                }
                if let Some(now) = &turn.now {
                    println!("{indent}    now: {now}");
                }
                if let Some(tools) = turn.tools.as_ref().filter(|tools| !tools.is_empty()) {
                    let line = tools
                        .iter()
                        .map(|(tool, count)| format!("{tool} {count}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    println!("{indent}    tools: {line}");
                }
            }
        }
    }
}
