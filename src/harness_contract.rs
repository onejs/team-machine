//! native global instruction paths shared by context and launch boundaries.
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

use crate::accounts::{AccountAdapter, AccountProvider};
use crate::harness::Harness;
use anyhow::{Context, Result, bail};

pub(crate) const MAX_CONTRACT_BYTES: usize = 24_000;

pub(crate) fn instruction_path(
    harness: Harness,
    env: &BTreeMap<String, String>,
) -> Result<Option<PathBuf>> {
    if matches!(harness, Harness::Shell | Harness::Other) {
        return Ok(None);
    }
    let home = PathBuf::from(
        env.get("HOME")
            .context("global contract: HOME is not set")?,
    );
    let configured = |key: &str, default: PathBuf| {
        env.get(key)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or(default)
    };
    let xdg = configured("XDG_CONFIG_HOME", home.join(".config"));
    let path = match harness {
        Harness::Claude => configured("CLAUDE_CONFIG_DIR", home.join(".claude")).join("CLAUDE.md"),
        Harness::Codex => configured("CODEX_HOME", home.join(".codex")).join("AGENTS.md"),
        Harness::Grok => configured("GROK_HOME", home.join(".grok")).join("AGENTS.md"),
        Harness::Agy => home.join(".gemini/config/AGENTS.md"),
        Harness::Muse => xdg.join("muse/AGENTS.md"),
        Harness::OpenCode => {
            configured("OPENCODE_CONFIG_DIR", xdg.join("opencode")).join("AGENTS.md")
        }
        Harness::Pi => configured("PI_CODING_AGENT_DIR", home.join(".pi/agent")).join("AGENTS.md"),
        Harness::Fx => home.join(".fx/AGENTS.md"),
        Harness::Shell | Harness::Other => unreachable!(),
    };
    validate_path(&path)?;
    Ok(Some(path))
}

fn effective_path(harness: Harness, env: &BTreeMap<String, String>) -> Result<Option<PathBuf>> {
    let Some(mut path) = instruction_path(harness, env)? else {
        return Ok(None);
    };
    if harness == Harness::Codex {
        let override_path = path.with_file_name("AGENTS.override.md");
        match read_contract_bytes(&override_path) {
            Ok(bytes) if !bytes.iter().all(u8::is_ascii_whitespace) => path = override_path,
            Ok(_) => {}
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && fs::symlink_metadata(&override_path).is_err() => {}
            Err(e) => {
                return Err(e).with_context(|| {
                    format!(
                        "read global contract override {}; run tm context apply",
                        override_path.display()
                    )
                });
            }
        }
    }
    Ok(Some(path))
}

fn validate_path(path: &Path) -> Result<()> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        bail!(
            "global contract path must be absolute without parent traversal: {}",
            path.display()
        );
    }
    let mut parent = path.parent();
    while let Some(p) = parent {
        match fs::symlink_metadata(p) {
            Ok(m) if m.file_type().is_symlink() || !m.is_dir() => bail!(
                "global contract parent is not a plain directory: {}",
                p.display()
            ),
            Ok(_) => break,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => parent = p.parent(),
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("inspect global contract parent {}", p.display()));
            }
        }
    }
    Ok(())
}

pub(crate) fn ambient_environment() -> BTreeMap<String, String> {
    std::env::vars().collect()
}

pub(crate) fn account_instruction_path(
    provider: &AccountProvider,
    root: &str,
) -> Result<Option<PathBuf>> {
    let harness = match provider.adapter() {
        AccountAdapter::Claude => Harness::Claude,
        AccountAdapter::Codex => Harness::Codex,
        AccountAdapter::Agy => Harness::Agy,
        AccountAdapter::Grok => Harness::Grok,
        AccountAdapter::Muse => Harness::Muse,
        AccountAdapter::Opencode => Harness::OpenCode,
        AccountAdapter::Unsupported => return Ok(None),
    };
    let mut env = ambient_environment();
    env.insert(provider.home_env(), root.to_string());
    if harness == Harness::Muse {
        env.extend(crate::accounts::muse_profile_env(root));
    }
    // opencode credentials live in a data root, independently of native rules.
    instruction_path(harness, &env)
}

pub(crate) fn destinations(files: &BTreeMap<String, Vec<u8>>) -> Result<BTreeSet<PathBuf>> {
    destinations_with(files, false)
}

/// Account projections for applying a verified bundle on a peer whose current
/// engine does not load. The bundle carries the engine bytes that heal it, so
/// projections fall back to those bytes instead of refusing the deploy.
/// Staged candidate validation still fails loudly on a genuinely invalid
/// result, so this only ever bridges a healable gap.
pub(crate) fn destinations_lenient(files: &BTreeMap<String, Vec<u8>>) -> Result<BTreeSet<PathBuf>> {
    destinations_with(files, true)
}

