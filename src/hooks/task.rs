use std::collections::{BTreeSet, HashMap, HashSet, hash_map::Entry};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Value, json};
use tm_policy::hooks::{Hook, HookEvent};
use utoipa::ToSchema;

use super::events::HookSession;
use crate::authorization::{Actor, ActorGrant, ActorKind};
use crate::commands::federated::{DaemonClient, session_path};
use crate::session::{self, SessionRecord};
use crate::tasks::{self, TaskPatch, TaskRecord, TaskStatus};

#[derive(Serialize, ToSchema)]
pub(crate) struct TaskMutation {
    actor: TaskActor,
    sessions: Vec<TaskSession>,
    lanes: Vec<TaskFacts>,
    targets: Vec<Vec<TaskFacts>>,
    new_parent: Option<Vec<TaskFacts>>,
    /// open children already under `new_parent`, counted in the targets' lane.
    parent_open_children: Option<usize>,
    change: Value,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct TaskActor {
    pub kind: ActorKind,
    pub id: String,
    pub grants: Vec<ActorGrant>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct TaskSession {
    pub id: String,
    pub slug: Option<String>,
    pub agent: Option<String>,
    pub permissions: Option<String>,
    pub parent_id: Option<String>,
    pub launch_lane: Option<String>,
    pub exec_origin: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct TaskFacts {
    pub id: String,
    pub title: String,
    pub labels: Vec<String>,
    pub status: TaskStatus,
    pub claimed_by: Option<String>,
    pub assignees: Vec<String>,
    pub parent_id: Option<String>,
    pub has_slots: bool,
    pub slot_lead: Option<String>,
}

impl From<&TaskRecord> for TaskFacts {
    fn from(task: &TaskRecord) -> Self {
        Self {
            id: task.id.clone(),
            title: task.title.clone(),
            labels: task.labels.clone(),
            status: task.status,
            claimed_by: task.claimed_by.clone(),
            assignees: task.assignees.clone(),
            parent_id: task.parent_id.clone(),
            has_slots: task.slot_rule().is_some(),
            slot_lead: task
                .slot_rule()
                .and_then(|rule| rule.get("lead"))
                .and_then(|lead| lead.as_str())
                .map(str::trim)
                .filter(|lead| !lead.is_empty())
                .map(str::to_owned),
        }
    }
}

fn related(
    dir: &Path,
    id: &str,
    local_first: bool,
    cache: &mut HashMap<String, Option<TaskFacts>>,
) -> Result<Option<TaskFacts>> {
    let task = match cache.entry(id.to_owned()) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => {
            let record = if local_first {
                tasks::load_related_task_local_first(dir, id, Duration::from_secs(3))?
            } else {
                tasks::load_related_task(dir, id)?
            };
            entry.insert(record.as_ref().map(TaskFacts::from))
        }
    };
    Ok(task.clone())
}

/// open children under `parent` in `dir`'s lane, for hooks that keep a tree shape.
fn open_children(dir: &Path, parent: &str) -> Result<usize> {
    let filter = tasks::TaskFilter {
        include_terminal: false,
        parent_ids: vec![parent.to_string()],
        bodies: false,
        ..tasks::TaskFilter::everything()
    };
    Ok(tasks::scan_dir_indexed(dir, None, &filter)?.len())
}

fn ancestry(
    dir: &Path,
    task: TaskFacts,
    local_first: bool,
    cache: &mut HashMap<String, Option<TaskFacts>>,
) -> Result<Vec<TaskFacts>> {
    let mut seen = HashSet::from([task.id.clone()]);
    let mut path = vec![task];
    while let Some(parent) = path.last().and_then(|task| task.parent_id.as_deref()) {
        if !seen.insert(parent.to_owned()) {
            break;
        }
        let Some(task) = related(dir, parent, local_first, cache)? else {
            break;
        };
        path.push(task);
    }
    Ok(path)
}

pub(crate) struct TaskDecision {
    event: HookEvent,
    cwd: Option<PathBuf>,
    hooks: Vec<Hook>,
    session: Option<HookSession>,
    launch_actor_kind: Option<ActorKind>,
    sessions: Vec<TaskSession>,
}

impl TaskDecision {
    pub(crate) fn load(
        event: HookEvent,
        cwd: Option<&Path>,
        actor: &Actor,
    ) -> Result<Option<Self>> {
        let snapshot = match cwd {
            Some(cwd) => crate::config_engine::runtime_snapshot(cwd)?,
            None => crate::config_engine::runtime_global_snapshot()?,
        };
        let hooks = super::runner::decision_hooks(snapshot.hooks.iter().map(|h| &h.value), event);
        if hooks.is_empty() {
            return Ok(None);
        }
        let mut session = None;
        let mut launch_actor_kind = None;
        let mut sessions = Vec::new();
        if actor.kind == ActorKind::AgentSession {
            let mut seen = HashSet::new();
            let mut id = actor.id.clone();
            let timeout = Duration::from_secs(3);
            while seen.insert(id.clone()) {
                let result = session::load_record_readonly(&id).or_else(|_| {
                    DaemonClient::load_fleet_with_timeout(Some(timeout))?
                        .get_json_once_with_timeout::<SessionRecord>(
                            &session_path(&id, ""),
                            timeout,
                        )
                });
                let record = if session.is_none() {
                    let caller = result.with_context(|| format!("read acting session `{id}`"))?;
                    session = Some(HookSession::from(&caller));
                    launch_actor_kind = caller.launch_actor_kind;
                    caller
                } else {
                    let Ok(parent) = result else { break };
                    parent
                };
                let parent = record.parent_id.clone();
                let exec_origin = session::exec_reply_target(&record)
                    .zip(record.privilege_origin.as_ref())
                    .filter(|(parent, origin)| *parent == origin.session.as_str())
                    .map(|(parent, _)| parent.to_string());
                sessions.push(TaskSession {
                    id: record.id,
                    slug: record.slug,
                    agent: record.agent,
                    permissions: record.permissions,
                    parent_id: parent.clone(),
                    launch_lane: record.launch_receipt.and_then(|r| r.lane_task),
                    exec_origin,
                });
                let Some(parent) = parent else { break };
                id = parent;
            }
        }
        Ok(Some(Self {
            event,
            cwd: cwd.map(Path::to_path_buf),
            hooks: hooks.into_iter().cloned().collect(),
            session,
            launch_actor_kind,
            sessions,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create(
        &self,
        actor: &Actor,
        dir: &Path,
        title: &str,
        body: Option<&str>,
        priority: Option<u8>,
        parent_id: Option<&str>,
        resolved_parent: Option<Option<&TaskRecord>>,
        labels: &[String],
        global: bool,
    ) -> Result<()> {
        let parent_id = parent_id.map(str::trim).filter(|id| !id.is_empty());
        let mut cache = HashMap::new();
        let parent = match (parent_id, resolved_parent) {
            (Some(_), Some(Some(task))) => {
                Some(ancestry(dir, TaskFacts::from(task), true, &mut cache)?)
            }
            (Some(_), Some(None)) => None,
            (Some(id), None) => related(dir, id, true, &mut cache)?
                .map(|task| ancestry(dir, task, true, &mut cache))
                .transpose()?,
            (None, _) => None,
        };
        let lanes = self.load_lanes(&[dir])?;
        let parent_open_children = parent_id.map(|id| open_children(dir, id)).transpose()?;
        let payload = super::events::TaskCreate {
            title,
            body,
            priority,
            parent_id,
            labels,
            global,
            launch_actor_kind: self.launch_actor_kind,
            actor: TaskActor {
                kind: actor.kind,
                id: actor.id.clone(),
                grants: actor.grants.clone(),
            },
            sessions: self.sessions.clone(),
            lanes,
            parent,
            parent_open_children,
        };
        self.evaluate(payload)
    }

    pub(crate) fn update<'a>(
        &self,
        actor: &Actor,
        targets: impl IntoIterator<Item = (&'a Path, &'a str)>,
        patch: &TaskPatch,
        claim: Option<&str>,
        release: bool,
    ) -> Result<()> {
        let targets = targets
            .into_iter()
            .map(|(dir, id)| Ok((dir, tasks::load_record_for_read(dir, id)?)))
            .collect::<Result<Vec<_>>>()?;
        let targets = targets
            .iter()
            .map(|(dir, task)| (*dir, task))
            .collect::<Vec<_>>();
        self.check(
            actor,
            &targets,
            patch.parent_id.as_deref(),
            json!({ "patch": patch, "claim": claim, "release": release }),
        )
    }

    pub(crate) fn check(
        &self,
        actor: &Actor,
        targets: &[(&Path, &TaskRecord)],
        new_parent: Option<&str>,
        change: Value,
    ) -> Result<()> {
        let mut cache = HashMap::new();
        let new_parent = new_parent
            .map(|id| -> Result<_> {
                let id = id.trim();
                if id.is_empty() {
                    return Ok(Vec::new());
                }
                let (dir, _) = targets.first().context("no task updates")?;
                let parent = related(dir, id, false, &mut cache)?
                    .with_context(|| format!("no such parent task `{id}`"))?;
                ancestry(dir, parent, false, &mut cache)
            })
            .transpose()?;
        let task_paths = targets
            .iter()
            .map(|(dir, task)| ancestry(dir, TaskFacts::from(*task), false, &mut cache))
            .collect::<Result<Vec<_>>>()?;
        let target_dirs: Vec<&Path> = targets.iter().map(|(dir, _)| *dir).collect();
        let parent_open_children = match (&new_parent, target_dirs.first()) {
            (Some(path), Some(dir)) if !path.is_empty() => Some(open_children(dir, &path[0].id)?),
            _ => None,
        };
        let lanes = self.load_lanes(&target_dirs)?;
        let payload = TaskMutation {
            actor: TaskActor {
                kind: actor.kind,
                id: actor.id.clone(),
                grants: actor.grants.clone(),
            },
            sessions: self.sessions.clone(),
            lanes,
            targets: task_paths,
            new_parent,
            parent_open_children,
            change,
        };
        self.evaluate(payload)
    }

    fn load_lanes(&self, extra_dirs: &[&Path]) -> Result<Vec<TaskFacts>> {
        if self.sessions.is_empty() {
            return Ok(Vec::new());
        }
        let wanted: HashSet<&str> = self
            .sessions
            .iter()
            .flat_map(|s| std::iter::once(s.id.as_str()).chain(s.slug.as_deref()))
            .collect();
        let mut dirs: BTreeSet<PathBuf> = extra_dirs
            .iter()
            .map(|dir| dir.to_path_buf())
            .chain(
                self.cwd
                    .as_deref()
                    .into_iter()
                    .flat_map(tasks::cached_lookup_dirs_for_cwd),
            )
            .chain(
                tasks::configured_project_lanes()?
                    .into_iter()
                    .map(|(dir, _)| dir),
            )
            .collect();
        if let Ok(global) = tasks::global_cache_dir() {
            dirs.insert(global);
        }
        let active = tasks::TaskFilter {
            include_terminal: false,
            bodies: false,
            ..tasks::TaskFilter::everything()
        };
        let mut lanes = Vec::new();
        let mut seen = HashSet::new();
        for lane_dir in dirs {
            for lane in tasks::scan_dir_indexed(&lane_dir, None, &active)? {
                if lane.slot_rule().is_some()
                    && (lane
                        .claimed_by
                        .as_deref()
                        .is_some_and(|id| wanted.contains(id))
                        || lane
                            .assignees
                            .iter()
                            .any(|who| wanted.contains(who.as_str()))
                        || lane
                            .slot_rule()
                            .and_then(|rule| rule.get("lead"))
                            .and_then(|lead| lead.as_str())
                            .map(str::trim)
                            .is_some_and(|lead| wanted.contains(lead)))
                    && seen.insert(lane.id.clone())
                {
                    lanes.push(TaskFacts::from(&lane));
                }
            }
        }
        Ok(lanes)
    }

    fn evaluate(&self, payload: impl Serialize) -> Result<()> {
        let event =
            super::HookEnvelope::new(self.event, session::now_ms(), self.session.clone(), payload)?;
        let hooks: Vec<_> = self.hooks.iter().collect();
        let home;
        let base = match self.cwd.as_deref() {
            Some(cwd) => cwd,
            None => {
                home = crate::paths::login_home_dir()?;
                home.as_path()
            }
        };
        let verdict = super::runner::run_decision_hooks(&hooks, &event, base);
        match verdict.action {
            tm_policy::Action::Block => bail!(
                "{}",
                verdict
                    .reason
                    .as_deref()
                    .unwrap_or("task change blocked by a hook")
            ),
            tm_policy::Action::Warn => {
                if let Some(reason) = verdict.reason {
                    eprintln!("Team Machine: {reason}");
                }
            }
            _ => {}
        }
        Ok(())
    }
}

pub(crate) fn sample(event: HookEvent) -> Value {
    json!({
        "actor": { "kind": "local_cli", "id": "cli:example", "grants": [] },
        "sessions": [],
        "lanes": [],
        "targets": [[{
            "id": "t-example", "title": "Example lane", "labels": [],
            "status": "open", "claimed_by": null, "assignees": [],
            "parent_id": null, "has_slots": true,
            "slot_lead": null
        }]],
        "new_parent": null,
        "parent_open_children": null,
        "change": if event == HookEvent::TaskSlotsBefore {
            json!({ "limit": 0, "remove": false })
        } else {
            json!({ "patch": { "status": "done" }, "claim": null, "release": false })
        },
    })
}
