//! Deterministic, loud retention for ended-session PTY storage.
//!
//! Deletion is intentionally armed by one reviewed `retention apply <plan-id>`.
//! Until then the daemon continuously computes and surfaces the plan, but does
//! not remove history. The reviewed plan fingerprints the complete storage
//! snapshot so apply aborts if liveness, sizes, mtimes, or policy changed.

use crate::home_layout::{HomeFile, PENDING_PTY_LOGS, PENDING_SESSION_LOGS, RETENTION_INDEX};

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::session::{self, ScopeFilter};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct RetentionPolicy {
    #[serde(default)]
    pub session_log_retention_days: u64,
    pub retention_days: u64,
    pub disk_budget_mb: u64,
    #[serde(default)]
    pub unused_log_grace_ms: u64,
}

impl RetentionPolicy {
    fn from_config(config: &Config) -> Self {
        Self {
            retention_days: config.terminal.retention_days,
            session_log_retention_days: config.terminal.session_log_retention_days,
            disk_budget_mb: config.terminal.disk_budget_mb,
            unused_log_grace_ms: config.terminal.unused_log_grace_ms,
        }
    }

    fn retention_ms(&self) -> u64 {
        self.retention_days.saturating_mul(24 * 60 * 60 * 1000)
    }

    fn budget_bytes(&self) -> u64 {
        self.disk_budget_mb.saturating_mul(1024 * 1024)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReapReason {
    Age,
    Budget,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct RetentionVictim {
    pub session_id: String,
    pub path: String,
    pub bytes: u64,
    pub mtime_ms: u64,
    pub reason: ReapReason,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct LocalLogSnapshot {
    #[schema(value_type = String)]
    pub path: PathBuf,
    pub bytes: u64,
    pub mtime_ms: u64,
    pub inode: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct SessionLogVictim {
    pub session_id: String,
    pub exited_at_ms: u64,
    pub events: Option<LocalLogSnapshot>,
    pub run: Option<LocalLogSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct RetentionPlan {
    #[serde(default)]
    pub session_log_victims: Vec<SessionLogVictim>,
    pub plan_id: String,
    pub generated_at_ms: u64,
    pub policy: RetentionPolicy,
    pub total_bytes: u64,
    pub live_bytes: u64,
    pub live_count: usize,
    pub ended_bytes: u64,
    pub ended_count: usize,
    pub fresh_bytes: u64,
    pub fresh_count: usize,
    pub over_budget_bytes: u64,
    pub victim_count: usize,
    pub reclaim_bytes: u64,
    pub oldest_retained_at_ms: Option<u64>,
    pub protected_live_count: usize,
    pub protected_fresh_count: usize,
    pub victims: Vec<RetentionVictim>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct RetentionReport {
    pub policy: Option<RetentionPolicy>,
    /// False until a reviewed plan has been applied once. While false the
    /// background daemon only plans and reports; it never deletes.
    pub armed: bool,
    pub scan_at_ms: Option<u64>,
    pub total_bytes: u64,
    pub live_bytes: u64,
    pub live_count: usize,
    pub ended_bytes: u64,
    pub ended_count: usize,
    pub over_budget_bytes: u64,
    pub planned_victim_count: usize,
    pub planned_reclaim_bytes: u64,
    pub oldest_retained_at_ms: Option<u64>,
    pub protected_live_count: usize,
    pub protected_fresh_count: usize,
    pub plan_id: Option<String>,
    pub last_sweep_at_ms: Option<u64>,
    pub last_reclaimed_bytes: u64,
    pub last_reclaimed_count: usize,
    pub last_error: Option<String>,
}

impl RetentionReport {
    pub fn over_budget(&self) -> bool {
        self.over_budget_bytes > 0
    }

    pub fn has_error(&self) -> bool {
        self.last_error
            .as_ref()
            .is_some_and(|error| !error.is_empty())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReapedMarkerState {
    Prepared,
    Complete,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct PtyReapedMarker {
    pub state: ReapedMarkerState,
    pub at_ms: u64,
    pub reason: ReapReason,
    pub reclaimed_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RetentionState {
    #[serde(default)]
    armed: bool,
    #[serde(default)]
    report: RetentionReport,
}

#[derive(Debug, Clone, Serialize)]
struct PlanFingerprint<'a> {
    policy: &'a RetentionPolicy,
    victims: &'a [RetentionVictim],
    session_log_victims: &'a [SessionLogVictim],
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct PtyLogEntry {
    session_id: String,
    path: PathBuf,
    size: u64,
    mtime_ms: u64,
    live: bool,
    fresh: bool,
}

impl PtyLogEntry {
    fn eligible(&self) -> bool {
        !self.live && !self.fresh
    }

    fn history_backup_narrowed(&self) -> bool {
        self.path
            .parent()
            .filter(|directory| directory.ends_with("logs"))
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .and_then(|scope| scope.to_str())
            .is_some_and(|scope| history_backup_narrowed(scope, &self.session_id))
    }
}

fn history_backup_narrowed(scope: &str, session_id: &str) -> bool {
    use crate::artifacts::{ArtifactKind, SyncNarrowing};

    // unreadable narrowing still fails at backup, where the error is reported.
    SyncNarrowing::read(scope, session_id).is_ok_and(|narrowing| {
        narrowing.is_some_and(|narrowing| narrowing.covers(ArtifactKind::Transformed))
    })
}

pub fn build_plan() -> Result<RetentionPlan> {
    build_plan_inner(false)?.context("foreground retention scan deferred")
}

fn build_plan_inner(yield_to_quiet: bool) -> Result<Option<RetentionPlan>> {
    let config = Config::load()?;
    let policy = RetentionPolicy::from_config(&config);
    let live = session::list_stored_live_records(ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })?;
    let unregistered = with_inventory(|db| {
        let mut statement = db.prepare("SELECT 1 FROM pty_logs WHERE path = ?1")?;
        let mut unregistered = Vec::new();
        for record in &live {
            if !statement.exists([record.pty_log_path.to_string_lossy().as_ref()])? {
                unregistered.push(record.pty_log_path.clone());
            }
        }
        Ok(unregistered)
    })?;
    for paths in unregistered.chunks(64) {
        with_inventory(|db| {
            let transaction = db.transaction()?;
            for path in paths {
                insert_pty_log(&transaction, path)?;
            }
            transaction.commit()?;
            Ok(())
        })?;
    }
    let live_ids = live.into_iter().map(|record| record.id).collect();
    let now_ms = session::now_ms();
    let Some(entries) = enumerate_pty_logs(
        &live_ids,
        now_ms,
        policy.unused_log_grace_ms,
        yield_to_quiet,
    )?
    else {
        return Ok(None);
    };
    let Some(logs) = session_log_victims(&live_ids, &policy, now_ms, yield_to_quiet)? else {
        return Ok(None);
    };
    let mut plan = plan_from_entries(policy, entries, now_ms);
    plan.reclaim_bytes += logs
        .iter()
        .flat_map(|victim| [&victim.events, &victim.run])
        .flatten()
        .map(|log| log.bytes)
        .sum::<u64>();
    plan.victim_count += logs.len();
    plan.session_log_victims = logs;
    plan.plan_id = crate::federation::sha256_hex(&serde_json::to_vec(&PlanFingerprint {
        policy: &plan.policy,
        victims: &plan.victims,
        session_log_victims: &plan.session_log_victims,
    })?);
    Ok(Some(plan))
}

fn plan_from_entries(
    policy: RetentionPolicy,
    mut entries: Vec<PtyLogEntry>,
    now_ms: u64,
) -> RetentionPlan {
    entries.sort_by(|a, b| {
        a.mtime_ms
            .cmp(&b.mtime_ms)
            .then_with(|| a.path.cmp(&b.path))
    });
    let total_bytes = entries.iter().map(|entry| entry.size).sum::<u64>();
    let live_bytes = entries
        .iter()
        .filter(|entry| entry.live)
        .map(|entry| entry.size)
        .sum();
    let live_count = entries.iter().filter(|entry| entry.live).count();
    let ended_bytes = total_bytes.saturating_sub(live_bytes);
    let ended_count = entries.len().saturating_sub(live_count);
    let fresh_bytes = entries
        .iter()
        .filter(|entry| !entry.live && entry.fresh)
        .map(|entry| entry.size)
        .sum();
    let fresh_count = entries
        .iter()
        .filter(|entry| !entry.live && entry.fresh)
        .count();

    let retention_ms = policy.retention_ms();
    let budget_bytes = policy.budget_bytes();
    // budget is enforced against the ended backlog, not the whole store: live-session logs change every sub-second, so counting them would churn the victim set (and the plan id) and a reviewed plan would never apply.
    let over_budget_bytes = if budget_bytes == 0 {
        0
    } else {
        ended_bytes.saturating_sub(budget_bytes)
    };
    let mut selected: HashMap<PathBuf, ReapReason> = HashMap::new();
    let mut removed_bytes = 0_u64;

    if retention_ms > 0 {
        for entry in entries.iter().filter(|entry| {
            entry.eligible()
                && now_ms.saturating_sub(entry.mtime_ms) >= retention_ms
                && !entry.history_backup_narrowed()
        }) {
            selected.insert(entry.path.clone(), ReapReason::Age);
            removed_bytes = removed_bytes.saturating_add(entry.size);
        }
    }

    if budget_bytes > 0 {
        let mut remaining_over = ended_bytes
            .saturating_sub(removed_bytes)
            .saturating_sub(budget_bytes);
        for entry in &entries {
            if remaining_over == 0 {
                break;
            }
            if !entry.eligible()
                || selected.contains_key(&entry.path)
                || entry.history_backup_narrowed()
            {
                continue;
            }
            selected.insert(entry.path.clone(), ReapReason::Budget);
            removed_bytes = removed_bytes.saturating_add(entry.size);
            remaining_over = remaining_over.saturating_sub(entry.size);
        }
    }

    let victims = entries
        .iter()
        .filter_map(|entry| {
            selected.get(&entry.path).map(|reason| RetentionVictim {
                session_id: entry.session_id.clone(),
                path: entry.path.display().to_string(),
                bytes: entry.size,
                mtime_ms: entry.mtime_ms,
                reason: *reason,
            })
        })
        .collect::<Vec<_>>();
    let reclaim_bytes = victims.iter().map(|victim| victim.bytes).sum();
    let oldest_retained_at_ms = entries
        .iter()
        .filter(|entry| !selected.contains_key(&entry.path))
        .map(|entry| entry.mtime_ms)
        .min();
    // fingerprint the policy and the concrete victim set only (path, bytes, mtime of each ended, non-fresh log we will delete), so any change to a file we intend to remove or to set membership invalidates a reviewed plan, while live sessions writing their logs do not perturb the id.
    let fingerprint = serde_json::to_vec(&PlanFingerprint {
        policy: &policy,
        victims: &victims,
        session_log_victims: &[],
    })
    .unwrap_or_default();
    let plan_id = crate::federation::sha256_hex(&fingerprint);

    RetentionPlan {
        session_log_victims: Vec::new(),
        plan_id,
        generated_at_ms: now_ms,
        policy,
        total_bytes,
        live_bytes,
        live_count,
        ended_bytes,
        ended_count,
        fresh_bytes,
        fresh_count,
        over_budget_bytes,
        victim_count: victims.len(),
        reclaim_bytes,
        oldest_retained_at_ms,
        protected_live_count: live_count,
        protected_fresh_count: fresh_count,
        victims,
    }
}

fn insert_session_log(db: &Connection, path: &Path) -> Result<()> {
    db.execute(
        "INSERT INTO session_logs(path, cache_revision) VALUES (?1, randomblob(16))
         ON CONFLICT(path) DO UPDATE SET exited_at_ms = NULL, cache_revision = excluded.cache_revision",
        [path.to_string_lossy().as_ref()],
    )?;
    Ok(())
}

fn local_log_snapshot(path: &Path) -> Result<Option<LocalLogSnapshot>> {
    use std::os::unix::fs::MetadataExt;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("stat {}", path.display())),
    };
    if !metadata.is_file() {
        bail!("session log is not a regular file: {}", path.display());
    }
    Ok(Some(LocalLogSnapshot {
        path: path.to_path_buf(),
        bytes: metadata.len(),
        mtime_ms: metadata
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis() as u64,
        inode: metadata.ino(),
    }))
}

fn session_log_snapshot(record: &session::SessionRecord) -> Result<SessionLogVictim> {
    let expected = crate::paths::events_path(&record.scope, &record.id)?;
    if record.events_path != expected {
        bail!("session event source is outside its owner-scoped path");
    }
    let run = expected.with_file_name(format!("{}.run.log", record.id));
    Ok(SessionLogVictim {
        session_id: record.id.clone(),
        exited_at_ms: record.exited_at_ms.context("session has no exit time")?,
        events: local_log_snapshot(&expected)?,
        run: local_log_snapshot(&run)?,
    })
}

fn session_logs_old(
    record: &session::SessionRecord,
    policy: &RetentionPolicy,
    now_ms: u64,
) -> bool {
    let age = policy.session_log_retention_days.saturating_mul(86_400_000);
    age > 0
        && matches!(record.state, crate::state::State::Exited)
        && record
            .exited_at_ms
            .is_some_and(|ended| now_ms.saturating_sub(ended) >= age)
}

struct SessionLogExitUpdate {
    path: String,
    cache_revision: Option<Vec<u8>>,
    exited_at_ms: Option<u64>,
}

fn flush_session_log_exit_times(updates: &[SessionLogExitUpdate]) -> Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    with_inventory(|db| {
        let transaction = db.transaction()?;
        let mut statement = transaction.prepare_cached(
            "UPDATE session_logs SET exited_at_ms = ?2 WHERE path = ?1 AND cache_revision IS ?3",
        )?;
        for update in updates {
            let value = update
                .exited_at_ms
                .map(|ms| i64::try_from(ms).unwrap_or(i64::MAX));
            statement.execute(params![update.path, value, update.cache_revision])?;
        }
        drop(statement);
        transaction.commit()?;
        Ok(())
    })
}

const ORPHAN_SESSION_LOG_SENTINEL: u64 = i64::MAX as u64;

fn warn_unreadable_session_log_once(
    raw_path: &str,
    cache_revision: &Option<Vec<u8>>,
    id: &str,
    error: &anyhow::Error,
) {
    type WarnedKey = (String, Option<Vec<u8>>);
    static WARNED: LazyLock<Mutex<HashSet<WarnedKey>>> =
        LazyLock::new(|| Mutex::new(HashSet::new()));
    let mut warned = WARNED.lock().unwrap_or_else(|e| e.into_inner());
    if warned.len() >= 4096 {
        warned.clear();
    }
    if warned.insert((raw_path.to_owned(), cache_revision.clone())) {
        tracing::warn!(session_id = id, %error, "retaining logs without a readable session record");
    }
}

fn session_log_victims(
    live: &HashSet<String>,
    policy: &RetentionPolicy,
    now_ms: u64,
    yield_to_quiet: bool,
) -> Result<Option<Vec<SessionLogVictim>>> {
    let age = policy.session_log_retention_days.saturating_mul(86_400_000);
    if age == 0 {
        return Ok(Some(Vec::new()));
    }
    let cutoff = now_ms
        .checked_sub(age)
        .map(|ms| i64::try_from(ms).unwrap_or(i64::MAX));
    let candidates = with_inventory(|db| {
        let mut statement = db.prepare(
            "WITH candidates AS MATERIALIZED (
                SELECT path, exited_at_ms, cache_revision FROM session_logs WHERE exited_at_ms IS NULL
                UNION ALL
                SELECT path, exited_at_ms, cache_revision FROM session_logs WHERE exited_at_ms <= ?1
            )
            SELECT path, exited_at_ms, cache_revision FROM candidates ORDER BY path",
        )?;
        let rows = statement.query_map([cutoff], |row| {
            let path: String = row.get(0)?;
            let exited: Option<i64> = row.get(1)?;
            let cache_revision: Option<Vec<u8>> = row.get(2)?;
            Ok((
                path,
                exited.and_then(|v| u64::try_from(v).ok()),
                cache_revision,
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let mut quiet_check = QuietCheck::new(yield_to_quiet);
    let mut victims = Vec::new();
    let mut exit_updates = Vec::new();
    for (raw_path, cached_exited, cache_revision) in candidates {
        if quiet_check.deferred() {
            return Ok(None);
        }
        let path = PathBuf::from(&raw_path);
        let Some(id) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".events.jsonl"))
        else {
            continue;
        };
        if live.contains(id) {
            continue;
        }
        let record = match session::load_record(id) {
            Ok(record) => record,
            Err(error) => {
                let run_path = path.with_file_name(format!("{id}.run.log"));
                let events = local_log_snapshot(&path)?;
                let run = local_log_snapshot(&run_path)?;
                if events.is_none() && run.is_none() {
                    with_inventory(|db| {
                        db.execute(
                            "DELETE FROM session_logs WHERE path = ?1 AND cache_revision IS ?2",
                            params![raw_path, cache_revision],
                        )?;
                        Ok(())
                    })?;
                    continue;
                }
                let fresh = [&events, &run]
                    .into_iter()
                    .flatten()
                    .any(|log| now_ms.saturating_sub(log.mtime_ms) < policy.unused_log_grace_ms);
                if fresh {
                    continue;
                }
                warn_unreadable_session_log_once(&raw_path, &cache_revision, id, &error);
                if error.downcast_ref::<session::SessionNotFound>().is_some()
                    && cached_exited != Some(ORPHAN_SESSION_LOG_SENTINEL)
                {
                    exit_updates.push(SessionLogExitUpdate {
                        path: raw_path.clone(),
                        cache_revision: cache_revision.clone(),
                        exited_at_ms: Some(ORPHAN_SESSION_LOG_SENTINEL),
                    });
                    if exit_updates.len() == 64 {
                        flush_session_log_exit_times(&exit_updates)?;
                        exit_updates.clear();
                    }
                }
                continue;
            }
        };
        let authoritative_exited = matches!(record.state, crate::state::State::Exited)
            .then_some(record.exited_at_ms)
            .flatten();
        if record.events_path != path {
            continue;
        }
        if authoritative_exited != cached_exited {
            exit_updates.push(SessionLogExitUpdate {
                path: raw_path.clone(),
                cache_revision: cache_revision.clone(),
                exited_at_ms: authoritative_exited,
            });
            if exit_updates.len() == 64 {
                flush_session_log_exit_times(&exit_updates)?;
                exit_updates.clear();
            }
        }
        if !session_logs_old(&record, policy, now_ms) || session::is_record_live(&record) {
            continue;
        }
        let victim = session_log_snapshot(&record)?;
        if victim.events.is_none() && victim.run.is_none() {
            with_inventory(|db| {
                db.execute(
                    "DELETE FROM session_logs WHERE path = ?1 AND cache_revision IS ?2",
                    params![raw_path, cache_revision],
                )?;
                Ok(())
            })?;
            continue;
        }
        if [&victim.events, &victim.run]
            .into_iter()
            .flatten()
            .any(|log| now_ms.saturating_sub(log.mtime_ms) < policy.unused_log_grace_ms)
            || history_backup_narrowed(&record.scope, id)
        {
            continue;
        }
        victims.push(victim);
    }
    flush_session_log_exit_times(&exit_updates)?;
    Ok(Some(victims))
}

fn validate_session_log_victim(victim: &SessionLogVictim, policy: &RetentionPolicy) -> Result<()> {
    let record = session::load_record(&victim.session_id)?;
    if session::is_record_live_fresh(&record)
        || !session_logs_old(&record, policy, session::now_ms())
        || session_log_snapshot(&record)? != *victim
    {
        bail!(
            "session log victim {} changed or became live before deletion; aborting sweep",
            victim.session_id
        );
    }
    Ok(())
}

// measurements feed planning only; every victim is measured again before deletion.
const PTY_MEASUREMENT_MAX_AGE_MS: u64 = 3_600_000;

struct PtyMeasurementUpdate {
    path: PathBuf,
    revision: Option<[u8; 16]>,
    measurement: Option<(u64, u64)>,
}

fn flush_pty_measurements(updates: &[PtyMeasurementUpdate], now_ms: u64) -> Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    with_inventory(|db| {
        let transaction = db.transaction()?;
        let mut statement = transaction.prepare_cached(
            "UPDATE pty_logs SET measured_at_ms = ?2, mtime_ms = ?3, size_bytes = ?4,
                cache_revision = randomblob(16) WHERE path = ?1 AND cache_revision IS ?5",
        )?;
        for update in updates {
            statement.execute(params![
                update.path.to_string_lossy(),
                update.measurement.map(|_| now_ms),
                update.measurement.map(|(mtime_ms, _)| mtime_ms),
                update.measurement.map(|(_, size)| size),
                update.revision,
            ])?;
        }
        drop(statement);
        transaction.commit()?;
        Ok(())
    })
}

fn enumerate_pty_logs(
    live_ids: &HashSet<String>,
    now_ms: u64,
    unused_log_grace_ms: u64,
    yield_to_quiet: bool,
) -> Result<Option<Vec<PtyLogEntry>>> {
    let mut quiet_check = QuietCheck::new(yield_to_quiet);
    if !import_pty_inventory(&mut quiet_check)? {
        return Ok(None);
    }
    if !import_pending_pty_logs(&mut quiet_check)? {
        return Ok(None);
    }
    let paths = with_inventory(|db| {
        let mut statement = db.prepare(
            "SELECT path, cache_revision, measured_at_ms, mtime_ms, size_bytes FROM pty_logs",
        )?;
        let rows = statement.query_map([], |row| {
            let path: String = row.get(0)?;
            let revision: Option<[u8; 16]> = row.get(1)?;
            let measured_at: Option<u64> = row.get(2)?;
            let mtime: Option<u64> = row.get(3)?;
            let size: Option<u64> = row.get(4)?;
            Ok((path, revision, measured_at, mtime.zip(size)))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let mut out = Vec::new();
    let mut missing = Vec::new();
    let mut updates = Vec::new();
    let mut directory_files = HashMap::<PathBuf, Option<HashSet<OsString>>>::new();
    for (path, revision, measured_at, measurement) in paths {
        if quiet_check.deferred() {
            return Ok(None);
        }
        let path = PathBuf::from(path);
        let Some(session_id) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".pty.log"))
        else {
            bail!("invalid PTY inventory path {}", path.display());
        };
        let live = live_ids.contains(session_id);
        if yield_to_quiet
            && !live
            && let Some((mtime_ms, size)) = measurement
            && measured_at
                .and_then(|measured_at| now_ms.checked_sub(measured_at))
                .is_some_and(|age| age < PTY_MEASUREMENT_MAX_AGE_MS)
        {
            out.push(PtyLogEntry {
                session_id: session_id.to_string(),
                size,
                mtime_ms,
                live: false,
                fresh: now_ms.saturating_sub(mtime_ms) < unused_log_grace_ms,
                path,
            });
            continue;
        }
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing.push(path);
                continue;
            }
            Err(error) => return Err(error).with_context(|| format!("stat {}", path.display())),
        };
        let mtime_ms = metadata
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis() as u64;
        let fresh = now_ms.saturating_sub(mtime_ms) < unused_log_grace_ms;
        // settled logs share one directory read instead of probing absent companions individually.
        let files = if !live && !fresh {
            path.parent().and_then(|directory| {
                directory_files
                    .entry(directory.to_owned())
                    .or_insert_with(|| {
                        fs::read_dir(directory)
                            .and_then(|entries| {
                                entries
                                    .map(|entry| entry.map(|entry| entry.file_name()))
                                    .collect()
                            })
                            .ok()
                    })
                    .as_ref()
            })
        } else {
            None
        };
        let entry = PtyLogEntry {
            session_id: session_id.to_string(),
            size: crate::transcript::storage_size_with_current(&path, metadata.len(), files),
            mtime_ms,
            live,
            fresh,
            path,
        };
        if entry.eligible() || measured_at.is_some() {
            updates.push(PtyMeasurementUpdate {
                path: entry.path.clone(),
                revision,
                measurement: entry.eligible().then_some((entry.mtime_ms, entry.size)),
            });
            if updates.len() == 256 {
                flush_pty_measurements(&updates, now_ms)?;
                updates.clear();
            }
        }
        out.push(entry);
    }
    flush_pty_measurements(&updates, now_ms)?;
    for path in missing {
        with_inventory(|db| {
            let transaction =
                db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if matches!(fs::metadata(&path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
            {
                transaction.execute(
                    "DELETE FROM pty_logs WHERE path = ?1",
                    [path.to_string_lossy().as_ref()],
                )?;
            }
            transaction.commit()?;
            Ok(())
        })?;
    }
    Ok(Some(out))
}

struct QuietCheck {
    enabled: bool,
    next: std::time::Instant,
}

impl QuietCheck {
    fn new(enabled: bool) -> Self {
        Self {
            enabled,
            next: std::time::Instant::now(),
        }
    }

    fn deferred(&mut self) -> bool {
        if self.enabled && std::time::Instant::now() >= self.next {
            self.next = std::time::Instant::now() + std::time::Duration::from_millis(200);
            return crate::windows::quiet_active();
        }
        false
    }
}

fn with_inventory<T>(read: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
    static INVENTORY: Mutex<Option<(PathBuf, Connection)>> = Mutex::new(None);
    let path = RETENTION_INDEX.prepare()?;
    let mut inventory = INVENTORY.lock().unwrap_or_else(|error| error.into_inner());
    if inventory.as_ref().is_none_or(|(opened, _)| opened != &path) {
        let db = open_inventory(&path)?;
        *inventory = Some((path, db));
    }
    let (path, db) = inventory.as_mut().expect("opened inventory");
    read(db).with_context(|| format!("PTY retention inventory {}", path.display()))
}

fn open_inventory(path: &Path) -> Result<Connection> {
    // concurrent first openers cannot both upgrade sqlite's journal lock.
    let _initialize = crate::session_id::FileLock::acquire(&path.with_extension("init.lock"))?;
    let db = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
    db.busy_timeout(std::time::Duration::from_secs(2))?;
    db.pragma_update(None, "journal_mode", "WAL")
        .with_context(|| format!("enable PTY retention WAL {}", path.display()))?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS pty_logs (
            path TEXT PRIMARY KEY, cache_revision BLOB, measured_at_ms INTEGER,
            mtime_ms INTEGER, size_bytes INTEGER
        );
        CREATE TABLE IF NOT EXISTS reaped (path TEXT PRIMARY KEY, marker TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS inventory_state (imported INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS session_logs (path TEXT PRIMARY KEY, exited_at_ms INTEGER, cache_revision BLOB);
        CREATE TABLE IF NOT EXISTS session_logs_state (imported INTEGER NOT NULL);",
    )
    .with_context(|| format!("initialize PTY retention schema {}", path.display()))?;
    for (table, expected_columns) in [
        (
            "pty_logs",
            &[
                ("cache_revision", "BLOB"),
                ("measured_at_ms", "INTEGER"),
                ("mtime_ms", "INTEGER"),
                ("size_bytes", "INTEGER"),
            ][..],
        ),
        (
            "session_logs",
            &[("exited_at_ms", "INTEGER"), ("cache_revision", "BLOB")][..],
        ),
    ] {
        let columns = {
            let mut statement = db.prepare(&format!("PRAGMA table_info({table})"))?;
            statement
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (column, kind) in expected_columns {
            if !columns.iter().any(|existing| existing == column) {
                db.execute(
                    &format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"),
                    [],
                )?;
            }
        }
    }
    db.execute(
        "CREATE INDEX IF NOT EXISTS session_logs_exited_at_idx ON session_logs(exited_at_ms)",
        [],
    )?;
    Ok(db)
}

pub(crate) fn register_pty_log(path: &Path) -> Result<()> {
    register_log(path, ".pty.log")
}

pub(crate) fn register_session_log(path: &Path) -> Result<()> {
    register_log(path, ".events.jsonl")
}

fn register_log(path: &Path, suffix: &str) -> Result<()> {
    // only managed transcripts belong to the machine's retention policy.
    let scopes = crate::paths::state_dir()?.join("scopes");
    if !path.starts_with(scopes)
        || !path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().ends_with(suffix))
    {
        return Ok(());
    }
    let directory = if suffix == ".pty.log" {
        PENDING_PTY_LOGS
    } else {
        PENDING_SESSION_LOGS
    };
    let pending = directory.prepare()?;
    let entry = pending.join(format!("{:032x}.json", rand::random::<u128>()));
    write_json_atomic(&entry, &path.to_string_lossy())
}

fn insert_pty_log(db: &Connection, path: &Path) -> Result<()> {
    db.execute(
        "INSERT INTO pty_logs(path, cache_revision) VALUES (?1, randomblob(16))
         ON CONFLICT(path) DO UPDATE SET measured_at_ms = NULL, cache_revision = excluded.cache_revision",
        [path.to_string_lossy().as_ref()],
    )?;
    Ok(())
}

fn import_pending_pty_logs(quiet_check: &mut QuietCheck) -> Result<bool> {
    if !import_pending_logs(PENDING_PTY_LOGS, quiet_check)? {
        return Ok(false);
    }
    import_pending_logs(PENDING_SESSION_LOGS, quiet_check)
}

fn import_pending_logs(directory: HomeFile, quiet_check: &mut QuietCheck) -> Result<bool> {
    let pending = directory.prepare()?;
    let entries = match fs::read_dir(&pending) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error).with_context(|| format!("list {}", pending.display())),
    };
    let mut batch = Vec::new();
    for entry in entries {
        if quiet_check.deferred() {
            return Ok(false);
        }
        let entry = entry?.path();
        if entry
            .extension()
            .is_none_or(|extension| extension != "json")
        {
            continue;
        }
        let bytes = match fs::read(&entry) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).with_context(|| format!("read {}", entry.display())),
        };
        let path: PathBuf = serde_json::from_slice(&bytes)
            .with_context(|| format!("decode {}", entry.display()))?;
        batch.push((entry, path));
    }
    for entries in batch.chunks(64) {
        if quiet_check.deferred() {
            return Ok(false);
        }
        with_inventory(|db| {
            let transaction = db.transaction()?;
            for (_, path) in entries {
                if path.to_string_lossy().ends_with(".events.jsonl") {
                    insert_session_log(&transaction, path)?;
                } else {
                    insert_pty_log(&transaction, path)?;
                }
            }
            transaction.commit()?;
            Ok(())
        })?;
        for (entry, _) in entries {
            match fs::remove_file(entry) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("remove {}", entry.display()));
                }
            }
        }
    }
    Ok(true)
}

fn inventory_imported(db: &Connection) -> Result<bool> {
    // the flag is only ever inserted, so a store seen imported stays imported.
    static IMPORTED: Mutex<Option<PathBuf>> = Mutex::new(None);
    let store = db.path().map(Path::new);
    if store.is_some()
        && IMPORTED
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_deref()
            == store
    {
        return Ok(true);
    }
    let imported = db
        .prepare_cached("SELECT imported FROM inventory_state LIMIT 1")?
        .query_row([], |row| row.get::<_, bool>(0))
        .optional()?
        .unwrap_or(false);
    if imported {
        *IMPORTED.lock().unwrap_or_else(|error| error.into_inner()) = store.map(Path::to_path_buf);
    }
    Ok(imported)
}

fn import_pty_inventory(quiet_check: &mut QuietCheck) -> Result<bool> {
    if with_inventory(|db| {
        Ok(inventory_imported(db)?
            && db
                .prepare_cached("SELECT 1 FROM session_logs_state LIMIT 1")?
                .exists([])?)
    })? {
        return Ok(true);
    }
    for scope in fs::read_dir(crate::paths::scopes_dir()?)? {
        if quiet_check.deferred() {
            return Ok(false);
        }
        let scope = scope?;
        if !scope.file_type()?.is_dir() {
            continue;
        }
        let logs = scope.path().join("logs");
        let files = match fs::read_dir(&logs) {
            Ok(files) => files,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).with_context(|| format!("list {}", logs.display())),
        };
        let mut paths = Vec::new();
        let mut markers = Vec::new();
        let mut session_paths = HashSet::new();
        for file in files {
            if quiet_check.deferred() {
                return Ok(false);
            }
            let file = file?;
            let name = file.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.ends_with(".pty.log") {
                paths.push(file.path());
            } else if let Some(id) = name
                .strip_suffix(".events.jsonl")
                .or_else(|| name.strip_suffix(".run.log"))
            {
                session_paths.insert(logs.join(format!("{id}.events.jsonl")));
            } else if let Some(base) = name.strip_suffix(".reaped.json")
                && base.ends_with(".pty.log")
            {
                let bytes = match fs::read(file.path()) {
                    Ok(bytes) => bytes,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("read {}", file.path().display()));
                    }
                };
                let marker: PtyReapedMarker = match serde_json::from_slice(&bytes) {
                    Ok(marker) => marker,
                    Err(error) => {
                        tracing::warn!(path = %file.path().display(), %error, "leaving unreadable legacy PTY marker in place");
                        continue;
                    }
                };
                markers.push((file.path(), logs.join(base), marker));
            }
        }
        for batch in paths.chunks(64) {
            with_inventory(|db| {
                let transaction = db.transaction()?;
                for path in batch {
                    insert_pty_log(&transaction, path)?;
                }
                transaction.commit()?;
                Ok(())
            })?;
        }
        let session_paths: Vec<_> = session_paths.into_iter().collect();
        for batch in session_paths.chunks(64) {
            with_inventory(|db| {
                let transaction = db.transaction()?;
                for path in batch {
                    insert_session_log(&transaction, path)?;
                }
                transaction.commit()?;
                Ok(())
            })?;
        }
        for batch in markers.chunks(64) {
            with_inventory(|db| {
                let transaction = db.transaction()?;
                for (_, path, marker) in batch {
                    transaction.execute(
                        "INSERT OR IGNORE INTO reaped(path, marker) VALUES (?1, ?2)",
                        params![path.to_string_lossy(), serde_json::to_string(marker)?],
                    )?;
                }
                transaction.commit()?;
                Ok(())
            })?;
        }
        forget_reaped_markers();
        for (legacy, _, _) in markers {
            match fs::remove_file(&legacy) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("remove {}", legacy.display()));
                }
            }
        }
    }
    with_inventory(|db| {
        db.execute("INSERT INTO inventory_state(imported) SELECT 1 WHERE NOT EXISTS (SELECT 1 FROM inventory_state)", [])?;
        db.execute("INSERT INTO session_logs_state(imported) SELECT 1 WHERE NOT EXISTS (SELECT 1 FROM session_logs_state)", [])?;
        Ok(true)
    })
}

