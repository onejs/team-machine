//! `tm setup-git`: git hooks plus hidden note/task ref sync.
//!
//! session and model trailers ride the commit message (`prepare-commit-msg`); a hidden note in
//! `refs/notes/team-machine` (`post-commit`) travels via the task lane's explicit fetch, union-merge
//! and lease-push. ordinary `git fetch`/`push` never touch notes or task refs, so a branch sync
//! cannot drop an unpushed note or race a post-commit write. hooks read `TM_SESSION`, which
//! wrapped sessions inject; a bare-shell commit carries nothing and is left untouched.

use crate::git::command as git_command;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::cli::SetupGitRequest;
use crate::session_id::FileLock;
use crate::tasks::{LEGACY_NOTES_REF, NOTES_REF};

mod post_commit;
pub(crate) use post_commit::reconcile as reconcile_post_commit;

const MARKER: &str = "# >>> tm setup-git (";
const BAK_SUFFIX: &str = ".team-machine.bak";

struct HookSpec {
    name: &'static str,
    summary: &'static str,
    body: &'static str,
}

const HOOKS: &[HookSpec] = &[
    HookSpec {
        name: "pre-commit",
        summary: "refuses a commit that stages unformatted Rust (CI runs `cargo fmt --check`)",
        body: PRE_COMMIT,
    },
    HookSpec {
        name: "prepare-commit-msg",
        summary: "writes the visible `Team-Machine-Session:` and `Team-Machine-Model:` trailers",
        body: PREPARE_COMMIT_MSG,
    },
    HookSpec {
        name: "post-commit",
        summary: "writes the hidden note in refs/notes/team-machine",
        body: POST_COMMIT,
    },
];

const PREPARE_COMMIT_MSG: &str = r#"#!/bin/sh
# >>> tm setup-git (prepare-commit-msg) >>>
# managed by `tm setup-git`; remove with `tm setup-git --uninstall`.
# a conflict-resolved cherry-pick or revert also reports source=merge.
if [ -n "${TM_SESSION:-${TM_WAIT_SESSION:-}}" ] && {
  [ "${2:-}" != merge ] \
    || git rev-parse -q --verify CHERRY_PICK_HEAD >/dev/null 2>&1 \
    || git rev-parse -q --verify REVERT_HEAD >/dev/null 2>&1
}; then
  __tm_owner=$(tm _commit-owner --with-model 2>/dev/null) \
    || __tm_owner=$(tm _commit-owner 2>/dev/null) || __tm_owner=
  {
    IFS= read -r __tm_session
    IFS= read -r __tm_model
  } <<EOF
$__tm_owner
EOF
  __tm_session=${__tm_session:-${TM_SESSION:-${TM_WAIT_SESSION:-}}}
  if [ -n "$__tm_session" ]; then
    git interpret-trailers --in-place --where after --if-exists addIfDifferentNeighbor \
      --trailer "Team-Machine-Session: ${__tm_session}" \
      --where end --if-exists replace \
      ${__tm_model:+--trailer} ${__tm_model:+"Team-Machine-Model: ${__tm_model}"} \
      "$1" 2>/dev/null || true
  fi
fi
# <<< tm setup-git (prepare-commit-msg) <<<
__tm_prior=$(git config --get team-machine.priorhookspath 2>/dev/null)
__tm_name=$(basename "$0")
# never chain into ourselves: a prior dir naming this hooks dir (directly or
# through a symlink) would exec this same file forever. `-ef` compares
# device+inode so spellings and symlinks cannot dodge it. A prior hook that
# carries our own marker is another managed hook, never a genuine foreign
# one, so chaining there is skipped the same way.
if [ -n "$__tm_prior" ] && [ -x "$__tm_prior/$__tm_name" ] \
  && ! [ "$__tm_prior/$__tm_name" -ef "$0" ] \
  && ! grep -Fqx '# >>> tm setup-git ('"$__tm_name"') >>>' "$__tm_prior/$__tm_name" 2>/dev/null; then
  exec "$__tm_prior/$__tm_name" "$@"
fi
if [ -x "$0.team-machine.bak" ]; then exec "$0.team-machine.bak" "$@"; fi
"#;

const PRE_COMMIT: &str = r#"#!/bin/sh
# >>> tm setup-git (pre-commit) >>>
# a Cargo repo's CI fails on unformatted Rust, so refuse it at commit time.
# only the staged contents of .rs files are checked, and only when rustfmt is installed.
# managed by `tm setup-git`; a deliberate bypass is `git commit --no-verify`.
if [ -f Cargo.toml ] && command -v rustfmt >/dev/null 2>&1; then
  __tm_edition=$(sed -n 's/^edition *= *"\([0-9]*\)".*/\1/p' Cargo.toml | head -n 1)
  __tm_bad=
  __tm_blob=$(mktemp)
  for __tm_f in $(git diff --cached --name-only --diff-filter=ACMR -- '*.rs'); do
    git show ":$__tm_f" >"$__tm_blob" 2>/dev/null || continue
    # rustfmt --check exits 0 on stdin, so compare its output with the index blob
    rustfmt --edition "${__tm_edition:-2024}" <"$__tm_blob" 2>/dev/null | cmp -s - "$__tm_blob" \
      || __tm_bad="$__tm_bad $__tm_f"
  done
  rm -f "$__tm_blob"
  if [ -n "$__tm_bad" ]; then
    printf >&2 'pre-commit: unformatted Rust, run `rustfmt --edition %s` on:%s\n' \
      "${__tm_edition:-2024}" "$__tm_bad"
    exit 1
  fi
fi
# <<< tm setup-git (pre-commit) <<<
__tm_prior=$(git config --get team-machine.priorhookspath 2>/dev/null)
__tm_name=$(basename "$0")
# same self/managed recursion guard as prepare-commit-msg above.
if [ -n "$__tm_prior" ] && [ -x "$__tm_prior/$__tm_name" ] \
  && ! [ "$__tm_prior/$__tm_name" -ef "$0" ] \
  && ! grep -Fqx '# >>> tm setup-git ('"$__tm_name"') >>>' "$__tm_prior/$__tm_name" 2>/dev/null; then
  exec "$__tm_prior/$__tm_name" "$@"
fi
if [ -x "$0.team-machine.bak" ]; then exec "$0.team-machine.bak" "$@"; fi
"#;

const POST_COMMIT: &str = r#"#!/bin/sh
# >>> tm setup-git (post-commit) >>>
# reconcile the committed paths in one process; the helper reads NUL-delimited
# git records and only repairs an index entry still equal to its parent blob.
tm _clear-dirty-owner --post-commit 2>/dev/null || true

