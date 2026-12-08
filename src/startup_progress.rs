//! boot progress a booting `tm serve` publishes before it can answer `/health`.
//! a deployment cannot tell a loaded boot from a wedged one by elapsed time, so readiness waits watch this counter:
//! advancing means working, frozen means stalled. one small JSON file rewritten in place so a crashed boot leaves its last phase.

use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

/// Where a boot is, coarsely. Only [`Phase::Serving`] is terminal: past it the
/// listener is published and readiness is `/health`'s answer, not this file's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Starting,
    Rehydrating,
    Binding,
    Serving,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartupProgress {
    pub pid: u32,
    #[serde(default)]
    pub exec_restart: bool,
    /// strictly increasing within one boot. observers treat an advance as proof of work and never treat elapsed time as either.
    pub step: u64,
    pub phase: Phase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub updated_ms: u64,
}

static STEP: AtomicU64 = AtomicU64::new(0);

/// best effort: a boot must never fail because its progress file could not be written.
pub fn publish(phase: Phase, detail: Option<String>) {
    let step = STEP.fetch_add(1, Ordering::Relaxed) + 1;
    let progress = StartupProgress {
        pid: std::process::id(),
        exec_restart: true,
        step,
        phase,
        detail,
        updated_ms: crate::events::now_ms(),
    };
    let _ = write(&progress);
}

fn write(progress: &StartupProgress) -> anyhow::Result<()> {
    let path = crate::paths::startup_progress_path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("progress.tmp");
    std::fs::write(&tmp, serde_json::to_vec(progress)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// a missing or unreadable file means nothing observable, never an error.
pub fn load() -> Option<StartupProgress> {
    let path = crate::paths::startup_progress_path().ok()?;
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}
