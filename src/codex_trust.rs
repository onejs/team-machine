//! pre-trust a codex working directory before launch. codex gates a fresh directory behind a
//! "trust this folder?" prompt separate from the approvals policy (`--yolo` does not skip it);
//! in a detached PTY it auto-resolves to "No, quit". trust lives in `~/.codex/config.toml`
//! under `[projects."<dir>"] trust_level = "trusted"`; add the entry only if missing.

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use toml::Value;

/// also pins the notice defaults agent sessions need; idempotent.
pub fn ensure_trusted_with_home(cwd: &Path, codex_home: Option<&Path>) -> Result<()> {
    let key = trust_key(cwd);
    let config_path = codex_config_path(codex_home);
    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }

    let lock_path = config_path.with_extension("toml.lock");
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("open {}", lock_path.display()))?;
    crate::launch_attempt::flock(&lock_file, libc::LOCK_EX)
        .with_context(|| format!("lock {}", lock_path.display()))?;

    let mut doc = if config_path.exists() {
        let raw = std::fs::read_to_string(&config_path)
            .with_context(|| format!("read {}", config_path.display()))?;
        raw.parse::<Value>()
            .with_context(|| format!("parse {}", config_path.display()))?
    } else {
        Value::Table(toml::map::Map::new())
    };

    let trusted = set_trusted(&mut doc, &key);
    let pruned = prune_missing_projects(&mut doc, &key);
    let nudged = set_hide_rate_limit_model_nudge(&mut doc);
    if trusted || pruned || nudged {
        let serialized = toml::to_string(&doc).context("serialize codex config")?;
        crate::paths::atomic_write_private(&config_path, serialized.as_bytes())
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

/// drop auto-trusted project entries whose directories are confirmed missing so config.toml stays small.
fn prune_missing_projects(doc: &mut Value, keep_key: &str) -> bool {
    let Value::Table(root) = doc else {
        return false;
    };
    let Some(Value::Table(projects)) = root.get_mut("projects") else {
        return false;
    };
    let before = projects.len();
    projects.retain(|path, value| {
        if path == keep_key || !matches!(Path::new(path).try_exists(), Ok(false)) {
            return true;
        }
        // only drop the exact auto-trusted shape; preserve untrusted, empty, or custom entries
        !matches!(
            value,
            Value::Table(table)
                if table.len() == 1
                    && table.get("trust_level").and_then(Value::as_str) == Some("trusted")
        )
    });
    projects.len() != before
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

    #[test]
    fn ensure_trusted_prunes_dead_projects_and_writes_atomically() {
        let root = tempfile::tempdir().unwrap();
        let codex_home = root.path().join("codex-home");
        let existing = root.path().join("live-proj");
        let target = root.path().join("target-proj");
        let dead = root.path().join("gone-proj");
        let dead_custom = root.path().join("gone-custom");
        let dead_untrusted = root.path().join("gone-untrusted");
        let dead_empty = root.path().join("gone-empty");
        std::fs::create_dir_all(&codex_home).unwrap();
        std::fs::create_dir_all(&existing).unwrap();
        std::fs::create_dir_all(&target).unwrap();

        let existing_key = trust_key(&existing);
        let target_key = trust_key(&target);
        let dead_key = dead.to_string_lossy().to_string();
        let dead_custom_key = dead_custom.to_string_lossy().to_string();
        let dead_untrusted_key = dead_untrusted.to_string_lossy().to_string();
        let dead_empty_key = dead_empty.to_string_lossy().to_string();

        let initial = format!(
            "model = \"gpt-5.5\"\n\
             [projects.{existing_key:?}]\ntrust_level = \"trusted\"\n\
             [projects.{dead_key:?}]\ntrust_level = \"trusted\"\n\
             [projects.{dead_custom_key:?}]\ntrust_level = \"trusted\"\nsandbox_mode = \"read-only\"\n\
             [projects.{dead_untrusted_key:?}]\ntrust_level = \"untrusted\"\n\
             [projects.{dead_empty_key:?}]\n"
        );
        std::fs::write(codex_home.join("config.toml"), initial).unwrap();

        ensure_trusted_with_home(&target, Some(&codex_home)).unwrap();

        let out = std::fs::read_to_string(codex_home.join("config.toml")).unwrap();
        let doc: Value = out.parse().unwrap();
        let projects = doc.get("projects").and_then(Value::as_table).unwrap();
        assert!(projects.contains_key(&existing_key));
        assert!(projects.contains_key(&target_key));
        assert!(!projects.contains_key(&dead_key));
        assert!(projects.contains_key(&dead_custom_key));
        assert!(projects.contains_key(&dead_untrusted_key));
        assert!(projects.contains_key(&dead_empty_key));
    }
}