# Record the team-machine session that made this commit as a hidden note in
# refs/notes/team-machine. The note travels with the repo via the task lane's
# explicit tracking fetch, union-merge and lease-push; ordinary fetch never
# touches it. Managed by `tm setup-git`. Retry briefly: the lane's merge holds
# the notes lock for milliseconds and a dropped note is still a lost annotation
# even though the trailer above preserves attribution.
# a missing notes tree in a partial clone can scan the entire promisor pack.
# a headless `tm exec` shell resolves to its durable parent; a binary without
# the helper leaves it empty and the environment session applies.
__tm_session=$(tm _commit-owner 2>/dev/null) || __tm_session=
__tm_session=${__tm_session:-${TM_SESSION:-${TM_WAIT_SESSION:-}}}
if [ -n "$__tm_session" ]; then
  sha=$(git rev-parse HEAD 2>/dev/null) || sha=
  if [ -n "$sha" ]; then
    for __tm_i in 1 2 3 4 5 6 7 8 9 10; do
      if GIT_NO_LAZY_FETCH=1 git notes --ref=team-machine add -f \
           -m "Team-Machine-Session: ${__tm_session}" "$sha" 2>/dev/null; then
        break
      fi
      sleep 0.1
    done || true
  fi
fi
# <<< tm setup-git (post-commit) <<<
__tm_prior=$(git config --get team-machine.priorhookspath 2>/dev/null)
__tm_name=$(basename "$0")
# same self/managed recursion guard as prepare-commit-msg above.
if [ -n "$__tm_prior" ] && [ -x "$__tm_prior/$__tm_name" ] \
  && ! [ "$__tm_prior/$__tm_name" -ef "$0" ] \
  && ! grep -Fqx '# >>> tm setup-git ('"$__tm_name"') >>>' "$__tm_prior/$__tm_name" 2>/dev/null; then
  exec "$__tm_prior/$__tm_name" "$@"
fi
if [ -x "$0.team-machine.bak" ]; then exec "$0.team-machine.bak" "$@"; fi
"#;

pub(crate) fn print_commit_owner(with_model: bool) {
    use crate::session::{current_backend_model, exec_reply_target, load_record_readonly};

    let Some(session) = crate::authorization::current_session().or_else(|| {
        std::env::var("TM_WAIT_SESSION")
            .ok()
            .filter(|session| !session.is_empty())
    }) else {
        return;
    };
    let record = load_record_readonly(&session).ok();
    let parent = record.as_ref().and_then(exec_reply_target);
    let owner = parent.unwrap_or(&session).to_string();
    println!("{owner}");
    if !with_model {
        return;
    }
    let record = match parent {
        Some(parent) => load_record_readonly(parent).ok(),
        None => record,
    };
    let model = record.and_then(current_backend_model).or_else(|| {
        let carried = std::env::var("TM_COMMIT_OWNER").ok()?;
        let (session, model) = carried.split_once('\n')?;
        (session == owner).then(|| model.to_string())
    });
    if let Some(model) = model
        && crate::session::is_resolved_runtime_model(Some(&model))
        && !model.chars().any(char::is_control)
    {
        println!("{model}");
    }
}

pub fn run(request: SetupGitRequest) -> Result<i32> {
    let repo = resolve_repo(request.repo.as_deref())?;
    let hooks_dir = hooks_dir(&repo)?;
    let _lock = (request.yes && !request.dry_run)
        .then(|| lock_hooks(&hooks_dir))
        .transpose()?;
    let remote = request
        .remote
        .clone()
        .or_else(|| git_stdout(&repo, &["config", "--get", "team-machine.tasksRemote"]))
        .unwrap_or_else(|| "origin".into());

    if request.uninstall {
        return run_uninstall(&repo, &remote, &hooks_dir, &request);
    }

    let plan = Plan::build(&repo, &remote, &hooks_dir)?;
    plan.render();

    if plan.is_noop() {
        println!("\nalready installed and up to date — nothing to do.");
        return Ok(0);
    }

    if let Some(foreign) = plan.foreign_hook()
        && !request.force
    {
        bail!(
            "a non-team-machine `{foreign}` hook already exists; not overwriting it.\n\
             re-run with --force to back it up to `{foreign}{BAK_SUFFIX}` and chain it \
             (our hook runs first, then yours)."
        );
    }

    if request.dry_run {
        println!("\ndry run: no changes made.");
        return Ok(0);
    }

    if !request.yes {
        if !io::stdin().is_terminal() {
            bail!("setup-git needs --yes when stdin is not interactive");
        }
        if !confirm("Apply this setup?", true)? {
            bail!("setup cancelled");
        }
        return run(SetupGitRequest {
            yes: true,
            ..request
        });
    }

    plan.apply()?;
    println!("\ninstalled. commits made inside a Team Machine session are now tied to it.");
    println!("verify any commit with: tm git why commit <sha>");
    Ok(0)
}