/// retention is armed by a one-time reviewed `retention apply` (persisted `state.armed`) or by `terminal.auto_reap` in config; the report's armed flag must reflect this effective policy.
fn effective_armed(state_armed: bool) -> bool {
    state_armed
        || Config::load()
            .map(|config| config.terminal.auto_reap)
            .unwrap_or(false)
}

pub fn refresh_report() -> Result<RetentionPlan> {
    let plan = build_plan()?;
    save_plan_report(&plan)?;
    Ok(plan)
}

fn save_plan_report(plan: &RetentionPlan) -> Result<()> {
    let mut state = load_state()?;
    update_report_from_plan(&mut state.report, effective_armed(state.armed), plan);
    save_state(&state)
}

pub fn report_snapshot() -> RetentionReport {
    let mut report = match load_state() {
        Ok(state) => state.report,
        Err(error) => RetentionReport {
            last_error: Some(format!("load retention state: {error:#}")),
            ..RetentionReport::default()
        },
    };
    if let Ok(error) = runtime_error().lock()
        && error.is_some()
    {
        report.last_error.clone_from(&error);
    }
    report
}

pub fn record_error(error: &anyhow::Error) {
    let message = format!("{error:#}");
    if let Ok(mut latest) = runtime_error().lock() {
        *latest = Some(message.clone());
    }
    let mut state = load_state().unwrap_or_default();
    state.report.last_error = Some(message);
    let _ = save_state(&state);
}

