//! In-memory inventory of accepted local `POST /api/spawn` operations.
//!
//! Tokened attempts settle through durable receipts
//! (`crate::launch_attempt`); untokened ones had no pre-session record at
//! all, so a caller whose reply never arrived could not tell "still
//! preparing" from "never arrived". This registry tracks every accepted
//! local spawn from handler entry (before its first await) through detached
//! launch ownership, tokened or not, with minimal snapshot fields and no
//! payload secrets. It is memory-only: a restart clears it, and an empty
//! list means "no tracked active spawns", never universal absence.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Refuse new tracking past this many live entries, loudly, instead of
/// silently dropping or truncating.
pub(crate) const MAX_ACTIVE_SPAWNS: usize = 128;

/// What this inventory does and does not cover. Served verbatim so a reader
/// never mistakes an empty list for proof nothing is launching.
pub(crate) const COVERAGE: &str = "local-spawn-inventory-v1: accepted POST /api/spawn operations from handler entry through detached launch ownership, in memory since daemon start; no retroactive coverage of older binaries or launches that began before tracking; an empty list means no tracked active spawns, never universal absence";

/// Where one accepted operation currently sits.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SpawnPhase {
    Accepted,
    Preparing,
    Launching,
}

/// Minimal pre-session snapshot. Fingerprints and digests only: never a full
/// command, env, bearer, or key.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub(crate) struct SpawnSnapshot {
    pub attempt_id: String,
    pub phase: SpawnPhase,
    /// the slow step preparation is in now, when it has named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub started_at_ms: u64,
    pub has_launch_token: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_token_digest: Option<String>,
    pub command_fingerprint: String,
}

/// Authenticated read model for `GET /api/spawn/inventory`. Identity and
/// coverage ride along so partial or unsupported coverage stays explicit.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub(crate) struct SpawnInventoryResponse {
    pub coverage: String,
    pub machine_id: String,
    pub daemon_started_at_ms: u64,
    pub tracking_since_ms: u64,
    pub spawns: Vec<SpawnSnapshot>,
}

/// Explicit overflow refusal. Rendered as a 503, never a silent truncation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InventoryFull {
    pub limit: usize,
}

impl std::fmt::Display for InventoryFull {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "local spawn inventory is full ({} active operations); retry after running launches settle instead of assuming absence",
            self.limit
        )
    }
}

impl std::error::Error for InventoryFull {}

struct Inner {
    entries: HashMap<String, SpawnSnapshot>,
    next: u64,
}

/// Shared registry held on `AppState`. `std::sync::Mutex` (never held across
/// an await) so the guard stays `Send` and can move to the launch thread.
pub(crate) struct SpawnInventory {
    inner: Mutex<Inner>,
}

pub(crate) type SharedSpawnInventory = Arc<SpawnInventory>;

impl SpawnInventory {
    pub(crate) fn shared() -> SharedSpawnInventory {
        Arc::new(SpawnInventory {
            inner: Mutex::new(Inner {
                entries: HashMap::new(),
                next: 0,
            }),
        })
    }

    /// Record one accepted operation before its first await. Fails loudly at
    /// [`MAX_ACTIVE_SPAWNS`] instead of truncating.
    pub(crate) fn track(
        self: Arc<Self>,
        started_at_ms: u64,
        has_launch_token: bool,
        launch_token_digest: Option<String>,
        command_fingerprint: String,
    ) -> Result<ActiveSpawn, InventoryFull> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.entries.len() >= MAX_ACTIVE_SPAWNS {
            return Err(InventoryFull {
                limit: MAX_ACTIVE_SPAWNS,
            });
        }
        inner.next += 1;
        let attempt_id = format!("lsi-{:06}", inner.next);
        inner.entries.insert(
            attempt_id.clone(),
            SpawnSnapshot {
                attempt_id: attempt_id.clone(),
                phase: SpawnPhase::Accepted,
                detail: None,
                started_at_ms,
                has_launch_token,
                launch_token_digest,
                command_fingerprint,
            },
        );
        Ok(ActiveSpawn {
            inventory: Some(Arc::clone(&self)),
            attempt_id,
        })
    }

    /// Every live snapshot, oldest first. Errors instead of truncating when
    /// the registry somehow exceeds its bound.
    pub(crate) fn snapshot(&self) -> Result<Vec<SpawnSnapshot>, InventoryFull> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.entries.len() > MAX_ACTIVE_SPAWNS {
            return Err(InventoryFull {
                limit: MAX_ACTIVE_SPAWNS,
            });
        }
        let mut snapshots: Vec<SpawnSnapshot> = inner.entries.values().cloned().collect();
        snapshots.sort_by(|a, b| {
            (a.started_at_ms, &a.attempt_id).cmp(&(b.started_at_ms, &b.attempt_id))
        });
        Ok(snapshots)
    }

    fn remove(&self, attempt_id: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.entries.remove(attempt_id);
        }
    }

    fn set_phase(&self, attempt_id: &str, phase: SpawnPhase) {
        if let Ok(mut inner) = self.inner.lock()
            && let Some(entry) = inner.entries.get_mut(attempt_id)
        {
            entry.phase = phase;
            entry.detail = None;
        }
    }

    fn set_detail(&self, attempt_id: &str, detail: String) {
        if let Ok(mut inner) = self.inner.lock()
            && let Some(entry) = inner.entries.get_mut(attempt_id)
        {
            entry.detail = Some(detail);
        }
    }
}

