//! model selection: the report a launch records about its runner, and the repo check that keeps contributor models out of private work.
//! the contract lives in specs/model-selection.md.

use serde::{Deserialize, Serialize};

use crate::accounts::PoolPace;
use crate::config_engine::{ContributorRepo, ContributorScope, RunnerOptionChoice};

/// What one launch asks of selection beyond its group: `--avoid`, `--need`,
/// `--private` and `--contributor`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SelectionHints {
    /// drop models carrying any of these catalog tags.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub avoid: Vec<String>,
    /// keep only models whose `good_for` lists every one of these words.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub need: Vec<String>,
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

    /// why `--avoid` or `--need` rules a model out, if it does.
    pub fn model_refusal(&self, model: Option<&RunnerOptionChoice>) -> Option<String> {
        if let Some(tag) =
            model.and_then(|model| model.tags.iter().find(|tag| self.avoid.contains(tag)))
        {
            return Some(format!("avoided, tagged {tag}"));
        }
        self.need
            .iter()
            .find(|word| !model.is_some_and(|model| model.good_for.contains(word)))
            .map(|word| format!("not listed as good for {word}"))
    }
}

/// credentials, scheme, port and `.git` are dropped so scp, https and ssh spellings of one repo compare equal.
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
    /// always 0. a session process keeps the build it started with, and builds before v0.1.75 cannot read a record without this field.
    #[serde(default)]
    #[schema(ignore)]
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
    pub fn render(&self) -> String {
        let odds = self
            .odds
            .iter()
            .map(|(runner, percent)| format!("{runner} {percent:.0}"))
            .collect::<Vec<_>>()
            .join("  ");
        format!(
            "runner: {} (group {}, odds {:.0}%)\n  repo: {}\n  pace: {}\n  odds: {odds}",
            self.runner,
            self.group,
            self.odds_percent,
            self.repo,
            self.pace.join(" | "),
        )
    }
}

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