fn clear_runtime_error() {
    if let Ok(mut latest) = runtime_error().lock() {
        *latest = None;
    }
}

fn runtime_error() -> &'static Mutex<Option<String>> {
    static ERROR: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    ERROR.get_or_init(|| Mutex::new(None))
}

pub fn apply_reviewed_plan(expected_plan_id: &str) -> Result<RetentionPlan> {
    let plan = build_plan()?;
    if plan.plan_id != expected_plan_id {
        bail!(
            "retention plan changed: reviewed {}, current {}; run `tm setup retention plan` again",
            expected_plan_id,
            plan.plan_id
        );
    }
    match apply_plan(&plan, true) {
        Ok(true) => {}
        Ok(false) => bail!("retention deferred for a quiet window; try again afterward"),
        Err(error) => {
            record_error(&error);
            return Err(error);
        }
    }
    let mut state = load_state()?;
    state.armed = true;
    state.report.armed = true;
    state.report.last_error = None;
    state.report.last_sweep_at_ms = Some(session::now_ms());
    state.report.last_reclaimed_bytes = plan.reclaim_bytes;
    state.report.last_reclaimed_count = plan.victim_count;
    save_state(&state)?;
    clear_runtime_error();
    refresh_report()
}

pub fn apply_armed_plan() -> Result<Option<RetentionPlan>> {
    // the daemon sweep scans every archive and backs victims up with rclone and gzip, so a quiet measurement must not share the host with it: the pass defers whole and the next tick retries.
    if crate::windows::quiet_active() {
        return Ok(None);
    }
    let mut state = load_state()?;
    // `auto_reap` in config arms the sweep with no reviewed-apply handshake; a one-time `retention apply <id>` still arms via persisted state.
    let armed = effective_armed(state.armed);
    let Some(plan) = build_plan_inner(true)? else {
        return Ok(None);
    };
    update_report_from_plan(&mut state.report, armed, &plan);
    save_state(&state)?;
    if !armed {
        return Ok(None);
    }
    if !apply_plan(&plan, true)? {
        return Ok(None);
    }
    state.report.last_error = None;
    state.report.last_sweep_at_ms = Some(session::now_ms());
    state.report.last_reclaimed_bytes = plan.reclaim_bytes;
    state.report.last_reclaimed_count = plan.victim_count;
    save_state(&state)?;
    clear_runtime_error();
    // an empty apply did not change storage. keep the plan just published
    // instead of walking every archived log again for the same report.
    if plan.victim_count > 0
        && let Some(refreshed) = build_plan_inner(true)?
    {
        save_plan_report(&refreshed)?;
    }
    Ok(Some(plan))
}

