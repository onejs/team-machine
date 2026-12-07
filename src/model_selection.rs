//! Model selection: the report a launch records about its runner, and the repo
//! check that keeps contributor models out of private work. The tier walk by
//! pool pace is the launch decide command's `runner_select`. The contract and its
//! worked examples live in specs/model-selection.md.

use serde::{Deserialize, Serialize};

use crate::accounts::PoolPace;
use crate::config_engine::{ContributorRepo, ContributorScope};

/// What one launch asks of selection beyond its group: `--avoid`, `--private`
/// and `--contributor`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SelectionHints {
    /// drop models carrying any of these catalog tags.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub avoid: Vec<String>,
    /// the launch carries private content whatever its repo says.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub private: bool,
    /// the owner clears an `on_request` repo for contributor models.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub contributor: bool,
}

impl SelectionHints {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// `host/owner/name` for a git remote URL, lowercased, or `None` for text with
/// no host and path. Credentials, scheme, port and `.git` are dropped, so the
/// scp, https and ssh spellings of one repository compare equal.
pub fn normalize_origin(url: &str) -> Option<String> {
    let url = url.trim();
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let rest = match rest.split_once('/') {
        Some((authority, path)) => {
            let authority = authority
                .rsplit_once('@')
                .map_or(authority, |(_, host)| host);
            let (host, port) = authority.split_once(':').unwrap_or((authority, ""));
            if port.chars().all(|c| c.is_ascii_digit()) {
                format!("{host}/{path}")
            } else {
                // scp form with a path after the colon and a slash further on
                format!("{host}/{port}/{path}")
            }
        }
        None => {
            let rest = rest.rsplit_once('@').map_or(rest, |(_, host)| host);
            rest.replacen(':', "/", 1)
        }
    };
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let mut parts = rest.split('/');
    let host = parts.next().filter(|host| !host.is_empty())?;
    let path = parts.collect::<Vec<_>>().join("/");
    (!path.is_empty()).then(|| format!("{host}/{path}").to_lowercase())
}

/// How the launch's repository classifies for contributor models.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct RepoClass {
    pub origin: Option<String>,
    pub scope: Option<ContributorScope>,
}

pub fn classify_repo(origin_url: Option<&str>, repos: &[ContributorRepo]) -> RepoClass {
    let origin = origin_url.and_then(normalize_origin);
    let scope = origin.as_deref().and_then(|origin| {
        repos
            .iter()
            .find(|repo| {
                normalize_origin(&format!("https://{}", repo.origin)).as_deref() == Some(origin)
            })
            .map(|repo| repo.scope)
    });
    RepoClass { origin, scope }
}

/// Why a contributor model may not run in this repo, or `None` when it may.
pub fn contributor_refusal(hints: &SelectionHints, repo: &RepoClass) -> Option<&'static str> {
    if hints.private {
        return Some("contributor, launch is --private");
    }
    match repo.scope {
        None => Some("contributor, repo not cleared"),
        Some(ContributorScope::OnRequest) if !hints.contributor => {
            Some("contributor, repo clears only on request; pass --contributor")
        }
        Some(_) => None,
    }
}

/// The `repo:` line of the selection block.
pub fn repo_summary(hints: &SelectionHints, repo: &RepoClass) -> String {
    let origin = repo.origin.as_deref().unwrap_or("no origin");
    let cleared = contributor_refusal(hints, repo).is_none();
    let verdict = if cleared {
        "contributor allowed"
    } else {
        "contributor refused"
    };
    let class = match (hints.private, repo.scope) {
        (true, _) => "private (--private)".to_string(),
        (false, None) => format!("private ({origin})"),
        (false, Some(scope)) => {
            let scope = match scope {
                ContributorScope::All => "all",
                ContributorScope::OnRequest => "on_request",
            };
            if cleared {
                format!("cleared ({origin}, {scope})")
            } else {
                format!("private ({origin}, {scope})")
            }
        }
    };
    format!("{class}; {verdict}")
}

/// What a launch records and prints about how its runner was chosen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SelectionReport {
    pub group: String,
    pub runner: String,
    /// unavailable preferred runners and their reasons when the group was a fallback.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback_from: Vec<(String, String)>,
    pub tier: usize,
    pub odds_percent: f64,
    pub repo: String,
    /// what the launch asked of selection; a replacement reselects under the
    /// same hints.
    #[serde(default, skip_serializing_if = "SelectionHints::is_empty")]
    pub hints: SelectionHints,
    /// one cell per provider among the eligible members.
    pub pace: Vec<String>,
    /// every drawable member with its odds in percent.
    pub odds: Vec<(String, f64)>,
}

impl SelectionReport {
    /// The block `tm run` and `--dry-run` print above the skip lines.
    pub fn render(&self) -> String {
        let odds = self
            .odds
            .iter()
            .map(|(runner, percent)| format!("{runner} {percent:.0}"))
            .collect::<Vec<_>>()
            .join("  ");
        format!(
            "runner: {} (group {}, tier {}, odds {:.0}%)\n  repo: {}\n  pace: {}\n  odds: {odds}",
            self.runner,
            self.group,
            self.tier,
            self.odds_percent,
            self.repo,
            self.pace.join(" | "),
        )
    }
}

/// One `provider ...` cell of the pace line.
pub fn pace_cell(label: &str, pace: PoolPace) -> String {
    match pace {
        PoolPace::Unmeasured => format!("{label} unmeasured"),
        PoolPace::Paused => format!("{label} paused"),
        PoolPace::Measured {
            ratio, horizon_ms, ..
        } if ratio.is_infinite() => {
            format!("{label} spent (H {}h)", horizon_ms / 3_600_000)
        }
        PoolPace::Measured {
            ratio, horizon_ms, ..
        } => format!("{label} F={ratio:.1} (H {}h)", horizon_ms / 3_600_000),
    }
}
