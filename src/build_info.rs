use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BuildInfo {
    pub git_sha: String,
    pub git_sha_short: String,
    pub git_dirty: bool,
    #[serde(default)]
    pub origin_main_ancestor: bool,
    pub build_time: String,
    pub source_cwd: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RuntimeRepoStatus {
    pub source_cwd: String,
    pub repo_head: Option<String>,
    pub main_head: Option<String>,
    pub build_matches_main: Option<bool>,
    pub build_behind_main_by: Option<u32>,
    pub warning: Option<String>,
}

static BUILD: OnceLock<BuildInfo> = OnceLock::new();

pub(crate) fn initialize(identity: Option<&str>) {
    if let Some(identity) = identity {
        let build = serde_json::from_str(identity).expect("invalid embedded build identity");
        BUILD
            .set(build)
            .expect("build identity already initialized");
    }
}

pub fn current() -> BuildInfo {
    BUILD
        .get_or_init(|| BuildInfo {
            git_sha: "unknown".to_string(),
            git_sha_short: "unknown".to_string(),
            git_dirty: true,
            origin_main_ancestor: false,
            build_time: "unknown".to_string(),
            source_cwd: "unknown".to_string(),
        })
        .clone()
}

pub fn summary(build: &BuildInfo) -> String {
    format!(
        "{} dirty={} origin_main={} built={} cwd={}",
        build.git_sha_short,
        build.git_dirty,
        build.origin_main_ancestor,
        build.build_time,
        build.source_cwd
    )
}

pub fn require_daemon_build() -> Result<()> {
    require_daemon_build_for(&current())
}

pub fn require_daemon_build_sha(expected_sha: &str) -> Result<()> {
    let build = current();
    require_daemon_build_sha_for(&build, expected_sha)
}

fn require_daemon_build_sha_for(build: &BuildInfo, expected_sha: &str) -> Result<()> {
    require_daemon_build_for(build)?;
    if build.git_sha != expected_sha {
        bail!(
            "daemon candidate SHA mismatch: expected {expected_sha}, built {}",
            build.git_sha
        );
    }
    Ok(())
}

fn daemon_build_is_eligible_for(build: &BuildInfo) -> bool {
    build.git_sha != "unknown"
        && !build.git_sha.trim().is_empty()
        && !build.git_dirty
        && build.origin_main_ancestor
}

fn require_daemon_build_for(build: &BuildInfo) -> Result<()> {
    if daemon_build_is_eligible_for(build) {
        return Ok(());
    }

    let reason = if build.git_sha == "unknown" || build.git_sha.trim().is_empty() {
        "the source commit is unknown"
    } else if build.git_dirty {
        "the source checkout was dirty"
    } else {
        "the source commit was not an ancestor of origin/main when this binary was built"
    };
    bail!(
        "refusing daemon operation from build {}: {reason}. Build from a clean checkout at the exact origin/main commit",
        summary(build)
    )
}

/// the version route answers every client and peer probe, and phones time its
/// reachability probe out in under a second, while the git processes behind the
/// repo status take seconds on a loaded machine. the route serves the last
/// advisory answer and a background thread refreshes it once it is half a minute old.
pub fn runtime_repo_status() -> RuntimeRepoStatus {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, PoisonError};
    use std::time::{Duration, Instant};
    static CACHED: Mutex<Option<(Instant, RuntimeRepoStatus)>> = Mutex::new(None);
    static REFRESHING: AtomicBool = AtomicBool::new(false);
    let cached = CACHED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let stale = cached
        .as_ref()
        .is_none_or(|(at, _)| at.elapsed() >= Duration::from_secs(30));
    if stale && !REFRESHING.swap(true, Ordering::AcqRel) {
        std::thread::spawn(|| {
            let status = runtime_repo_status_for(&current());
            *CACHED.lock().unwrap_or_else(PoisonError::into_inner) = Some((Instant::now(), status));
            REFRESHING.store(false, Ordering::Release);
        });
    }
    cached.map_or_else(
        || RuntimeRepoStatus {
            source_cwd: current().source_cwd,
            repo_head: None,
            main_head: None,
            build_matches_main: None,
            build_behind_main_by: None,
            warning: None,
        },
        |(_, status)| status,
    )
}

pub fn runtime_repo_status_for(build: &BuildInfo) -> RuntimeRepoStatus {
    let source_cwd = build.source_cwd.clone();
    let repo = Path::new(&source_cwd);
    let repo_head = git(repo, &["rev-parse", "HEAD"]);
    let main_head = git(repo, &["rev-parse", "--verify", "@{upstream}"]);
    let target = main_head.as_deref().or(repo_head.as_deref());
    let build_known = build.git_sha != "unknown" && !build.git_sha.trim().is_empty();
    let build_matches_main = target.map(|head| head == build.git_sha);
    let build_behind_main_by = target.and_then(|head| {
        if !build_known || head == build.git_sha {
            return None;
        }
        if !git_success(repo, &["merge-base", "--is-ancestor", &build.git_sha, head]) {
            return None;
        }
        git(
            repo,
            &["rev-list", "--count", &format!("{}..{head}", build.git_sha)],
        )
        .and_then(|count| count.parse::<u32>().ok())
        .filter(|count| *count > 0)
    });

    let warning = if let Some(count) = build_behind_main_by {
        let target_short = target
            .map(short_sha)
            .unwrap_or_else(|| "unknown".to_string());
        Some(format!(
            "running binary built from {} is behind the tracked revision {} by {count} commit(s)",
            build.git_sha_short, target_short
        ))
    } else if build_known && build_matches_main == Some(false) {
        Some(format!(
            "running binary built from {} does not match the tracked revision {}",
            build.git_sha_short,
            target
                .map(short_sha)
                .unwrap_or_else(|| "unknown".to_string())
        ))
    } else if build.git_dirty {
        Some(format!(
            "running binary was built from dirty source at {}",
            build.source_cwd
        ))
    } else {
        None
    };

    RuntimeRepoStatus {
        source_cwd,
        repo_head,
        main_head,
        build_matches_main,
        build_behind_main_by,
        warning,
    }
}

fn git(repo: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    Some(text.trim().to_string()).filter(|s| !s.is_empty())
}

fn git_success(repo: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .current_dir(repo)
        .args(args)
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(12).collect()
}