/// returns false when the remaining work must wait for another pass.
fn apply_plan(plan: &RetentionPlan, yield_to_quiet: bool) -> Result<bool> {
    // do not re-fingerprint the whole store here: live sessions rewrite pty.log every sub-second, so a global re-derive raced forever and no sweep ran. the guarantee is per victim below (re-checked as not-live and byte/mtime-identical to the plan immediately before deletion). preflight every victim before writing a tombstone so a changed entry cannot cause a partial apply.
    let mut quiet_check = QuietCheck::new(yield_to_quiet);
    for victim in &plan.victims {
        if quiet_check.deferred() {
            return Ok(false);
        }
        validate_victim(victim)?;
    }

    for victim in &plan.session_log_victims {
        if quiet_check.deferred() {
            return Ok(false);
        }
        validate_session_log_victim(victim, &plan.policy)?;
    }
    if plan.victims.is_empty() && plan.session_log_victims.is_empty() {
        return Ok(true);
    }
    let mut backup = match crate::artifacts::prepare_retention_backup(yield_to_quiet)? {
        Some(Some(backup)) => backup,
        Some(None) => bail!("history backup is disabled; retaining local history"),
        None => return Ok(false),
    };
    // the read-only namespace scan is preemptible and can take minutes on its own.
    let window = if yield_to_quiet {
        let Some(window) = crate::windows::BackgroundWindow::try_acquire("pty retention")? else {
            return Ok(false);
        };
        Some(window)
    } else {
        None
    };
    const BACKUP_WINDOW_BUDGET: Duration = Duration::from_secs(120);
    let work = crate::artifacts::HistoryWork {
        yield_to_quiet,
        deadline: window
            .as_ref()
            .map(|_| crate::artifacts::HistoryDeadline::after(BACKUP_WINDOW_BUDGET)),
    };
    let mut errors = Vec::new();
    let mut backed_up = HashSet::new();
    const BACKUP_BATCH_SIZE: usize = 64;
    for chunk in plan.victims.chunks(BACKUP_BATCH_SIZE) {
        if !back_up_victims(
            chunk.iter().map(|victim| victim.session_id.as_str()),
            &mut backup,
            work,
            &mut backed_up,
            &mut errors,
        )? {
            return retention_outcome(&errors, false);
        }
        for victim in chunk {
            if work.deferred() {
                return retention_outcome(&errors, false);
            }
            if !backed_up.contains(&victim.session_id) {
                continue;
            }
            let path = PathBuf::from(&victim.path);
            // re-validate this victim immediately before touching it: not-live and byte/mtime-identical to the plan. the all-victim preflight can go stale during a long sweep, so a log that changed or whose session respawned must not be unlinked; liveness alone would still delete a file that grew or rotated.
            validate_victim(victim)?;
            let mut marker = PtyReapedMarker {
                state: ReapedMarkerState::Prepared,
                at_ms: session::now_ms(),
                reason: victim.reason,
                reclaimed_bytes: 0,
                error: None,
            };
            write_reaped_marker(&path, &marker)?;
            match crate::transcript::remove_storage(&path) {
                Ok(bytes) => {
                    marker.state = ReapedMarkerState::Complete;
                    marker.reclaimed_bytes = bytes;
                    write_reaped_marker(&path, &marker)?;
                }
                Err(error) => {
                    marker.state = ReapedMarkerState::Error;
                    marker.error = Some(error.to_string());
                    let _ = write_reaped_marker(&path, &marker);
                    errors.push(format!("{}: {error}", path.display()));
                }
            }
        }
    }
    for chunk in plan.session_log_victims.chunks(BACKUP_BATCH_SIZE) {
        if !back_up_victims(
            chunk.iter().map(|victim| victim.session_id.as_str()),
            &mut backup,
            work,
            &mut backed_up,
            &mut errors,
        )? {
            return retention_outcome(&errors, false);
        }
        for victim in chunk {
            if work.deferred() {
                return retention_outcome(&errors, false);
            }
            if !backed_up.contains(&victim.session_id) {
                continue;
            }
            let events_path = victim
                .events
                .as_ref()
                .map(|log| log.path.clone())
                .unwrap_or_else(|| {
                    victim
                        .run
                        .as_ref()
                        .expect("local log victim")
                        .path
                        .with_file_name(format!("{}.events.jsonl", victim.session_id))
                });
            let Some(_history_lock) = crate::events::lock_history(&events_path, true)? else {
                return retention_outcome(&errors, false);
            };
            validate_session_log_victim(victim, &plan.policy)?;
            // remove the run log first so a failed unlink keeps the backup source.
            for log in [&victim.run, &victim.events].into_iter().flatten() {
                if victim.events.as_ref() == Some(log) {
                    write_reaped_marker(
                        &log.path,
                        &PtyReapedMarker {
                            state: ReapedMarkerState::Complete,
                            at_ms: session::now_ms(),
                            reason: ReapReason::Age,
                            reclaimed_bytes: log.bytes,
                            error: None,
                        },
                    )?;
                }
                fs::remove_file(&log.path)
                    .with_context(|| format!("remove {}", log.path.display()))?;
            }
            remove_session_log_helpers(&events_path, &victim.session_id);
            let record = session::load_record(&victim.session_id)?;
            with_inventory(|db| {
                db.execute(
                    "DELETE FROM session_logs WHERE path = ?1",
                    [record.events_path.to_string_lossy().as_ref()],
                )?;
                Ok(())
            })?;
        }
    }
    retention_outcome(&errors, true)
}

