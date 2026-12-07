//! One live holder per standing agent identity, enforced at the single spawn
//! seam every launch path passes through (the reconciler's managed executor,
//! `tm profile start`, `tm session resume`, startup recovery, respawn successors and a
//! plain `tm run --agent`).
//!
//! A standing agent's holder is the root session `tm send <agent>` reaches. A
//! helper is a subordinate launched beside a live holder (`tm run --agent
//! disk --parent-id <lead>`); it shares the binding but never owns the
//! identity. A record carries its role from the launch that created it, so a
//! resume cannot reclaim a holder role that a replacement took in the meantime:
//! a cascade stop followed by a managed relaunch and then a native resume of the
//! stopped run used to leave two holders. A launch reserves the identity under
//! a per-identity file lock, rechecks the live holders under it, and keeps the
//! lock until the new session has announced its id.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::commands::spawn::SpawnRequest;
use crate::config_engine::{AgentActivation, EffectiveConfigSnapshot, Placement};
use crate::home_layout::{AGENT_HOLDERS, LivePaths};
use crate::session_id::FileLock;

/// Set by respawn on a fresh replacement: the session it continues. That
/// session may still be live while the replacement launches, so it neither
/// counts as the holder nor blocks the launch, and the replacement keeps its role.
pub(crate) const SUCCEEDS_ENV: &str = "TM_AGENT_HOLDER_SUCCEEDS";

/// A launch can queue behind another launch of the same identity for as long
/// as that one takes to become ready.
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
    helper: bool,
    _lock: FileLock,
    layout: LivePaths,
}

impl Reservation {
    /// Record the launched session's role. Only helpers need a marker: a record
    /// without one is a holder, which is also what every session launched before
    /// markers existed was.
    pub(crate) fn mark(&self, session_id: &str) -> Result<()> {
        if self.helper {
            let path = helper_marker(&self.layout, session_id)?;
            std::fs::write(&path, b"")
                .with_context(|| format!("write helper marker {}", path.display()))?;
        }
        Ok(())
    }
}

fn helper_marker(layout: &LivePaths, session_id: &str) -> Result<PathBuf> {
    let directory = layout.path(AGENT_HOLDERS)?.join("helpers");
    std::fs::create_dir_all(&directory)
        .with_context(|| format!("create {}", directory.display()))?;
    Ok(directory.join(session_id))
}

pub(crate) fn is_helper(session_id: &str) -> bool {
    LivePaths::acquire()
        .and_then(|layout| Ok(helper_marker(&layout, session_id)?.exists()))
        .unwrap_or(false)
}

pub(crate) fn live_holder_sessions(
    qualified_id: &str,
) -> Result<Vec<crate::session::SessionRecord>> {
    Ok(crate::agents::live_agent_sessions(qualified_id)?
        .into_iter()
        .filter(|record| !is_helper(&record.id))
        .collect())
}

/// Reserve the holder identity for `request`, or `None` when its agent is not a
/// standing one. Manual agents run any number of instances.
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
    let layout = LivePaths::acquire()?;
    let lock_path = layout.path(AGENT_HOLDERS)?.join(format!(
        "{}.lock",
        crate::federation::sha256_hex(identity.as_bytes())
    ));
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
        _lock: lock,
        layout,
    }))
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}