/// bring a configured repo to the shipped hooks: rewrite drifted managed hooks and add new ones. foreign hooks, git config, refspecs and maintenance stay `tm setup git`'s decision; unconfigured repos change nothing.
pub fn refresh_managed_hooks(cwd: &Path) -> Result<()> {
    let Some(repo) = crate::git::toplevel(cwd) else {
        return Ok(());
    };
    let hooks_dir = hooks_dir(&repo)?;
    let pending = || {
        let states: Vec<_> = HOOKS
            .iter()
            .map(|spec| (spec, hook_state(&hooks_dir.join(spec.name), spec.body)))
            .collect();
        let configured = states
            .iter()
            .any(|(_, state)| matches!(state, HookState::UpToDate | HookState::Update));
        states.into_iter().filter_map(move |(spec, state)| {
            (state == HookState::Update || (configured && state == HookState::Install))
                .then_some(spec)
        })
    };
    if pending().next().is_none() {
        return Ok(());
    }
    let _lock = lock_hooks(&hooks_dir)?;
    for spec in pending() {
        write_hook(&hooks_dir.join(spec.name), spec.body)?;
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum HookState {
    Install,
    UpToDate,
    Update,
    Foreign,
}

struct HookPlan {
    spec: &'static HookSpec,
    path: PathBuf,
    state: HookState,
    /// the chained backup still holds an older Team Machine hook, which would run after the batched heal.
    retired_bak: bool,
}

struct Plan {
    repo: PathBuf,
    remote: String,
    hooks_dir: PathBuf,
    hooks: Vec<HookPlan>,
    /// a `core.hooksPath` elsewhere shadows our hooks dir; set a repo-local override.
    shadowed: bool,
    /// the shadowing dir our hooks chain to; never a managed dir, or the hook execs itself forever.
    prior_hooks_path: Option<PathBuf>,
    /// the recorded prior path is a managed hooks dir; drop it so hooks stop delegating to themselves.
    drop_managed_prior: bool,
    /// the raw `--local` `core.hooksPath` if the shadowing value was repo-local, so `--uninstall` restores it instead of exposing a global value.
    prior_hooks_path_local: Option<String>,
    /// add `notes.rewriteRef` so git copies the note across amend/rebase.
    add_notes_rewriteref: bool,
    /// a leftover local `notes.rewriteRef = refs/notes/agentbus` whose ref is gone makes git warn on every amend; only that exact value is unset.
    drop_legacy_notes_rewriteref: bool,
    /// `git maintenance register`: turns off per-command auto maintenance, which on git 2.54 drops `objects/maintenance.lock` when it forks and stacked repacks on every commit. scheduled runs keep the lock.
    register_maintenance: bool,
    scheduler_missing: bool,
    script_backed: bool,
    /// auto maintenance is already off, so a missing schedule means nothing maintains the repo; setup never turns it back on.
    auto_maintenance_off: bool,
    /// launchd cannot read removable volumes, so a repo there fails every scheduled run; keep it out of the maintenance list.
    unregister_unreachable_maintenance: bool,
    /// the repo is not yet in the scheduled script's maintenance list (`team-machine.maintenanceRepo`).
    list_script_maintenance: bool,
    /// bound the refs scheduled maintenance leaves: the incremental strategy's hourly prefetch copies every remote branch into `refs/prefetch/*`, and a weekly `pack-refs --prune` over 27k loose refs saturated the disk. our fetches ask for one ref, so prefetch buys nothing.
    bound_maintenance_refs: bool,
    set_fetch_negotiation: bool,
    /// git status reads every directory for untracked files unless the index caches their listing.
    set_untracked_cache: bool,
    has_remote: bool,
    /// drop an older direct notes fetch mapping (including the pre-rename agentbus one, which fails every fetch) so the lane owns notes through tracking; branch and foreign refspecs stay.
    drop_fetch_notes: bool,
    drop_fetch_tasks: bool,
    set_tasks_remote: bool,
    /// drop an older direct notes push mapping (the lane pushes with a lease) and restore `push.default` when only the `HEAD` setup added remains.
    drop_push_notes: bool,
}

impl Plan {
    fn build(repo: &Path, remote: &str, hooks_dir: &Path) -> Result<Self> {
        Self::build_with_schedulers(
            repo,
            remote,
            hooks_dir,
            maintenance_schedule_loaded(),
            script_schedule_configured(),
        )
    }

    fn build_with_schedulers(
        repo: &Path,
        remote: &str,
        hooks_dir: &Path,
        schedule_loaded: bool,
        script_configured: bool,
    ) -> Result<Self> {
        let hooks = HOOKS
            .iter()
            .map(|spec| {
                let path = hooks_dir.join(spec.name);
                // a foreign hook's apply renames over the backup, so the new backup must not be cleaned.
                let state = hook_state(&path, spec.body);
                HookPlan {
                    spec,
                    retired_bak: state != HookState::Foreign
                        && holds_retired_hook(repo, &path, spec.name),
                    state,
                    path,
                }
            })
            .collect();

        let shadowing = git_stdout(repo, &["config", "--get", "core.hooksPath"])
            .map(|raw| resolve_hookspath(repo, &raw))
            .filter(|dir| !same_dir(dir, hooks_dir));
        let shadowed = shadowing.is_some();
        let prior_hooks_path = shadowing.filter(|dir| !is_managed_hooks_dir(dir));
        let prior_hooks_path_local = prior_hooks_path
            .as_ref()
            .and_then(|_| git_stdout(repo, &["config", "--local", "--get", "core.hooksPath"]));
        let drop_managed_prior = prior_hooks_path.is_none()
            && git_stdout(repo, &["config", "--get", "team-machine.priorHooksPath"]).is_some_and(
                |raw| {
                    let dir = resolve_hookspath(repo, &raw);
                    same_dir(&dir, hooks_dir) || is_managed_hooks_dir(&dir)
                },
            );

        let has_remote = git_stdout(repo, &["remote", "get-url", remote]).is_some();
        let (mut drop_fetch_notes, mut drop_fetch_tasks, mut drop_push_notes) =
            (false, false, false);
        if has_remote {
            let fetch_vals = git_lines(
                repo,
                &["config", "--get-all", &format!("remote.{remote}.fetch")],
            );
            let push_vals = git_lines(
                repo,
                &["config", "--get-all", &format!("remote.{remote}.push")],
            );
            drop_fetch_notes = fetch_vals
                .iter()
                .any(|v| crate::tasks::is_notes_fetch_refspec(v));
            drop_fetch_tasks = fetch_vals
                .iter()
                .any(|v| crate::tasks::is_task_fetch_refspec(v));
            drop_push_notes = push_vals
                .iter()
                .any(|v| crate::tasks::is_notes_push_refspec(v));
        }

        // let git carry the note across amend/rebase instead of orphaning it on the old sha.
        let add_notes_rewriteref = !git_lines(repo, &["config", "--get-all", "notes.rewriteRef"])
            .iter()
            .any(|v| v.contains(NOTES_REF));
        let drop_legacy_notes_rewriteref = git_lines(
            repo,
            &["config", "--local", "--get-all", "notes.rewriteRef"],
        )
        .iter()
        .any(|v| v == LEGACY_NOTES_REF)
            // `--verify --quiet` exits 1 only for a missing ref; a git error exits 128 and keeps the value.
            && git_output(
                repo,
                &["rev-parse", "--verify", "--quiet", LEGACY_NOTES_REF],
            )
            .is_ok_and(|out| out.status.code() == Some(1));
        let register_maintenance =
            git_stdout(repo, &["config", "--local", "--get", "maintenance.auto"]).as_deref()
                != Some("false");
        let unreachable_by_launchd = repo.starts_with("/Volumes");
        // a linked worktree shares its main checkout's object store, already registered; a second entry goes stale on removal.
        let linked_worktree =
            git_stdout(repo, &["rev-parse", "--path-format=absolute", "--git-dir"])
                != git_stdout(
                    repo,
                    &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                );
        let unregister_unreachable_maintenance = (unreachable_by_launchd || linked_worktree)
            && git_lines(
                repo,
                &["config", "--global", "--get-all", "maintenance.repo"],
            )
            .iter()
            .any(|listed| Path::new(listed) == repo);
        let list_script_maintenance = unreachable_by_launchd
            && !linked_worktree
            && !git_lines(
                repo,
                &[
                    "config",
                    "--global",
                    "--get-all",
                    SCRIPT_MAINTENANCE_REPO_KEY,
                ],
            )
            .iter()
            .any(|listed| Path::new(listed) == repo);
        let in_scheduled_set = !unreachable_by_launchd;
        let scheduler_available = schedule_loaded || script_configured;
        let scheduler_missing = in_scheduled_set && !scheduler_available;
        let auto_maintenance_off =
            git_stdout(repo, &["config", "--get", "maintenance.auto"]).as_deref() == Some("false")
                || git_stdout(repo, &["config", "--get", "gc.auto"]).as_deref() == Some("0");
        let register_maintenance =
            register_maintenance && in_scheduled_set && scheduler_available && !linked_worktree;
        let script_backed = register_maintenance && !schedule_loaded;
        let bound_maintenance_refs = git_stdout(
            repo,
            &["config", "--local", "--get", "maintenance.prefetch.enabled"],
        )
        .as_deref()
            != Some("false")
            || git_stdout(
                repo,
                &[
                    "config",
                    "--local",
                    "--get",
                    "maintenance.pack-refs.schedule",
                ],
            )
            .as_deref()
                != Some("hourly")
            || git_stdout(repo, &["for-each-ref", "--count=1", PREFETCH_REFS]).is_some();
        let set_tasks_remote = has_remote
            && git_stdout(repo, &["config", "--get", "team-machine.tasksRemote"]).as_deref()
                != Some(remote);
        let set_fetch_negotiation = git_output(repo, &["config", "--get", FETCH_NEGOTIATION])?
            .status
            .code()
            == Some(1);
        let set_untracked_cache = git_output(repo, &["config", "--get", UNTRACKED_CACHE])?
            .status
            .code()
            == Some(1);

        Ok(Plan {
            repo: repo.to_path_buf(),
            remote: remote.to_string(),
            hooks_dir: hooks_dir.to_path_buf(),
            hooks,
            shadowed,
            prior_hooks_path,
            prior_hooks_path_local,
            drop_managed_prior,
            add_notes_rewriteref,
            drop_legacy_notes_rewriteref,
            register_maintenance,
            scheduler_missing,
            script_backed,
            auto_maintenance_off,
            unregister_unreachable_maintenance,
            list_script_maintenance,
            bound_maintenance_refs,
            set_fetch_negotiation,
            set_untracked_cache,
            has_remote,
            drop_fetch_notes,
            drop_fetch_tasks,
            set_tasks_remote,
            drop_push_notes,
        })
    }

    fn is_noop(&self) -> bool {
        self.hooks
            .iter()
            .all(|h| h.state == HookState::UpToDate && !h.retired_bak)
            && !self.shadowed
            && !self.drop_managed_prior
            && !self.add_notes_rewriteref
            && !self.drop_legacy_notes_rewriteref
            && !self.register_maintenance
            && !self.unregister_unreachable_maintenance
            && !self.list_script_maintenance
            && !self.bound_maintenance_refs
            && !self.set_fetch_negotiation
            && !self.set_untracked_cache
            && !self.drop_fetch_notes
            && !self.drop_fetch_tasks
            && !self.set_tasks_remote
            && !self.drop_push_notes
    }

    fn foreign_hook(&self) -> Option<&'static str> {
        self.hooks
            .iter()
            .find(|h| h.state == HookState::Foreign)
            .map(|h| h.spec.name)
    }

    fn render(&self) {
        println!("Team Machine setup-git");
        println!("  repo:    {}", self.repo.display());
        println!("  remote:  {}", self.remote);
        println!("  hooks:   {}", self.hooks_dir.display());
        println!();
        println!("hooks:");
        for h in &self.hooks {
            println!(
                "  {:<20} {:<9} {}",
                h.spec.name,
                hook_action_label(h.state),
                h.spec.summary
            );
            if h.retired_bak {
                println!(
                    "  {:<20} {:<9} drop the retired Team Machine hook from {}",
                    "",
                    "clean",
                    bak_path(&h.path).display()
                );
            }
        }

        if let Some(prior) = &self.prior_hooks_path {
            println!();
            println!(
                "core.hooksPath: a hooks dir at {} currently shadows this repo's hooks;\n                will set a repo-local core.hooksPath = {} so the Team Machine\n                hooks run (chaining to {} preserves yours).",
                prior.display(),
                self.hooks_dir.display(),
                prior.display()
            );
        } else if self.shadowed {
            println!();
            println!(
                "core.hooksPath: points at another Team Machine hooks dir; will set it to {}",
                self.hooks_dir.display()
            );
        }
        if self.drop_managed_prior {
            println!();
            println!(
                "team-machine.priorHooksPath: names a Team Machine hooks dir, so the hooks \
                 would exec themselves; will unset it"
            );
        }

        println!();
        if !self.has_remote {
            println!(
                "note sync: remote `{}` not found — skipping (notes are still recorded\n           locally; re-run setup-git after adding the remote).",
                self.remote
            );
        } else if self.drop_fetch_notes
            || self.drop_fetch_tasks
            || self.drop_push_notes
            || self.set_tasks_remote
        {
            println!("note sync (remote {}):", self.remote);
            if self.drop_fetch_notes {
                println!(
                    "  - fetch  notes direct mappings ({NOTES_REF} and legacy {LEGACY_NOTES_REF}; the lane fetches tracking explicitly; ordinary fetch stays branch-only)"
                );
            }
            if self.drop_fetch_tasks {
                println!("  - fetch  task refs (the task lane fetches its own refs)");
            }
            if self.drop_push_notes {
                println!("  - push   {NOTES_REF} (the lane pushes with a lease)");
            }
            if self.set_tasks_remote {
                println!("  + config team-machine.tasksRemote = {}", self.remote);
            }
        } else {
            println!(
                "note sync (remote {}): lane-owned (ordinary fetch/push stay branch-only)",
                self.remote
            );
        }

        if self.add_notes_rewriteref {
            println!();
            println!(
                "history rewrites: + notes.rewriteRef {NOTES_REF} (the note follows commit\n                  --amend / rebase; the trailer rides the message already)"
            );
        }

        if self.drop_legacy_notes_rewriteref {
            println!();
            println!(
                "history rewrites: - notes.rewriteRef {LEGACY_NOTES_REF} (stale local value, the ref is gone)"
            );
        }

        if self.bound_maintenance_refs {
            println!();
            println!(
                "git maintenance: + prefetch off, pack-refs hourly (drops refs/prefetch/*;\n                 scheduled maintenance stops accumulating loose refs)"
            );
        }

        if self.set_fetch_negotiation {
            println!("git fetch: + {FETCH_NEGOTIATION} skipping");
        }
        if self.set_untracked_cache {
            println!("git status: + {UNTRACKED_CACHE} true");
        }

        if self.unregister_unreachable_maintenance {
            println!();
            println!(
                "git maintenance: - unregister (launchd cannot read removable volumes; the scheduled job failed on this repo)"
            );
        }

        if self.list_script_maintenance {
            println!();
            println!(
                "git maintenance: + enroll in the Team Machine script list (incremental strategy)"
            );
        }

        if self.scheduler_missing {
            println!();
            println!("{}", scheduler_missing_message(self.auto_maintenance_off));
        }

        if self.register_maintenance {
            println!();
            if self.script_backed {
                println!(
                    "git maintenance: + register (maintenance.auto false; scheduled runs only,\n                 run by the Team Machine maintenance hook)"
                );
            } else {
                println!(
                    "git maintenance: + register (maintenance.auto false; scheduled runs only.\n                 `git maintenance start` once per machine installs the schedule)"
                );
            }
        }

        println!();
        println!(
            "effect: commits made inside a Team Machine session get tagged with their\n\
             session id — visibly in the message trailer and invisibly in a git note\n\
             that travels with the repo via the task lane. Notes and task refs stay\n\
             out of ordinary git fetch/pull; the lane syncs them explicitly."
        );
    }

    fn apply(&self) -> Result<()> {
        fs::create_dir_all(&self.hooks_dir)
            .with_context(|| format!("create {}", self.hooks_dir.display()))?;

        // a global core.hooksPath shadows our hooks: record the prior dir (hooks chain to it) and point core.hooksPath at ours. the recorded prior is how --uninstall knows we set it.
        if self.drop_managed_prior {
            for key in [
                "team-machine.priorHooksPath",
                "team-machine.priorHooksPathLocal",
            ] {
                let _ = git_ok(&self.repo, &["config", "--unset", key]);
            }
        }
        if let Some(prior) = &self.prior_hooks_path {
            git_ok(
                &self.repo,
                &[
                    "config",
                    "team-machine.priorHooksPath",
                    &prior.display().to_string(),
                ],
            )?;
            if let Some(local_raw) = &self.prior_hooks_path_local {
                git_ok(
                    &self.repo,
                    &["config", "team-machine.priorHooksPathLocal", local_raw],
                )?;
            }
        }
        if self.shadowed {
            git_ok(
                &self.repo,
                &[
                    "config",
                    "core.hooksPath",
                    &self.hooks_dir.display().to_string(),
                ],
            )?;
        }

        for h in &self.hooks {
            match h.state {
                HookState::UpToDate => {}
                HookState::Install | HookState::Update => write_hook(&h.path, h.spec.body)?,
                HookState::Foreign => {
                    let bak = bak_path(&h.path);
                    fs::rename(&h.path, &bak).with_context(|| {
                        format!("back up {} → {}", h.path.display(), bak.display())
                    })?;
                    write_hook(&h.path, h.spec.body)?;
                }
            }
        }

        for h in self.hooks.iter().filter(|h| h.retired_bak) {
            drop_retired_hook(&bak_path(&h.path))?;
        }

        if self.add_notes_rewriteref {
            git_ok(
                &self.repo,
                &["config", "--add", "notes.rewriteRef", NOTES_REF],
            )?;
        }

        if self.drop_legacy_notes_rewriteref {
            git_ok(
                &self.repo,
                &[
                    "config",
                    "--local",
                    "--unset-all",
                    "notes.rewriteRef",
                    "^refs/notes/agentbus$",
                ],
            )?;
        }

        if self.register_maintenance {
            git_ok(&self.repo, &["maintenance", "register"])?;
        }
        if self.unregister_unreachable_maintenance {
            git_ok(&self.repo, &["maintenance", "unregister", "--force"])?;
        }

        if self.list_script_maintenance {
            git_ok(
                &self.repo,
                &["config", "--local", "maintenance.strategy", "incremental"],
            )?;
            let repo = self.repo.to_string_lossy();
            git_ok(
                &self.repo,
                &[
                    "config",
                    "--global",
                    "--add",
                    SCRIPT_MAINTENANCE_REPO_KEY,
                    &repo,
                ],
            )?;
        }

        if self.bound_maintenance_refs {
            git_ok(
                &self.repo,
                &["config", "--local", "maintenance.prefetch.enabled", "false"],
            )?;
            git_ok(
                &self.repo,
                &[
                    "config",
                    "--local",
                    "maintenance.pack-refs.schedule",
                    "hourly",
                ],
            )?;
            delete_prefetch_refs(&self.repo)?;
        }

        if self.set_fetch_negotiation {
            git_ok(
                &self.repo,
                &["config", "--local", FETCH_NEGOTIATION, "skipping"],
            )?;
        }
        if self.set_untracked_cache {
            git_ok(&self.repo, &["config", "--local", UNTRACKED_CACHE, "true"])?;
        }

        if self.has_remote {
            if self.drop_fetch_notes {
                crate::tasks::remove_notes_fetch_refspecs(&self.repo, &self.remote);
            }
            if self.drop_fetch_tasks {
                crate::tasks::remove_task_fetch_refspecs(&self.repo, &self.remote);
            }
            if self.set_tasks_remote {
                git_ok(
                    &self.repo,
                    &["config", "team-machine.tasksRemote", &self.remote],
                )?;
            }
            if self.drop_push_notes {
                crate::tasks::remove_managed_notes_push(&self.repo, &self.remote);
            }
        }
        Ok(())
    }
}

fn run_uninstall(
    repo: &Path,
    remote: &str,
    hooks_dir: &Path,
    request: &SetupGitRequest,
) -> Result<i32> {
    let mut removable: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    for spec in HOOKS {
        let path = hooks_dir.join(spec.name);
        if hook_state(&path, spec.body) == HookState::Foreign {
            continue; // not ours — never touch
        }
        if path.exists() {
            let bak = bak_path(&path);
            removable.push((path, bak.exists().then_some(bak)));
        }
    }
    // the prior dir's presence signals we set core.hooksPath locally.
    let restore_hookspath = git_stdout(
        repo,
        &["config", "--local", "--get", "team-machine.priorHooksPath"],
    )
    .is_some();
    let has_rewriteref = git_lines(repo, &["config", "--get-all", "notes.rewriteRef"])
        .iter()
        .any(|v| v.contains(NOTES_REF));
    let has_remote = git_stdout(repo, &["remote", "get-url", remote]).is_some();
    let push_has_notes = has_remote
        && git_lines(
            repo,
            &["config", "--get-all", &format!("remote.{remote}.push")],
        )
        .iter()
        .any(|v| crate::tasks::is_notes_push_refspec(v));
    let fetch_has_notes = has_remote
        && git_lines(
            repo,
            &["config", "--get-all", &format!("remote.{remote}.fetch")],
        )
        .iter()
        .any(|v| crate::tasks::is_notes_fetch_refspec(v));
    let fetch_has_tasks = has_remote
        && git_lines(
            repo,
            &["config", "--get-all", &format!("remote.{remote}.fetch")],
        )
        .iter()
        .any(|v| crate::tasks::is_task_fetch_refspec(v));
    let has_tasks_remote = git_stdout(repo, &["config", "--get", "team-machine.tasksRemote"])
        .as_deref()
        == Some(remote);

    println!("Team Machine setup-git --uninstall");
    println!("  repo: {}", repo.display());
    for (path, bak) in &removable {
        match bak {
            Some(_) => println!("  - {} (restore backed-up hook)", path.display()),
            None => println!("  - {}", path.display()),
        }
    }
    if restore_hookspath {
        println!("  - repo-local core.hooksPath override (restores your prior hooks dir)");
    }
    if has_rewriteref {
        println!("  - notes.rewriteRef  {NOTES_REF}");
    }
    if fetch_has_notes {
        println!(
            "  - remote.{remote}.fetch  notes direct mappings ({NOTES_REF} and legacy {LEGACY_NOTES_REF})"
        );
    }
    if fetch_has_tasks {
        println!(
            "  - remote.{remote}.fetch  {}",
            crate::tasks::task_fetch_refspec(remote)
        );
    }
    if has_tasks_remote {
        println!("  - team-machine.tasksRemote  {remote}");
    }
    if push_has_notes {
        println!("  - remote.{remote}.push   {NOTES_REF} (direct mapping)");
    }
    println!("  (the {NOTES_REF} notes themselves are kept — they're your data)");

    if removable.is_empty()
        && !restore_hookspath
        && !has_rewriteref
        && !fetch_has_notes
        && !fetch_has_tasks
        && !has_tasks_remote
        && !push_has_notes
    {
        println!("\nnothing installed by Team Machine here, nothing to remove.");
        return Ok(0);
    }
    if request.dry_run {
        println!("\ndry run: no changes made.");
        return Ok(0);
    }
    if !request.yes {
        if !io::stdin().is_terminal() {
            bail!("setup-git --uninstall needs --yes when stdin is not interactive");
        }
        if !confirm("Remove these?", true)? {
            bail!("uninstall cancelled");
        }
        return run(SetupGitRequest {
            yes: true,
            ..request.clone()
        });
    }

    for (path, bak) in &removable {
        match bak {
            Some(bak) => fs::rename(bak, path)
                .with_context(|| format!("restore {} from {}", path.display(), bak.display()))?,
            None => fs::remove_file(path).with_context(|| format!("remove {}", path.display()))?,
        }
    }
    if restore_hookspath {
        match git_stdout(
            repo,
            &[
                "config",
                "--local",
                "--get",
                "team-machine.priorHooksPathLocal",
            ],
        ) {
            Some(raw) => {
                let _ = git_ok(repo, &["config", "--local", "core.hooksPath", &raw]);
            }
            None => {
                let _ = git_ok(repo, &["config", "--local", "--unset", "core.hooksPath"]);
            }
        }
        let _ = git_ok(
            repo,
            &[
                "config",
                "--local",
                "--unset",
                "team-machine.priorHooksPath",
            ],
        );
        let _ = git_ok(
            repo,
            &[
                "config",
                "--local",
                "--unset",
                "team-machine.priorHooksPathLocal",
            ],
        );
    }
    if has_rewriteref {
        let _ = git_ok(
            repo,
            &["config", "--unset-all", "notes.rewriteRef", NOTES_REF],
        );
    }
    // remove only managed direct notes mappings; push cleanup restores push.default when only the `HEAD` setup added remains.
    if fetch_has_notes {
        crate::tasks::remove_notes_fetch_refspecs(repo, remote);
    }
    if fetch_has_tasks {
        crate::tasks::remove_task_fetch_refspecs(repo, remote);
    }
    if has_tasks_remote {
        let _ = git_ok(repo, &["config", "--unset", "team-machine.tasksRemote"]);
    }
    if push_has_notes {
        crate::tasks::remove_managed_notes_push(repo, remote);
    }
    println!("\nremoved.");
    Ok(0)
}

fn resolve_repo(repo: Option<&Path>) -> Result<PathBuf> {
    let start = repo
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    crate::git::toplevel(&start)
        .with_context(|| format!("{} is not inside a git repository", start.display()))
}

/// the repo's own hooks dir (`$GIT_COMMON_DIR/hooks`), deliberately not `git rev-parse --git-path hooks`, which honors a global `core.hooksPath` and once clobbered a shared hooks dir. linked worktrees share the common dir.
fn hooks_dir(repo: &Path) -> Result<PathBuf> {
    let common_dir = git_stdout(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .context("could not resolve the git common directory")?;
    Ok(PathBuf::from(common_dir).join("hooks"))
}

fn lock_hooks(hooks_dir: &Path) -> Result<FileLock> {
    FileLock::acquire(&hooks_dir.with_file_name("team-machine-setup-git.lock"))
}

fn is_managed_hook(body: &str, name: &str) -> bool {
    let boundary = format!("{MARKER}{name}) >>>");
    body.lines().any(|line| line == boundary)
}

fn is_managed_hooks_dir(dir: &Path) -> bool {
    fs::read_to_string(dir.join("prepare-commit-msg"))
        .is_ok_and(|body| is_managed_hook(&body, "prepare-commit-msg"))
}

fn resolve_hookspath(repo: &Path, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() { p } else { repo.join(p) }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

fn hook_state(path: &Path, body: &str) -> HookState {
    match fs::read_to_string(path) {
        Err(_) => HookState::Install,
        Ok(existing) if existing == body => HookState::UpToDate,
        Ok(existing)
            if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| is_managed_hook(&existing, name)) =>
        {
            HookState::Update
        }
        Ok(_) => HookState::Foreign,
    }
}

fn hook_action_label(state: HookState) -> &'static str {
    match state {
        HookState::Install => "install",
        HookState::UpToDate => "ok",
        HookState::Update => "update",
        HookState::Foreign => "chain",
    }
}

fn bak_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(BAK_SUFFIX);
    path.with_file_name(name)
}

