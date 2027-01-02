//! One live holder per standing agent identity, enforced at the single spawn seam every launch path
//! passes through. A standing agent's holder is the root session `tm send <agent>` reaches; a helper
//! launched beside a live holder (`tm run --agent disk --parent-id <lead>`) shares the binding but never
//! owns the identity. A record carries its role from the launch that created it, so a resume cannot
//! reclaim a role a replacement took. A launch reserves the identity under a per-identity file lock,
//! rechecks live holders, and keeps the lock until the new session has announced its id.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::commands::spawn::SpawnRequest;
use crate::config_engine::{AgentActivation, EffectiveConfigSnapshot, Placement};
use crate::home_layout::AGENT_HOLDERS;
use crate::session_id::FileLock;

/// Set by respawn on a fresh replacement: the session it continues. That
/// session may still be live while the replacement launches, so it neither
/// counts as the holder nor blocks the launch, and the replacement keeps its role.
pub(crate) const SUCCEEDS_ENV: &str = "TM_AGENT_HOLDER_SUCCEEDS";

const LOCK_WAIT: Duration = Duration::from_secs(180);

/// The identity already has a live holder. The managed executor treats this as
/// "already satisfied"; every other launch path reports it.
#[derive(Debug)]
pub(crate) struct HolderExists {
    pub agent: String,
    pub holder: String,
}

impl std::fmt::Display for HolderExists {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "profile `{}` already has live session `{}`; not launching a second holder",
            self.agent, self.holder
        )
    }
}

impl std::error::Error for HolderExists {}

pub(crate) struct Reservation {
    pub(crate) holder: Option<String>,
    helper: bool,
    _lock: FileLock,
}

impl Reservation {
    /// record the launched session's role. only helpers carry a marker; a record without one is a holder.
    pub(crate) fn mark(&self, session_id: &str) -> Result<()> {
        if self.helper {
            let path = helper_marker(session_id)?;
            std::fs::write(&path, b"")
                .with_context(|| format!("write helper marker {}", path.display()))?;
        }
        Ok(())
    }
}

fn helper_marker(session_id: &str) -> Result<PathBuf> {
    let directory = AGENT_HOLDERS.prepare()?.join("helpers");
    std::fs::create_dir_all(&directory)
        .with_context(|| format!("create {}", directory.display()))?;
    Ok(directory.join(session_id))
}

pub(crate) fn is_helper(session_id: &str) -> bool {
    helper_marker(session_id).is_ok_and(|marker| marker.exists())
}

pub(crate) fn live_holder_sessions(
    qualified_id: &str,
) -> Result<Vec<crate::session::SessionRecord>> {
    Ok(crate::agents::live_agent_sessions(qualified_id)?
        .into_iter()
        .filter(|record| !is_helper(&record.id))
        .collect())
}

/// another machine's live holder of a role, kept on the network host's disk: after a restart or a
/// dropped link its sessions are missing, which does not mean the role is free.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PeerHolder {
    pub session: String,
    pub machine: String,
}

fn peer_holders_path() -> Result<PathBuf> {
    Ok(AGENT_HOLDERS.prepare()?.join("peers.json"))
}

