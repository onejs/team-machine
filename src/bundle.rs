//! optional per-project `.team-machine/` bundle: user-defined agents, a shared `AGENTS.md` prompt,
//! Agent Skills, and policy. Discovery finds it for profile and skill loading; materialization wires it
//! into each harness's conventions (AGENTS.md → CLAUDE.md `@import`, skills → `.claude/skills/` or
//! `.agents/skills/`), non-destructively, removing only what Team Machine created.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::harness::Harness;
use crate::session_id::FileLock;

pub const BUNDLE_DIR: &str = ".team-machine";

/// path equality alone fails when a caller reaches a directory through a symlink.
pub fn is_same_dir(left: &Path, right: &Path) -> bool {
    let canonical = |path: &Path| {
        crate::diag::startup_operation("config_bundle_canonicalize", path, || path.canonicalize())
    };
    match (canonical(left), canonical(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

pub fn find_bundle(cwd: &Path) -> Option<PathBuf> {
    let key = cwd.to_string_lossy();
    if let Some(found) = crate::diag::startup_memo_get::<Option<PathBuf>>("bundle", &key) {
        return found;
    }
    let found = find_bundle_outside(cwd, crate::paths::state_dir().ok().as_deref());
    crate::diag::startup_memo_insert("bundle", &key, found.clone());
    found
}

/// the bundle walk with the state directory named explicitly. the global state directory has the
/// project bundle's name and sits in `$HOME`, so it must never be adopted as repository configuration.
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

/// Files Team Machine created in a session's directory. every session there holds
/// `users` shared, so the last one out removes them and a killed session's
/// leftovers go at the next launch.
pub struct Materialization {
    ledger: PathBuf,
    users: Option<FileLock>,
}

#[derive(Default, Serialize, Deserialize)]
struct Created {
    files: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
}

impl Materialization {
    /// purely additive: an existing `CLAUDE.md` or skill is never overwritten.
    pub fn apply(harness: Harness, cwd: &Path) -> Result<Option<Materialization>> {
        let Some(bundle) = find_bundle(cwd) else {
            return Ok(None);
        };
        let key = cwd.canonicalize()?;
        let ledger = crate::paths::state_dir()?
            .join("materialized")
            .join(crate::federation::sha256_hex(
                key.as_os_str().as_encoded_bytes(),
            ))
            .with_extension("json");
        let _change = FileLock::acquire(&ledger.with_extension("change"))?;
        remove_unused(&ledger)?;
        let mut created = read_created(&ledger);
        if bundle.join("AGENTS.md").is_file()
            && let Some(prompt_file) = harness_prompt_file(harness)
        {
            created.import_agents_md(cwd, prompt_file);
        }
        if let Some(destination) = skills_destination(harness) {
            created.link_skills_from(cwd, &bundle.join("skills"), destination);
            // a folder agent may carry private skills. materialize only those for
            // the session using that agent.
            if let Ok(source) = std::env::var(crate::commands::spawn::AGENT_INSTRUCTIONS_SOURCE_ENV)
                && let Some(agent_dir) = Path::new(&source).parent()
            {
                created.link_skills_from(cwd, &agent_dir.join("skills"), destination);
            }
        }
        created.files.sort();
        created.files.dedup();
        created.dirs.sort();
        created.dirs.dedup();
        crate::paths::atomic_write_private(&ledger, &serde_json::to_vec(&created)?)?;
        let users = FileLock::acquire_shared(&ledger.with_extension("users"))?;
        Ok(Some(Materialization {
            ledger,
            users: Some(users),
        }))
    }
}

impl Drop for Materialization {
    fn drop(&mut self) {
        let Ok(_change) = FileLock::acquire(&self.ledger.with_extension("change")) else {
            return;
        };
        self.users = None;
        if let Err(error) = remove_unused(&self.ledger) {
            crate::note!("could not remove linked skills: {error:#}");
        }
    }
}

fn read_created(ledger: &Path) -> Created {
    std::fs::read(ledger)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// call with the ledger's `change` lock held.
fn remove_unused(ledger: &Path) -> Result<()> {
    if FileLock::try_acquire(&ledger.with_extension("users"))?.is_none() || !ledger.exists() {
        return Ok(());
    }
    let created = read_created(ledger);
    for path in &created.files {
        let _ = std::fs::remove_file(path);
    }
    // deepest first, and `remove_dir` only deletes empty directories.
    let mut dirs = created.dirs;
    dirs.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
    for dir in dirs {
        let _ = std::fs::remove_dir(&dir);
    }
    std::fs::remove_file(ledger)?;
    Ok(())
}

/// the project folder this runner discovers skills in.
fn skills_destination(harness: Harness) -> Option<&'static str> {
    match harness {
        Harness::Claude | Harness::Grok | Harness::Muse | Harness::OpenCode => {
            Some(".claude/skills")
        }
        Harness::Codex | Harness::Agy | Harness::Pi => Some(".agents/skills"),
        Harness::Fx | Harness::Shell | Harness::Other => None,
    }
}

impl Created {
    fn import_agents_md(&mut self, cwd: &Path, prompt_file: &str) {
        let target = cwd.join(prompt_file);
        if target.exists() {
            return;
        }
        let body = format!("@{}/AGENTS.md\n", BUNDLE_DIR);
        if std::fs::write(&target, body).is_ok() {
            self.files.push(target);
        }
    }

    fn link_skills_from(&mut self, cwd: &Path, skills_src: &Path, destination: &str) {
        let Ok(entries) = std::fs::read_dir(skills_src) else {
            return;
        };
        let dest_dir = cwd.join(destination);
        let mut linked = Vec::new();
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
                let parent_missing = dest_dir.parent().is_some_and(|parent| !parent.exists());
                if std::fs::create_dir_all(&dest_dir).is_err() {
                    return;
                }
                self.dirs.push(dest_dir.clone());
                if parent_missing && let Some(parent_dir) = dest_dir.parent() {
                    self.dirs.push(parent_dir.to_path_buf());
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
                self.dirs.push(dest.clone());
                linked.push(name.to_string_lossy().into_owned());
                let target_skill_md = dest.join("SKILL.md");
                if std::fs::write(&target_skill_md, transformed).is_ok() {
                    self.files.push(target_skill_md);
                }
                if let Ok(skill_entries) = std::fs::read_dir(entry.path()) {
                    for child in skill_entries.flatten() {
                        if child.file_name() == "SKILL.md" {
                            continue;
                        }
                        let child_dest = dest.join(child.file_name());
                        #[cfg(unix)]
                        if std::os::unix::fs::symlink(child.path(), &child_dest).is_ok() {
                            self.files.push(child_dest);
                        }
                    }
                }
            } else {
                #[cfg(unix)]
                if std::os::unix::fs::symlink(entry.path(), &dest).is_ok() {
                    self.files.push(dest);
                    linked.push(name.to_string_lossy().into_owned());
                }
            }
        }
        if !linked.is_empty()
            && let Err(error) = crate::git::exclude_locally(&dest_dir, &linked)
        {
            crate::note!("linked skills will show in git status: {error:#}");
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
    content.to_string()
}

/// opencode/pi read AGENTS.md directly, so they need no materialized file.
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

            let materialization = Materialization::apply(Harness::Codex, dir.path()).unwrap();
            let linked = dir.path().join(".agents/skills/check-evidence");
            assert!(linked.exists(), "selected agent skill not materialized");
            drop(materialization);
            assert!(!linked.exists(), "agent skill not cleaned up");
        }

        {
            let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
            let dir = repo();
            std::fs::create_dir_all(dir.path().join(".team-machine")).unwrap();
            std::fs::write(dir.path().join(".team-machine/AGENTS.md"), "shared").unwrap();
            std::fs::write(dir.path().join("CLAUDE.md"), "USER OWNED").unwrap();

            let m = Materialization::apply(Harness::Claude, dir.path()).unwrap();
            assert_eq!(
                std::fs::read_to_string(dir.path().join("CLAUDE.md")).unwrap(),
                "USER OWNED"
            );
            drop(m);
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
            let m = Materialization::apply(Harness::Claude, dir.path()).unwrap();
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
            let codex = Materialization::apply(Harness::Codex, dir.path()).unwrap();
            drop(m);
            assert!(target.join("SKILL.md").exists(), "a session still uses it");
            assert!(dir.path().join(".agents/skills/worker/SKILL.md").exists());
            drop(codex);
            assert!(!dir.path().join(".claude").exists());
            assert!(!dir.path().join(".agents").exists());
        }
    }
}
