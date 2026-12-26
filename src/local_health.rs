use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::commands::setup::{self, ProviderStatus};

const GIB: u64 = 1024 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Check {
    pub name: String,
    pub status: String,
    pub detail: String,
}

impl Check {
    fn new(name: &str, result: Result<(bool, String)>) -> Self {
        let (status, detail) = match result {
            Ok((true, detail)) => ("ok", detail),
            Ok((false, detail)) => ("warn", detail),
            Err(error) => ("unavailable", error.to_string()),
        };
        Self {
            name: name.into(),
            status: status.into(),
            detail,
        }
    }
}

pub(crate) fn checks(providers: &[ProviderStatus]) -> Vec<Check> {
    let mut checks = vec![Check::new("Disk", disk())];
    checks.extend(process_and_login(providers));
    checks
}

pub(crate) fn process_and_login(providers: &[ProviderStatus]) -> [Check; 2] {
    [
        Check::new("Processes", processes()),
        Check::new("Provider sign-in", Ok(logins(providers))),
    ]
}

pub(crate) fn free_disk_bytes() -> Result<u64> {
    let state = crate::paths::state_dir()?;
    let path = state
        .ancestors()
        .find(|path| path.is_dir())
        .context("data volume unavailable")?;
    crate::machine::disk_free_bytes_at(path).context("available space could not be measured")
}

fn disk() -> Result<(bool, String)> {
    let free = free_disk_bytes()?;
    let minimum = crate::windows::configured_local_policy()?.minimum_home_free_disk_gib;
    let gib = free as f64 / GIB as f64;
    let sufficient = free > 0 && gib >= minimum;
    let detail = if sufficient {
        format!("{gib:.1} GiB free")
    } else {
        format!("{gib:.1} GiB free, below the disk space limit")
    };
    Ok((sufficient, detail))
}

fn processes() -> Result<(bool, String)> {
    let user = unsafe { libc::getuid() };
    let rows = crate::process_hygiene::scan_ps()?;
    let count = rows
        .iter()
        .filter(|row| row.uid == user && row.zombie)
        .count();
    let detail = format!(
        "{count} unreaped {}",
        if count == 1 { "process" } else { "processes" }
    );
    Ok((count == 0, detail))
}

fn logins(providers: &[ProviderStatus]) -> (bool, String) {
    let mut ready = false;
    let details: Vec<_> = providers
        .iter()
        .filter(|provider| provider.version.is_some())
        .map(|provider| {
            ready |= provider.sign_in == Some(true);
            let status = match provider.sign_in {
                Some(true) => "ready",
                Some(false) => "signed out",
                None => "sign-in unverified",
            };
            format!("{} {status}", provider.provider.as_str())
        })
        .collect();
    (
        ready,
        if details.is_empty() {
            "No providers installed".into()
        } else {
            details.join(", ")
        },
    )
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ProviderSetupRow {
    pub id: String,
    pub label: String,
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in: Option<bool>,
    #[serde(default)]
    pub can_install: bool,
}

fn provider_setup_rows(providers: &[ProviderStatus]) -> Vec<ProviderSetupRow> {
    providers
        .iter()
        .map(|provider| {
            let adapter = provider.provider.adapter();
            ProviderSetupRow {
                id: provider.provider.as_str().to_string(),
                label: setup::display_label(adapter).to_string(),
                installed: provider.version.is_some(),
                version: provider.version.clone(),
                signed_in: provider.sign_in,
                can_install: crate::scripts::has_account_harness(provider.provider.as_str()),
            }
        })
        .collect()
}

fn is_candidate_project_folder(path: &Path, home: &Path) -> bool {
    if !path.is_absolute() || path == home || path == Path::new("/") {
        return false;
    }
    let rel = path.strip_prefix(home).ok();
    if rel.is_none() {
        let raw = path.to_string_lossy();
        if raw.starts_with("/tmp") || raw.starts_with("/private/tmp") || raw.starts_with("/var/") {
            return false;
        }
    }
    let check_path = rel.unwrap_or(path);
    if check_path.components().any(|component| {
        component
            .as_os_str()
            .to_str()
            .is_some_and(|name| name.starts_with('.'))
    }) {
        return false;
    }
    path.is_dir()
}

fn discover_recent_folders_in(home: &Path) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut folders: Vec<(SystemTime, String)> = Vec::new();
    let mut push = |raw: &str| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let path = PathBuf::from(trimmed);
        if !is_candidate_project_folder(&path, home) {
            return;
        }
        let canonical = path.to_string_lossy().into_owned();
        if !seen.insert(canonical.clone()) {
            return;
        }
        let mtime = std::fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        folders.push((mtime, canonical));
    };

    if let Ok(raw) = std::fs::read_to_string(home.join(".claude.json"))
        && let Ok(doc) = serde_json::from_str::<serde_json::Value>(&raw)
        && let Some(projects) = doc.get("projects").and_then(serde_json::Value::as_object)
    {
        for key in projects.keys() {
            push(key);
        }
    }

    if let Ok(raw) = std::fs::read_to_string(home.join(".codex/config.toml")) {
        for line in raw.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("[projects.\"")
                && let Some(path) = rest.strip_suffix("\"]")
            {
                push(path);
            }
        }
    }

    folders.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    folders.into_iter().take(8).map(|(_, path)| path).collect()
}