/// The daemon's hold on one tracked operation. Dropping it without
/// [`ActiveSpawn::finish`] (an early return, a panic, handler cancellation
/// before the launch thread takes ownership) releases the entry, so a dead
/// operation never lingers. Moving it into the launch closure transfers
/// ownership: caller disconnect can no longer erase surviving work.
pub(crate) struct ActiveSpawn {
    inventory: Option<SharedSpawnInventory>,
    attempt_id: String,
}

impl ActiveSpawn {
    pub(crate) fn set_phase(&self, phase: SpawnPhase) {
        if let Some(inventory) = &self.inventory {
            inventory.set_phase(&self.attempt_id, phase);
        }
    }

    pub(crate) fn set_detail(&self, detail: String) {
        if let Some(inventory) = &self.inventory {
            inventory.set_detail(&self.attempt_id, detail);
        }
    }

    /// The operation ended (a session id was announced or the launch
    /// failed): remove the entry and disarm the drop.
    pub(crate) fn finish(mut self) {
        if let Some(inventory) = self.inventory.take() {
            inventory.remove(&self.attempt_id);
        }
    }
}

impl Drop for ActiveSpawn {
    fn drop(&mut self) {
        if let Some(inventory) = self.inventory.take() {
            inventory.remove(&self.attempt_id);
        }
    }
}

/// Opaque digest of a launch token's presence. The raw token never leaves
/// the request; only this digest is observable.
pub(crate) fn launch_token_digest(token: &str) -> String {
    crate::federation::sha256_hex(token.as_bytes())
}

/// Fingerprint over the spawn selectors (command, runner, agent, group).
/// Equal selectors share a fingerprint; the fingerprint reveals nothing else.
pub(crate) fn command_fingerprint(
    command: &[String],
    runner: Option<&str>,
    agent: Option<&str>,
    group: Option<&str>,
) -> String {
    fn push_field(out: &mut Vec<u8>, tag: &str, value: &str) {
        out.extend_from_slice(tag.as_bytes());
        out.push(0);
        out.extend_from_slice(&(value.len() as u64).to_le_bytes());
        out.extend_from_slice(value.as_bytes());
        out.push(0);
    }

    let mut canonical = Vec::new();
    for arg in command {
        push_field(&mut canonical, "cmd", arg);
    }
    if let Some(runner) = runner {
        push_field(&mut canonical, "runner", runner);
    }
    if let Some(agent) = agent {
        push_field(&mut canonical, "agent", agent);
    }
    if let Some(group) = group {
        push_field(&mut canonical, "group", group);
    }
    crate::federation::sha256_hex(&canonical)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_fingerprint() -> String {
        command_fingerprint(
            &["sh".to_string(), "-c".to_string(), "true".to_string()],
            None,
            None,
            None,
        )
    }

    #[test]
    fn spawn_snapshots_refuse_unsafe_size_and_secret_payloads() {
        {
            let inventory = SpawnInventory::shared();
            let mut guards = Vec::new();
            for index in 0..MAX_ACTIVE_SPAWNS {
                guards.push(
                    inventory
                        .clone()
                        .track(index as u64, false, None, fixture_fingerprint())
                        .expect("track within bound"),
                );
            }
            let refused = inventory
                .clone()
                .track(999, false, None, fixture_fingerprint());
            assert!(
                refused.is_err(),
                "past-bound tracking must be refused, never truncated"
            );
            // the full set is still served; nothing was silently dropped.
            let visible = inventory.snapshot().expect("bounded snapshot serves");
            assert_eq!(visible.len(), MAX_ACTIVE_SPAWNS);
            for guard in guards {
                guard.finish();
            }
            assert!(inventory.snapshot().expect("snapshot").is_empty());
        }

        {
            let secret_command =
                "curl -H 'X-Fixture-Credential: fixture-secret-value' https://example.invalid"
                    .to_string();
            let fingerprint = command_fingerprint(
                &[secret_command.clone()],
                Some("runner-fixture"),
                None,
                None,
            );
            let inventory = SpawnInventory::shared();
            let guard = inventory
                .clone()
                .track(
                    3,
                    true,
                    Some(launch_token_digest("lt-fixture-absent")),
                    fingerprint,
                )
                .expect("track");
            let visible = inventory.snapshot().expect("snapshot");
            let encoded = serde_json::to_vec(&visible).expect("serialize");
            let text = String::from_utf8(encoded).expect("utf8");
            assert!(
                !text.contains("fixture-secret-value"),
                "no raw secret may be observable:\n{text}"
            );
            assert!(
                !text.contains("lt-fixture-absent"),
                "no raw token may be observable:\n{text}"
            );
            assert!(visible[0].launch_token_digest.is_some());
            guard.finish();
        }
    }
}
