use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tm_machine::storage::StalledVolume;

use crate::config_engine::MachinePolicy;

pub(crate) fn read(policy: &MachinePolicy) -> Vec<StalledVolume> {
    let mut configured = policy
        .storage_mounts
        .iter()
        .chain(policy.heavy_data_dir.as_ref())
        .chain(policy.worktree_root.as_ref())
        .peekable();
    if configured.peek().is_none() {
        return Vec::new();
    }
    let configured = configured
        .map(|path| PathBuf::from(crate::paths::expand_home(&path.to_string_lossy())))
        .collect::<Vec<_>>();
    let Some(mut stalled) = crate::paths::state_dir()
        .ok()
        .and_then(|dir| std::fs::read(dir.join("stalled-volumes.json")).ok())
        .and_then(|bytes| serde_json::from_slice::<Vec<StalledVolume>>(&bytes).ok())
    else {
        return Vec::new();
    };
    // ignore reports for storage that has since been removed from policy.
    stalled.retain(|volume| {
        configured
            .iter()
            .any(|path| path == Path::new(&volume.path))
    });
    stalled
}

pub(crate) fn apply_fallback(policy: &mut MachinePolicy, stalled: &[StalledVolume]) -> Result<()> {
    let Some(root) = policy
        .storage_fallback_root
        .as_ref()
        .filter(|_| !stalled.is_empty())
    else {
        return Ok(());
    };
    let root = PathBuf::from(crate::paths::expand_home(&root.to_string_lossy()));
    let worktrees = root.join("worktrees");
    std::fs::create_dir_all(&worktrees)
        .with_context(|| format!("create fallback storage root {}", worktrees.display()))?;
    policy.worktree_root = Some(worktrees);
    policy.heavy_data_dir = Some(root);
    policy.storage_mounts.clear();
    Ok(())
}

pub(crate) fn cwd_refusal(stalled: &[StalledVolume], cwd: &Path) -> Option<String> {
    let volume = stalled
        .iter()
        .find(|volume| cwd.starts_with(&volume.path))?;
    Some(format!(
        "cwd {} is on external volume {}, which is stalled",
        cwd.display(),
        volume.path
    ))
}
