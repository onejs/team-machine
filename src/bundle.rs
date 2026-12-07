//! optional per-project `.team-machine/` bundle: user-defined agents, a
//! shared `AGENTS.md` prompt, Agent Skills, and policy. It rides with the repo
//! so the same agents and guidance work across machines.
//!
//! Two jobs:
//!   * **discovery** — find `.team-machine/` for profile and skill loading.
//!   * **materialization** — on spawn, wire the bundle into each harness's
//!     own conventions (AGENTS.md → CLAUDE.md `@import`, skills → `.claude/
//!     skills/`), non-destructively, removing only what Team Machine created.

use std::path::{Path, PathBuf};

use crate::harness::Harness;

pub const BUNDLE_DIR: &str = ".team-machine";

/// True when both paths name the same directory once symlinks are resolved.
///
/// Path equality alone is not the same question when a caller reaches a
/// directory through a symlink.
pub fn is_same_dir(left: &Path, right: &Path) -> bool {
    let canonical = |path: &Path| {
        crate::diag::startup_operation("config_bundle_canonicalize", path, || path.canonicalize())
    };
    match (canonical(left), canonical(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

/// Find the `.team-machine/` bundle by walking up from `cwd` to the repo root.
pub fn find_bundle(cwd: &Path) -> Option<PathBuf> {
    let key = cwd.to_string_lossy();
    if let Some(found) = crate::diag::startup_memo_get::<Option<PathBuf>>("bundle", &key) {
        return found;
    }
    let found = find_bundle_outside(cwd, crate::paths::state_dir().ok().as_deref());
    crate::diag::startup_memo_insert("bundle", &key, found.clone());
    found
}

/// The bundle walk, with the state directory named explicitly so it is
/// testable without touching the process environment.
///
/// The global state directory is never a project bundle. It has the same name
/// as the project bundle and sits in `$HOME`, so without this guard a session
/// under `$HOME` but outside a repository can adopt machine state as repository
/// configuration.
fn find_bundle_outside(cwd: &Path, state_dir: Option<&Path>) -> Option<PathBuf> {
    let mut current = Some(cwd);
    while let Some(dir) = current {
        let candidate = dir.join(BUNDLE_DIR);
        if crate::diag::startup_operation("config_bundle_entry", &candidate, || candidate.is_dir())
            && !state_dir.is_some_and(|state_dir| is_same_dir(&candidate, state_dir))
        {
            return Some(candidate);
        }
        let marker = dir.join(".git");
        if crate::diag::startup_operation("config_bundle_git", &marker, || marker.exists()) {
            break;
        }
        current = dir.parent();
    }
    None
}

// ---------------------------------------------------------------------------
// materialization
// ---------------------------------------------------------------------------

/// Files Team Machine created while materializing a bundle, removed on session
/// exit so a repo that had no `CLAUDE.md` / `.claude/skills/` before is left
/// exactly as it was.
pub struct Materialization {
    created: Vec<PathBuf>,
    created_dirs: Vec<PathBuf>,
}

impl Materialization {
    /// Wire the bundle at `cwd` into `harness`'s own conventions. Purely
    /// additive: an existing `CLAUDE.md` or skill is never overwritten. A
    /// no-op (empty handle) when there is no bundle.
    pub fn apply(harness: Harness, cwd: &Path) -> Materialization {
        let mut m = Materialization {
            created: Vec::new(),
            created_dirs: Vec::new(),
        };
        let Some(bundle) = find_bundle(cwd) else {
            return m;
        };
        // 1. shared prompt: import AGENTS.md into the harness's prompt file.
        if bundle.join("AGENTS.md").is_file()
            && let Some(prompt_file) = harness_prompt_file(harness)
        {
            m.import_agents_md(cwd, prompt_file);
        }
        // 2. skills: link each .team-machine/skills/<name> into .claude/skills/.
        if harness == Harness::Claude {
            m.link_skills_from(cwd, &bundle.join("skills"), ".claude/skills");
        }
        // a folder agent may carry private skills. materialize only those for
        // the session using that agent; other agents in the repo never
        // see them.
        if let Ok(source) = std::env::var(crate::commands::spawn::AGENT_INSTRUCTIONS_SOURCE_ENV)
            && let Some(agent_dir) = Path::new(&source).parent()
        {
            let destination = match harness {
                Harness::Claude => Some(".claude/skills"),
                Harness::Codex => Some(".agents/skills"),
                _ => None,
            };
            if let Some(destination) = destination {
                m.link_skills_from(cwd, &agent_dir.join("skills"), destination);
            }
        }
        m
    }

    /// Write a harness prompt file (e.g. `CLAUDE.md`) that `@import`s the
    /// bundle's AGENTS.md — only when the harness file does not already exist.
    fn import_agents_md(&mut self, cwd: &Path, prompt_file: &str) {
        let target = cwd.join(prompt_file);
        if target.exists() {
            return;
        }
        // claude/gemini honor `@path` imports inside their prompt file.
        let body = format!("@{}/AGENTS.md\n", BUNDLE_DIR);
        if std::fs::write(&target, body).is_ok() {
            self.created.push(target);
        }
    }

    /// symlink each skill directory into the harness's repo-local skill store,
    /// removing model overrides when targeting Claude.
    fn link_skills_from(&mut self, cwd: &Path, skills_src: &Path, destination: &str) {
        let Ok(entries) = std::fs::read_dir(skills_src) else {
            return;
        };
        let dest_dir = cwd.join(destination);
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            let name = entry.file_name();
            let dest = dest_dir.join(&name);
            if dest.exists() {
                continue;
            }
            if !dest_dir.exists() {
                if std::fs::create_dir_all(&dest_dir).is_err() {
                    return;
                }
                self.created_dirs.push(dest_dir.clone());
                if let Some(claude_dir) = dest_dir.parent() {
                    // track `.claude` too if we just made it.
                    self.created_dirs.push(claude_dir.to_path_buf());
                }
            }

            let skill_md_path = entry.path().join("SKILL.md");
            if destination.contains(".claude")
                && skill_md_path.is_file()
                && let Ok(content) = std::fs::read_to_string(&skill_md_path)
                && let transformed = transform_skill_for_claude(&content)
                && transformed != content
            {
                if std::fs::create_dir_all(&dest).is_err() {
                    continue;
                }
                self.created_dirs.push(dest.clone());
                let target_skill_md = dest.join("SKILL.md");
                if std::fs::write(&target_skill_md, transformed).is_ok() {
                    self.created.push(target_skill_md);
                }
                if let Ok(skill_entries) = std::fs::read_dir(entry.path()) {
                    for child in skill_entries.flatten() {
                        if child.file_name() == "SKILL.md" {
                            continue;
                        }
                        let child_dest = dest.join(child.file_name());
                        #[cfg(unix)]
                        if std::os::unix::fs::symlink(child.path(), &child_dest).is_ok() {
                            self.created.push(child_dest);
                        }
                    }
                }
            } else {
                #[cfg(unix)]
                if std::os::unix::fs::symlink(entry.path(), &dest).is_ok() {
                    self.created.push(dest);
                }
            }
        }
    }

    /// Remove everything materialization created (files first, then any dirs
    /// it made, deepest-last so `remove_dir` only deletes empty ones).
    pub fn cleanup(self) {
        for path in &self.created {
            let _ = std::fs::remove_file(path);
        }
        // dedup + deepest-first: remove .claude/skills before .claude.
        let mut dirs = self.created_dirs;
        dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
        dirs.dedup();
        for dir in dirs {
            let _ = std::fs::remove_dir(&dir);
        }
    }
}

/// remove model overrides from skill frontmatter so loading a skill preserves
/// the session's model. All other bytes, including line endings, stay intact.
pub fn transform_skill_for_claude(content: &str) -> String {
    let mut lines = content.split_inclusive('\n');
    let Some(opening) = lines.next() else {
        return content.to_string();
    };
    if opening.trim_end_matches(['\r', '\n']) != "---" {
        return content.to_string();
    }
    let mut output = String::with_capacity(content.len());
    output.push_str(opening);
    for line in lines.by_ref() {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            output.push_str(line);
            output.extend(lines);
            return output;
        }
        if !line.trim_start().starts_with("model:") {
            output.push_str(line);
        }
    }
    // an unclosed header is not frontmatter.
    content.to_string()
}

/// The prompt file a harness reads from its working directory, for the
/// AGENTS.md import. opencode/pi read AGENTS.md directly, so they need no
/// materialized file.
fn harness_prompt_file(harness: Harness) -> Option<&'static str> {
    match harness {
        Harness::Claude => Some("CLAUDE.md"),
        Harness::Codex
        | Harness::OpenCode
        | Harness::Pi
        | Harness::Grok
        | Harness::Agy
        | Harness::Muse
        | Harness::Fx
        | Harness::Shell
        | Harness::Other => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();
        dir
    }

    #[test]
    fn materialized_bundle_selects_skills_without_overwriting_user_files() {
        {
            let (mut _guard, _home) = crate::test_env::EnvGuard::temp_state_home();
            let dir = repo();
            let agent_dir = dir.path().join(".team-machine/agents/reviewer");
            let skill_dir = agent_dir.join("skills/check-evidence");
            std::fs::create_dir_all(&skill_dir).unwrap();
            std::fs::write(agent_dir.join("profile.md"), "Review the change.").unwrap();
            std::fs::write(skill_dir.join("SKILL.md"), "# Check evidence\n").unwrap();
            let key = crate::commands::spawn::AGENT_INSTRUCTIONS_SOURCE_ENV;
            _guard.set_var(key, agent_dir.join("profile.md"));

            let materialization = Materialization::apply(Harness::Codex, dir.path());
            let linked = dir.path().join(".agents/skills/check-evidence");
            assert!(linked.exists(), "selected agent skill not materialized");
            materialization.cleanup();
            assert!(!linked.exists(), "agent skill not cleaned up");
        }

        {
            let dir = repo();
            std::fs::create_dir_all(dir.path().join(".team-machine")).unwrap();
            std::fs::write(dir.path().join(".team-machine/AGENTS.md"), "shared").unwrap();
            std::fs::write(dir.path().join("CLAUDE.md"), "USER OWNED").unwrap();

            let m = Materialization::apply(Harness::Claude, dir.path());
            assert_eq!(
                std::fs::read_to_string(dir.path().join("CLAUDE.md")).unwrap(),
                "USER OWNED"
            );
            m.cleanup();
            // the user's file survives cleanup (we never created it).
            assert!(dir.path().join("CLAUDE.md").is_file());
        }

        {
            let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
            let dir = repo();
            let skill = dir.path().join(".team-machine/skills/worker");
            std::fs::create_dir_all(skill.join("references")).unwrap();
            std::fs::write(skill.join("references/guide.md"), "guide").unwrap();
            let body =
                "---\nname: worker\nmodel: haiku\ndescription: worker skill\n---\n# Worker\n";
            std::fs::write(skill.join("SKILL.md"), body).unwrap();
            let m = Materialization::apply(Harness::Claude, dir.path());
            let target = dir.path().join(".claude/skills/worker");
            assert!(!target.is_symlink());
            assert_eq!(
                std::fs::read_to_string(target.join("SKILL.md")).unwrap(),
                "---\nname: worker\ndescription: worker skill\n---\n# Worker\n"
            );
            assert!(target.join("references").is_symlink());
            assert_eq!(
                std::fs::read_to_string(target.join("references/guide.md")).unwrap(),
                "guide"
            );
            assert_eq!(
                std::fs::read_to_string(skill.join("SKILL.md")).unwrap(),
                body
            );
            m.cleanup();
            assert!(!dir.path().join(".claude").exists());
        }
    }
}