fn discover_recent_folders() -> Vec<String> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    discover_recent_folders_in(&home)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct AppStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_release: Option<String>,
    pub checks: Vec<Check>,
    pub storage: Option<crate::worktree_lifecycle::RetirementInventory>,
    #[serde(default)]
    pub providers: Vec<ProviderSetupRow>,
    #[serde(default)]
    pub recent_folders: Vec<String>,
}

struct StatusCache {
    latest: Option<(Instant, AppStatus)>,
    refreshing: bool,
}

static STATUS: Mutex<StatusCache> = Mutex::new(StatusCache {
    latest: None,
    refreshing: false,
});

fn build_status() -> AppStatus {
    let providers = crate::commands::setup::providers();
    AppStatus {
        latest_release: crate::commands::release_update::available(),
        checks: checks(&providers),
        storage: crate::worktree_lifecycle::retirement_inventory().ok(),
        providers: provider_setup_rows(&providers),
        recent_folders: discover_recent_folders(),
    }
}

pub(crate) fn refresh_status_now() -> AppStatus {
    let status = build_status();
    if let Ok(mut cache) = STATUS.lock() {
        cache.latest = Some((Instant::now(), status.clone()));
        cache.refreshing = false;
    }
    status
}

pub(crate) fn cached_status() -> Option<AppStatus> {
    let mut cache = STATUS.lock().ok()?;
    if !cache.refreshing
        && cache
            .latest
            .as_ref()
            .is_none_or(|(at, _)| at.elapsed() >= Duration::from_secs(60))
    {
        cache.refreshing = true;
        std::thread::spawn(|| {
            let status = build_status();
            if let Ok(mut cache) = STATUS.lock() {
                cache.latest = Some((Instant::now(), status));
                cache.refreshing = false;
            }
        });
    }
    cache.latest.as_ref().map(|(_, status)| status.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_folders_parses_claude_and_codex_and_skips_hidden_or_missing() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let alpha = home.join("alpha");
        let beta = home.join("beta");
        let hidden = home.join(".team-machine/work");
        std::fs::create_dir_all(&alpha).unwrap();
        std::fs::create_dir_all(&beta).unwrap();
        std::fs::create_dir_all(&hidden).unwrap();
        let missing = home.join("deleted-repo");

        std::fs::write(
            home.join(".claude.json"),
            serde_json::json!({
                "projects": {
                    alpha.to_string_lossy().to_string(): {},
                    home.to_string_lossy().to_string(): {},
                    hidden.to_string_lossy().to_string(): {},
                    missing.to_string_lossy().to_string(): {},
                }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::write(
            home.join(".codex/config.toml"),
            format!(
                "[projects.\"/\"]\ntrust_level = \"trusted\"\n[projects.\"{}\"]\ntrust_level = \"trusted\"\n",
                beta.display()
            ),
        )
        .unwrap();

        let found = discover_recent_folders_in(home);
        assert!(found.contains(&alpha.to_string_lossy().to_string()));
        assert!(found.contains(&beta.to_string_lossy().to_string()));
        assert!(!found.contains(&home.to_string_lossy().to_string()));
        assert!(!found.contains(&hidden.to_string_lossy().to_string()));
        assert!(!found.contains(&missing.to_string_lossy().to_string()));
    }
}
