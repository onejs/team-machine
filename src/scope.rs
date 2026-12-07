use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

pub fn resolve(cwd: &Path) -> String {
    scope_name(&git_toplevel(cwd).unwrap_or_else(|| cwd.to_path_buf()))
}

pub fn project_name(cwd: &Path) -> String {
    scope_name(&project_root(cwd))
}

/// Whether `cwd` sits inside a git checkout. Outside one there is no project
/// to scope to — callers list machine-wide instead of filtering to the bare
/// directory name.
pub(crate) fn in_git_project(cwd: &Path) -> bool {
    git_toplevel(cwd).is_some()
}

/// Stable local project root for a primary checkout or any linked worktree.
/// Linked worktrees share a common git directory with a configured primary.
/// Without that ownership record, display-only callers keep the local root.
pub fn project_root(cwd: &Path) -> PathBuf {
    let toplevel = git_toplevel(cwd).unwrap_or_else(|| cwd.to_path_buf());
    primary_root(&toplevel).unwrap_or(toplevel)
}

/// resolve checkout metadata without spawning git in a possibly dead login
/// context. unlike display-only scope resolution, config callers propagate
/// unreadable pointers rather than selecting a different policy directory.
pub(crate) fn primary_root(toplevel: &Path) -> Result<PathBuf> {
    let toplevel = crate::diag::startup_operation("config_canonicalize", toplevel, || {
        std::fs::canonicalize(toplevel)
    })
    .unwrap_or_else(|_| toplevel.to_path_buf());
    let dot_git = toplevel.join(".git");
    if !crate::diag::startup_operation("config_git_file", &dot_git, || dot_git.is_file()) {
        return Ok(toplevel);
    }
    let git_dir = checkout_git_dir(&toplevel)?;
    let common_pointer = git_dir.join("commondir");
    let common =
        match crate::diag::startup_operation("config_git_commondir", &common_pointer, || {
            std::fs::read_to_string(&common_pointer)
        }) {
            Ok(common) => common,
            // submodules and --separate-git-dir checkouts are their own project.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                crate::diag::startup_operation("config_git_metadata", &git_dir, || {
                    std::fs::metadata(&git_dir)
                })
                .with_context(|| format!("read git directory {}", git_dir.display()))?;
                return Ok(toplevel);
            }
            Err(error) => {
                return Err(error).with_context(|| format!("read {}", common_pointer.display()));
            }
        };
    if common.trim().is_empty() {
        bail!(
            "empty common directory pointer in {}",
            common_pointer.display()
        );
    }
    let common_path = git_dir.join(common.trim());
    let common = crate::diag::startup_operation("config_canonicalize", &common_path, || {
        std::fs::canonicalize(&common_path)
    })
    .with_context(|| format!("resolve common directory from {}", common_pointer.display()))?;
    // git records no primary backlink, even when a separate store is named
    // .git. use the explicit project ownership record and verify its forward
    // pointer instead of inferring ownership from the common directory's name.
    let snapshot = crate::config_engine::current_runtime_global_snapshot()?;
    let roots = snapshot
        .engine
        .as_ref()
        .map(|engine| engine.value.projects.roots.as_slice())
        .unwrap_or_default();
    let mut primary = None;
    for root in roots {
        let root = crate::paths::expand_home(&root.to_string_lossy());
        let root =
            match crate::diag::startup_operation("config_project_root", Path::new(&root), || {
                std::fs::canonicalize(&root)
            }) {
                Ok(root) => root,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error).with_context(|| format!("resolve project root {root}"));
                }
            };
        let candidate = match checkout_git_dir(&root) {
            Ok(candidate) => candidate,
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        if candidate == common {
            if primary.as_ref().is_some_and(|primary| primary != &root) {
                bail!(
                    "multiple configured primary checkouts for {}",
                    common.display()
                );
            }
            primary = Some(root);
        }
    }
    if primary.is_none() {
        // an unconfigured repository still has a verifiable owner when the
        // common directory sits at `<root>/.git` and that root's own `.git`
        // resolves back to it. a separate git dir has no such forward
        // pointer, so it stays unidentified and needs projects.roots.
        primary = common.parent().and_then(|root| {
            let candidate = checkout_git_dir(root).ok()?;
            (candidate == common).then(|| root.to_path_buf())
        });
    }
    primary.with_context(|| {
        format!(
            "cannot identify a primary checkout from common git directory {}; \
             configure its primary checkout in projects.roots or use the primary checkout directly",
            common.display()
        )
    })
}

fn checkout_git_dir(root: &Path) -> Result<PathBuf> {
    let marker = root.join(".git");
    if crate::diag::startup_operation("config_git_metadata", &marker, || {
        std::fs::metadata(&marker)
    })
    .with_context(|| format!("read {}", marker.display()))?
    .is_dir()
    {
        return crate::diag::startup_operation("config_canonicalize", &marker, || {
            std::fs::canonicalize(&marker)
        })
        .with_context(|| format!("resolve {}", marker.display()));
    }
    let pointer = crate::diag::startup_operation("config_git_pointer", &marker, || {
        std::fs::read_to_string(&marker)
    })
    .with_context(|| format!("read {}", marker.display()))?;
    let git_dir = pointer
        .trim()
        .strip_prefix("gitdir:")
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .with_context(|| format!("invalid gitdir pointer in {}", marker.display()))?;
    let path = root.join(git_dir);
    crate::diag::startup_operation("config_canonicalize", &path, || {
        std::fs::canonicalize(&path)
    })
    .with_context(|| format!("resolve git directory from {}", marker.display()))
}

/// Stored scope names that have represented this project. New sessions use the
/// primary project name; older sessions may live under a linked worktree's
/// basename, so archive readers include both without walking unrelated scopes.
pub fn project_scope_names(cwd: &Path) -> std::collections::HashSet<String> {
    let root = project_root(cwd);
    let mut names = std::collections::HashSet::from([scope_name(&root)]);
    for worktree in crate::worktrees::project_worktree_paths(&root) {
        names.insert(scope_name(&worktree));
    }
    names
}

fn scope_name(path: &Path) -> String {
    let raw = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "_".to_string());
    sanitize(&raw)
}

pub(crate) fn git_toplevel(cwd: &Path) -> Option<PathBuf> {
    let mut current: Option<&Path> = Some(cwd);
    while let Some(dir) = current {
        if dir.join(".git").exists() {
            return Some(dir.to_path_buf());
        }
        current = dir.parent();
    }
    None
}

fn sanitize(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    if out.is_empty() { "_".to_string() } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linked_worktree_resolves_to_the_primary_project() {
        let (_guard, state) = crate::test_env::EnvGuard::temp_state_home();
        let dir = tempfile::tempdir().unwrap();
        let primary = dir.path().join("soot");
        let worktree = dir.path().join("factory-wave-next");
        let git_dir = primary.join(".git/worktrees/factory-wave-next");
        std::fs::create_dir_all(&git_dir).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", git_dir.display()),
        )
        .unwrap();
        std::fs::write(git_dir.join("commondir"), "../..\n").unwrap();
        std::fs::write(
            state.path().join("engine.yaml"),
            format!(
                "schema: 1\nprojects:\n  roots: [{}]\n",
                serde_json::to_string(&primary).unwrap()
            ),
        )
        .unwrap();

        assert_eq!(
            project_root(&worktree),
            std::fs::canonicalize(primary).unwrap()
        );
        assert_eq!(resolve(&worktree), "factory-wave-next");
        assert_eq!(project_name(&worktree), "soot");
    }
}
