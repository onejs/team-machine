//! grok policy guard — the grok half of the unified hook engine.
//!
//! grok is block-capable in both surfaces it offers this harness: a
//! `PreToolUse` hook can deny a tool call before it runs (grok
//! user-guide/10-hooks.md). Team Machine registers the same
//! `tm _policy-check --grok-hook` verdict probe in each:
//!
//! - embedded `grok agent stdio` sessions (every `tm run grok` runner): a
//!   session plugin written to the transport dir and named in the
//!   `session/new` (and `session/resume`) `_meta.pluginDirs`. Session
//!   plugins are trusted automatically and die with the session
//!   (user-guide/09-plugins.md).
//! - the interactive TUI wrapper: a project-local hook file under
//!   `<cwd>/.grok/hooks/`, auto-discovered like pi's extension dir.
//!   Project hooks need the folder's trust and an untrusted folder skips
//!   them silently, so a guard that can't install there is fail-open by
//!   grok's own contract.
//!
//! Both artifacts are removed when the session ends.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// How long grok waits for one `_policy-check` verdict. The probe is a
/// short local process, so this only bounds a pathological stall; a timed
/// out hook fails open, matching the fail-open contract every other Team
/// Machine hook surface has.
const GROK_GUARD_TIMEOUT_SECS: u64 = tm_policy::hooks::PROVIDER_WATCHDOG_SECS;

/// The guard hooks document, with the Team Machine binary path baked in
/// (the same binary that launched this session shells back out for the
/// verdict). Deliberately carries no `matcher`, so every tool grok routes
/// through the hook path reaches the policy and the rules decide what they
/// apply to — the same matcher-less shape the codex hook registers.
fn guard_hooks_json() -> Result<String> {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from(crate::paths::BINARY_NAME));
    let command = format!(
        "{} _policy-check --grok-hook",
        crate::activity::shell_quote(exe.to_string_lossy().as_ref())
    );
    let hooks = serde_json::json!({
        "hooks": {
            "PreToolUse": [
                {
                    "hooks": [
                        { "type": "command", "command": command, "timeout": GROK_GUARD_TIMEOUT_SECS }
                    ]
                }
            ]
        }
    });
    serde_json::to_string_pretty(&hooks).context("serialize grok guard hooks")
}

/// Session-scoped guard plugin for embedded `grok agent stdio` sessions,
/// passed to the backend through the `session/new` (and `session/resume`)
/// `_meta.pluginDirs`. Removed when the session ends.
pub struct GrokSessionGuard {
    dir: PathBuf,
}

impl GrokSessionGuard {
    /// Write the guard plugin for `session_id` under the transport dir.
    pub fn install(session_id: &str) -> Result<Self> {
        let dir = crate::paths::grok_guard_plugin_dir(session_id)?;
        let hooks_dir = dir.join("hooks");
        std::fs::create_dir_all(&hooks_dir)
            .with_context(|| format!("create {}", hooks_dir.display()))?;
        std::fs::write(hooks_dir.join("hooks.json"), guard_hooks_json()?)
            .with_context(|| format!("write {}", dir.display()))?;
        Ok(GrokSessionGuard { dir })
    }

    /// The plugin directory to name in `_meta.pluginDirs`.
    pub fn plugin_dir(&self) -> &Path {
        &self.dir
    }
}

impl Drop for GrokSessionGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Project-local guard hook for the interactive TUI wrapper, dropped into
/// `<cwd>/.grok/hooks/` where grok auto-discovers it. One file per session,
/// so two wrapped sessions in the same checkout never share a guard and an
/// exiting session removes only its own file. The `.grok/hooks` tree is
/// removed when it is left empty, so a repo that had no `.grok/` before
/// keeps no trace — while a tree holding anything else (a live co-tenant
/// guard, the user's own files) is left be.
pub struct GrokTuiGuard {
    hook_path: PathBuf,
}

