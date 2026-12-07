//! Caller-side memory of peers whose startup just failed.
//!
//! When automatic placement retries a confirmed startup failure on the next
//! candidate, the failed machine is recorded here for the configured
//! `placement.startup_failure_block_ms`. Later placements from this machine
//! treat it as ineligible with the recorded reason, so a broken peer
//! (alpha-24's denied external volume) does not win every placement until it
//! recovers. Each fresh failure re-records, so the block lasts until the
//! machine launches successfully; an explicit `--machine` bypasses it, since
//! a deliberate choice outranks this memory. Zero disables the block.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Cap on one stored reason. Startup errors can carry stderr tails; the file
/// stays small while keeping enough to diagnose the block.
const MAX_STORED_REASON_CHARS: usize = 2000;

/// Cap on the reason shown in a placement decision. Dry-run listings stay
/// readable; the full text lives in the blocker file.
const MAX_DISPLAY_REASON_CHARS: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BlockerEntry {
    reason: String,
    expires_at_ms: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct BlockerFile {
    #[serde(default)]
    blockers: BTreeMap<String, BlockerEntry>,
}

fn blocker_path() -> Result<PathBuf> {
    crate::home_layout::PLACEMENT_BLOCKERS.path()
}

fn load() -> BlockerFile {
    let Ok(path) = blocker_path() else {
        return BlockerFile::default();
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return BlockerFile::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn store(file: &BlockerFile) -> Result<()> {
    let path = blocker_path()?;
    let bytes = serde_json::to_vec(file).context("encode placement blockers")?;
    crate::paths::atomic_write_private(&path, &bytes)
}

fn prune(file: &mut BlockerFile, now_ms: u64) {
    file.blockers
        .retain(|_, entry| entry.expires_at_ms > now_ms);
}

/// The configured block window for `cwd`: `placement.startup_failure_block_ms`,
/// zero when unconfigured or unreadable (no block).
pub(crate) fn configured_ttl_ms(cwd: Option<&std::path::Path>) -> u64 {
    let cwd = cwd
        .map(|p| p.to_path_buf())
        .or_else(|| std::env::current_dir().ok());
    cwd.and_then(|cwd| crate::config_engine::runtime_snapshot(&cwd).ok())
        .and_then(|snapshot| {
            snapshot
                .engine
                .as_ref()
                .map(|engine| engine.value.placement.startup_failure_block_ms)
        })
        .unwrap_or(0)
}

/// Record a confirmed startup failure on `machine_id` for `ttl_ms`.
/// Zero disables the block: the failure is not recorded. Every fresh
/// failure re-records, so a still-broken machine stays blocked.
pub(crate) fn record(machine_id: &str, reason: &str, ttl_ms: u64) -> Result<()> {
    if ttl_ms == 0 {
        return Ok(());
    }
    record_with_expiry(
        machine_id,
        reason,
        crate::events::now_ms().saturating_add(ttl_ms),
    )
}

pub(crate) fn record_with_expiry(machine_id: &str, reason: &str, expires_at_ms: u64) -> Result<()> {
    let mut file = load();
    file.blockers.insert(
        machine_id.to_string(),
        BlockerEntry {
            reason: truncate(reason, MAX_STORED_REASON_CHARS),
            expires_at_ms,
        },
    );
    prune(&mut file, crate::events::now_ms());
    store(&file)
}

/// Live blocks as machine id to recorded reason. Expired entries are pruned
/// from the file when any are found.
pub(crate) fn active(now_ms: u64) -> BTreeMap<String, String> {
    let mut file = load();
    let before = file.blockers.len();
    prune(&mut file, now_ms);
    if file.blockers.len() != before {
        let _ = store(&file);
    }
    file.blockers
        .into_iter()
        .map(|(machine, entry)| (machine, entry.reason))
        .collect()
}

/// Exclude blocked machines from an automatic placement decision, moving the
/// choice to the next eligible candidate. An explicitly named machine is
/// never blocked: a deliberate `--machine` outranks this memory.
pub(crate) fn apply_to_decision(
    decision: &mut crate::placement::PlacementDecision,
    explicit: Option<&str>,
    now_ms: u64,
) {
    let blockers = active(now_ms);
    if blockers.is_empty() {
        return;
    }
    for candidate in &mut decision.candidates {
        let Some(reason) = blockers.get(&candidate.machine_id) else {
            continue;
        };
        if explicit.is_some_and(|wanted| candidate.matches(wanted)) {
            continue;
        }
        candidate.eligible = false;
        candidate.reason = format!(
            "startup failed recently, blocked from automatic placement: {}",
            truncate(reason, MAX_DISPLAY_REASON_CHARS)
        );
    }
    let chosen_usable = decision.chosen_machine_id.as_deref().is_some_and(|chosen| {
        decision
            .candidates
            .iter()
            .any(|candidate| candidate.machine_id == chosen && candidate.eligible)
    });
    if !chosen_usable {
        decision.chosen_machine_id = decision
            .candidates
            .iter()
            .find(|candidate| candidate.eligible)
            .map(|candidate| candidate.machine_id.clone());
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    if line.chars().count() <= max_chars {
        return line.to_string();
    }
    let kept: String = line.chars().take(max_chars).collect();
    format!("{kept}...")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decision() -> crate::placement::PlacementDecision {
        crate::placement::PlacementDecision {
            chosen_machine_id: Some("alpha-24".to_string()),
            candidates: vec![
                crate::placement::RankedCandidate {
                    machine_id: "alpha-24".to_string(),
                    label: "alpha-24".to_string(),
                    eligible: true,
                    score: Some(9.0),
                    target_cwd: None,
                    execution_target: None,
                    group_tier: None,
                    load_per_core: None,
                    operating_system: None,
                    reason: "best".to_string(),
                },
                crate::placement::RankedCandidate {
                    machine_id: "m32635".to_string(),
                    label: "m32635".to_string(),
                    eligible: true,
                    score: Some(5.0),
                    target_cwd: None,
                    execution_target: None,
                    group_tier: None,
                    load_per_core: None,
                    operating_system: None,
                    reason: "second".to_string(),
                },
            ],
        }
    }

    #[test]
    fn a_recorded_startup_failure_blocks_automatic_placement_until_it_expires() {
        let _home = crate::machine::TempStateHome::new();
        let now = crate::events::now_ms();
        record("alpha-24", "harness startup timed out", 600_000).expect("record blocker");
        assert!(
            active(now)
                .get("alpha-24")
                .is_some_and(|reason| reason.contains("timed out")),
            "a recorded failure blocks the machine"
        );

        let mut automatic = decision();
        apply_to_decision(&mut automatic, None, now);
        assert!(
            !automatic.candidates[0].eligible,
            "automatic placement skips the blocked machine"
        );
        assert!(
            automatic.candidates[0]
                .reason
                .contains("harness startup timed out"),
            "the block names its cause: {}",
            automatic.candidates[0].reason
        );
        assert_eq!(
            automatic.chosen_machine_id.as_deref(),
            Some("m32635"),
            "the choice moves to the next eligible candidate"
        );

        let mut explicit = decision();
        apply_to_decision(&mut explicit, Some("alpha-24"), now);
        assert!(
            explicit.candidates[0].eligible,
            "an explicit --machine bypasses the block"
        );
        assert_eq!(explicit.chosen_machine_id.as_deref(), Some("alpha-24"));

        record_with_expiry("alpha-24", "harness startup timed out", 1).expect("expire blocker");
        assert!(
            active(now).get("alpha-24").is_none(),
            "an expired block no longer excludes the machine"
        );
        let mut recovered = decision();
        apply_to_decision(&mut recovered, None, now);
        assert!(recovered.candidates[0].eligible);
        assert_eq!(recovered.chosen_machine_id.as_deref(), Some("alpha-24"));
    }
}
