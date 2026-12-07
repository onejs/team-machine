//! pi policy guard (roles.md §4) — the pi half of the unified hook engine.
//!
//! assistant message completion supplies usage; tool calls share the policy hook.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// The dropped guard extension, cleaned up when the session ends.
pub struct PiGuard {
    extension_path: PathBuf,
    /// Directories we created (and should remove if still empty on exit), so
    /// Team Machine leaves no trace in a repo that had no `.pi/` before.
    created_dirs: Vec<PathBuf>,
}

impl PiGuard {
    /// Install the guard extension under `<cwd>/.pi/extensions/`. `cwd` must
    /// be pi's working directory (where it auto-discovers project-local
    /// extensions).
    pub fn install(cwd: &Path) -> Result<Self> {
        let pi_dir = cwd.join(".pi");
        let ext_dir = pi_dir.join("extensions");

        // track which dirs we create so cleanup can remove only those.
        let mut created_dirs = Vec::new();
        if !pi_dir.exists() {
            created_dirs.push(pi_dir.clone());
        }
        if !ext_dir.exists() {
            created_dirs.push(ext_dir.clone());
        }
        std::fs::create_dir_all(&ext_dir)
            .with_context(|| format!("create {}", ext_dir.display()))?;

        let extension_path = ext_dir.join("team-machine-guard.js");
        std::fs::write(&extension_path, guard_source()?)
            .with_context(|| format!("write {}", extension_path.display()))?;
        Ok(PiGuard {
            extension_path,
            created_dirs,
        })
    }

    pub fn shutdown(self) {
        let _ = std::fs::remove_file(&self.extension_path);
        // remove dirs we created, deepest first; remove_dir only succeeds on
        // an empty dir, so a `.pi/` holding the user's own files is left be.
        for dir in self.created_dirs.iter().rev() {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

/// The guard extension source, with the Team Machine binary path baked in (the
/// same binary that launched this session shells back out for the verdict).
fn guard_source() -> Result<String> {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from(crate::paths::BINARY_NAME));
    let exe_json = serde_json::to_string(&exe.to_string_lossy())
        .context("serialize Team Machine binary path")?;
    let watchdog_ms = tm_policy::hooks::PROVIDER_WATCHDOG_SECS * 1000;
    Ok(format!(
        r#"// Team Machine policy guard (roles.md §4), auto-generated and removed on exit.
import {{ spawnSync }} from "node:child_process";

const TEAM_MACHINE_EXE = {exe_json};

export default function (pi) {{
  pi.on("message_end", async (event, ctx) => {{
    if (event.message.role !== "assistant") return;
    spawnSync(TEAM_MACHINE_EXE, ["_harness-hook", process.env.TM_SESSION], {{
      input: JSON.stringify({{
        hook_event_name: "PiUsage", message: event.message,
        sessionFile: ctx.sessionManager.getSessionFile(),
      }}),
      encoding: "utf8", timeout: 2000,
    }});
  }});
  pi.on("tool_call", async (event) => {{
    if (event.toolName !== "bash") return undefined;
    const command = (event.input && event.input.command) || "";
    try {{
      const res = spawnSync(TEAM_MACHINE_EXE, [
        "_policy-check", "--event", "tool_call", "--tool", "bash"
      ], {{ input: command, encoding: "utf8", timeout: {watchdog_ms} }});
      if (res.status === 0 && res.stdout) {{
        const verdict = JSON.parse(res.stdout.trim());
        if (verdict.decision === "block") {{
          return {{ block: true, reason: "Team Machine policy: " + (verdict.reason || "blocked") }};
        }}
      }}
    }} catch (_) {{
      // fail-open: a dead or slow Team Machine process never blocks a tool the policy
      // did not deny.
    }}
    return undefined;
  }});
}}
"#
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_guard_install_and_shutdown_preserve_existing_state() {
        {
            let dir = tempfile::tempdir().unwrap();
            let guard = PiGuard::install(dir.path()).expect("install");
            let ext = dir.path().join(".pi/extensions/team-machine-guard.js");
            assert!(ext.is_file(), "guard extension not written");
            // the generated extension must be valid JS.
            if let Ok(out) = std::process::Command::new("node")
                .arg("--check")
                .arg(&ext)
                .output()
            {
                assert!(
                    out.status.success(),
                    "node --check rejected the guard:\n{}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }

            guard.shutdown();
            assert!(!ext.exists(), "guard not removed on shutdown");
            // the .pi tree we created is gone (it had nothing else).
            assert!(!dir.path().join(".pi").exists(), ".pi not cleaned up");
        }

        {
            let dir = tempfile::tempdir().unwrap();
            // user already has a .pi with their own content.
            std::fs::create_dir_all(dir.path().join(".pi/extensions")).unwrap();
            std::fs::write(dir.path().join(".pi/settings.json"), "{}").unwrap();
            let guard = PiGuard::install(dir.path()).expect("install");
            guard.shutdown();
            // our guard is gone, but the user's .pi survives.
            assert!(
                !dir.path()
                    .join(".pi/extensions/team-machine-guard.js")
                    .exists()
            );
            assert!(dir.path().join(".pi/settings.json").exists());
        }
    }
}

pub(crate) fn record_usage(session_id: &str, payload: &serde_json::Value) -> Result<()> {
    #[derive(serde::Deserialize)]
    struct Message {
        timestamp: u64,
        usage: Usage,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Usage {
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
        #[serde(default)]
        reasoning: u64,
    }
    let message: Message =
        serde_json::from_value(payload["message"].clone()).context("decode pi assistant usage")?;
    let usage = message.usage;
    let record = crate::session::load_record(session_id)?;
    if record.harness != crate::harness::Harness::Pi {
        return Ok(());
    }
    if let Some(path) = payload["sessionFile"].as_str()
        && record.harness_session_id.as_deref() != Some(path)
        && Path::new(path).is_absolute()
        && Path::new(path).is_file()
    {
        crate::session::mutate_record(session_id, |record| {
            record.harness_session_id = Some(path.to_string());
        })?;
    }
    let log = crate::events::EventLog::create(record.events_path)?;
    super::ActivitySink::new(log).emit_with(
        super::Activity::ModelUsage {
            usage: super::ModelUsage {
                input_tokens: usage
                    .input
                    .saturating_add(usage.cache_read)
                    .saturating_add(usage.cache_write),
                cached_input_tokens: usage.cache_read,
                output_tokens: usage.output,
                reasoning_output_tokens: usage.reasoning,
            },
            provider_message_id: Some(format!("pi:{session_id}:{}", message.timestamp)),
        },
        "pi_message",
        crate::events::Confidence::Exact,
        None,
    );
    Ok(())
}
