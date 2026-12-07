use std::path::{Path, PathBuf};

use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tm_policy::hooks::HookEvent;
use utoipa::ToSchema;

use crate::authorization::{Action, Actor, ActorKind, Resource};
use crate::git_operations::ManagedLifecycle;
use crate::session::{self, SessionRecord};
use crate::worktree_lifecycle::{self, RelaunchWorktree};

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResumeDirective {
    cwd: Option<PathBuf>,
    fallback_to_primary: Option<bool>,
    recreate_worktree: Option<bool>,
    note: Option<String>,
    allow_finished: Option<bool>,
    allow_superseded: Option<bool>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ResumeState {
    actor: ResumeActor,
    session: ResumeSession,
    worktree: ResumeWorktree,
    repo: ResumeRepo,
}

#[derive(Serialize, ToSchema)]
struct ResumeActor {
    kind: ActorKind,
    is_human: bool,
}

#[derive(Serialize, ToSchema)]
struct ResumeSession {
    id: String,
    slug: Option<String>,
    harness: String,
    harness_session_id: Option<String>,
    cwd: String,
    finished_at_ms: Option<u64>,
    superseded_by: Option<String>,
    machine_id: Option<String>,
}

#[derive(Serialize, ToSchema)]
struct ResumeWorktree {
    exists: bool,
    managed_lifecycle: Option<ManagedLifecycle>,
    path: String,
}

#[derive(Serialize, ToSchema)]
struct ResumeRepo {
    primary_checkout: Option<String>,
    default_branch: Option<String>,
}

pub(crate) struct ResumeDecision {
    directive: ResumeDirective,
    primary: Option<PathBuf>,
}

fn primary_checkout(record: &SessionRecord) -> Option<PathBuf> {
    let context = session::config_resolution_cwd(record);
    let primary = [session::relaunch_cwd(record), context]
        .into_iter()
        .filter(|path| path.is_dir())
        .find_map(crate::git::primary_worktree)
        .filter(|path| path.is_dir());
    primary.or_else(|| {
        let project_id = record.project_id.as_deref()?;
        crate::projects::configured_projects(record.machine_id.as_deref())
            .into_iter()
            .find(|project| project.project_id == project_id)
            .and_then(|project| project.git_root)
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
    })
}

fn default_branch(primary: &Path) -> Option<String> {
    let symbolic_ref = |name| {
        let output =
            crate::git::git_output(primary, &["symbolic-ref", "--quiet", "--short", name]).ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    symbolic_ref("refs/remotes/origin/HEAD")
        .map(|name| name.strip_prefix("origin/").unwrap_or(&name).to_owned())
        .or_else(|| symbolic_ref("HEAD"))
}

impl ResumeDecision {
    pub(crate) fn evaluate(record: &SessionRecord, actor: &Actor) -> Result<Self> {
        let path = session::relaunch_cwd(record);
        let primary = primary_checkout(record);
        let context = primary
            .as_deref()
            .unwrap_or_else(|| session::config_resolution_cwd(record));
        let snapshot = crate::config_engine::runtime_snapshot(context)?;
        let event = HookEvent::SessionResumeBefore;
        let hooks =
            super::runner::decision_hooks(snapshot.hooks.iter().map(|hook| &hook.value), event);
        let mut directive = ResumeDirective::default();
        if !hooks.is_empty() {
            let superseded_by = crate::commands::respawn::resume_successor_of(record)?;
            let actor_kind = actor.launch_kind();
            let is_human = actor_kind.is_human()
                || actor_kind == actor.kind
                    && crate::authorization::authorize(
                        actor,
                        Action::PolicyWrite,
                        &Resource::Network,
                        session::now_ms(),
                    )
                    .allowed;
            let payload = ResumeState {
                actor: ResumeActor {
                    kind: actor_kind,
                    is_human,
                },
                session: ResumeSession {
                    id: record.id.clone(),
                    slug: record.slug.clone(),
                    harness: record.harness.as_str().to_owned(),
                    harness_session_id: record.harness_session_id.clone(),
                    cwd: record.cwd.clone(),
                    finished_at_ms: record.finished_at_ms,
                    superseded_by,
                    machine_id: record.machine_id.clone(),
                },
                worktree: ResumeWorktree {
                    exists: path.is_dir(),
                    managed_lifecycle: worktree_lifecycle::relaunch_lifecycle(path, context)?,
                    path: record.cwd.clone(),
                },
                repo: ResumeRepo {
                    primary_checkout: primary
                        .as_ref()
                        .map(|path| path.to_string_lossy().into_owned()),
                    default_branch: primary.as_deref().and_then(default_branch),
                },
            };
            let base = context
                .ancestors()
                .find(|path| path.is_dir())
                .map(Path::to_path_buf)
                .map_or_else(crate::paths::login_home_dir, Ok)?;
            let source = super::events::HookSession::from(record);
            let envelope =
                super::HookEnvelope::new(event, session::now_ms(), Some(source), &payload)?;
            let (verdict, resume) = super::runner::collect_decisions(&hooks, &envelope, &base);
            match verdict.action {
                tm_policy::Action::Block => bail!(
                    "{}",
                    verdict
                        .reason
                        .as_deref()
                        .unwrap_or("session resume blocked by a hook")
                ),
                tm_policy::Action::Warn => {
                    if let Some(reason) = verdict.reason {
                        eprintln!("Team Machine: {reason}");
                    }
                }
                _ => {}
            }
            directive = resume.unwrap_or_default();
            ensure!(
                directive.allow_finished != Some(false) || payload.session.finished_at_ms.is_none(),
                "session {} is finished and the resume hook disallows it",
                record.id
            );
            ensure!(
                directive.allow_superseded != Some(false)
                    || payload.session.superseded_by.is_none(),
                "session {} has a successor and the resume hook disallows it",
                record.id
            );
        }
        Ok(Self { directive, primary })
    }

    pub(crate) fn workspace(
        &self,
        record: &SessionRecord,
        explicit: Option<&Path>,
    ) -> Result<RelaunchWorktree> {
        let recorded = session::relaunch_cwd(record);
        let context = self
            .primary
            .as_deref()
            .unwrap_or_else(|| session::config_resolution_cwd(record));
        let selected = self
            .directive
            .cwd
            .as_deref()
            .or(explicit)
            .unwrap_or(recorded);
        let validate = |path: &Path| -> Result<PathBuf> {
            ensure!(path.is_absolute(), "resume cwd must be an absolute path");
            let path = crate::commands::spawn::validate_spawn_cwd(Some(path))?;
            let _fence = worktree_lifecycle::hold_relaunch_worktree(&path, context)?;
            Ok(path)
        };
        let mut recovered = match validate(selected) {
            Ok(cwd) => RelaunchWorktree { cwd, note: None },
            Err(original) => {
                let failure =
                    if selected == recorded && self.directive.recreate_worktree == Some(true) {
                        match worktree_lifecycle::try_recover_resume_worktree(record, context) {
                            Ok(worktree) => return Ok(self.with_note(worktree)),
                            Err(error) => error,
                        }
                    } else {
                        original
                    };
                let primary = self.primary.as_deref().filter(|path| *path != selected);
                let fallback = self
                    .directive
                    .fallback_to_primary
                    .unwrap_or(explicit.is_none());
                if !fallback {
                    return Err(failure);
                }
                let Some(primary) = primary else {
                    return Err(failure);
                };
                let cwd = validate(primary)?;
                let note = format!(
                    "{} Your previous workspace {} was removed or is unavailable. This session now continues in the primary checkout at {}.",
                    worktree_lifecycle::RECOVERY_NOTE_MARKER,
                    recorded.display(),
                    cwd.display()
                );
                RelaunchWorktree {
                    cwd,
                    note: Some(note),
                }
            }
        };
        if recovered.note.is_none() && recovered.cwd != recorded && explicit.is_none() {
            recovered.note = Some(format!(
                "{} This session now continues in {}.",
                worktree_lifecycle::RECOVERY_NOTE_MARKER,
                recovered.cwd.display()
            ));
        }
        Ok(self.with_note(recovered))
    }

    fn with_note(&self, mut worktree: RelaunchWorktree) -> RelaunchWorktree {
        if let Some(note) = self
            .directive
            .note
            .as_deref()
            .filter(|note| !note.trim().is_empty())
        {
            worktree.note = Some(match worktree.note {
                Some(existing) => format!("{existing}\n\n{note}"),
                None => format!("{} {note}", worktree_lifecycle::RECOVERY_NOTE_MARKER),
            });
        }
        worktree
    }
}

pub(crate) fn sample(cwd: &str) -> Result<Value> {
    let path = Path::new(cwd).join("old-worktree");
    Ok(serde_json::to_value(ResumeState {
        actor: ResumeActor {
            kind: ActorKind::LocalCli,
            is_human: true,
        },
        session: ResumeSession {
            id: "ab-example".into(),
            slug: Some("example".into()),
            harness: "claude".into(),
            harness_session_id: Some("native-example".into()),
            cwd: path.to_string_lossy().into_owned(),
            finished_at_ms: Some(1),
            superseded_by: None,
            machine_id: Some("mc-example".into()),
        },
        worktree: ResumeWorktree {
            exists: false,
            managed_lifecycle: Some(ManagedLifecycle::Archived),
            path: path.to_string_lossy().into_owned(),
        },
        repo: ResumeRepo {
            primary_checkout: Some(cwd.into()),
            default_branch: Some("main".into()),
        },
    })?)
}
