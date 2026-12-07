//! Launch hold for a standing agent whose only runners the provider refuses.
//!
//! A quota-wedged holder keeps its place until a successor is available. If
//! its wrapper exits first, a lone served probe turn can clear the recorded
//! refusal before the provider will serve real work. The hold defers a cold
//! launch until the recorded reset or a change to the agent's runner set.
//! `tm profile status` reports the hold while the agent is down.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct QuotaHold {
    pub agent: String,
    pub until_ms: u64,
    pub reason: String,
    /// the runner set the hold was made for; a different set lifts it.
    pub runners: String,
}

fn store_path() -> Result<PathBuf> {
    Ok(crate::paths::require_state_dir()?.join("agent-quota-holds.json"))
}

fn load_all() -> Result<BTreeMap<String, QuotaHold>> {
    let path = store_path()?;
    match fs::read(&path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

fn save_all(holds: &BTreeMap<String, QuotaHold>) -> Result<()> {
    let json = serde_json::to_vec_pretty(holds).context("serialize agent quota holds")?;
    crate::paths::atomic_write_private(&store_path()?, &json)
}

/// Hold `key` until `hold.until_ms`.
pub(crate) fn set(key: &str, hold: QuotaHold) -> Result<()> {
    let mut holds = load_all()?;
    holds.insert(key.to_string(), hold);
    save_all(&holds)
}

/// Drop `key`'s hold, returning whether one existed.
pub(crate) fn clear(key: &str) -> Result<bool> {
    let mut holds = load_all()?;
    let existed = holds.remove(key).is_some();
    if existed {
        save_all(&holds)?;
    }
    Ok(existed)
}

/// Every hold still ahead of `now_ms`, keyed by agent session key.
pub(crate) fn active(now_ms: u64) -> Result<BTreeMap<String, QuotaHold>> {
    let mut holds = load_all()?;
    holds.retain(|_, hold| hold.until_ms > now_ms);
    Ok(holds)
}