fn destinations_with(
    files: &BTreeMap<String, Vec<u8>>,
    lenient: bool,
) -> Result<BTreeSet<PathBuf>> {
    let env = ambient_environment();
    let home = PathBuf::from(env.get("HOME").context("HOME is not set")?);
    let mut paths = BTreeSet::new();
    for harness in [
        Harness::Claude,
        Harness::Codex,
        Harness::Grok,
        Harness::Agy,
        Harness::Muse,
        Harness::OpenCode,
        Harness::Pi,
        Harness::Fx,
    ] {
        paths.insert(instruction_path(harness, &env)?.context("missing native contract mapping")?);
        // defaults remain managed when apply is invoked from an account profile.
        let defaults = BTreeMap::from([("HOME".to_string(), home.to_string_lossy().into_owned())]);
        paths.insert(
            instruction_path(harness, &defaults)?.context("missing default contract mapping")?,
        );
    }
    for entry in fs::read_dir(&home)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == ".codex" || name.starts_with(".codex-") {
            if !entry.file_type()?.is_dir() {
                bail!(
                    "Codex profile is not a directory: {}",
                    entry.path().display()
                );
            }
            paths.insert(entry.path().join("AGENTS.md"));
        }
    }
    let report = crate::config_engine::load_from_roots(&crate::paths::config_dir()?, None);
    let accounts = match report.snapshot {
        Some(snapshot) => snapshot
            .engine
            .as_ref()
            .map(|e| e.value.accounts.clone())
            .unwrap_or_default(),
        None if lenient => Default::default(),
        None => bail!("cannot enumerate contract accounts: global engine is invalid"),
    };
    let mut account_config = serde_json::json!({ "accounts": accounts });
    // a pending fleet.json defines newly registered accounts before the transaction writes them.
    let written = crate::paths::config_dir()?.join(crate::account_credentials::REGISTRY_SOURCE);
    if let Some(bytes) = files.get(&written.to_string_lossy().to_string()) {
        let document: serde_json::Value = serde_json::from_slice(bytes)?;
        if let Some(patch) = document.get("accounts") {
            crate::tree::merge(
                &mut account_config,
                serde_json::json!({ "accounts": patch }),
                true,
            );
        }
    }
    let accounts: crate::config_engine::AccountsSettings = account_config
        .as_object_mut()
        .and_then(|config| config.remove("accounts"))
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();
    for (name, provider_accounts) in accounts.providers {
        let provider = AccountProvider::parse(&name)?;
        for (_, account) in provider_accounts.accounts {
            let configured = account.home.to_string_lossy();
            let expanded = crate::accounts::expand_configured_account_home(&configured)?;
            let root = match provider.resolve_home(&expanded) {
                Ok(root) => root,
                Err(error)
                    if error.chain().any(|cause| {
                        cause
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
                    }) =>
                {
                    if configured.starts_with("~/") {
                        expanded
                    } else {
                        continue;
                    }
                }
                Err(error) => return Err(error),
            };
            if let Some(path) = account_instruction_path(&provider, &root)? {
                paths.insert(path);
            }
        }
    }
    for path in &paths {
        validate_path(path)?;
    }
    Ok(paths)
}

pub(crate) fn verify(
    harness: Harness,
    command: &[OsString],
    env: &BTreeMap<String, String>,
) -> Result<Option<Vec<u8>>> {
    if matches!(harness, Harness::Shell | Harness::Other) {
        return Ok(None);
    }
    // apply rewrites managed files and then the applied record under this lock;
    // reading both outside it can see the new file against the old record.
    let _apply = crate::global_context::ContextLock::acquire_announcing(
        "apply",
        std::time::Duration::from_secs(120),
    )?;
    let machine = crate::machine::Machine::load_or_init()?;
    let Some(applied) = crate::global_context::load_applied_for(machine.id())? else {
        if crate::global_context::load_desired_for(machine.id())?.is_some()
            || crate::global_context::manifest_path()?.try_exists()?
        {
            bail!("no applied global contract; run tm context apply");
        }
        return Ok(None);
    };
    let Some(path) = effective_path(harness, env)? else {
        return Ok(None);
    };
    let suppresses = command.iter().any(|arg| {
        matches!(
            (harness, arg.to_str()),
            (Harness::Claude, Some("--bare"))
                | (Harness::Codex, Some("--ignore-rules"))
                | (Harness::Pi, Some("--no-context-files" | "-nc"))
        )
    });
    if suppresses {
        bail!("launch disables the global contract; remove the rule suppression option");
    }
    let globals: Vec<_> = applied
        .entries
        .iter()
        .filter(|e| e.kind == "prompts" && e.item == "global")
        .collect();
    let digests: BTreeSet<_> = globals.iter().map(|e| e.sha256.as_str()).collect();
    if digests.len() != 1 {
        bail!("applied global contract is missing or ambiguous; run tm context apply");
    }
    let expected = globals[0].sha256.as_str();
    match read_matching(&path, expected) {
        Err(error)
            if format!("{error:#}").starts_with("stale global contract")
                && managed_restore_target(&path, &globals).is_some_and(|(target, entry)| {
                    crate::global_context::restore_drifted_contract(&target, entry).is_ok()
                }) =>
        {
            Ok(Some(read_matching(&path, expected)?))
        }
        result => Ok(Some(result?)),
    }
}