pub(crate) fn peer_holders() -> Result<BTreeMap<String, PeerHolder>> {
    let path = peer_holders_path()?;
    match std::fs::read(&path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

/// record the holders peers report now. a known holder stays until its machine has reported without
/// it, which `unproven` decides.
pub(crate) fn update_peer_holders(
    mut live: BTreeMap<String, PeerHolder>,
    unproven: impl Fn(&str, &PeerHolder) -> bool,
) -> Result<BTreeMap<String, PeerHolder>> {
    let known = peer_holders()?;
    // between a respawn's stop and its launch, a peer's helper must not take the role.
    live.retain(|agent, _| {
        known.contains_key(agent) || !crate::commands::respawn::agent_respawn_in_flight(agent)
    });
    for (agent, holder) in &known {
        if unproven(agent, holder) {
            live.entry(agent.clone()).or_insert_with(|| holder.clone());
        }
    }
    if live != known {
        save_peer_holders(&live)?;
    }
    Ok(live)
}

/// a stop a person asked for also frees the role from a machine that never came back.
pub(crate) fn forget_peer_holder(qualified_id: &str) -> Result<()> {
    let mut holders = peer_holders()?;
    if holders.remove(qualified_id).is_some() {
        save_peer_holders(&holders)?;
    }
    Ok(())
}

fn save_peer_holders(holders: &BTreeMap<String, PeerHolder>) -> Result<()> {
    crate::paths::atomic_write_private(&peer_holders_path()?, &serde_json::to_vec_pretty(holders)?)
}

/// reserve the holder identity for `request`, or `None` for a manual agent (any number of instances).
pub(crate) fn reserve(
    request: &SpawnRequest,
    snapshot: &EffectiveConfigSnapshot,
    config_context: &Path,
) -> Result<Option<Reservation>> {
    let Some(agent) = request
        .agent
        .as_deref()
        .and_then(|reference| snapshot.resolve_agent(reference))
    else {
        return Ok(None);
    };
    let lifecycle = &agent.value.definition.lifecycle;
    if lifecycle.activation == AgentActivation::Manual {
        return Ok(None);
    }
    let qualified = agent.qualified_id.as_str();
    // a global identity is the agent itself; a project identity is the agent in
    // one project, the way the reconciler keys it.
    let project = (lifecycle.activation == AgentActivation::ProjectActive
        || lifecycle.placement == Placement::Project)
        .then(|| canonical(&crate::git::toplevel(config_context).unwrap_or(config_context.into())));
    let identity = format!(
        "{qualified}\n{}",
        project.as_deref().unwrap_or(Path::new("")).display()
    );

    let continued = request
        .adopt_session_id
        .as_deref()
        .or_else(|| request.env.get(SUCCEEDS_ENV).map(String::as_str));
    let identity = crate::federation::sha256_hex(identity.as_bytes());
    let lock_path = AGENT_HOLDERS.prepare()?.join(format!("{identity}.lock"));
    let deadline = Instant::now() + LOCK_WAIT;
    let lock = loop {
        if let Some(lock) = FileLock::try_acquire(&lock_path)? {
            break lock;
        }
        if Instant::now() >= deadline {
            bail!(
                "another launch of agent `{qualified}` still holds its identity reservation; this request launched nothing, retry once that one settles"
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    };

    if request.lifecycle_managed
        && lifecycle.placement == Placement::Network
        && let Some(peer) = peer_holders()?.remove(qualified)
    {
        return Err(HolderExists {
            agent: qualified.to_owned(),
            holder: peer.session,
        }
        .into());
    }

    let holder = live_holder_sessions(qualified)?.into_iter().find(|record| {
        Some(record.id.as_str()) != continued
            && project
                .as_deref()
                .is_none_or(|root| canonical(crate::session::config_resolution_cwd(record)) == root)
    });
    // finish can be revoked during grace, but a replacement launched then
    // must not inherit a helper role after the holder exits.
    if continued.is_none()
        && let Some(holder) = holder
            .as_ref()
            .filter(|record| record.finished_at_ms.is_some())
    {
        return Err(HolderExists {
            agent: qualified.to_owned(),
            holder: holder.id.clone(),
        }
        .into());
    }
    let helper = match continued {
        Some(id) => is_helper(id),
        // an unmanaged launch beside a live holder is a helper; the first one
        // with no holder becomes the holder, as the reconciler already counts it.
        None => !request.lifecycle_managed && holder.is_some(),
    };
    if !helper {
        if let Some(holder) = holder {
            return Err(HolderExists {
                agent: qualified.to_owned(),
                holder: holder.id,
            }
            .into());
        }
        // a respawn stops the old holder before it launches the new one; in that
        // gap a launch that is not the respawn itself would add a second holder.
        if continued.is_none() && crate::commands::respawn::agent_respawn_in_flight(qualified) {
            bail!("profile `{qualified}` is being respawned; its replacement is the holder");
        }
    }
    Ok(Some(Reservation {
        helper,
        holder: if helper {
            None
        } else {
            // a new definition at the same path must not inherit an old grant.
            std::fs::metadata(&agent.path)
                .and_then(|m| m.created())
                .ok()
                .map(|created| {
                    crate::federation::sha256_hex(
                        format!("{identity}\n{}\n{created:?}", agent.path.display()).as_bytes(),
                    )
                })
        },
        _lock: lock,
    }))
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peer_keeps_its_role_until_it_reports_without_it() {
        let _home = crate::machine::TempStateHome::new();
        let role = "global:owner".to_string();
        let held = BTreeMap::from([(
            role.clone(),
            PeerHolder {
                session: "s100".into(),
                machine: "mc-peer".into(),
            },
        )]);
        update_peer_holders(held.clone(), |_, _| false).unwrap();
        // the host restarted and the peer has not reported yet: launching here made a second owner.
        assert_eq!(
            update_peer_holders(BTreeMap::new(), |_, holder| holder.machine == "mc-peer").unwrap(),
            held
        );
        assert_eq!(peer_holders().unwrap(), held);
        assert!(
            update_peer_holders(BTreeMap::new(), |_, _| false)
                .unwrap()
                .is_empty()
        );
    }
}