const SESSION_LOG_HELPER_SUFFIXES: &[&str] = &[
    ".events.delivery-receipts",
    ".events.cleanup.log",
    ".events.timeline-cursor.json",
    ".events.causes.lock",
    ".events.causes.json",
    ".events.recent-sends",
    ".events.budget-notified.json",
    ".artifact-sync.log",
    ".codex-app-server.log",
    ".stream.jsonl",
    ".thought",
    ".sidecar.log",
    // remove the history lock last while the exclusive lock fd is still held.
    ".events.history.lock",
];

fn remove_session_log_helpers(events_path: &Path, session_id: &str) {
    let Some(dir) = events_path.parent() else {
        return;
    };
    let outputs = crate::activity::tool_output::directory(events_path);
    if let Err(error) = fs::remove_dir_all(&outputs)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(path = %outputs.display(), %error, "remove tool outputs");
    }
    for suffix in SESSION_LOG_HELPER_SUFFIXES {
        let helper = dir.join(format!("{session_id}{suffix}"));
        match fs::remove_file(&helper) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::debug!(
                    path = %helper.display(),
                    %error,
                    "failed to remove session log helper"
                );
            }
        }
    }
}

fn retention_outcome(errors: &[String], completed: bool) -> Result<bool> {
    if !errors.is_empty() {
        bail!("session retention failed: {}", errors.join("; "));
    }
    Ok(completed)
}

fn back_up_victims<'a>(
    ids: impl Iterator<Item = &'a str>,
    backup: &mut crate::artifacts::RetentionBackup,
    work: crate::artifacts::HistoryWork,
    backed_up: &mut HashSet<String>,
    errors: &mut Vec<String>,
) -> Result<bool> {
    let mut seen = HashSet::new();
    let pending: Vec<_> = ids
        .filter(|id| !backed_up.contains(*id) && seen.insert(*id))
        .collect();
    let Some(mut failed) =
        crate::artifacts::backup_histories_before_retention(&pending, backup, work)?
    else {
        return Ok(false);
    };
    for id in pending {
        if let Some(error) = failed.remove(id) {
            errors.push(format!("{id}: backup failed: {error:#}"));
        } else {
            backed_up.insert(id.to_owned());
        }
    }
    Ok(true)
}

fn validate_victim(victim: &RetentionVictim) -> Result<()> {
    if let Ok(record) = session::load_record(&victim.session_id)
        && session::is_record_live(&record)
    {
        forget_pty_measurement(&victim.path)?;
        bail!(
            "retention victim {} became live before deletion; aborting sweep",
            victim.session_id
        );
    }
    let path = Path::new(&victim.path);
    let current_bytes = crate::transcript::storage_size(path);
    let current_mtime_ms = fs::metadata(path)
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    if current_bytes != victim.bytes || current_mtime_ms != victim.mtime_ms {
        forget_pty_measurement(&victim.path)?;
        bail!(
            "retention victim {} changed before deletion; aborting sweep",
            victim.session_id
        );
    }
    Ok(())
}

fn forget_pty_measurement(path: &str) -> Result<()> {
    with_inventory(|db| {
        db.execute(
            "UPDATE pty_logs SET measured_at_ms = NULL, cache_revision = randomblob(16) WHERE path = ?1",
            [path],
        )?;
        Ok(())
    })
}

fn update_report_from_plan(report: &mut RetentionReport, armed: bool, plan: &RetentionPlan) {
    report.policy = Some(plan.policy.clone());
    report.armed = armed;
    report.scan_at_ms = Some(plan.generated_at_ms);
    report.total_bytes = plan.total_bytes;
    report.live_bytes = plan.live_bytes;
    report.live_count = plan.live_count;
    report.ended_bytes = plan.ended_bytes;
    report.ended_count = plan.ended_count;
    report.over_budget_bytes = plan.over_budget_bytes;
    report.planned_victim_count = plan.victim_count;
    report.planned_reclaim_bytes = plan.reclaim_bytes;
    report.oldest_retained_at_ms = plan.oldest_retained_at_ms;
    report.protected_live_count = plan.protected_live_count;
    report.protected_fresh_count = plan.protected_fresh_count;
    report.plan_id = Some(plan.plan_id.clone());
}

fn retention_state_path() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join("retention.json"))
}

fn load_state() -> Result<RetentionState> {
    let path = retention_state_path()?;
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("parse retention state {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(RetentionState::default()),
        Err(error) => {
            Err(error).with_context(|| format!("read retention state {}", path.display()))
        }
    }
}

fn save_state(state: &RetentionState) -> Result<()> {
    write_json_atomic(&retention_state_path()?, state)
}

pub fn reaped_marker_path(log_path: &Path) -> PathBuf {
    let mut name: OsString = log_path.as_os_str().to_owned();
    name.push(".reaped.json");
    PathBuf::from(name)
}

/// reaped markers already read, kept until the inventory's files move. session
/// views and census rows read one per session on every poll, and a query per
/// row was most of their retention cost. this process clears it on its own
/// writes; another writer is seen within [`REAPED_STAMP_CHECK`].
#[derive(Default)]
struct ReapedMemo {
    stamp: Option<[Option<(u64, u128)>; 2]>,
    checked_at: Option<Instant>,
    markers: HashMap<PathBuf, Option<PtyReapedMarker>>,
}

const REAPED_STAMP_CHECK: Duration = Duration::from_secs(1);

fn reaped_memo() -> std::sync::MutexGuard<'static, ReapedMemo> {
    static MEMO: LazyLock<Mutex<ReapedMemo>> = LazyLock::new(Default::default);
    MEMO.lock().unwrap_or_else(|error| error.into_inner())
}

fn forget_reaped_markers() {
    reaped_memo().markers.clear();
}

pub fn read_reaped_marker(log_path: &Path) -> Option<PtyReapedMarker> {
    {
        let mut memo = reaped_memo();
        if memo
            .checked_at
            .is_none_or(|at| at.elapsed() >= REAPED_STAMP_CHECK)
        {
            let stamp = RETENTION_INDEX.prepare().ok().map(|db| {
                [
                    crate::session::file_fingerprint(&db),
                    crate::session::file_fingerprint(&db.with_extension("sqlite-wal")),
                ]
            });
            if stamp.is_none() || stamp != memo.stamp {
                memo.markers.clear();
            }
            memo.stamp = stamp;
            memo.checked_at = Some(Instant::now());
        }
        if let Some(marker) = memo.markers.get(log_path) {
            return marker.clone();
        }
    }
    let marker = read_reaped_marker_uncached(log_path)?;
    let mut memo = reaped_memo();
    if memo.markers.len() >= 8192 {
        memo.markers.clear();
    }
    memo.markers.insert(log_path.to_path_buf(), marker.clone());
    marker
}

