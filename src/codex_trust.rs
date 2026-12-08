//! pre-trust a codex working directory before launch. codex gates a fresh directory behind a
//! "trust this folder?" prompt separate from the approvals policy (`--yolo` does not skip it);
//! in a detached PTY it auto-resolves to "No, quit". trust lives in `~/.codex/config.toml`
//! under `[projects."<dir>"] trust_level = "trusted"`; add the entry only if missing.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use toml::Value;

/// also pins the notice defaults agent sessions need; idempotent.
pub fn ensure_trusted_with_home(cwd: &Path, codex_home: Option<&Path>) -> Result<()> {
    let key = trust_key(cwd);
    let config_path = codex_config_path(codex_home);

    let mut doc = if config_path.exists() {
        let raw = std::fs::read_to_string(&config_path)
            .with_context(|| format!("read {}", config_path.display()))?;
        raw.parse::<Value>()
            .with_context(|| format!("parse {}", config_path.display()))?
    } else {
        Value::Table(toml::map::Map::new())
    };

    let changed = set_trusted(&mut doc, &key);
    if set_hide_rate_limit_model_nudge(&mut doc) || changed {
        if let Some(parent) = config_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        let serialized = toml::to_string(&doc).context("serialize codex config")?;
        std::fs::write(&config_path, serialized)
            .with_context(|| format!("write {}", config_path.display()))?;
    }
    Ok(())
}

/// canonicalize to follow symlinks the way codex does, falling back to the raw absolute path.
fn trust_key(cwd: &Path) -> String {
    cwd.canonicalize()
        .unwrap_or_else(|_| cwd.to_path_buf())
        .to_string_lossy()
        .to_string()
}

fn set_trusted(doc: &mut Value, key: &str) -> bool {
    let Value::Table(root) = doc else {
        // a non-table top level is malformed; refuse to mangle it.
        return false;
    };
    let projects = root
        .entry("projects".to_string())
        .or_insert_with(|| Value::Table(toml::map::Map::new()));
    let Value::Table(projects) = projects else {
        return false;
    };
    let entry = projects
        .entry(key.to_string())
        .or_insert_with(|| Value::Table(toml::map::Map::new()));
    let Value::Table(entry) = entry else {
        return false;
    };
    if entry.get("trust_level").and_then(Value::as_str) == Some("trusted") {
        return false;
    }
    entry.insert(
        "trust_level".to_string(),
        Value::String("trusted".to_string()),
    );
    true
}

/// codex's "approaching rate limits, switch to <mini>?" dialog defaults to the downgrade, so
/// an injected Enter would silently swap in a tiny model. account routing rotates accounts
/// instead. respects an explicit user value.
fn set_hide_rate_limit_model_nudge(doc: &mut Value) -> bool {
    let Value::Table(root) = doc else {
        return false;
    };
    let notice = root
        .entry("notice".to_string())
        .or_insert_with(|| Value::Table(toml::map::Map::new()));
    let Value::Table(notice) = notice else {
        return false;
    };
    if notice.contains_key("hide_rate_limit_model_nudge") {
        return false;
    }
    notice.insert(
        "hide_rate_limit_model_nudge".to_string(),
        Value::Boolean(true),
    );
    true
}

/// mirrors the codex-home resolution in `activity/codex_transport.rs`.
fn codex_config_path(codex_home: Option<&Path>) -> PathBuf {
    let home = if let Some(home) = codex_home {
        home.to_path_buf()
    } else if let Some(home) = std::env::var_os("CODEX_HOME") {
        PathBuf::from(home)
    } else {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".codex")
    };
    home.join("config.toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_existing_config_and_other_projects() {
        let raw = r#"
model = "gpt-5.5"
[projects."/Users/x/a"]
trust_level = "trusted"
"#;
        let mut doc = raw.parse::<Value>().unwrap();
        assert!(set_trusted(&mut doc, "/Users/x/b"));
        let out = toml::to_string(&doc).unwrap();
        assert!(out.contains("model = \"gpt-5.5\""));
        assert!(out.contains("[projects.\"/Users/x/a\"]"));
        assert!(out.contains("[projects.\"/Users/x/b\"]"));
    }
}
