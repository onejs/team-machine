//! `tm session respawn <session> --resume --cwd <tree>`: continue an idle detached
//! session's own native thread from another, already prepared, managed
//! worktree on the same machine.
//!
//! Relocation reuses native-resume respawn, so the Team Machine id, native id,
//! slug, parent, children, account, runner options and group carry over exactly
//! as they do for any resume. All this module adds is the preflight that runs
//! before anything stops: the target must be an active managed tree of the same
//! repository, the session must have nothing in flight, and the thread must
//! be present to carry. It copies no repository and creates no tree, and the
//! source tree stays on disk for its ordinary lifetime rules.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::commands::respawn::RespawnDaemonRequest;
use crate::session::SessionRecord;

/// A path with repeated separators, trailing separators and `.` folded away,
/// without touching the filesystem: the recorded source may be on an
/// unavailable volume, so equivalent spellings of it have to compare equal by
/// text alone. `..` is kept, since folding it across a symlink names a
/// different directory; such a path never matches a ledger path.
fn lexical_path(path: &Path) -> std::path::PathBuf {
    path.components()
        .filter(|component| *component != std::path::Component::CurDir)
        .collect()
}

/// The canonical target tree for a relocating request, or `None` when the
/// request keeps the session where it is. Fails, without side effects, when
/// the session cannot move or the target cannot receive it.
pub(crate) fn preflight(
    record: &SessionRecord,
    request: &RespawnDaemonRequest,
) -> Result<Option<PathBuf>> {
    if request.stop_first && request.cwd.is_none() {
        bail!("--stop-first stops the session for a relocation; add --cwd");
    }
    let Some(requested) = request.cwd.as_deref() else {
        return Ok(None);
    };
    let id = &record.id;
    if !request.resume {
        bail!("--cwd continues the session's native thread; add --resume");
    }
    // the session keeps its recorded runner, account and options: a relocation
    // changes where it works and nothing else.
    if request.agent.is_some()
        || request.runner.is_some()
        || request.group.is_some()
        || request.effort_level.is_some()
        || request.account.is_some()
        || request.account_strategy.is_some()
        || !request.account_pool.is_empty()
        || request.execution_target.is_some()
        || !request.options.is_empty()
        || request.handoff.is_some()
        || request.prompt_override.is_some()
        || request.idle
        || request.reroute
    {
        bail!(
            "--cwd relocates the session as it is; it takes no agent, runner, account, effort or handoff"
        );
    }
    if record.lifecycle_managed {
        bail!(
            "session `{id}` is a managed agent; it always relaunches from its configured workspace"
        );
    }
    if !record.headless {
        bail!("session `{id}` is attached to a terminal; only detached sessions relocate");
    }
    if record
        .harness_session_id
        .as_deref()
        .is_none_or(str::is_empty)
        || crate::session_move::native_home_key(record.harness).is_none()
    {
        bail!(
            "session `{id}` has no native {} thread to continue elsewhere",
            record.harness.as_str()
        );
    }
    if crate::session::is_record_live(record) {
        // an idle record is not a stable gate: mail, a send, or a wake can
        // start the next turn in the milliseconds between observing idle and
        // reaching the daemon (s181520 lost a 231ms window to a disk-status
        // send). --stop-first skips the race by stopping the session first,
        // through the same teardown a plain resume uses.
        if record.state != crate::state::State::Idle && !request.stop_first {
            bail!(
                "session `{id}` is {}; relocate it once it is idle, or pass --stop-first to stop it and relocate now",
                record.state.as_str()
            );
        }
    } else if crate::process_env::session_has_live_process(id) {
        bail!(
            "session `{id}` has a live process but no reachable control socket; stop it deliberately first"
        );
    }

    let target = Path::new(requested);
    if !target.is_absolute() {
        bail!("--cwd must be an absolute path to a managed worktree");
    }
    let target = std::fs::canonicalize(target)
        .with_context(|| format!("target workspace {requested} does not exist"))?;
    crate::worktree_lifecycle::active_managed_root(&target)?;
    // the same repository. the target repository's own managed ledger is read
    // first, as plain records: a source it lists by its recorded path is proven
    // to belong to this repository, and that path is then never touched (it may
    // be on an unavailable volume, and even a failed canonicalize reaches it).
    // only a source the ledger does not list is read from disk, and compared by
    // root commit.
    let machine = crate::machine::this_machine_id();
    let project = crate::projects::ProjectRecord::derive(&target, machine.as_deref());
    let project_id = project.project_id.clone();
    let service = machine
        .as_deref()
        .filter(|_| project.git_root.is_some())
        .and_then(|machine| {
            crate::git_operations::GitOperations::open(project, machine, "session-relocate").ok()
        })
        .with_context(|| format!("{} has no readable repository", target.display()))?;
    let recorded = service.list_managed()?.into_iter().any(|managed| {
        lexical_path(Path::new(&managed.canonical_path)) == lexical_path(Path::new(&record.cwd))
            && machine.as_deref() == Some(managed.machine_id.as_str())
    });
    if recorded {
        if lexical_path(Path::new(&record.cwd)) == target {
            bail!("session `{id}` already runs in {}", target.display());
        }
    } else if !Path::new(&record.cwd).exists()
        && record.project_id.as_deref() == Some(project_id.as_str())
    {
        // the workspace is gone (an unplugged volume). the recorded project id
        // keys on the repository's root commit, so a matching id proves the
        // same repository without reading the old path.
    } else {
        let source = std::fs::canonicalize(&record.cwd).with_context(|| {
            format!(
                "session `{id}` workspace {} is not readable and is not a managed worktree of {}'s repository",
                record.cwd,
                target.display()
            )
        })?;
        if target == source {
            bail!("session `{id}` already runs in {}", target.display());
        }
        // the target is a tree root, so a source inside a repository has to be
        // one too or its position inside the repository would be lost. a
        // workspace outside any repository (a scratch folder) has no such
        // position, so it moves into any managed tree.
        if crate::git::toplevel(&source).is_some() {
            let identity = |path: &Path| {
                crate::git::toplevel(path)
                    .filter(|top| std::fs::canonicalize(top).is_ok_and(|top| top == path))
                    .and_then(|top| crate::git::root_commit(&top))
            };
            let source_root = identity(&source).with_context(|| {
                format!(
                    "session `{id}` workspace {} is not a repository root",
                    source.display()
                )
            })?;
            let target_root = identity(&target).with_context(|| {
                format!("{} has no readable repository history", target.display())
            })?;
            if source_root != target_root {
                bail!(
                    "{} is a different repository from the session's {}",
                    target.display(),
                    source.display()
                );
            }
        }
    }
    // the thread must be readable now, before the stop, not discovered missing
    // by the resume after it.
    crate::session_move::native_files(record)?;
    Ok(Some(target))
}
