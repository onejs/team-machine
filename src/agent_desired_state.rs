//! durable desired runtime state (`running`|`stopped`) per managed agent id + machine (`plans/agents-and-teams.md` "Runtime controls").
//! stored beside the definitions so editing one cannot erase a stop decision; the reconciler never launches a stopped agent, even after a restart.
//! only explicit CLI controls (`tm profile start|stop|restart`) write here, not internal reconciler stops.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DesiredRuntimeState {
    Running,
    Stopped,
    Paused,
}

impl DesiredRuntimeState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Stopped => "stopped",
            Self::Paused => "paused",
        }
    }
}

impl std::fmt::Display for DesiredRuntimeState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DesiredStateEntry {
    desired: DesiredRuntimeState,
    updated_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DesiredStateFile {
    #[serde(default = "default_schema")]
    schema: u16,
    #[serde(default)]
    entries: BTreeMap<String, BTreeMap<String, DesiredStateEntry>>,
}

impl Default for DesiredStateFile {
    fn default() -> Self {
        Self {
            schema: default_schema(),
            entries: BTreeMap::new(),
        }
    }
}

fn default_schema() -> u16 {
    1
}

fn store_path() -> Result<PathBuf> {
    Ok(crate::paths::require_state_dir()?.join("agent-desired-state.json"))
}

fn lock_path() -> Result<PathBuf> {
    Ok(crate::paths::require_state_dir()?.join("agent-desired-state.lock"))
}

fn load_file() -> Result<DesiredStateFile> {
    let path = store_path()?;
    match fs::read(&path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(DesiredStateFile::default())
        }
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

/// absent means `running`: only an explicit stop creates a record.
pub fn get(agent_id: &str, machine_id: &str) -> Result<DesiredRuntimeState> {
    let file = load_file()?;
    Ok(file
        .entries
        .get(machine_id)
        .and_then(|agents| agents.get(agent_id))
        .map(|entry| entry.desired)
        .unwrap_or(DesiredRuntimeState::Running))
}

pub fn agents_in_state(machine_id: &str, desired: DesiredRuntimeState) -> Result<HashSet<String>> {
    let file = load_file()?;
    Ok(file
        .entries
        .get(machine_id)
        .map(|agents| {
            agents
                .iter()
                .filter(|(_, entry)| entry.desired == desired)
                .map(|(agent, _)| agent.clone())
                .collect()
        })
        .unwrap_or_default())
}

/// fails closed on a corrupt store rather than dropping other agents' decisions; callers record the stop before terminating, so a failure must abort it.
pub fn set(agent_id: &str, machine_id: &str, desired: DesiredRuntimeState) -> Result<()> {
    // concurrent `tm profile stop` invocations share this file, so the lock spans the whole read-modify-write (same shape as `Network::update_locked`).
    let lock = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_path()?)
        .context("open agent desired-state lock")?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;

        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(std::io::Error::last_os_error()).context("lock agent desired-state");
        }
    }
    let _held = lock;
    let path = store_path()?;
    let raw = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            serde_json::to_vec(&DesiredStateFile::default())?
        }
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    let mut file: DesiredStateFile =
        serde_json::from_slice(&raw).with_context(|| format!("parsing {}", path.display()))?;
    if file.schema != 1 {
        bail!("{} has unknown schema {}", path.display(), file.schema);
    }
    file.entries
        .entry(machine_id.to_string())
        .or_default()
        .insert(
            agent_id.to_string(),
            DesiredStateEntry {
                desired,
                updated_at_ms: crate::session::now_ms(),
            },
        );
    let json = serde_json::to_vec_pretty(&file).context("serialize agent desired-state")?;
    crate::paths::atomic_write_private(&path, &json)
}

pub fn this_machine_id() -> Result<String> {
    crate::machine::this_machine_id().context("machine identity is unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desired_state_round_trips_and_rejects_corrupt_storage() {
        {
            let _home = crate::machine::TempStateHome::new();
            set("global:operator", "mc-test", DesiredRuntimeState::Stopped).expect("record stop");
            assert_eq!(
                get("global:operator", "mc-test").expect("read stop"),
                DesiredRuntimeState::Stopped
            );
            assert_eq!(
                agents_in_state("mc-test", DesiredRuntimeState::Stopped).expect("list stops"),
                HashSet::from(["global:operator".to_string()])
            );
            // an unrelated agent on the same machine is unaffected.
            assert_eq!(
                get("global:other", "mc-test").expect("read other"),
                DesiredRuntimeState::Running
            );
            set("global:operator", "mc-test", DesiredRuntimeState::Running).expect("record start");
            assert_eq!(
                get("global:operator", "mc-test").expect("read start"),
                DesiredRuntimeState::Running
            );
            assert!(
                agents_in_state("mc-test", DesiredRuntimeState::Stopped)
                    .expect("list after start")
                    .is_empty()
            );
        }

        {
            let _home = crate::machine::TempStateHome::new();
            set("global:keeper", "mc-test", DesiredRuntimeState::Stopped).expect("record stop");
            fs::write(store_path().expect("store path"), "{not json").expect("corrupt store");
            assert!(get("global:keeper", "mc-test").is_err());
            // the write must fail rather than silently drop the keeper's decision.
            assert!(set("global:other", "mc-test", DesiredRuntimeState::Stopped).is_err());
        }
    }
}
