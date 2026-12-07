//! `tm machine artifacts backfill --history`: compact redacted conversation history
//! for local sessions, or for the legacy artifact bucket with its raw copies
//! removed once the compact copy is stored and read back.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{BufReader, Write};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::artifacts::{self, RetentionBackup};
use crate::session::ScopeFilter;

const MAX_ERROR_LINES: usize = 20;
const DELETE_BATCH: usize = 5000;
const PROGRESS_EVERY: usize = 2000;
const REPORT_EVERY: usize = 20000;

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

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Listed {
    path: String,
    size: u64,
}

#[derive(Default)]
struct LegacySession {
    has_events: bool,
    /// raw provider copies and everything under logs/, with sizes
    deletable: Vec<(String, u64)>,
    has_raw: bool,
}

#[derive(Default)]
struct HarnessStats {
    migrated: usize,
    compact_bytes: u64,
    freed_objects: usize,
    freed_bytes: u64,
    kept: usize,
    kept_bytes: u64,
}

#[derive(Default)]
struct Totals {
    done: usize,
    unreadable: usize,
    failed: usize,
    delete_failed: usize,
    harnesses: BTreeMap<String, HarnessStats>,
    pending_delete: Vec<String>,
    errors: Vec<String>,
}

struct Shared {
    queue: VecDeque<(String, LegacySession)>,
    total: usize,
    totals: Totals,
}