/// `None` when the inventory could not be read, so the answer is not kept.
fn read_reaped_marker_uncached(log_path: &Path) -> Option<Option<PtyReapedMarker>> {
    match with_inventory(|db| {
        let marker = db
            .prepare_cached("SELECT marker FROM reaped WHERE path = ?1")?
            .query_row([log_path.to_string_lossy().as_ref()], |row| {
                row.get::<_, String>(0)
            })
            .optional()?;
        if let Some(marker) = marker {
            return Ok(Some(serde_json::from_str(&marker)?));
        }
        if !inventory_imported(db)? {
            let legacy = reaped_marker_path(log_path);
            if let Ok(bytes) = fs::read(&legacy) {
                return Ok(Some(serde_json::from_slice(&bytes)?));
            }
        }
        Ok(None)
    }) {
        Ok(marker) => Some(marker),
        Err(error) => {
            let message = format!("read PTY retention marker: {error:#}");
            if let Ok(mut previous) = runtime_error().lock()
                && previous.as_ref() != Some(&message)
            {
                tracing::error!(%error, "read PTY retention marker failed");
                *previous = Some(message);
            }
            None
        }
    }
}

pub fn marker_notice(marker: &PtyReapedMarker) -> String {
    let when = crate::timeutil::format_timestamp_utc(marker.at_ms);
    match marker.state {
        ReapedMarkerState::Complete => format!(
            "[PTY:REAPED] raw terminal history was removed by {:?} retention at {when} ({} bytes reclaimed); summaries remain available",
            marker.reason, marker.reclaimed_bytes
        ),
        ReapedMarkerState::Prepared => format!(
            "[PTY:REAP-INCOMPLETE] retention began at {when} but did not finalize; raw terminal history may be incomplete"
        ),
        ReapedMarkerState::Error => format!(
            "[PTY:REAPER-ERROR] retention failed at {when}; raw terminal history may be incomplete: {}",
            marker.error.as_deref().unwrap_or("unknown error")
        ),
    }
}

fn write_reaped_marker(log_path: &Path, marker: &PtyReapedMarker) -> Result<()> {
    with_inventory(|db| {
        let transaction = db.transaction()?;
        transaction.execute("INSERT INTO reaped(path, marker) VALUES (?1, ?2) ON CONFLICT(path) DO UPDATE SET marker = excluded.marker", params![log_path.to_string_lossy(), serde_json::to_string(marker)?])?;
        if marker.state == ReapedMarkerState::Complete {
            transaction.execute(
                "DELETE FROM pty_logs WHERE path = ?1",
                [log_path.to_string_lossy().as_ref()],
            )?;
        }
        transaction.commit()?;
        Ok(())
    })?;
    forget_reaped_markers();
    Ok(())
}

fn write_json_atomic(path: &Path, value: &impl Serialize) -> Result<()> {
    crate::paths::atomic_write_json_private(path, value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, size: u64, mtime_ms: u64, live: bool, fresh: bool) -> PtyLogEntry {
        PtyLogEntry {
            session_id: id.to_string(),
            path: PathBuf::from(format!("/{id}.pty.log")),
            size,
            mtime_ms,
            live,
            fresh,
        }
    }

    #[test]
    fn ended_logs_require_verified_backup_and_stay_restorable() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;
        use std::time::{Duration, SystemTime};

        crate::test_env::with_temp_team_machine_home(|home| {
            let rclone = home.join("rclone");
            fs::write(
                &rclone,
                r#"#!/bin/sh
case "$1" in
lsjson)
  printf '[{"Path":"root-file","Size":100,"IsDir":false},{"Path":"a","Size":-1,"IsDir":true},{"Path":"b","Size":-1,"IsDir":true}]\n'
  ;;
size)
  case "$2" in
    */a) printf '{"bytes":%s}\n' "$(cat "$(dirname "$0")/remote-bytes")" ;;
    */b) printf '{"bytes":200}\n' ;;
    *) exit 1 ;;
  esac
  ;;
copy)
  mkdir -p "$3" && cp -R "$2/." "$3" || exit 1
  if [ -e "$2/repo/ab-unconfirmed/logs/events.jsonl.gz" ]; then
    echo "simulated upload checksum mismatch" >&2
    exit 1
  fi
  ;;
