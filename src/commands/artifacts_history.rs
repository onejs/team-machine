//! `tm machine artifacts backfill --history`: compact redacted conversation history
//! for local sessions.

use std::collections::BTreeSet;
use std::io::BufReader;

use anyhow::{Context, Result};

use crate::artifacts::{self, RetentionBackup};
use crate::session::ScopeFilter;

const MAX_ERROR_LINES: usize = 20;

fn open_backup() -> Result<RetentionBackup> {
    artifacts::prepare_retention_backup(false)?
        .flatten()
        .context("artifact sync is disabled, so there is no history destination")
}

pub fn local(scope: Option<String>, dry_run: bool) -> Result<i32> {
    let mut backup = open_backup()?;
    let mut records = crate::session::list_records(ScopeFilter {
        scope: scope.as_deref(),
        all_scopes: scope.is_none(),
        include_exited: true,
    })?;
    let mut seen = BTreeSet::new();
    records.retain(|record| seen.insert(record.id.clone()));

    let (mut stored, mut already, mut live, mut missing, mut compact_bytes) = (0, 0, 0, 0, 0u64);
    let mut errors = Vec::new();
    for record in &records {
        if crate::session::is_record_live(record) {
            live += 1;
            continue;
        }
        if !record.events_path.exists() {
            missing += 1;
            continue;
        }
        let (_, manifest) = artifacts::manifest_for_session(&record.id)?;
        if manifest
            .last_sync
            .values()
            .any(|attempt| attempt.ok && attempt.remote_path.ends_with("events.jsonl.gz"))
        {
            already += 1;
            continue;
        }
        if dry_run {
            let file = std::fs::File::open(&record.events_path)?;
            compact_bytes += artifacts::compact_history(BufReader::new(file))?.gz.len() as u64;
            stored += 1;
            continue;
        }
        match artifacts::backup_history_before_retention(&record.id, &mut backup, false) {
            Ok(_) => stored += 1,
            Err(error) if errors.len() < MAX_ERROR_LINES => {
                errors.push(format!("{}: {error:#}", record.id));
            }
            Err(_) => {}
        }
    }
    let verb = if dry_run { "would store" } else { "stored" };
    println!(
        "history backfill: {} session(s); {verb} {stored}, already stored {already}, live {live}, no local log {missing}, failed {}{}",
        records.len(),
        errors.len(),
        if dry_run {
            format!(", compact bytes {compact_bytes}")
        } else {
            String::new()
        }
    );
    for error in &errors {
        println!("  - {error}");
    }
    Ok(i32::from(!errors.is_empty()))
}
