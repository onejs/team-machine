use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::paths;

/// Per-consumer cursor file under
/// `~/.team-machine/scopes/<scope>/cursors/<consumer>.json`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CursorFile {
    /// session_id -> last consumer cursor. context consumers store raw
    /// event-log seqs here; mailbox uses a sentinel key for message seqs.
    #[serde(default)]
    pub seen: BTreeMap<String, u64>,
}

fn cursor_path(scope: &str, consumer: &str) -> Result<PathBuf> {
    Ok(paths::scope_dir(scope)?
        .join("cursors")
        .join(format!("{}.json", sanitize(consumer))))
}

fn load(scope: &str, consumer: &str) -> Result<CursorFile> {
    let path = cursor_path(scope, consumer)?;
    match fs::read(&path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(CursorFile::default()),
        Err(err) => Err(err).with_context(|| format!("read {}", path.display())),
    }
}

fn save(scope: &str, consumer: &str, file: &CursorFile) -> Result<()> {
    let path = cursor_path(scope, consumer)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_vec_pretty(file).context("serialize cursor file")?;
    fs::write(&tmp, json)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn get(scope: &str, consumer: &str, session_id: &str) -> Result<u64> {
    Ok(load(scope, consumer)?
        .seen
        .get(session_id)
        .copied()
        .unwrap_or(0))
}

pub fn set(scope: &str, consumer: &str, session_id: &str, seq: u64) -> Result<()> {
    let mut file = load(scope, consumer)?;
    file.seen.insert(session_id.to_string(), seq);
    save(scope, consumer, &file)
}

fn sanitize(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    if out.is_empty() {
        "default".to_string()
    } else {
        out
    }
}