cat) cat "$2" ;;
*) exit 1 ;;
esac
"#,
            )
            .unwrap();
            fs::set_permissions(&rclone, fs::Permissions::from_mode(0o700)).unwrap();
            let remote_bytes = home.join("remote-bytes");
            fs::write(&remote_bytes, "699").unwrap();
            fs::write(crate::config::config_path().unwrap(), serde_json::to_vec(&serde_json::json!({
                "terminal": { "retention_days": 14, "disk_budget_mb": 1, "session_log_retention_days": 14 },
                "artifacts": { "sync": { "enabled": true, "rclone": rclone, "default_destination": "test",
                    "destinations": { "test": { "remote": home.join("remote"), "prefix": "{scope}/{session_id}", "max_bytes": 1000 } } } }
            })).unwrap()).unwrap();
            let now = session::now_ms();
            let day = 86_400_000;
            let mut records = Vec::new();
            for id in [
                "ab-retained",
                "ab-unconfirmed",
                "ab-live",
                "ab-recent",
                "ab-changed",
                "ab-writer",
                "ab-malformed",
                "ab-narrowed",
            ] {
                let events = crate::paths::events_path("repo", id).unwrap();
                let record: session::SessionRecord = serde_json::from_value(serde_json::json!({
                    "id": id, "pid": 999999, "command": ["codex"], "cwd": home,
                    "scope": "repo", "harness": "codex", "kind": "worker", "state": "exited",
                    "awaiting_answer": false, "started_at_ms": 1, "exited_at_ms": if id == "ab-recent" { now - day } else { now - 15 * day },
                    "socket_path": crate::paths::socket_path(id).unwrap(),
                    "pty_log_path": crate::paths::pty_log_path("repo", id).unwrap(),
                    "events_path": events, "summary_path": crate::paths::summary_path("repo", id).unwrap()
                })).unwrap();
                if id == "ab-malformed" {
                    fs::write(&events, b"torn{").unwrap();
                } else {
                    fs::write(&events, b"\n{\"kind\":\"activity\",\"ts_ms\":1,\"type\":\"assistant_message\",\"text\":\"keep this history\"}\n\n").unwrap();
                }
                let run = events.with_file_name(format!("{id}.run.log"));
                fs::write(&run, b"runner output").unwrap();
                for suffix in [
                    ".events.delivery-receipts",
                    ".events.cleanup.log",
                    ".events.timeline-cursor.json",
                    ".events.causes.lock",
                    ".events.causes.json",
                    ".artifact-sync.log",
                ] {
                    fs::write(events.with_file_name(format!("{id}{suffix}")), b"helper").unwrap();
                }
                for path in [&events, &run] {
                    fs::File::open(path)
                        .unwrap()
                        .set_modified(SystemTime::now() - Duration::from_secs(600))
                        .unwrap();
                }
                session::write_record_at(
                    &crate::paths::archived_record_path("repo", id).unwrap(),
                    &record,
                )
                .unwrap();
                fs::write(&record.summary_path, b"saved summary").unwrap();
                if id == "ab-narrowed" {
                    fs::write(&record.pty_log_path, vec![b'x'; 1024 * 1024 + 1]).unwrap();
                    fs::File::open(&record.pty_log_path)
                        .unwrap()
                        .set_modified(SystemTime::now() - Duration::from_secs(15 * 86_400))
                        .unwrap();
                    crate::artifacts::narrow_session_sync(
                        &record,
                        &[crate::artifacts::ArtifactKind::Transformed],
                        "test-owner",
                        "keep history local",
                    )
                    .unwrap();
                }
                records.push(record);
            }
            let index = crate::search_index::SearchIndex::open_with_retention(
                &home.join("search.sqlite"),
                None,
            )
            .unwrap();
            index.index_session_header(&records[0]).unwrap();
            index
                .index_session_events(
                    &records[0],
                    &crate::events::read_all_indexed(&records[0].events_path).unwrap(),
                    true,
                    "before retention",
                )
                .unwrap();
            let live = UnixListener::bind(&records[2].socket_path).unwrap();
            let writer = crate::events::EventLog::create(records[5].events_path.clone()).unwrap();
            let mut plan = build_plan().unwrap();
            assert!(plan.victims.is_empty(), "narrowed PTY history stays local");
            assert_eq!(plan.session_log_victims.len(), 5);
            assert!(
                !plan.session_log_victims.iter().any(
                    |victim| victim.session_id == "ab-live" || victim.session_id == "ab-recent"
                )
            );
            let changed = plan
                .session_log_victims
                .iter()
                .find(|victim| victim.session_id == "ab-changed")
                .unwrap();
            fs::write(&changed.events.as_ref().unwrap().path, b"new writes").unwrap();
            assert!(apply_plan(&plan, false).is_err());
            assert!(records[0].events_path.exists());
            plan.session_log_victims
                .retain(|victim| victim.session_id != "ab-changed");
            plan.victim_count = plan.session_log_victims.len();
            let error = apply_plan(&plan, true).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("history backup byte ceiling reached")
            );
            fs::write(&remote_bytes, "700").unwrap();
            assert!(apply_plan(&plan, true).is_err());
            fs::remove_file(&remote_bytes).unwrap();
            let error = apply_plan(&plan, true).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("history backup byte ceiling reached")
            );
            let error = apply_plan(&plan, false).unwrap_err();
            assert!(format!("{error:#}").contains("decode history backup listing"));
            assert!(records[0].events_path.exists());
            assert!(!home.join("remote").exists());

            fs::write(&remote_bytes, "0").unwrap();
            assert!(
                apply_plan(&plan, false).is_err(),
                "failed copy verification must retain all unconfirmed sessions"
            );
            for record in &records {
                assert!(record.events_path.exists());
            }
            plan.session_log_victims
                .retain(|victim| victim.session_id != "ab-unconfirmed");
            plan.victim_count = plan.session_log_victims.len();
            let error = apply_plan(&plan, false).unwrap_err();
            assert!(error.to_string().contains("ab-malformed"), "{error:#}");
            for (index, record) in records.iter().enumerate() {
                assert_eq!(record.events_path.exists(), index != 0);
                assert_eq!(
                    record
                        .events_path
                        .with_file_name(format!("{}.run.log", record.id))
                        .exists(),
                    index != 0
                );
                for suffix in [
                    ".events.delivery-receipts",
                    ".events.cleanup.log",
                    ".events.timeline-cursor.json",
                    ".events.causes.lock",
                    ".events.causes.json",
                    ".events.history.lock",
                    ".artifact-sync.log",
                ] {
                    if suffix == ".events.history.lock" && index != 0 {
                        continue;
                    }
                    assert_eq!(
                        record
                            .events_path
                            .with_file_name(format!("{}{suffix}", record.id))
                            .exists(),
                        index != 0,
                        "helper {suffix} for {}",
                        record.id
                    );
                }
            }
            let narrowed = records.last().unwrap();
            assert!(narrowed.pty_log_path.exists());
            assert!(read_reaped_marker(&narrowed.pty_log_path).is_none());
            assert!(!home.join("remote/repo/ab-narrowed").exists());
            let retained = &records[0];
            assert_eq!(fs::read(&retained.summary_path).unwrap(), b"saved summary");
            index
                .index_session_events(retained, &[], true, "missing")
                .unwrap();
            let found = index
                .query(crate::search_index::SearchQuery {
                    session: None,
                    candidate: Some("\"history\""),
                    scope: None,
                    since_ms: None,
                    human_only: false,
                    tracked_only: false,
                    tags: &[],
                    waiting_on: None,
                    row_limit: 10,
                    deadline: std::time::Instant::now() + Duration::from_secs(1),
                })
                .unwrap();
            assert_eq!(
                found.documents.len(),
                1,
                "a missing-log refold preserves indexed history"
            );
            assert!(
                crate::events::read_all(&retained.events_path)
                    .unwrap()
                    .is_empty()
            );
            assert!(
                crate::events::read_all_shared(&retained.events_path)
                    .unwrap()
                    .is_empty()
            );
            assert!(
                crate::events::read_all_indexed(&retained.events_path)
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(crate::events::last_seq(&retained.events_path).unwrap(), 0);
            assert!(
                crate::events::read_indexed_suffix(&retained.events_path, 1000, 10)
                    .unwrap()
                    .events
                    .is_empty()
            );
            let detail = crate::conversation::detail_for_range(retained, 1, 1, 4096).unwrap();
            assert!(detail.items.is_empty());
            let (_, manifest) = crate::artifacts::manifest_for_session(&retained.id).unwrap();
            let remote = &manifest.last_sync["logs/events.jsonl"].remote_path;
            let archived = fs::read(remote).unwrap();
            fs::write(
                remote,
                crate::artifacts::compact_history(std::io::Cursor::new(b"\n"))
                    .unwrap()
                    .gz,
            )
            .unwrap();
            let appended = crate::events::Event::State {
                ts_ms: now,
                state: crate::state::State::Running,
                awaiting_answer: false,
                question: None,
                pending_question: None,
            };
            assert!(crate::events::append(&retained.events_path, &appended).is_err());
            assert!(
                !retained.events_path.exists(),
                "a replaced remote must not create a suffix-only log"
            );
            fs::write(remote, archived).unwrap();
            crate::events::append(&retained.events_path, &appended).unwrap();
            assert_eq!(
                crate::events::last_seq(&retained.events_path).unwrap(),
                4,
                "restoration preserves source line cursors"
            );
            let log = crate::events::EventLog::create(retained.events_path.clone()).unwrap();
            drop(log);
            let restored = crate::events::read_all(&retained.events_path).unwrap();
            assert_eq!(
                restored.len(),
                2,
                "writer reopen restores the archived history"
            );
            assert!(
                fs::read_to_string(&retained.events_path)
                    .unwrap()
                    .contains("keep this history")
            );
            drop(writer);
            drop(live);
        });
    }

    #[test]
    fn retention_requires_verified_archive_copies_and_keeps_live_sessions() {
        {
            let policy = RetentionPolicy {
                retention_days: 7,
                session_log_retention_days: 0,
                disk_budget_mb: 4,
                unused_log_grace_ms: 0,
            };
            let now = 10 * 24 * 60 * 60 * 1000;
            let entries = vec![
                entry("old", 3 * 1024 * 1024, 1, false, false),
                entry("ended", 3 * 1024 * 1024, now - 86_400_000, false, false),
                entry("live", 3 * 1024 * 1024, 2, true, false),
                entry("fresh", 3 * 1024 * 1024, now, false, true),
            ];
            let first = plan_from_entries(policy.clone(), entries.clone(), now);
            let second = plan_from_entries(policy, entries, now + 1);
            assert_eq!(first.plan_id, second.plan_id);
            assert!(
                first
                    .victims
                    .iter()
                    .any(|victim| victim.session_id == "old")
            );
            assert!(
                first
                    .victims
                    .iter()
                    .any(|victim| victim.session_id == "ended")
            );
            assert!(
                !first
                    .victims
                    .iter()
                    .any(|victim| victim.session_id == "live")
            );
            assert!(
                !first
                    .victims
                    .iter()
                    .any(|victim| victim.session_id == "fresh")
            );
            assert_eq!(first.protected_live_count, 1);
            assert_eq!(first.protected_fresh_count, 1);
        }

        {
            crate::test_env::with_temp_team_machine_home(|_| {
                let database = crate::paths::state_dir()
                    .unwrap()
                    .join("pty-retention.sqlite");
                Connection::open(&database)
                    .unwrap()
                    .execute("CREATE TABLE pty_logs (path TEXT PRIMARY KEY)", [])
                    .unwrap();
                let ready = std::sync::Barrier::new(8);
                std::thread::scope(|scope| {
                    let workers: Vec<_> = (0..8)
                        .map(|_| {
                            scope.spawn(|| {
                                ready.wait();
                                open_inventory(&database).unwrap();
                            })
                        })
                        .collect();
                    for worker in workers {
                        worker.join().unwrap();
                    }
                });
                let path = crate::paths::pty_log_path("repo", "ab-old").unwrap();
                fs::write(&path, b"history").unwrap();
                fs::write(path.with_file_name("ab-old.pty.log.1"), b"rotated").unwrap();
                fs::write(path.with_file_name("ab-old.pty.log.stderr.1"), b"stderr").unwrap();
                let events = path.with_file_name("ab-old.events.jsonl");
                fs::write(&events, b"preserved events").unwrap();
                let reaped = path.with_file_name("ab-reaped.pty.log");
                let marker = PtyReapedMarker {
                    state: ReapedMarkerState::Complete,
                    at_ms: 10,
                    reason: ReapReason::Age,
                    reclaimed_bytes: 123,
                    error: None,
                };
                write_json_atomic(&reaped_marker_path(&reaped), &marker).unwrap();
                let malformed = path.with_file_name("ab-malformed.pty.log.reaped.json");
                fs::write(&malformed, b"unreadable notice").unwrap();
                let live = HashSet::new();
                let now = session::now_ms();
                let entries = enumerate_pty_logs(&live, now, 0, true).unwrap().unwrap();
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].size, 20);
                assert_eq!(read_reaped_marker(&reaped), Some(marker.clone()));
                assert!(!reaped_marker_path(&reaped).exists());
                assert_eq!(fs::read(&malformed).unwrap(), b"unreadable notice");
                assert_eq!(fs::read(&events).unwrap(), b"preserved events");

                fs::write(&path, b"expanded history").unwrap();
                let warm = enumerate_pty_logs(&live, now, 0, true).unwrap().unwrap();
                assert_eq!(warm, entries);
                let victim = RetentionVictim {
                    session_id: warm[0].session_id.clone(),
                    path: path.to_string_lossy().into_owned(),
                    bytes: warm[0].size,
                    mtime_ms: warm[0].mtime_ms,
                    reason: ReapReason::Age,
                };
                assert!(validate_victim(&victim).is_err());
                let refreshed = enumerate_pty_logs(&live, session::now_ms(), 0, true)
                    .unwrap()
                    .unwrap();
                assert_eq!(refreshed[0].size, 29);

                let new = crate::paths::pty_log_path("new-scope", "ab-new").unwrap();
                let blocking = open_inventory(&database).unwrap();
                blocking.execute_batch("BEGIN IMMEDIATE").unwrap();
                let transcript = crate::transcript::Transcript::create(new.clone()).unwrap();
                drop(transcript);
                let pending = PENDING_PTY_LOGS.path().unwrap();
                let entries: Vec<_> = fs::read_dir(pending)
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .collect();
                assert_eq!(entries.len(), 1);
                assert_eq!(
                    serde_json::from_slice::<PathBuf>(&fs::read(&entries[0]).unwrap()).unwrap(),
                    new
                );
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    assert_eq!(
                        fs::metadata(&entries[0]).unwrap().permissions().mode() & 0o777,
                        0o600
                    );
                }
                blocking.execute_batch("ROLLBACK").unwrap();
                let unregistered = path.with_file_name("ab-unregistered.pty.log");
                fs::write(unregistered, b"outside the writer").unwrap();
                let entries = enumerate_pty_logs(&live, session::now_ms(), 300_000, false)
                    .unwrap()
                    .unwrap();
                assert_eq!(entries.len(), 2);
                assert!(entries.iter().any(|entry| entry.path == new));

                crate::transcript::remove_storage(&path).unwrap();
                write_reaped_marker(&path, &marker).unwrap();
                assert_eq!(read_reaped_marker(&path), Some(marker));
                assert!(!reaped_marker_path(&path).exists());
                let entries = enumerate_pty_logs(&live, session::now_ms(), 300_000, false)
                    .unwrap()
                    .unwrap();
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].path, new);
                assert_eq!(fs::read(&events).unwrap(), b"preserved events");
            });
        }

        {
            crate::test_env::with_temp_team_machine_home(|home| {
                Connection::open(
                    crate::paths::state_dir()
                        .unwrap()
                        .join("pty-retention.sqlite"),
                )
                .unwrap()
                .execute("CREATE TABLE session_logs (path TEXT PRIMARY KEY)", [])
                .unwrap();
                let now_ms = session::now_ms();
                let day_ms = 86_400_000u64;
                let scope = "repo";
                let fresh_id = "s-fresh-bound";
                let old_id = "s-old-bound";
                let fresh_events = crate::paths::events_path(scope, fresh_id).unwrap();
                let old_events = crate::paths::events_path(scope, old_id).unwrap();
                fs::create_dir_all(fresh_events.parent().unwrap()).unwrap();
                fs::write(&fresh_events, b"{\"ok\":true}\n").unwrap();
                fs::write(&old_events, b"{\"ok\":true}\n").unwrap();

                let make_record =
                    |id: &str, events_path: &Path, exited_at_ms: u64| -> session::SessionRecord {
                        let record: session::SessionRecord =
                            serde_json::from_value(serde_json::json!({
                                "id": id,
                                "pid": 999_999,
                                "command": ["codex"],
                                "cwd": home,
                                "scope": scope,
                                "harness": "codex",
                                "kind": "worker",
                                "state": "exited",
                                "awaiting_answer": false,
                                "started_at_ms": exited_at_ms.saturating_sub(1_000),
                                "exited_at_ms": exited_at_ms,
                                "socket_path": crate::paths::socket_path(id).unwrap(),
                                "pty_log_path": crate::paths::pty_log_path(scope, id).unwrap(),
                                "events_path": events_path,
                                "summary_path": crate::paths::summary_path(scope, id).unwrap()
                            }))
                            .unwrap();
                        session::write_record_at(
                            &crate::paths::archived_record_path(scope, id).unwrap(),
                            &record,
                        )
                        .unwrap();
                        record
                    };
                let fresh_exit = now_ms - day_ms;
                let old_exit = now_ms - (10 * day_ms);
                let mut fresh_record = make_record(fresh_id, &fresh_events, fresh_exit);
                make_record(old_id, &old_events, old_exit);

                assert!(import_pending_pty_logs(&mut QuietCheck::new(false)).unwrap());

                let mut policy = RetentionPolicy::from_config(&Config::default());
                policy.session_log_retention_days = 7;
                policy.unused_log_grace_ms = 0;
                let live = HashSet::new();
                let first = session_log_victims(&live, &policy, now_ms, false)
                    .unwrap()
                    .unwrap();
                assert_eq!(first.len(), 1);
                assert_eq!(first[0].session_id, old_id);

                // both rows have their authoritative exited_at_ms cached in SQLite; writing an already-expired timestamp directly to disk proves the warm sweep does not re-read unexpired cached records.
                with_inventory(|db| {
                    db.execute(
                        "DELETE FROM session_logs WHERE path = ?1",
                        [old_events.to_string_lossy().as_ref()],
                    )?;
                    Ok(())
                })
                .unwrap();
                fresh_record.exited_at_ms = Some(old_exit);
                let fresh_record_path =
                    crate::paths::archived_record_path(scope, fresh_id).unwrap();
                fs::write(
                    &fresh_record_path,
                    serde_json::to_vec_pretty(&fresh_record).unwrap(),
                )
                .unwrap();
                assert!(import_pending_pty_logs(&mut QuietCheck::new(false)).unwrap());
                let warm = session_log_victims(&live, &policy, now_ms + 300_000, false)
                    .unwrap()
                    .unwrap();
                assert!(
                    warm.is_empty(),
                    "warm sweep must skip unexpired cached rows"
                );

                let stale_update = with_inventory(|db| {
                    Ok(SessionLogExitUpdate {
                        path: fresh_events.to_string_lossy().into_owned(),
                        cache_revision: db.query_row(
                            "SELECT cache_revision FROM session_logs WHERE path = ?1",
                            [fresh_events.to_string_lossy().as_ref()],
                            |row| row.get(0),
                        )?,
                        exited_at_ms: Some(fresh_exit),
                    })
                })
                .unwrap();
                session::write_record_at(&fresh_record_path, &fresh_record).unwrap();
                assert!(import_pending_pty_logs(&mut QuietCheck::new(false)).unwrap());
                flush_session_log_exit_times(&[stale_update]).unwrap();
                let invalidated = session_log_victims(&live, &policy, now_ms + 300_000, false)
                    .unwrap()
                    .unwrap();
                assert_eq!(invalidated.len(), 1);
                assert_eq!(invalidated[0].session_id, fresh_id);

                // orphan logs without a session record cache the sentinel after the grace window,
                // and deleted orphan files drop their stale inventory row immediately.
                let orphan_id = "orphan-log-session";
                let orphan_events = crate::paths::events_path(scope, orphan_id).unwrap();
                fs::write(&orphan_events, "{}\n").unwrap();
                let deleted_id = "deleted-orphan-session";
                let deleted_events = crate::paths::events_path(scope, deleted_id).unwrap();
                with_inventory(|db| {
                    insert_session_log(db, &orphan_events)?;
                    insert_session_log(db, &deleted_events)?;
                    Ok(())
                })
                .unwrap();
                let victims = session_log_victims(&live, &policy, now_ms + 600_000, false)
                    .unwrap()
                    .unwrap();
                assert!(
                    !victims
                        .iter()
                        .any(|v| v.session_id == orphan_id || v.session_id == deleted_id)
                );
                let orphan_exited: Option<i64> = with_inventory(|db| {
                    db.query_row(
                        "SELECT exited_at_ms FROM session_logs WHERE path = ?1",
                        [orphan_events.to_string_lossy().as_ref()],
                        |row| row.get(0),
                    )
                    .optional()
                    .map(|v| v.flatten())
                    .map_err(Into::into)
                })
                .unwrap();
                assert_eq!(orphan_exited, Some(i64::MAX));
                let deleted_row: Option<String> = with_inventory(|db| {
                    db.query_row(
                        "SELECT path FROM session_logs WHERE path = ?1",
                        [deleted_events.to_string_lossy().as_ref()],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(Into::into)
                })
                .unwrap();
                assert!(deleted_row.is_none());
            });
        }
    }

    fn quiet_entry() -> crate::windows::WindowEntry {
        let pid = std::process::id();
        let started = crate::windows::process_started_ms(pid).expect("own start");
        crate::windows::WindowEntry {
            id: "quiet-test".into(),
            kind: crate::windows::WindowKind::Quiet,
            cores: 0,
            resource_sized: false,
            requires_console: false,
            movable: false,
            service: false,
            independent: None,
            holder_pid: pid,
            holder_started_ms: started,
            pgid: None,
            maintenance_reserves_core: false,
            members: Vec::new(),
            session: None,
            command: "tm window run quiet -- probe".into(),
            job_kind: String::new(),
            expected_memory_mib: None,
            argv: Some(vec![
                "tm".into(),
                "window".into(),
                "run".into(),
                "quiet".into(),
            ]),
            since_ms: crate::events::now_ms(),
            granted_ms: Some(crate::events::now_ms()),
            lease_ms: None,
            borrowed_quiet: false,
            command_started_ms: Some(crate::events::now_ms()),
            waiting_for: None,
            quiet_wait: None,
            noise_wait: false,
            alone_since_ms: None,
            unavailable: false,
            quiet_deferred: false,
            yielded: 0,
            min_cpu_idle_percent: None,
            max_gpu_busy_percent: None,
            max_load_1m: None,
            narrow: false,
            priority: 0,
            boost: None,
            memory_mib: 0,
            memory_exempt: false,
            scopes: Vec::new(),
            successor_of: None,
            hold_cores: false,
            profile: None,
        }
    }

    #[test]
    fn quiet_interrupts_namespace_scan_without_reaping() {
        use std::io::Read;
        use std::os::fd::AsRawFd;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;

        crate::test_env::with_temp_team_machine_home(|home| {
            let fifo = home.join("scan-started");
            let fifo_name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(fifo_name.as_ptr(), 0o600) }, 0);
            let rclone = home.join("rclone");
            fs::write(
                &rclone,
                format!(
                    "#!/bin/sh\nif [ \"$1\" = lsjson ]; then\n  printf '[{{\"Path\":\"prefix\",\"Size\":-1,\"IsDir\":true}}]\\n'\n  exit 0\nfi\nprintf x > '{}'\nexec sleep 30\n",
                    fifo.display()
                ),
            )
            .unwrap();
            fs::set_permissions(&rclone, fs::Permissions::from_mode(0o700)).unwrap();
            fs::write(crate::config::config_path().unwrap(), serde_json::to_vec(&serde_json::json!({
                "artifacts": { "sync": { "enabled": true, "rclone": rclone, "default_destination": "test", "destinations": { "test": { "remote": "test:history", "max_bytes": 1000 } } } }
            })).unwrap()).unwrap();
            let log = home.join("pty.log");
            fs::write(&log, b"retain this history").unwrap();
            let metadata = fs::metadata(&log).unwrap();
            let mtime_ms = metadata
                .modified()
                .unwrap()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64;
            let plan = plan_from_entries(
                RetentionPolicy {
                    retention_days: 1,
                    session_log_retention_days: 0,
                    disk_budget_mb: 1,
                    unused_log_grace_ms: 0,
                },
                vec![PtyLogEntry {
                    session_id: "quiet-probe".into(),
                    path: log.clone(),
                    size: metadata.len(),
                    mtime_ms,
                    live: false,
                    fresh: false,
                }],
                mtime_ms + 86_400_000,
            );
            let mut signal_pipe = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&fifo)
                .unwrap();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let mut poll = libc::pollfd {
                        fd: signal_pipe.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    assert_eq!(
                        unsafe { libc::poll(&mut poll, 1, 5000) },
                        1,
                        "namespace scan did not start"
                    );
                    let mut signal = [0];
                    signal_pipe.read_exact(&mut signal).unwrap();
                    crate::windows::with_gate(|state| {
                        assert!(
                            state
                                .grants
                                .iter()
                                .all(|grant| grant.command != "pty retention")
                        );
                        state.pending.push(quiet_entry());
                    })
                    .unwrap();
                });
                assert!(!apply_plan(&plan, true).unwrap());
            });
            assert_eq!(fs::read(&log).unwrap(), b"retain this history");
            assert!(read_reaped_marker(&log).is_none());

            crate::windows::with_gate(|state| state.pending.clear()).unwrap();
            fs::write(crate::config::config_path().unwrap(), b"{}").unwrap();
            assert!(apply_plan(&plan, true).is_err());
            assert_eq!(fs::read(&log).unwrap(), b"retain this history");
            assert!(read_reaped_marker(&log).is_none());
        });
    }
}