fn managed_restore_target<'a>(
    path: &Path,
    globals: &[&'a crate::global_context::SnapshotEntry],
) -> Option<(PathBuf, &'a crate::global_context::SnapshotEntry)> {
    let entry = *globals.iter().find(|e| Path::new(&e.path) == path)?;
    if !fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Some((path.to_path_buf(), entry));
    }
    let canon = fs::canonicalize(path).ok()?;
    let target = *globals.iter().find(|e| {
        !fs::symlink_metadata(&e.path).is_ok_and(|m| m.file_type().is_symlink())
            && (Path::new(&e.path) == canon
                || fs::canonicalize(&e.path).ok().as_deref() == Some(canon.as_path()))
    })?;
    Some((PathBuf::from(&target.path), target))
}

pub(crate) fn verify_prepared(
    harness: Harness,
    env: &BTreeMap<String, String>,
    verified: &[u8],
) -> Result<()> {
    if let Some(path) = effective_path(harness, env)? {
        read_matching(&path, &crate::global_context::sha256_hex(verified))?;
    }
    Ok(())
}

pub(crate) fn read_matching(path: &Path, expected: &str) -> Result<Vec<u8>> {
    let bytes = read_contract_bytes(path).with_context(|| {
        format!(
            "read global contract {}; run tm context apply",
            path.display()
        )
    })?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        bail!(
            "global contract {} is empty; run tm context apply",
            path.display()
        );
    }
    let actual = crate::global_context::sha256_hex(&bytes);
    if actual != expected {
        // plan compares the file with the desired contract; this compares it with the
        // applied record, which only apply advances, so they can disagree.
        bail!(
            "stale global contract {}: file sha256 {} differs from applied record {}; run tm context apply (tm context plan compares with the desired contract, so it can show this file unchanged while the applied record is behind; if apply refuses on another file's conflict, resolve that conflict first)",
            path.display(),
            &actual[..12],
            &expected[..12]
        );
    }
    Ok(bytes)
}

fn read_contract_bytes(path: &Path) -> std::io::Result<Vec<u8>> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_CONTRACT_BYTES as u64 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "global contract must be a regular file within native rule limits",
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_CONTRACT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_CONTRACT_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "global contract exceeds native rule limits",
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::global_context::SnapshotEntry;

    fn entry(path: &Path) -> SnapshotEntry {
        SnapshotEntry {
            target_id: String::new(),
            local_projection: false,
            path: path.to_string_lossy().into_owned(),
            sha256: "abc".into(),
            source: "prompts/global.md".into(),
            item: "global".into(),
            set: "base".into(),
            kind: "prompts".into(),
            bytes: 10,
            executable: false,
        }
    }

    #[test]
    fn managed_restore_target_accepts_managed_files_and_links_and_rejects_shadows() {
        let dir = tempfile::tempdir().unwrap();
        let codex = dir.path().join(".codex");
        let linked = dir.path().join(".codex-example-app");
        let foreign = dir.path().join("foreign");
        fs::create_dir_all(&codex).unwrap();
        fs::create_dir_all(&linked).unwrap();
        fs::create_dir_all(&foreign).unwrap();

        let primary = codex.join("AGENTS.md");
        let link = linked.join("AGENTS.md");
        let override_file = codex.join("AGENTS.override.md");
        let foreign_file = foreign.join("AGENTS.md");
        let outside = dir.path().join("outside.md");

        fs::write(&primary, "contract\n").unwrap();
        fs::write(&override_file, "shadow\n").unwrap();
        fs::write(&foreign_file, "foreign\n").unwrap();
        fs::write(&outside, "outside\n").unwrap();
        std::os::unix::fs::symlink(&primary, &link).unwrap();

        let e_primary = entry(&primary);
        let e_link = entry(&link);
        let globals = vec![&e_primary, &e_link];

        let (target, resolved) = managed_restore_target(&primary, &globals).unwrap();
        assert_eq!(target, primary);
        assert_eq!(resolved.path, e_primary.path);

        let (target, resolved) = managed_restore_target(&link, &globals).unwrap();
        assert_eq!(target, primary);
        assert_eq!(resolved.path, e_primary.path);

        assert!(managed_restore_target(&override_file, &globals).is_none());
        assert!(managed_restore_target(&foreign_file, &globals).is_none());

        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        assert!(managed_restore_target(&link, &globals).is_none());
    }
}
