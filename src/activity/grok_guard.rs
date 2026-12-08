//! grok policy guard, the grok half of the unified hook engine. grok can deny a
//! tool call from a `PreToolUse` hook (grok user-guide/10-hooks.md); both
//! surfaces register the same `tm _policy-check --grok-hook` probe:
//! - embedded `grok agent stdio` sessions: a session plugin named in `_meta.pluginDirs`
//!   of `session/new`/`session/resume`; trusted automatically (user-guide/09-plugins.md).
//! - the interactive TUI wrapper: a hook file under `<cwd>/.grok/hooks/`. an untrusted
//!   folder skips project hooks silently, so a guard that can't install there is
//!   fail-open by grok's own contract.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// the probe is a short local process, so this only bounds a stall; a timed out hook fails open.
const GROK_GUARD_TIMEOUT_SECS: u64 = tm_policy::hooks::PROVIDER_WATCHDOG_SECS;

/// carries no `matcher`: every tool grok routes through the hook reaches the policy.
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

pub struct GrokSessionGuard {
    dir: PathBuf,
}

impl GrokSessionGuard {
    pub fn install(session_id: &str) -> Result<Self> {
        let dir = crate::paths::grok_guard_plugin_dir(session_id)?;
        let hooks_dir = dir.join("hooks");
        std::fs::create_dir_all(&hooks_dir)
            .with_context(|| format!("create {}", hooks_dir.display()))?;
        std::fs::write(hooks_dir.join("hooks.json"), guard_hooks_json()?)
            .with_context(|| format!("write {}", dir.display()))?;
        Ok(GrokSessionGuard { dir })
    }

    pub fn plugin_dir(&self) -> &Path {
        &self.dir
    }
}

impl Drop for GrokSessionGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// one file per session, so two wrapped sessions in one checkout never share a guard; the
/// `.grok/hooks` tree is removed when left empty and otherwise left be.
pub struct GrokTuiGuard {
    hook_path: PathBuf,
}

impl GrokTuiGuard {
    /// `cwd` must be grok's working directory.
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
        // remove_dir fails on a non-empty dir, so a co-tenant guard or the user's files are never
        // touched.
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
            assert!(!dir.path().join(".grok").exists(), ".grok not cleaned up");
        }

        {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(dir.path().join(".grok/hooks")).unwrap();
            std::fs::write(dir.path().join(".grok/config.toml"), "[ui]").unwrap();
            let guard = GrokTuiGuard::install("r-tui-1", dir.path()).expect("install");
            guard.shutdown();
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

            first.shutdown();
            assert!(!first_hook.exists(), "exited guard not removed");
            assert!(second_hook.is_file(), "live session lost its guard");
            let text = std::fs::read_to_string(&second_hook).unwrap();
            assert!(text.contains("_policy-check --grok-hook"));

            second.shutdown();
            assert!(!second_hook.exists(), "guard not removed on shutdown");
            assert!(!dir.path().join(".grok").exists(), ".grok not cleaned up");
        }
    }
}