fn rclone_lines(rclone: &str, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new(rclone)
        .args(args)
        .output()
        .with_context(|| format!("run {rclone} {}", args.join(" ")))?;
    if !output.status.success() {
        bail!(
            "{rclone} {} exited with {}: {}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(output.stdout)
}

pub fn migrate_legacy(
    source: &str,
    scope: Option<String>,
    concurrency: usize,
    dry_run: bool,
    delete: bool,
) -> Result<i32> {
    let backup = open_backup()?;
    let rclone = backup.rclone().to_string();
    let dest = backup.remote()?.trim_end_matches('/').to_string();
    let source = source.trim_end_matches('/').to_string();

    let listing = rclone_lines(
        &rclone,
        &[
            "lsjson",
            "-R",
            "--files-only",
            "--fast-list",
            "--no-mimetype",
            "--no-modtime",
            &source,
        ],
    )?;
    let listed: Vec<Listed> = serde_json::from_slice(&listing).context("parse legacy listing")?;
    let mut sessions: BTreeMap<String, LegacySession> = BTreeMap::new();
    for object in listed {
        let parts: Vec<&str> = object.path.splitn(4, '/').collect();
        let [machine, session_scope, session, rest] = parts[..] else {
            continue;
        };
        if scope
            .as_deref()
            .is_some_and(|wanted| wanted != session_scope)
        {
            continue;
        }
        let entry = sessions
            .entry(format!("{machine}/{session_scope}/{session}"))
            .or_default();
        if rest == "logs/events.jsonl" {
            entry.has_events = true;
        }
        if rest.starts_with("raw/") {
            entry.has_raw = true;
        }
        if rest.starts_with("raw/") || rest.starts_with("logs/") {
            entry.deletable.push((object.path, object.size));
        }
    }
    sessions.retain(|_, session| session.has_events);

    let stored = rclone_lines(&rclone, &["lsf", "-R", "--files-only", &dest])?;
    let stored = String::from_utf8_lossy(&stored)
        .lines()
        .filter(|line| line.ends_with("/logs/events.jsonl.gz"))
        .count();

    let total = sessions.len();
    println!(
        "legacy history{}: {total} session(s) with events in {source}, {} already stored in {dest}, concurrency {concurrency}{}",
        if dry_run { " [dry-run]" } else { "" },
        stored,
        if delete && !dry_run {
            ", deleting replaced legacy objects"
        } else if delete {
            ", dry run keeps legacy objects"
        } else {
            ""
        }
    );
    let backup = Arc::new(Mutex::new(backup));
    let shared = Arc::new(Mutex::new(Shared {
        queue: sessions.into_iter().collect(),
        total,
        totals: Totals::default(),
    }));

    thread::scope(|threads| {
        for _ in 0..concurrency.min(total.max(1)) {
            threads.spawn(|| {
                loop {
                    let next = shared
                        .lock()
                        .expect("migration queue poisoned")
                        .queue
                        .pop_front();
                    let Some((key, session)) = next else { break };
                    let outcome =
                        migrate_session(&rclone, &source, &key, &session, &backup, dry_run);
                    let mut guard = shared.lock().expect("migration totals poisoned");
                    let total = guard.total;
                    record(&mut guard.totals, &session, outcome, delete, dry_run);
                    if !dry_run && guard.totals.pending_delete.len() >= DELETE_BATCH {
                        let batch = std::mem::take(&mut guard.totals.pending_delete);
                        if let Err(error) = delete_objects(&rclone, &source, &batch) {
                            guard.totals.delete_failed += 1;
                            push_error(
                                &mut guard.totals.errors,
                                format!("delete batch: {error:#}"),
                            );
                        }
                    }
                    if guard.totals.done.is_multiple_of(PROGRESS_EVERY) {
                        println!("legacy history progress: {}/{total}", guard.totals.done);
                    }
                    if guard.totals.done.is_multiple_of(REPORT_EVERY) {
                        print_report(&guard.totals, dry_run, None);
                    }
                }
            });
        }
    });

    let mut guard = shared.lock().expect("migration totals poisoned");
    let batch = std::mem::take(&mut guard.totals.pending_delete);
    if !dry_run
        && !batch.is_empty()
        && let Err(error) = delete_objects(&rclone, &source, &batch)
    {
        guard.totals.delete_failed += 1;
        push_error(&mut guard.totals.errors, format!("delete batch: {error:#}"));
    }
    let remaining = backup
        .lock()
        .expect("history budget poisoned")
        .remaining_bytes();
    print_report(&guard.totals, dry_run, remaining);
    Ok(exit_code(&guard.totals))
}

fn exit_code(totals: &Totals) -> i32 {
    i32::from(totals.failed + totals.unreadable + totals.delete_failed > 0)
}

enum Outcome {
    Unreadable(String),
    Failed {
        harness: String,
        error: String,
    },
    /// the compact history is stored (or, in a dry run, would be)
    Compacted {
        harness: String,
        gz_bytes: u64,
        replaces_legacy: bool,
    },
}

fn migrate_session(
    rclone: &str,
    source: &str,
    key: &str,
    session: &LegacySession,
    backup: &Mutex<RetentionBackup>,
    dry_run: bool,
) -> Outcome {
    let history = match artifacts::compact_remote_history(
        rclone,
        &format!("{source}/{key}/logs/events.jsonl"),
    ) {
        Ok(history) => history,
        Err(error) => return Outcome::Unreadable(format!("{key}: {error:#}")),
    };
    // raw provider copies are only expendable when the compact history holds
    // prose the harness itself reported; otherwise they may be the sole copy.
    let replaces_legacy = history.native_prose || !session.has_raw;
    if !dry_run && let Err(error) = artifacts::store_migrated_history(backup, &history, key) {
        return Outcome::Failed {
            harness: history.harness,
            error: format!("{key}: {error:#}"),
        };
    }
    Outcome::Compacted {
        harness: history.harness,
        gz_bytes: history.gz.len() as u64,
        replaces_legacy,
    }
}

fn record(
    totals: &mut Totals,
    session: &LegacySession,
    outcome: Outcome,
    delete: bool,
    dry_run: bool,
) {
    totals.done += 1;
    let legacy_bytes: u64 = session.deletable.iter().map(|(_, size)| size).sum();
    match outcome {
        Outcome::Unreadable(error) => {
            totals.unreadable += 1;
            push_error(&mut totals.errors, error);
        }
        Outcome::Failed { harness, error } => {
            totals.failed += 1;
            push_error(&mut totals.errors, error);
            let stats = totals.harnesses.entry(harness).or_default();
            stats.kept += 1;
            stats.kept_bytes += legacy_bytes;
        }
        Outcome::Compacted {
            harness,
            gz_bytes,
            replaces_legacy,
        } => {
            let stats = totals.harnesses.entry(harness).or_default();
            stats.migrated += 1;
            stats.compact_bytes += gz_bytes;
            if replaces_legacy {
                stats.freed_objects += session.deletable.len();
                stats.freed_bytes += legacy_bytes;
                if delete && !dry_run {
                    totals
                        .pending_delete
                        .extend(session.deletable.iter().map(|(path, _)| path.clone()));
                }
            } else {
                stats.kept += 1;
                stats.kept_bytes += legacy_bytes;
            }
        }
    }
}

fn delete_objects(rclone: &str, source: &str, paths: &[String]) -> Result<()> {
    let mut list = tempfile::NamedTempFile::new()?;
    for path in paths {
        writeln!(list, "{path}")?;
    }
    list.flush()?;
    let list_path = list.path().to_string_lossy().to_string();
    rclone_lines(
        rclone,
        &[
            "delete",
            source,
            "--files-from-raw",
            &list_path,
            "--transfers",
            "32",
            "--checkers",
            "32",
            "--retries",
            "3",
        ],
    )
    .map(drop)
}

fn push_error(errors: &mut Vec<String>, error: String) {
    if errors.len() < MAX_ERROR_LINES {
        errors.push(error);
    }
}

fn print_report(totals: &Totals, dry_run: bool, remaining: Option<u64>) {
    let (mut compact, mut freed, mut kept) = (0u64, 0u64, 0u64);
    println!(
        "{:<10} {:>8} {:>14} {:>14} {:>8} {:>14}",
        "harness", "stored", "compact_bytes", "freed_bytes", "kept", "kept_bytes"
    );
    for (harness, stats) in &totals.harnesses {
        println!(
            "{:<10} {:>8} {:>14} {:>14} {:>8} {:>14}",
            if harness.is_empty() {
                "(none)"
            } else {
                harness
            },
            stats.migrated,
            stats.compact_bytes,
            stats.freed_bytes,
            stats.kept,
            stats.kept_bytes
        );
        compact += stats.compact_bytes;
        freed += stats.freed_bytes;
        kept += stats.kept_bytes;
    }
    println!(
        "legacy history{}: {} session(s); compact {compact} bytes, legacy replaced {freed} bytes, legacy kept {kept} bytes, unreadable {}, failed {}, delete failed {}, budget left {}",
        if dry_run { " [dry-run]" } else { "" },
        totals.done,
        totals.unreadable,
        totals.failed,
        totals.delete_failed,
        remaining.map_or("unbounded".to_string(), |bytes| bytes.to_string())
    );
    for error in &totals.errors {
        println!("  - {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deletable_session() -> LegacySession {
        LegacySession {
            has_events: true,
            deletable: vec![("m/scope/session/logs/events.jsonl".to_string(), 10)],
            has_raw: true,
        }
    }

    fn compacted() -> Outcome {
        Outcome::Compacted {
            harness: "claude".to_string(),
            gz_bytes: 5,
            replaces_legacy: true,
        }
    }

    #[test]
    fn compacted_history_only_queues_replaced_archives_on_real_runs() {
        {
            let mut totals = Totals::default();
            record(&mut totals, &deletable_session(), compacted(), true, true);
            assert!(totals.pending_delete.is_empty());
        }

        {
            let mut totals = Totals::default();
            record(&mut totals, &deletable_session(), compacted(), true, false);
            assert_eq!(totals.pending_delete.len(), 1);
        }
    }
}