/// retired when it carries our marker block, the old `heal phantom` loop, or a lefthook shim with no lefthook config (which falls through to `mint run` and rewrites the index under git's GIT_INDEX_FILE).
fn holds_retired_hook(repo: &Path, path: &Path, name: &str) -> bool {
    fs::read_to_string(bak_path(path)).is_ok_and(|body| {
        is_managed_hook(&body, name)
            || body.contains("heal phantom")
            || (body.contains("call_lefthook run") && !has_lefthook_config(repo))
    })
}

/// only a tracked config counts; lefthook leaves an untracked example template.
fn has_lefthook_config(repo: &Path) -> bool {
    let files = [
        "lefthook",
        ".lefthook",
        ".config/lefthook",
        "lefthook-local",
        ".lefthook-local",
    ]
    .iter()
    .flat_map(|stem| ["yml", "yaml", "json", "toml"].map(|ext| format!("{stem}.{ext}")));
    git_command()
        .arg("-C")
        .arg(repo)
        .args(["ls-files", "--"])
        .args(files)
        .output()
        .is_ok_and(|out| !out.stdout.is_empty())
}

fn drop_retired_hook(bak: &Path) -> Result<()> {
    let body = fs::read_to_string(bak).with_context(|| format!("read {}", bak.display()))?;
    let name = bak.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let hook = name.strip_suffix(BAK_SUFFIX).unwrap_or(name);
    if body.contains("git lfs") || body.contains("git-lfs") {
        let lfs = format!(
            "#!/bin/sh\ncommand -v git-lfs >/dev/null 2>&1 || {{ echo >&2 \"\\nThis repository is configured for Git LFS but 'git-lfs' was not found on your path.\\n\"; exit 2; }}\ngit lfs {hook} \"$@\"\n"
        );
        write_hook(bak, &lfs)
    } else {
        fs::remove_file(bak).with_context(|| format!("remove {}", bak.display()))
    }
}