impl GrokTuiGuard {
    /// Install the guard hook under `<cwd>/.grok/hooks/`. `cwd` must be
    /// grok's working directory (where it auto-discovers project hooks).
    pub fn install(session_id: &str, cwd: &Path) -> Result<Self> {
        crate::paths::validate_session_id(session_id)?;
        let hooks_dir = cwd.join(".grok").join("hooks");
        std::fs::create_dir_all(&hooks_dir)
            .with_context(|| format!("create {}", hooks_dir.display()))?;

        let hook_path = hooks_dir.join(format!("team-machine-guard-{session_id}.json"));
        std::fs::write(&hook_path, guard_hooks_json()?)
            .with_context(|| format!("write {}", hook_path.display()))?;
        Ok(GrokTuiGuard { hook_path })
    }

    pub fn shutdown(self) {
        let _ = std::fs::remove_file(&self.hook_path);
        // remove the tree only when it is empty, deepest first; remove_dir
        // fails on a non-empty dir, so a co-tenant guard or the user's own
        // files are never touched — whichever session exits last takes the
        // empty tree with it.
        if let Some(hooks_dir) = self.hook_path.parent() {
            let _ = std::fs::remove_dir(hooks_dir);
            if let Some(grok_dir) = hooks_dir.parent() {
                let _ = std::fs::remove_dir(grok_dir);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grok_guard_install_and_cleanup_preserve_other_users() {
        {
            let dir = tempfile::tempdir().unwrap();
            let guard = GrokTuiGuard::install("r-tui-1", dir.path()).expect("install");
            let hook = dir
                .path()
                .join(".grok/hooks/team-machine-guard-r-tui-1.json");
            assert!(hook.is_file(), "guard hook not written");
            let text = std::fs::read_to_string(&hook).unwrap();
            let hooks: serde_json::Value = serde_json::from_str(&text).expect("guard hook parses");
            assert!(hooks.pointer("/hooks/PreToolUse").is_some());

            guard.shutdown();
            assert!(!hook.exists(), "guard not removed on shutdown");
            // the .grok tree we created is gone (it had nothing else).
            assert!(!dir.path().join(".grok").exists(), ".grok not cleaned up");
        }

        {
            let dir = tempfile::tempdir().unwrap();
            // user already has a .grok with their own content.
            std::fs::create_dir_all(dir.path().join(".grok/hooks")).unwrap();
            std::fs::write(dir.path().join(".grok/config.toml"), "[ui]").unwrap();
            let guard = GrokTuiGuard::install("r-tui-1", dir.path()).expect("install");
            guard.shutdown();
            // our guard is gone, but the user's .grok survives.
            assert!(
                !dir.path()
                    .join(".grok/hooks/team-machine-guard-r-tui-1.json")
                    .exists()
            );
            assert!(dir.path().join(".grok/config.toml").exists());
        }

        {
            let dir = tempfile::tempdir().unwrap();
            let first = GrokTuiGuard::install("r-tui-1", dir.path()).expect("install first");
            let second = GrokTuiGuard::install("r-tui-2", dir.path()).expect("install second");
            let first_hook = dir
                .path()
                .join(".grok/hooks/team-machine-guard-r-tui-1.json");
            let second_hook = dir
                .path()
                .join(".grok/hooks/team-machine-guard-r-tui-2.json");
            assert!(first_hook.is_file() && second_hook.is_file());

            // the first session to exit removes only its own guard; the second
            // session stays gated.
            first.shutdown();
            assert!(!first_hook.exists(), "exited guard not removed");
            assert!(second_hook.is_file(), "live session lost its guard");
            let text = std::fs::read_to_string(&second_hook).unwrap();
            assert!(text.contains("_policy-check --grok-hook"));

            second.shutdown();
            assert!(!second_hook.exists(), "guard not removed on shutdown");
            // both guards gone: the .grok tree we created is removed.
            assert!(!dir.path().join(".grok").exists(), ".grok not cleaned up");
        }
    }
}
