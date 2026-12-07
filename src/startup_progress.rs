//! What a booting `tm serve` is doing before it can answer `/health`.
//!
//! The daemon's durable rehydration runs before it accepts requests. From
//! the outside a heavily loaded boot and a wedged one look identical.
//! A deployment that guesses how long that
//! phase should take is guessing about the machine, and it guesses wrong in the
//! expensive direction — Alder-24 needed ~75s to rehydrate thousands of sessions
//! and timelines, blew a fixed 45s gate, and had a healthy daemon rolled back.
//!
//! So the boot publishes what it is doing. A step counter that advances is
//! proof the process is working; a counter that stops advancing is a stalled
//! boot, whatever the machine's size. `crate::commands::daemon` watches this
//! file so every readiness wait is patient with work and prompt with wedges.
//!
//! The file is one small JSON object rewritten in place, so a crashed boot
//! leaves its last phase behind for triage rather than vanishing.

use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

/// Where a boot is, coarsely. Only [`Phase::Serving`] is terminal: past it the
/// listener is published and readiness is `/health`'s answer, not this file's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Process is up; identity, config, and the embedded store are opening.
    Starting,
    /// Rebuilding the derived store from durable sources. This is the phase
    /// that scales with how much history the machine holds.
    Rehydrating,
    /// Durable work is done; binding the listener and publishing `serve.info`.
    Binding,
    /// The listener is up. Readiness is decided by `/health` from here on.
    Serving,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartupProgress {
    /// The booting `tm serve` process.
    pub pid: u32,
    #[serde(default)]
    pub exec_restart: bool,
    /// Strictly increasing within one boot, and reset by the next one. An
    /// observer treats an advance as proof of work and a frozen counter as a
    /// stall; it never treats elapsed time as either.
    pub step: u64,
    pub phase: Phase,
    /// Human detail for triage, e.g. `1400/2700 sessions`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub updated_ms: u64,
}

/// This process's step counter. Every publish advances it, so a caller never
/// has to thread a counter through the boot to stay observably alive.
static STEP: AtomicU64 = AtomicU64::new(0);

/// Publish one observable step of this boot. Best effort: a boot must never
/// fail because its progress file could not be written.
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

/// Read the local daemon's published boot progress, if any. A missing or
/// unreadable file is simply "nothing observable", never an error: the caller's
/// job is to decide whether that absence is a stall.
pub fn load() -> Option<StartupProgress> {
    let path = crate::paths::startup_progress_path().ok()?;
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}