fn write_hook(path: &Path, body: &str) -> Result<()> {
    let parent = path.parent().context("hook path has no directory")?;
    fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("stage {}", path.display()))?;
    staged
        .write_all(body.as_bytes())
        .with_context(|| format!("write {}", path.display()))?;
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o755))
        .with_context(|| format!("chmod {}", path.display()))?;
    staged
        .persist(path)
        .with_context(|| format!("replace {}", path.display()))?;
    Ok(())
}

fn confirm(prompt: &str, default: bool) -> Result<bool> {
    let suffix = if default { "[Y/n]" } else { "[y/N]" };
    print!("{prompt} {suffix} ");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(match line.trim().to_ascii_lowercase().as_str() {
        "" => default,
        "y" | "yes" => true,
        "n" | "no" => false,
        _ => default,
    })
}

fn git_output(repo: &Path, args: &[&str]) -> Result<std::process::Output> {
    git_command()
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .with_context(|| format!("failed to spawn git {args:?}"))
}

const PREFETCH_REFS: &str = "refs/prefetch";
const FETCH_NEGOTIATION: &str = "fetch.negotiationAlgorithm";
const UNTRACKED_CACHE: &str = "core.untrackedCache";

/// drop refs a disabled prefetch task left; git only prunes them on the next prefetch.
fn delete_prefetch_refs(repo: &Path) -> Result<()> {
    let names = git_lines(
        repo,
        &["for-each-ref", "--format=%(refname)", PREFETCH_REFS],
    );
    if names.is_empty() {
        return Ok(());
    }
    let transaction: String = names
        .iter()
        .map(|name| format!("delete {name}\n"))
        .collect();
    let mut child = git_command()
        .arg("-C")
        .arg(repo)
        .args(["update-ref", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("failed to spawn git update-ref")?;
    child
        .stdin
        .take()
        .context("git update-ref has no stdin")?
        .write_all(transaction.as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "dropping {PREFETCH_REFS} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

const SCRIPT_MAINTENANCE_REPO_KEY: &str = "team-machine.maintenanceRepo";

fn script_schedule_configured() -> bool {
    use tm_policy::hooks::{HookEvent, HookOperation};

    crate::serve::ServeInfo::load()
        .ok()
        .filter(|info| !info.isolated)
        .and_then(|info| info.verified_pid())
        .is_some()
        && crate::machine::Machine::load_or_init().is_ok_and(|machine| {
            crate::config_engine::runtime_global_snapshot().is_ok_and(|snapshot| {
                snapshot.hooks.iter().any(|entry| {
                    entry.value.event == HookEvent::Schedule
                        && matches!(
                            &entry.value.operation,
                            HookOperation::Module { module, options }
                            if module.file_stem().is_some_and(|stem| stem == "git-maintenance")
                                && crate::hooks::machine_matches(
                                    options, machine.id(), machine.label(),
                                )
                        )
                })
            })
        })
}

/// whether the machine-wide `git maintenance start` schedule is loaded (three launchd agents on macOS, three user timers on Linux); other platforms report not loaded.
fn maintenance_schedule_loaded() -> bool {
    const SCHEDULES: [&str; 3] = ["hourly", "daily", "weekly"];
    if cfg!(target_os = "macos") {
        // SAFETY: getuid has no preconditions.
        let uid = unsafe { libc::getuid() };
        SCHEDULES.iter().all(|name| {
            Command::new("launchctl")
                .args(["print", &format!("gui/{uid}/org.git-scm.git.{name}")])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        })
    } else if cfg!(target_os = "linux") {
        SCHEDULES.iter().all(|name| {
            Command::new("systemctl")
                .args([
                    "--user",
                    "is-active",
                    &format!("git-maintenance@{name}.timer"),
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        })
    } else {
        false
    }
}

fn scheduler_missing_message(auto_maintenance_off: bool) -> String {
    let state = if auto_maintenance_off {
        "per-command auto maintenance is already off here (maintenance.auto false or gc.auto 0),\n                 so nothing maintains this repo until a scheduler runs"
    } else {
        "not registering this repo, so per-command auto maintenance stays on"
    };
    format!(
        "git maintenance: ! no scheduler (org.git-scm.git.* launchd agents,\n                 git-maintenance systemd timers, or the Team Machine maintenance hook); {state}.\n                 configure a schedule, then re-run `tm setup git`"
    )
}

fn git_ok(repo: &Path, args: &[&str]) -> Result<()> {
    let out = git_output(repo, args)?;
    if !out.status.success() {
        bail!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

fn git_stdout(repo: &Path, args: &[&str]) -> Option<String> {
    let out = git_output(repo, args).ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn git_lines(repo: &Path, args: &[&str]) -> Vec<String> {
    git_stdout(repo, args)
        .map(|s| s.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git_in(repo: &Path, args: &[&str]) {
        let ok = git_command()
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .expect("git")
            .status
            .success();
        assert!(ok, "git {args:?} failed");
    }

    fn seed_repo(repo: &Path) {
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join("src/a.txt"), "one\n").unwrap();
        git_in(repo, &["init", "-q"]);
        git_in(repo, &["config", "user.email", "t@t.test"]);
        git_in(repo, &["config", "user.name", "T"]);
        git_in(repo, &["config", "commit.gpgsign", "false"]);
        // pin hooks to this repo's own dir so tests never touch a machine-global core.hooksPath.
        let local_hooks = repo.join(".git").join("hooks");
        git_in(
            repo,
            &["config", "core.hooksPath", local_hooks.to_str().unwrap()],
        );
        git_in(repo, &["add", "."]);
        git_in(repo, &["commit", "-q", "-m", "seed"]);
    }

    #[test]
    fn install_is_idempotent_and_uninstall_reverts_hooks() {
        let mut guard = crate::test_env::EnvGuard::new();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let global = tempfile::NamedTempFile::new().unwrap();
        guard.set_var("GIT_CONFIG_GLOBAL", global.path());
        seed_repo(repo);
        let hooks = hooks_dir(repo).unwrap();

        Plan::build_with_schedulers(repo, "origin", &hooks, true, false)
            .unwrap()
            .apply()
            .unwrap();
        let plan = Plan::build_with_schedulers(repo, "origin", &hooks, true, false).unwrap();
        assert!(plan.is_noop(), "re-install should be a no-op");
        assert_eq!(
            git_stdout(repo, &["config", "--local", "maintenance.auto"]).as_deref(),
            Some("false"),
            "per-command auto maintenance must be off"
        );
        let scheduled = git_lines(
            repo,
            &["config", "--global", "--get-all", "maintenance.repo"],
        );
        let canonical = repo.canonicalize().unwrap();
        assert!(
            scheduled
                .iter()
                .any(|path| Path::new(path).canonicalize().ok().as_ref() == Some(&canonical)),
            "repo must be listed for scheduled maintenance: {scheduled:?}"
        );

        for spec in HOOKS {
            assert!(
                hooks.join(spec.name).exists(),
                "{} not installed",
                spec.name
            );
        }
        run_uninstall(
            repo,
            "origin",
            &hooks,
            &SetupGitRequest {
                repo: None,
                remote: None,
                uninstall: true,
                force: false,
                yes: true,
                dry_run: false,
            },
        )
        .unwrap();
        for spec in HOOKS {
            assert!(!hooks.join(spec.name).exists(), "{} not removed", spec.name);
        }
    }

    #[test]
    fn concurrent_setup_preserves_the_foreign_hook() {
        let mut guard = crate::test_env::EnvGuard::new();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("main");
        let linked = dir.path().join("linked");
        let global = tempfile::NamedTempFile::new().unwrap();
        guard.set_var("GIT_CONFIG_GLOBAL", global.path());
        guard.set_var("TM_HOME", dir.path());
        seed_repo(&repo);
        git_in(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                linked.to_str().unwrap(),
            ],
        );
        let hooks = hooks_dir(&repo).unwrap();
        let foreign = hooks.join("pre-commit");
        let original = "#!/bin/sh\necho theirs\n";
        fs::write(&foreign, original).unwrap();
        fs::set_permissions(&foreign, fs::Permissions::from_mode(0o751)).unwrap();

        let start = std::sync::Barrier::new(8);
        let request = SetupGitRequest {
            repo: None,
            remote: None,
            uninstall: false,
            force: true,
            yes: true,
            dry_run: false,
        };
        std::thread::scope(|scope| {
            for path in [&repo, &linked].into_iter().cycle().take(8) {
                let start = &start;
                let request = SetupGitRequest {
                    repo: Some(path.clone()),
                    ..request.clone()
                };
                scope.spawn(move || {
                    start.wait();
                    run(request).unwrap();
                });
            }
        });

        assert_eq!(fs::read_to_string(&foreign).unwrap(), PRE_COMMIT);
        assert_eq!(fs::read_to_string(bak_path(&foreign)).unwrap(), original);
        assert_eq!(
            git_lines(&repo, &["config", "--get-all", "notes.rewriteRef"]),
            [NOTES_REF]
        );
        run(SetupGitRequest {
            repo: Some(linked),
            uninstall: true,
            ..request
        })
        .unwrap();
        assert_eq!(fs::read_to_string(&foreign).unwrap(), original);
        assert_eq!(
            fs::metadata(&foreign).unwrap().permissions().mode() & 0o777,
            0o751
        );
    }

    /// deadline: a hook that execs itself never returns.
    fn commit_within(repo: &Path, msg: &str, session: &str) -> bool {
        let mut child = git_command()
            .arg("-C")
            .arg(repo)
            .args(["commit", "-aqm", msg])
            .env("TM_SESSION", session)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return status.success();
            }
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// a linked worktree shares the main checkout's hooks: setup there must leave one managed hook set chaining once to the real prior dir, not a per-worktree dir that makes the shared hook exec itself forever.
    #[test]
    fn linked_worktree_setup_keeps_one_hook_chain() {
        let mut guard = crate::test_env::EnvGuard::new();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("main");
        let global_hooks = dir.path().join("global-hooks");
        let counter = dir.path().join("prior-runs");
        fs::create_dir_all(&global_hooks).unwrap();
        let prior_hook = global_hooks.join("prepare-commit-msg");
        fs::write(
            &prior_hook,
            format!("#!/bin/sh\necho ran >> '{}'\n", counter.display()),
        )
        .unwrap();
        fs::set_permissions(&prior_hook, fs::Permissions::from_mode(0o755)).unwrap();
        let global = tempfile::NamedTempFile::new().unwrap();
        guard.set_var("GIT_CONFIG_GLOBAL", global.path());
        git_in(
            dir.path(),
            &[
                "config",
                "--global",
                "core.hooksPath",
                global_hooks.to_str().unwrap(),
            ],
        );
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join("src/a.txt"), "one\n").unwrap();
        git_in(&repo, &["init", "-q"]);
        git_in(&repo, &["config", "user.email", "t@t.test"]);
        git_in(&repo, &["config", "user.name", "T"]);
        git_in(&repo, &["config", "commit.gpgsign", "false"]);
        git_in(&repo, &["add", "."]);
        git_in(&repo, &["commit", "-q", "-m", "seed"]);
        fs::remove_file(&counter).unwrap();

        let main_hooks = hooks_dir(&repo).unwrap();
        Plan::build(&repo, "origin", &main_hooks)
            .unwrap()
            .apply()
            .unwrap();
        let worktree = dir.path().join("wt");
        git_in(
            &repo,
            &["worktree", "add", "-q", worktree.to_str().unwrap()],
        );
        let worktree_hooks = hooks_dir(&worktree).unwrap();
        assert!(
            same_dir(&worktree_hooks, &main_hooks),
            "a linked worktree runs the shared hooks dir"
        );
        let plan = Plan::build(&worktree, "origin", &worktree_hooks).unwrap();
        assert!(
            plan.is_noop(),
            "worktree setup over a set-up repo is a no-op"
        );
        plan.apply().unwrap();

        let prior = git_stdout(&repo, &["config", "--get", "team-machine.priorHooksPath"]).unwrap();
        assert!(
            same_dir(Path::new(&prior), &global_hooks),
            "prior is {prior}"
        );
        fs::write(worktree.join("src/a.txt"), "one\nwt\n").unwrap();
        assert!(
            commit_within(&worktree, "in worktree", "ab-wt"),
            "worktree commit hung or failed"
        );
        fs::write(repo.join("src/a.txt"), "one\nmain\n").unwrap();
        assert!(
            commit_within(&repo, "in main", "ab-main"),
            "main commit hung or failed"
        );
        let runs = fs::read_to_string(&counter).unwrap();
        assert_eq!(runs.lines().count(), 2, "prior hook runs once per commit");
        let message = git_stdout(&worktree, &["log", "-1", "--format=%B"]).unwrap();
        assert!(
            message.contains("Team-Machine-Session: ab-wt"),
            "trailer missing: {message}"
        );
    }
}
