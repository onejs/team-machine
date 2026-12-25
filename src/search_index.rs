use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use crate::activity::Activity;
use crate::events::Event;
use crate::session::SessionRecord;

const SCHEMA_VERSION: i64 = 6;
const EXTERNAL_INDEX_TAIL_BYTES: u64 = 512 * 1024;
const EXTERNAL_INDEX_ENTRY_LIMIT: usize = 128;
pub(super) const MAX_INDEXED_TEXT_BYTES: usize = 8 * 1024;
const EXTERNAL_INVENTORY_REFRESH: std::time::Duration = std::time::Duration::from_secs(5 * 60);
const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const RETENTION_PRUNE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60 * 60);
// each delete batch also removes its FTS postings, so keep the write lock short:
// on a cold 21 GB index 200 sessions took 120 ms at p50 and seconds at the tail.
const RETENTION_PRUNE_BATCH: usize = 500;
const RETENTION_PRUNE_SESSIONS: usize = 50;
// a 4096-page step took 900 ms on a cold 21 GB index.
const RETENTION_VACUUM_PAGES: u32 = 256;
// fts5 deletes leave tombstones until a merge rewrites their segments: on pro-128 a full merge after the first prune took used space from 17.65 GB to 7.45 GB. compact once pruned rows reach a quarter of the live ones.
const FTS_COMPACT_MIN_PRUNED: u64 = 10_000;
const FTS_COMPACT_STEP_PAGES: u32 = 200;
const FTS_PRUNED_META: &str = "fts_pruned_rows";
const FTS_COMPACTING_META: &str = "fts_compacting";
/// harnesses that run commands rather than agents: their sessions keep the shorter job window.
const JOB_HARNESSES: [&str; 2] = ["shell", "other"];

/// how long a session stays indexed after its last activity, by kind. the agent window also ages conversation events out of agent sessions it keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SearchRetention {
    pub agent_ms: u64,
    pub job_ms: u64,
}

#[derive(Clone)]
pub(crate) struct SearchIndex {
    connection: Arc<Mutex<Connection>>,
    path: Arc<Path>,
    reader: Arc<Mutex<Option<Connection>>>,
    external_cursor: Arc<Mutex<Option<PathBuf>>>,
    external_inventory: Arc<Mutex<ExternalInventory>>,
    /// Whether `team_machine_quarantine` in `search_meta` is non-empty. Lets
    /// the hot writer path skip the heal check with one relaxed load.
    quarantine_nonempty: Arc<std::sync::atomic::AtomicBool>,
    /// Sessions past their window and conversation events older than the
    /// agent window are neither indexed nor kept. None keeps everything.
    retention: Option<SearchRetention>,
}

#[derive(Default)]
struct ExternalInventory {
    refreshed_at: Option<Instant>,
    paths: Vec<PathBuf>,
    /// false when the walk hit its deadline: `paths` is a prefix of the
    /// corpus, so it cannot prove sources missing or the index complete.
    complete: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct IndexedDocument {
    pub machine_id: Option<String>,
    pub session_id: String,
    pub source: String,
    pub harness: String,
    pub scope: String,
    pub cwd: String,
    pub title: Option<String>,
    pub tags: Vec<String>,
    pub waiting_on: String,
    pub ts_ms: u64,
    pub kind: String,
    pub seq: Option<u64>,
    pub text: String,
    pub is_human: bool,
    pub origin: Option<String>,
}

pub(crate) struct SearchQuery<'a> {
    pub candidate: Option<&'a str>,
    pub scope: Option<&'a str>,
    pub since_ms: Option<u64>,
    /// Keep directly-human turns only. A relayed agent instruction is indexed
    /// as a human-scored user_message carrying its relaying session in
    /// `origin`, so the predicate excludes user_message rows with an origin
    /// rather than trusting `is_human` alone.
    pub human_only: bool,
    pub tracked_only: bool,
    /// ANY-match tag prefilter (already normalized); empty disables it. Applied
    /// in SQL before the row budget so unrelated recent rows cannot evict
    /// eligible matches.
    pub tags: &'a [String],
    /// Exact waiting-on prefilter (already normalized); None disables it.
    pub waiting_on: Option<&'a str>,
    /// One session's rows only (a chat's find); None searches every session.
    pub session: Option<&'a str>,
    pub row_limit: usize,
    pub deadline: Instant,
}

pub(crate) struct SearchQueryResult {
    pub documents: Vec<IndexedDocument>,
    pub truncated: bool,
    pub team_machine_index_complete: bool,
    pub external_index_complete: bool,
    /// Sessions (or session files) the last repair pass could not read,
    /// excluded from results and reported as one coverage line.
    pub team_machine_quarantine_count: usize,
    /// The quarantined files themselves, so the coverage report can name
    /// them instead of pointing at a daemon log.
    pub team_machine_quarantine: Vec<QuarantinedSource>,
    pub timed_out: bool,
}

/// the outcome of one [`SearchIndex::rebuild_team_machine`] pass: it finishes over every readable source, so `complete` is true unless the durable listing failed or transient index-write contention deferred part of it. file failures land in `quarantined`, which persists in `search_meta` until the live writer heals each session. transient SQLite contention is never quarantined: those sessions are deferred, the pass reports incomplete, and the persisted quarantine list is left untouched so a busy moment cannot quarantine readable history.
pub(crate) struct RebuildReport {
    pub complete: bool,
    pub quarantined: Vec<QuarantinedSource>,
}

/// true when `error` is transient SQLite writer contention (SQLITE_BUSY or SQLITE_LOCKED anywhere in the chain) rather than an unreadable or corrupt source.
fn is_transient_index_contention(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|cause| {
            cause
                .downcast_ref::<rusqlite::Error>()
                .and_then(rusqlite::Error::sqlite_error_code)
        })
        .any(|code| {
            matches!(
                code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            )
        })
}

/// sorts one repair-pass index failure into a genuine quarantine or a transient deferral; deferred sessions are left for the next pass or live writer.
fn note_repair_failure(
    quarantined: &mut Vec<QuarantinedSource>,
    deferred: &mut usize,
    record: &SessionRecord,
    corpus: &str,
    error: anyhow::Error,
) {
    if is_transient_index_contention(&error) {
        tracing::warn!(
            session_id = record.id,
            corpus,
            "search index: deferring session repair after transient index contention: {error:#}"
        );
        *deferred += 1;
    } else {
        tracing::warn!(
            session_id = record.id,
            "search index: quarantining session after repair failed: {error:#}"
        );
        quarantined.push(QuarantinedSource::for_record(record, corpus, &error));
    }
}

/// one session file a repair pass could not read, with the failure kept so the coverage report can name file and reason without a daemon log.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct QuarantinedSource {
    pub session_id: String,
    /// Which file failed: `record`, `events`, or `summaries`.
    pub corpus: String,
    pub path: String,
    /// The failure, one line. Older persisted entries predate this field.
    #[serde(default)]
    pub error: String,
}

impl QuarantinedSource {
    fn for_record(record: &SessionRecord, corpus: &str, error: &anyhow::Error) -> Self {
        QuarantinedSource {
            session_id: record.id.clone(),
            corpus: corpus.to_string(),
            path: match corpus {
                "events" => record.events_path.to_string_lossy().into_owned(),
                "summaries" => record.summary_path.to_string_lossy().into_owned(),
                _ => String::new(),
            },
            error: format!("{error:#}"),
        }
    }
}

/// Durable record files are `<id>.json`; the stem recovers the session id
/// even when the file itself won't parse.
fn session_id_from_record_path(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[derive(Clone)]
struct Document {
    id: String,
    ts_ms: u64,
    kind: String,
    seq: Option<u64>,
    text: String,
    is_human: bool,
    origin: Option<String>,
}

impl SearchIndex {
    pub(crate) fn open_default() -> Result<Self> {
        let search = &crate::config_engine::runtime_global_engine()?.search;
        let path = crate::home_layout::SEARCH_INDEX.prepare()?;
        Self::open_with_retention(
            &path,
            Some(SearchRetention {
                agent_ms: search.retention_days().saturating_mul(DAY_MS),
                job_ms: search.job_retention_days().saturating_mul(DAY_MS),
            }),
        )
    }

    #[cfg(test)]
    pub(crate) fn open(path: &Path) -> Result<Self> {
        Self::open_with_retention(path, None)
    }

    pub(crate) fn open_with_retention(
        path: &Path,
        retention: Option<SearchRetention>,
    ) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create search index directory {}", parent.display()))?;
        }
        if path.exists() {
            let existing =
                Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let version: i64 =
                existing.pragma_query_value(None, "user_version", |row| row.get(0))?;
            drop(existing);
            if version > SCHEMA_VERSION {
                bail!("search index schema {version} is newer than supported {SCHEMA_VERSION}");
            }
            if version > 0 && version < SCHEMA_VERSION {
                for stale in [
                    path.to_path_buf(),
                    PathBuf::from(format!("{}-wal", path.display())),
                    PathBuf::from(format!("{}-shm", path.display())),
                ] {
                    match std::fs::remove_file(&stale) {
                        Ok(()) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => {
                            return Err(error).with_context(|| {
                                format!("replace derived search index {}", stale.display())
                            });
                        }
                    }
                }
            }
        }
        let mut connection = Connection::open(path)
            .with_context(|| format!("open search index {}", path.display()))?;
        connection.busy_timeout(std::time::Duration::from_secs(2))?;
        // only takes effect before the first table exists; a stale-version
        // file was deleted above, so every index this build creates has it.
        connection.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        // the FTS corpus is gigabytes with an upsert per landed session
        // write; the 2 MB default page cache turns every one into a pread
        // storm. cache_size is negative-KiB, mmap_size a byte ceiling.
        connection.pragma_update(None, "cache_size", -131072)?;
        connection.pragma_update(None, "mmap_size", 1073741824)?;
        install_schema(&mut connection)?;
        connection.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_search_source_external
             ON search_source(source_id, corpus, fingerprint)
             WHERE corpus IN ('external', 'external_claimed');",
        )?;
        // pre-contention-repair coverage can be complete with readable history quarantined: invalidate only that coverage once, keeping documents and quarantine until an uncontended repair settles them.
        if !meta_is_true(&connection, "team_machine_repair_current")? {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // another opener may have completed migration while we waited.
            if !meta_is_true(&transaction, "team_machine_repair_current")? {
                set_meta_in(&transaction, "team_machine_complete", "0")?;
                set_meta_in(&transaction, "team_machine_repair_current", "1")?;
            }
            transaction.commit()?;
        }
        // revisit event sources with app sends plus native archives whose injected messages used to be marked human; keep the index available and report incomplete until the repair walk settles.
        if !meta_is_true(&connection, "human_search_attribution_current")? {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !meta_is_true(&transaction, "human_search_attribution_current")? {
                transaction.execute(
                    "UPDATE search_source SET fingerprint = 'human-attribution-v1:' || fingerprint
                     WHERE corpus = 'external' OR (corpus = 'event' AND source_id IN (
                         SELECT DISTINCT source_id FROM search_document
                         WHERE kind = 'send' AND origin LIKE 'service:daemon-client@%'
                           AND id LIKE '%:send:%' AND id NOT LIKE '%:send:tm:injection:%'
                     ))",
                    [],
                )?;
                set_meta_in(&transaction, "team_machine_complete", "0")?;
                set_meta_in(&transaction, "external_complete", "0")?;
                set_meta_in(&transaction, REBUILD_CURSOR_META_KEY, "")?;
                set_meta_in(&transaction, "human_search_attribution_current", "1")?;
            }
            transaction.commit()?;
        }
        // revisit event sources whose daemon-client sends used to read human on the actor alone: wait completion wakes and other daemon-minted ids are machine output. only sources holding such a send reopen; app and terminal sends (local: ids) keep their attribution.
        if !meta_is_true(&connection, "human_search_attribution_v2_current")? {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !meta_is_true(&transaction, "human_search_attribution_v2_current")? {
                transaction.execute(
                    "UPDATE search_source SET fingerprint = 'human-attribution-v2:' || fingerprint
                     WHERE corpus = 'event' AND source_id IN (
                         SELECT DISTINCT source_id FROM search_document
                         WHERE kind = 'send' AND origin LIKE 'service:daemon-client@%'
                           AND id LIKE '%:send:%' AND id NOT LIKE '%:send:tm:injection:%'
                           AND id NOT LIKE '%:send:local:%'
                     )",
                    [],
                )?;
                set_meta_in(&transaction, "team_machine_complete", "0")?;
                set_meta_in(&transaction, REBUILD_CURSOR_META_KEY, "")?;
                set_meta_in(&transaction, "human_search_attribution_v2_current", "1")?;
            }
            transaction.commit()?;
        }
        // heal v2 indexes whose racing rebuild marked complete with stale wait-wake rows: CLI and daemon repair skip the rebuild when complete, so only sources still holding a daemon-minted daemon-client send that reads human reopen; app and terminal sends (local: ids) never match.
        if !meta_is_true(&connection, "human_search_attribution_v3_current")? {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !meta_is_true(&transaction, "human_search_attribution_v3_current")? {
                let reopened = transaction.execute(
                    "UPDATE search_source SET fingerprint = 'human-attribution-v3:' || fingerprint
                     WHERE corpus = 'event' AND source_id IN (
                         SELECT DISTINCT source_id FROM search_document
                         WHERE kind = 'send' AND origin LIKE 'service:daemon-client@%'
                           AND id LIKE '%:send:%' AND id NOT LIKE '%:send:tm:injection:%'
                           AND id NOT LIKE '%:send:local:%' AND is_human != 0
                     )",
                    [],
                )?;
                if reopened > 0 {
                    set_meta_in(&transaction, "team_machine_complete", "0")?;
                    set_meta_in(&transaction, REBUILD_CURSOR_META_KEY, "")?;
                }
                set_meta_in(&transaction, "human_search_attribution_v3_current", "1")?;
            }
            transaction.commit()?;
        }
        // heal indexes whose unlinked codex harness context turns still read human (environment snapshot and goal continuations nobody typed). only sources still holding such a row reopen. a user turn linked to a send takes attribution from the send, so a linked owner quote of a harness tag stays human; relayed mail (origin set) never matches.
        if !meta_is_true(&connection, "human_search_attribution_v4_current")? {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !meta_is_true(&transaction, "human_search_attribution_v4_current")? {
                let reopened_events = transaction.execute(
                    "UPDATE search_source SET fingerprint = 'human-attribution-v4:' || fingerprint
                     WHERE corpus = 'event' AND source_id IN (
                         SELECT DISTINCT source_id FROM search_document
                         WHERE kind = 'user_message' AND is_human != 0 AND origin IS NULL
                           AND (ltrim(text) LIKE '<environment\\_context>%' ESCAPE '\\'
                             OR ltrim(text) LIKE '<codex\\_internal\\_context%' ESCAPE '\\')
                           AND NOT EXISTS (
                               SELECT 1 FROM search_document AS send
                               WHERE send.source_id = search_document.source_id
                                 AND send.kind = 'send'
                                 AND send.id = REPLACE(search_document.id, ':user:', ':send:')
                           )
                     )",
                    [],
                )?;
                let reopened_external = transaction.execute(
                    "UPDATE search_source SET fingerprint = 'human-attribution-v4:' || fingerprint
                     WHERE corpus = 'external' AND source_id IN (
                         SELECT DISTINCT source_id FROM search_document
                         WHERE kind = 'user_message' AND is_human != 0 AND origin IS NULL
                           AND (ltrim(text) LIKE '<environment\\_context>%' ESCAPE '\\'
                             OR ltrim(text) LIKE '<codex\\_internal\\_context%' ESCAPE '\\')
                           AND NOT EXISTS (
                               SELECT 1 FROM search_document AS send
                               WHERE send.source_id = search_document.source_id
                                 AND send.kind = 'send'
                                 AND send.id = REPLACE(search_document.id, ':user:', ':send:')
                           )
                     )",
                    [],
                )?;
                if reopened_events > 0 {
                    set_meta_in(&transaction, "team_machine_complete", "0")?;
                    set_meta_in(&transaction, REBUILD_CURSOR_META_KEY, "")?;
                }
                if reopened_external > 0 {
                    set_meta_in(&transaction, "external_complete", "0")?;
                }
                set_meta_in(&transaction, "human_search_attribution_v4_current", "1")?;
            }
            transaction.commit()?;
        }
        // heal indexes holding codex poll and sleep steers read as human: the tailer delivers them as user turns nobody typed. a user turn linked to a send takes attribution from the send.
        if !meta_is_true(&connection, "human_search_attribution_v5_current")? {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !meta_is_true(&transaction, "human_search_attribution_v5_current")? {
                let steer_rows = "SELECT DISTINCT source_id FROM search_document
                         WHERE kind = 'user_message' AND is_human != 0 AND origin IS NULL
                           AND (ltrim(text) LIKE 'Team Machine: you have polled %'
                             OR ltrim(text) LIKE 'Team Machine: you have called sleep %'
                             OR ltrim(text) LIKE 'Team Machine: this session has made %')
                           AND NOT EXISTS (
                               SELECT 1 FROM search_document AS send
                               WHERE send.source_id = search_document.source_id
                                 AND send.kind = 'send'
                                 AND send.id = REPLACE(search_document.id, ':user:', ':send:')
                                 AND send.is_human != 0
                           )";
                let reopened_events = transaction.execute(
                    &format!(
                        "UPDATE search_source SET fingerprint = 'human-attribution-v5:' || fingerprint
                         WHERE corpus = 'event' AND source_id IN ({steer_rows})"
                    ),
                    [],
                )?;
                let reopened_external = transaction.execute(
                    &format!(
                        "UPDATE search_source SET fingerprint = 'human-attribution-v5:' || fingerprint
                         WHERE corpus = 'external' AND source_id IN ({steer_rows})"
                    ),
                    [],
                )?;
                if reopened_events > 0 {
                    set_meta_in(&transaction, "team_machine_complete", "0")?;
                    set_meta_in(&transaction, REBUILD_CURSOR_META_KEY, "")?;
                }
                if reopened_external > 0 {
                    set_meta_in(&transaction, "external_complete", "0")?;
                }
                set_meta_in(&transaction, "human_search_attribution_v5_current", "1")?;
            }
            transaction.commit()?;
        }
        let quarantine_nonempty = !quarantine_entries_in(&connection).is_empty();
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
            path: Arc::from(path),
            reader: Arc::new(Mutex::new(None)),
            external_cursor: Arc::new(Mutex::new(None)),
            external_inventory: Arc::new(Mutex::new(ExternalInventory::default())),
            quarantine_nonempty: Arc::new(std::sync::atomic::AtomicBool::new(quarantine_nonempty)),
            retention,
        })
    }

    fn retention_cutoff_ms(&self) -> Option<u64> {
        self.retention
            .map(|retention| crate::session::now_ms().saturating_sub(retention.agent_ms))
    }

    /// whether a session last active at `last_active_ms` is past its window. the indexers skip such a session and the prune removes it, so a pruned session is never written back.
    fn session_expired(&self, harness: &str, last_active_ms: u64) -> bool {
        self.retention.is_some_and(|retention| {
            let window = if JOB_HARNESSES.contains(&harness) {
                retention.job_ms
            } else {
                retention.agent_ms
            };
            last_active_ms < crate::session::now_ms().saturating_sub(window)
        })
    }

    fn record_expired(&self, session: &SessionRecord, latest_ms: u64) -> bool {
        self.session_expired(
            session.harness.as_str(),
            session
                .last_state_change_ms
                .max(session.started_at_ms)
                .max(latest_ms),
        )
    }

    /// removes what retention no longer keeps, in short batches within `budget`: sessions past their window leave entirely (documents in every corpus, sources, session row, and with them their fts postings), and kept sessions lose conversation events older than the agent window. a deletion pass cut short resumes on the next call; a finished one waits an hour. every call then advances any fts compaction and returns freed pages to the filesystem.
    pub(crate) fn prune_expired(&self, budget: std::time::Duration) -> Result<()> {
        let started = Instant::now();
        // deletion and merging take at most half; freeing pages keeps the rest, since on studio-64 a merge freed 11k pages a minute while one trailing vacuum step returned 256.
        let deadline = started + budget / 2;
        let Some(retention) = self.retention else {
            return Ok(());
        };
        const LAST_PRUNE: &str = "last_retention_prune";
        let now = crate::session::now_ms();
        let policy = format!("{}/{}", retention.agent_ms, retention.job_ms);
        let due = {
            let connection = self.connection.lock().expect("search index lock poisoned");
            !meta_value_in(&connection, LAST_PRUNE)
                .as_deref()
                .and_then(|last| last.rsplit_once(':'))
                .is_some_and(|(last_policy, at)| {
                    last_policy == policy
                        && at.parse::<u64>().is_ok_and(|at| {
                            now >= at && now - at < RETENTION_PRUNE_INTERVAL.as_millis() as u64
                        })
                })
        };
        let mut start_compaction = false;
        if due {
            let (deleted, finished) = self.delete_expired(retention, now, deadline)?;
            let connection = self.connection.lock().expect("search index lock poisoned");
            let pruned = meta_value_in(&connection, FTS_PRUNED_META)
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(0)
                + deleted as u64;
            set_meta_in(&connection, FTS_PRUNED_META, &pruned.to_string())?;
            if finished {
                set_meta_in(&connection, LAST_PRUNE, &format!("{policy}:{now}"))?;
                if pruned >= FTS_COMPACT_MIN_PRUNED
                    && !meta_is_true(&connection, FTS_COMPACTING_META)?
                {
                    let live: i64 = connection.query_row(
                        "SELECT count(*) FROM search_document",
                        [],
                        |row| row.get(0),
                    )?;
                    start_compaction = pruned.saturating_mul(4) >= live as u64;
                }
            }
        }
        let compacting = start_compaction || {
            let connection = self.connection.lock().expect("search index lock poisoned");
            meta_is_true(&connection, FTS_COMPACTING_META)?
        };
        if compacting {
            // one merge step can take seconds on a giant prefix doclist; its own connection keeps the shared lock free, so live writes wait out their busy timeout and retry instead of blocking.
            let compactor = Connection::open(&self.path)?;
            compactor.busy_timeout(std::time::Duration::from_secs(2))?;
            if start_compaction {
                // a negative merge schedules every current segment into one merge; positive steps then finish it and otherwise only automerge, so compaction ends even while documents keep arriving.
                fts_merge_step(&compactor, -(FTS_COMPACT_STEP_PAGES as i64))?;
                set_meta_in(&compactor, FTS_COMPACTING_META, "1")?;
                set_meta_in(&compactor, FTS_PRUNED_META, "0")?;
            }
            while Instant::now() < deadline {
                if fts_merge_step(&compactor, FTS_COMPACT_STEP_PAGES as i64)? < 2 {
                    set_meta_in(&compactor, FTS_COMPACTING_META, "0")?;
                    break;
                }
            }
        }
        let vacuum_deadline = (started + budget).max(Instant::now() + budget / 2);
        // one short write per step, releasing the shared connection between steps so live writes interleave.
        while Instant::now() < vacuum_deadline {
            let connection = self.connection.lock().expect("search index lock poisoned");
            let free: i64 =
                connection.pragma_query_value(None, "freelist_count", |row| row.get(0))?;
            if free == 0 {
                break;
            }
            // each step frees one page, so the statement must be driven to the end.
            let mut vacuum = connection.prepare_cached(&format!(
                "PRAGMA incremental_vacuum({RETENTION_VACUUM_PAGES})"
            ))?;
            let mut freed = vacuum.query([])?;
            while freed.next()?.is_some() {}
        }
        Ok(())
    }

    /// deletes expired sessions and aged events in short transactions until `deadline`; returns the documents deleted and whether nothing expired is left.
    fn delete_expired(
        &self,
        retention: SearchRetention,
        now: u64,
        deadline: Instant,
    ) -> Result<(usize, bool)> {
        let agent_cutoff = now.saturating_sub(retention.agent_ms) as i64;
        let job_cutoff = now.saturating_sub(retention.job_ms) as i64;
        let jobs = JOB_HARNESSES
            .map(|harness| format!("'{harness}'"))
            .join(", ");
        // rowid order is roughly oldest first, so a backlog scan stops early without an index on updated_at_ms.
        let expired_sessions = format!(
            "SELECT session_id FROM search_session
             WHERE updated_at_ms < ?1 OR (updated_at_ms < ?2 AND harness IN ({jobs}))
             LIMIT ?3"
        );
        let mut total = 0;
        while Instant::now() < deadline {
            let mut connection = self.connection.lock().expect("search index lock poisoned");
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut deleted = transaction.execute(
                "DELETE FROM search_document WHERE id IN (
                     SELECT id FROM search_document
                     WHERE corpus = 'event' AND ts_ms < ?1 LIMIT ?2)",
                params![agent_cutoff, RETENTION_PRUNE_BATCH as i64],
            )?;
            let expired = transaction
                .prepare(&expired_sessions)?
                .query_map(
                    params![agent_cutoff, job_cutoff, RETENTION_PRUNE_SESSIONS as i64],
                    |row| row.get::<_, String>(0),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            {
                // a session's sources are its three team-machine ids plus any source its documents name (a native codex file).
                let mut sources = transaction.prepare(
                    "DELETE FROM search_source
                     WHERE source_id IN (SELECT source_id FROM search_document WHERE session_id = ?1)
                        OR source_id IN ('team-machine:header:' || ?1, 'team-machine:event:' || ?1,
                                         'team-machine:summary:' || ?1)",
                )?;
                let mut documents =
                    transaction.prepare("DELETE FROM search_document WHERE session_id = ?1")?;
                let mut sessions =
                    transaction.prepare("DELETE FROM search_session WHERE session_id = ?1")?;
                for session_id in &expired {
                    sources.execute([session_id])?;
                    deleted += documents.execute([session_id])?;
                    sessions.execute([session_id])?;
                }
            }
            transaction.commit()?;
            total += deleted;
            if deleted + expired.len() == 0 {
                return Ok((total, true));
            }
        }
        Ok((total, false))
    }

    fn open_reader(&self) -> Result<Connection> {
        let connection =
            Connection::open_with_flags(&self.path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        connection.busy_timeout(std::time::Duration::from_secs(2))?;
        // reader serves interactive searches and already mmaps up to 1 GiB; a 16 MB page cache avoids pinning a second 128 MB pcache alongside the writer.
        connection.pragma_update(None, "cache_size", -16384)?;
        connection.pragma_update(None, "mmap_size", 1073741824)?;
        Ok(connection)
    }

    pub(crate) fn index_session_header(&self, session: &SessionRecord) -> Result<()> {
        if self.record_expired(session, 0) {
            return Ok(());
        }
        let tags = serde_json::to_string(
            &session
                .latest_summary
                .as_ref()
                .map(|summary| summary.tags.as_slice())
                .unwrap_or_default(),
        )?;
        let waiting_on = session
            .latest_summary
            .as_ref()
            .map(|summary| summary.waiting_on.as_str())
            .unwrap_or_default();
        let fingerprint = serde_json::to_string(&(
            &session.machine_id,
            session.harness.as_str(),
            session.kind.as_str(),
            &session.scope,
            &session.cwd,
            &session.title,
            &tags,
            waiting_on,
            &session.command,
            session.started_at_ms,
        ))?;
        let source_id = format!("team-machine:header:{}", session.id);
        let mut connection = self.connection.lock().expect("search index lock poisoned");
        if source_is_current(&connection, &source_id, &fingerprint)? {
            return Ok(());
        }
        // immediate, not deferred: these transactions always write, and a deferred read-then-write upgrade fails with database-is-locked while another connection reads. taking the write lock up front makes contention wait at begin.
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;

        transaction.execute(
            "INSERT INTO search_session (
                 session_id, machine_id, source, harness, scope, cwd, title, tags_json,
                 waiting_on, updated_at_ms
             ) VALUES (?1, ?2, 'team-machine', ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(session_id) DO UPDATE SET
                 machine_id = excluded.machine_id,
                 source = excluded.source,
                 harness = excluded.harness,
                 scope = excluded.scope,
                 cwd = excluded.cwd,
                 title = excluded.title,
                 tags_json = excluded.tags_json,
                 waiting_on = excluded.waiting_on,
                 updated_at_ms = excluded.updated_at_ms",
            params![
                session.id,
                session.machine_id,
                session.harness.as_str(),
                session.scope,
                session.cwd,
                session.title,
                tags,
                waiting_on,
                session.last_state_change_ms as i64,
            ],
        )?;

        let mut documents = Vec::new();
        if let Some(title) = session
            .title
            .as_deref()
            .filter(|title| !title.trim().is_empty())
        {
            documents.push(Document {
                id: format!("team-machine:{}:header:title", session.id),
                ts_ms: session.started_at_ms,
                kind: "session_title".to_string(),
                seq: None,
                text: title.to_string(),
                is_human: false,
                origin: None,
            });
        }
        let command = session.command.join(" ");
        if !command.trim().is_empty() {
            documents.push(Document {
                id: format!("team-machine:{}:header:command", session.id),
                ts_ms: session.started_at_ms,
                kind: "command".to_string(),
                seq: None,
                text: command,
                is_human: false,
                origin: None,
            });
        }
        replace_documents(&transaction, &session.id, "header", &source_id, &documents)?;
        record_source(
            &transaction,
            &source_id,
            &session.id,
            "header",
            &fingerprint,
        )?;
        transaction.commit()?;
        clear_quarantine_in(
            &connection,
            &self.quarantine_nonempty,
            &session.id,
            "record",
        );
        Ok(())
    }

    pub(crate) fn index_session_events(
        &self,
        session: &SessionRecord,
        events: &[(u64, Event)],
        complete_fold: bool,
        fingerprint: &str,
    ) -> Result<()> {
        let latest_ms = events.iter().map(|(_, event)| event.ts_ms()).max();
        if self.record_expired(session, latest_ms.unwrap_or(0)) {
            return Ok(());
        }
        let source_id = format!("team-machine:event:{}", session.id);
        let mut connection = self.connection.lock().expect("search index lock poisoned");
        if fingerprint == "missing" {
            connection.execute(
                "UPDATE search_source SET fingerprint = ?1 WHERE source_id = ?2",
                params![fingerprint, source_id],
            )?;
            return Ok(());
        }
        if event_source_is_current(&connection, &source_id, fingerprint, complete_fold)? {
            return Ok(());
        }
        let stored_fingerprint = if complete_fold {
            None
        } else {
            connection
                .query_row(
                    "SELECT fingerprint FROM search_source WHERE source_id = ?1",
                    [&source_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
        };
        if !complete_fold && stored_fingerprint.is_none() {
            bail!(
                "search index has no complete event baseline for {}",
                session.id
            );
        }

        // native capture can arrive in a later fold than its send. the send
        // document is already our attribution store; do not guess from text.
        let mut previous_senders = HashMap::new();
        if !complete_fold {
            let mut lookup = connection.prepare_cached(
                "SELECT is_human FROM search_document WHERE id = ?1 AND kind = 'send'",
            )?;
            for (_, event) in events {
                if let Event::Activity {
                    activity:
                        Activity::UserMessage {
                            message_id: Some(id),
                            ..
                        },
                    ..
                } = event
                    && let Some(human) = lookup
                        .query_row([send_document_id(&session.id, id)], |row| {
                            row.get::<_, bool>(0)
                        })
                        .optional()?
                {
                    previous_senders.insert(id.as_str(), human);
                }
            }
        }
        let mut documents = event_documents(session, events, &previous_senders);
        // app-server capture can also beat the send audit row. repair the
        // already indexed observation when its authoritative sender arrives.
        if !complete_fold {
            let mut observations = Vec::new();
            let mut lookup = connection.prepare_cached(
                "SELECT ts_ms, seq, text FROM search_document
                 WHERE id = ?1 AND kind = 'user_message' AND origin IS NULL",
            )?;
            for (_, event) in events {
                if let Event::Send {
                    message_id: Some(id),
                    actor,
                    ..
                } = event
                {
                    previous_senders.insert(
                        id.as_str(),
                        event.is_human_send() || actor.as_ref().is_some_and(|a| a.is_human()),
                    );
                    if let Some((ts_ms, seq, text)) = lookup
                        .query_row([user_document_id(&session.id, id)], |row| {
                            Ok((
                                row.get::<_, u64>(0)?,
                                row.get::<_, u64>(1)?,
                                row.get::<_, String>(2)?,
                            ))
                        })
                        .optional()?
                    {
                        observations.push((
                            seq,
                            Event::Activity {
                                ts_ms,
                                turn_id: None,
                                source: "search_attribution".into(),
                                confidence: crate::events::Confidence::Exact,
                                activity: Activity::UserMessage {
                                    text,
                                    session_id: None,
                                    message_id: Some(id.clone()),
                                },
                            },
                        ));
                    }
                }
            }
            documents.extend(event_documents(session, &observations, &previous_senders));
        }
        if let Some(cutoff) = self.retention_cutoff_ms() {
            documents.retain(|document| document.ts_ms >= cutoff);
        }
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if complete_fold {
            replace_documents(&transaction, &session.id, "event", &source_id, &documents)?;
        } else {
            insert_documents(&transaction, &session.id, "event", &source_id, &documents)?;
        }
        // activity keeps a session inside its window even when its header never changes (a long-running job).
        if let Some(latest_ms) = latest_ms {
            transaction.execute(
                "UPDATE search_session SET updated_at_ms = ?2
                 WHERE session_id = ?1 AND updated_at_ms < ?2",
                params![session.id, latest_ms as i64],
            )?;
        }
        // an incremental fold only appends new rows, so it must not retire a
        // pending re-attribution: carry the marker onto the new fingerprint
        // and let the repair walk clear it with a full refold.
        let carried = (!complete_fold)
            .then(|| {
                stored_fingerprint
                    .as_deref()
                    .map(stale_attribution_marker)
                    .unwrap_or_default()
            })
            .filter(|marker| !marker.is_empty())
            .map(|marker| format!("{marker}{fingerprint}"));
        record_source(
            &transaction,
            &source_id,
            &session.id,
            "event",
            carried.as_deref().unwrap_or(fingerprint),
        )?;
        transaction.commit()?;
        clear_quarantine_in(
            &connection,
            &self.quarantine_nonempty,
            &session.id,
            "events",
        );
        Ok(())
    }

    pub(crate) fn index_session_summaries(
        &self,
        session: &SessionRecord,
        chunks: &[crate::chunks::SummaryChunk],
        fingerprint: &str,
    ) -> Result<()> {
        let latest_ms = chunks.iter().map(|chunk| chunk.ts_ms).max().unwrap_or(0);
        if self.record_expired(session, latest_ms) {
            return Ok(());
        }
        let source_id = format!("team-machine:summary:{}", session.id);
        let mut connection = self.connection.lock().expect("search index lock poisoned");
        if source_is_current(&connection, &source_id, fingerprint)? {
            return Ok(());
        }
        let documents = chunks
            .iter()
            .map(|chunk| Document {
                id: format!("team-machine:{}:summary:{}", session.id, chunk.seq),
                ts_ms: chunk.ts_ms,
                kind: "summary".to_string(),
                seq: Some(chunk.seq),
                text: format!("{}\n{}", chunk.headline, chunk.render_markdown()),
                is_human: false,
                origin: None,
            })
            .collect::<Vec<_>>();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        replace_documents(&transaction, &session.id, "summary", &source_id, &documents)?;
        record_source(
            &transaction,
            &source_id,
            &session.id,
            "summary",
            fingerprint,
        )?;
        transaction.commit()?;
        clear_quarantine_in(
            &connection,
            &self.quarantine_nonempty,
            &session.id,
            "summaries",
        );
        Ok(())
    }

    pub(crate) fn team_machine_complete(&self) -> Result<bool> {
        let connection = self.connection.lock().expect("search index lock poisoned");
        meta_is_true(&connection, "team_machine_complete").map_err(Into::into)
    }

    pub(crate) fn external_complete(&self) -> Result<bool> {
        let connection = self.connection.lock().expect("search index lock poisoned");
        meta_is_true(&connection, "external_complete").map_err(Into::into)
    }

    /// fills the Team Machine corpus directly from durable session files. installs with a populated Zero projection but an incomplete search index must not replay through SyncWriter, which would rewrite the Zero store and compete with phone sync; this touches only search.sqlite.
    /// a finished pass marks the index complete even when individual files fail: those are quarantined (counted, sampled, surfaced as one coverage line) instead of holding the index "still rebuilding". quarantined sessions heal through [`Self::index_session_header`] and friends once their files index.
    pub(crate) fn rebuild_team_machine(&self, deadline: Option<Instant>) -> Result<RebuildReport> {
        let crate::session::DurableRecords {
            mut records,
            moved,
            unreadable,
        } = crate::session::list_records_durable()?;
        // moved sessions are searchable from the relocated tree; they stay out of the cloud projection (see `DurableRecords::moved`) but the local index is where a recovery search looks.
        records.extend(moved);
        let mut quarantined = Vec::new();
        let mut deferred = 0usize;
        for (path, error) in unreadable {
            tracing::warn!(
                "search index: quarantining unreadable session record {}: {error}",
                path.display()
            );
            quarantined.push(QuarantinedSource {
                session_id: session_id_from_record_path(&path),
                corpus: "record".to_string(),
                path: path.to_string_lossy().into_owned(),
                error,
            });
        }

        // a caller with a time budget (the local CLI search) stops between sessions and leaves the index incomplete. restarting at the oldest session each pass could exhaust every budget before reaching newer ones, so a persisted cursor resumes each budgeted pass after the last finished session; the daemon's unbounded pass covers everything.
        let mut out_of_time = false;
        let mut resume_from = 0usize;
        if deadline.is_some() {
            let cursor = {
                let connection = self.connection.lock().expect("search index lock poisoned");
                meta_value_in(&connection, REBUILD_CURSOR_META_KEY)
            };
            if let Some(cursor) = cursor
                && let Some(position) = records.iter().position(|record| record.id == cursor)
            {
                resume_from = position + 1;
                // sessions skipped now were judged by an earlier pass; carry
                // its quarantine entries so completing here does not drop them.
                let skipped: HashSet<&str> = records[..resume_from]
                    .iter()
                    .map(|record| record.id.as_str())
                    .collect();
                let previous = {
                    let connection = self.connection.lock().expect("search index lock poisoned");
                    quarantine_entries_in(&connection)
                };
                quarantined.extend(
                    previous
                        .into_iter()
                        .filter(|entry| skipped.contains(entry.session_id.as_str())),
                );
            }
        }
        let mut finished_through = resume_from.checked_sub(1);
        for (position, record) in records.iter_mut().enumerate().skip(resume_from) {
            // at least one session per pass, so a spent budget still advances.
            if position > resume_from && deadline.is_some_and(|deadline| Instant::now() >= deadline)
            {
                out_of_time = true;
                break;
            }
            // a session past its window stays out without reading its files.
            if self.record_expired(record, 0) {
                if deferred == 0 {
                    finished_through = Some(position);
                }
                continue;
            }
            crate::session::enrich_latest_summary_read_only(record);
            crate::session::enrich_session_list_from_events_read_only(record);
            if let Err(error) = self.index_session_header(record) {
                note_repair_failure(&mut quarantined, &mut deferred, record, "record", error);
            }

            let events_fingerprint = source_fingerprint(&record.events_path, None);
            let read_events = self.session_events_current(record, &events_fingerprint);
            if let Err(error) = read_events {
                note_repair_failure(&mut quarantined, &mut deferred, record, "events", error);
            } else if matches!(read_events, Ok(false)) {
                match crate::events::read_all_indexed_lenient(&record.events_path) {
                    Ok((events, skipped)) => {
                        if skipped > 0 {
                            tracing::warn!(
                                session_id = record.id,
                                skipped,
                                "search index: skipped malformed event lines while indexing"
                            );
                        }
                        if let Err(error) =
                            self.index_session_events(record, &events, true, &events_fingerprint)
                        {
                            note_repair_failure(
                                &mut quarantined,
                                &mut deferred,
                                record,
                                "events",
                                error,
                            );
                        }
                    }
                    Err(error) => {
                        tracing::warn!(
                            session_id = record.id,
                            "search index: quarantining session with unreadable event log: {error:#}"
                        );
                        quarantined.push(QuarantinedSource::for_record(record, "events", &error));
                    }
                }
            }

            let chunks_path = crate::chunks::chunks_path_from_summary_path(&record.summary_path);
            let chunks_fingerprint = source_fingerprint(&chunks_path, None);
            let read_summaries = self.session_summaries_current(&record.id, &chunks_fingerprint);
            // read-only: the repair pass must not touch the state it inspects
            // (`ChunkLog::open` creates parent dirs and an empty log).
            if let Err(error) = read_summaries {
                note_repair_failure(&mut quarantined, &mut deferred, record, "summaries", error);
            } else if matches!(read_summaries, Ok(false)) {
                match crate::chunks::ChunkLog::read_all_at(&chunks_path) {
                    Ok(chunks) => {
                        if let Err(error) =
                            self.index_session_summaries(record, &chunks, &chunks_fingerprint)
                        {
                            note_repair_failure(
                                &mut quarantined,
                                &mut deferred,
                                record,
                                "summaries",
                                error,
                            );
                        }
                    }
                    Err(error) => {
                        // a missing log reads as empty, so any error here is genuine.
                        tracing::warn!(
                            session_id = record.id,
                            "search index: quarantining session with unreadable summary log: {error:#}"
                        );
                        quarantined.push(QuarantinedSource::for_record(
                            record,
                            "summaries",
                            &error,
                        ));
                    }
                }
            }
            // a session deferred on contention is revisited, so the cursor
            // never moves past work an earlier pass did not finish.
            if deferred == 0 {
                finished_through = Some(position);
            }
        }
        // the pass finished over every readable source: complete with quarantined gaps, unless transient contention deferred part of it. a deferred pass settles nothing: the persisted quarantine list stays and complete stays false so the next pass retries.
        let complete = self.settle_rebuild(&quarantined, deferred + usize::from(out_of_time))?;
        if out_of_time {
            tracing::warn!("search index: repair pass hit its time budget; index stays incomplete");
            // keep progress and coverage so the next budgeted pass resumes.
            let cursor = finished_through.map(|position| records[position].id.as_str());
            let persisted = match cursor {
                Some(cursor) => self.set_meta(REBUILD_CURSOR_META_KEY, cursor),
                None => Ok(()),
            }
            .and_then(|()| self.set_quarantine(&quarantined));
            if let Err(error) = persisted
                && !is_transient_index_contention(&error)
            {
                return Err(error);
            }
        } else {
            // a finished pass starts the next one from the beginning.
            match self.set_meta(REBUILD_CURSOR_META_KEY, "") {
                Ok(()) => {}
                Err(error) if is_transient_index_contention(&error) => {}
                Err(error) => return Err(error),
            }
        }
        if deferred > 0 {
            tracing::warn!(
                deferred,
                quarantined = quarantined.len(),
                "search index: repair pass deferred sessions on transient contention; index stays incomplete"
            );
        }
        Ok(RebuildReport {
            complete,
            quarantined,
        })
    }

    /// persists one repair pass's outcome and returns the pass's `complete`: false when any write was deferred by transient contention, in which case nothing is persisted. quarantine lands before the complete flag so a failed persist reads back as rebuilding, never complete with gaps. any other persist failure propagates.
    fn settle_rebuild(&self, quarantined: &[QuarantinedSource], deferred: usize) -> Result<bool> {
        if deferred > 0 {
            return Ok(false);
        }
        match self.set_quarantine(quarantined) {
            Ok(()) => {}
            Err(error) if is_transient_index_contention(&error) => return Ok(false),
            Err(error) => return Err(error),
        }
        match self.set_team_machine_complete(true) {
            Ok(()) => {}
            Err(error) if is_transient_index_contention(&error) => return Ok(false),
            Err(error) => return Err(error),
        }
        Ok(true)
    }

    pub(crate) fn refresh_external_codex(&self, deadline: Instant) -> Result<bool> {
        let refresh_inventory = self
            .external_inventory
            .lock()
            .expect("search index inventory lock poisoned")
            .refreshed_at
            .is_none_or(|refreshed_at| refreshed_at.elapsed() >= EXTERNAL_INVENTORY_REFRESH);
        if refresh_inventory {
            let (paths, inventory_complete) =
                crate::external_codex::session_files_checked(Some(deadline));
            let path_sources = paths
                .iter()
                .map(|path| format!("codex:{}", path.to_string_lossy()))
                .collect::<HashSet<_>>();
            let stale = {
                let connection = self.connection.lock().expect("search index lock poisoned");
                let mut statement = connection.prepare(
                    "SELECT source_id FROM search_source
                     WHERE corpus IN ('external', 'external_claimed')",
                )?;
                statement
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?
                    .into_iter()
                    .filter(|source_id| !path_sources.contains(source_id))
                    .collect::<Vec<_>>()
            };
            // a partial inventory proves nothing missing; stale sources stay.
            for source_id in stale.into_iter().filter(|_| inventory_complete) {
                self.remove_external_source(&source_id, "", "missing")?;
            }
            *self
                .external_inventory
                .lock()
                .expect("search index inventory lock poisoned") = ExternalInventory {
                // a partial walk is redone on the next pass, not cached.
                refreshed_at: inventory_complete.then(Instant::now),
                paths,
                complete: inventory_complete,
            };
        }
        let mut paths = self
            .external_inventory
            .lock()
            .expect("search index inventory lock poisoned")
            .paths
            .clone();
        if Instant::now() >= deadline {
            return Ok(false);
        }
        let previous = self
            .external_cursor
            .lock()
            .expect("search index cursor lock poisoned")
            .clone();
        if let Some(previous) = previous
            && let Some(index) = paths.iter().position(|path| *path == previous)
        {
            let next = (index + 1) % paths.len().max(1);
            paths.rotate_left(next);
        }
        let existing_fingerprints: HashMap<String, (String, String)> = {
            let connection = self.connection.lock().expect("search index lock poisoned");
            let mut statement = connection.prepare(
                "SELECT source_id, corpus, fingerprint FROM search_source
                 WHERE corpus IN ('external', 'external_claimed')",
            )?;
            statement
                .query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))?
                .collect::<rusqlite::Result<HashMap<_, _>>>()?
        };
        let mut changed = false;
        for path in paths {
            if Instant::now() >= deadline {
                break;
            }
            *self
                .external_cursor
                .lock()
                .expect("search index cursor lock poisoned") = Some(path.clone());
            let source_id = format!("codex:{}", path.to_string_lossy());
            let file_fp = source_fingerprint(&path, None);
            let raw_claim = crate::external_codex::claim_owner(&path);
            if let Some((_, existing)) = existing_fingerprints.get(&source_id) {
                let candidate_fp =
                    format!("{file_fp}:{}", raw_claim.as_deref().unwrap_or_default());
                if existing == &candidate_fp {
                    continue;
                }
            }
            let claim =
                raw_claim.filter(|owner| crate::session::load_record_readonly(owner).is_ok());
            let fingerprint = format!("{file_fp}:{}", claim.as_deref().unwrap_or_default());
            {
                let connection = self.connection.lock().expect("search index lock poisoned");
                if source_is_current(&connection, &source_id, &fingerprint)? {
                    continue;
                }
            }
            changed = true;
            if let Some(owner) = claim {
                self.remove_external_source(&source_id, &owner, &fingerprint)?;
                continue;
            }
            let Some(session) = crate::external_codex::read_session_file_tail(
                &path,
                EXTERNAL_INDEX_TAIL_BYTES,
                EXTERNAL_INDEX_ENTRY_LIMIT,
                deadline,
            ) else {
                if Instant::now() >= deadline {
                    break;
                }
                continue;
            };
            self.index_external_session(&session, &source_id, &fingerprint, deadline)?;
        }

        // an unchanged pass already holds the counts; only a write needs the query.
        let (indexed_sources, pending_attribution) = if !changed {
            let pending = existing_fingerprints
                .values()
                .filter(|(corpus, fp)| corpus == "external" && fp.starts_with("human-attribution-"))
                .count();
            (existing_fingerprints.len(), pending as i64)
        } else {
            let connection = self.connection.lock().expect("search index lock poisoned");
            connection.query_row(
                "SELECT COUNT(*), COALESCE(SUM(CASE WHEN corpus = 'external'
                     AND fingerprint LIKE 'human-attribution-%' THEN 1 ELSE 0 END), 0)
                 FROM search_source WHERE corpus IN ('external', 'external_claimed')",
                [],
                |row| Ok((row.get::<_, i64>(0)? as usize, row.get::<_, i64>(1)?)),
            )?
        };
        let complete = {
            let inventory = self
                .external_inventory
                .lock()
                .expect("search index inventory lock poisoned");
            inventory.complete
                && indexed_sources >= inventory.paths.len()
                && pending_attribution == 0
        };
        self.set_meta("external_complete", if complete { "1" } else { "0" })?;
        Ok(complete)
    }

    fn index_external_session(
        &self,
        session: &crate::external_codex::ExternalCodexSession,
        source_id: &str,
        fingerprint: &str,
        deadline: Instant,
    ) -> Result<()> {
        if Instant::now() >= deadline {
            bail!("native Codex indexing deadline expired");
        }
        let mut connection = self.connection.lock().expect("search index lock poisoned");
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // past its window the file is recorded as seen with nothing indexed, so it is not reread every pass.
        if self.session_expired("codex", session.updated_at_ms) {
            replace_documents(&transaction, &session.id, "external", source_id, &[])?;
            record_source(
                &transaction,
                source_id,
                &session.id,
                "external",
                fingerprint,
            )?;
            transaction.commit()?;
            return Ok(());
        }
        transaction.execute(
            "INSERT INTO search_session (
                 session_id, machine_id, source, harness, scope, cwd, title, tags_json,
                 waiting_on, updated_at_ms
             ) VALUES (?1, NULL, 'codex_native', 'codex', ?2, ?3, ?4, '[]', '', ?5)
             ON CONFLICT(session_id) DO UPDATE SET
                 machine_id = NULL,
                 source = excluded.source,
                 harness = excluded.harness,
                 scope = excluded.scope,
                 cwd = excluded.cwd,
                 title = excluded.title,
                 tags_json = '[]',
                 waiting_on = '',
                 updated_at_ms = excluded.updated_at_ms",
            params![
                session.id,
                session.scope,
                session.cwd,
                session.title,
                session.updated_at_ms as i64,
            ],
        )?;
        let source_hash = crate::terminal_engine::fnv1a(source_id.as_bytes());
        let entries = &session.entries[session
            .entries
            .len()
            .saturating_sub(EXTERNAL_INDEX_ENTRY_LIMIT)..];
        let mut documents = Vec::with_capacity(entries.len() + 1);
        if let Some(title) = &session.title {
            documents.push(Document {
                id: format!("codex:{source_hash:016x}:title"),
                ts_ms: session.started_at_ms,
                kind: "session_title".to_string(),
                seq: None,
                text: title.clone(),
                is_human: false,
                origin: None,
            });
        }
        documents.extend(entries.iter().map(|entry| Document {
            id: format!("codex:{source_hash:016x}:entry:{}", entry.seq),
            ts_ms: entry.ts_ms,
            kind: entry.kind.clone(),
            seq: Some(entry.seq),
            text: entry.text.clone(),
            is_human: entry.kind == "user_message"
                && !crate::title::is_injected_system_text(&entry.text),
            origin: None,
        }));
        replace_documents(&transaction, &session.id, "external", source_id, &documents)?;
        record_source(
            &transaction,
            source_id,
            &session.id,
            "external",
            fingerprint,
        )?;
        transaction.commit()?;
        Ok(())
    }

    fn remove_external_source(
        &self,
        source_id: &str,
        claimed_session: &str,
        fingerprint: &str,
    ) -> Result<()> {
        let mut connection = self.connection.lock().expect("search index lock poisoned");
        // immediate: this transaction reads the owning session before it writes, the deferred upgrade that deadlocks against a concurrent reader.
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let session_id = transaction
            .query_row(
                "SELECT session_id FROM search_source WHERE source_id = ?1",
                [source_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        transaction.execute(
            "DELETE FROM search_document WHERE source_id = ?1",
            [source_id],
        )?;
        transaction.execute(
            "DELETE FROM search_source WHERE source_id = ?1",
            [source_id],
        )?;
        if let Some(session_id) = session_id {
            let remaining: bool = transaction
                .query_row(
                    "SELECT 1 FROM search_document WHERE session_id = ?1 LIMIT 1",
                    [&session_id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if !remaining {
                transaction.execute(
                    "DELETE FROM search_session WHERE session_id = ?1 AND source = 'codex_native'",
                    [&session_id],
                )?;
            }
        }
        if fingerprint != "missing" {
            record_source(
                &transaction,
                source_id,
                claimed_session,
                "external_claimed",
                fingerprint,
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub(crate) fn query(&self, query: SearchQuery<'_>) -> Result<SearchQueryResult> {
        let mut cached = self.reader.try_lock().ok();
        let uncached;
        let connection = if let Some(slot) = cached.as_mut() {
            if slot.is_none() {
                **slot = Some(self.open_reader()?);
            }
            slot.as_ref().expect("reader initialized")
        } else {
            uncached = self.open_reader()?;
            &uncached
        };
        let limit = query.row_limit.saturating_add(1).min(i64::MAX as usize) as i64;
        let scope = query.scope;
        let since = query.since_ms.map(|value| value as i64);
        let human_only = if query.human_only { 1_i64 } else { 0_i64 };
        let tracked_only = if query.tracked_only { 1_i64 } else { 0_i64 };
        // one bound JSON array rides through json_each (see sync/writer.rs) so
        // the tag count stays out of the SQL shape; None disables the filter.
        let tags_json = if query.tags.is_empty() {
            None
        } else {
            Some(serde_json::to_string(query.tags)?)
        };
        let waiting_on = query.waiting_on;
        let session = query.session;
        let deadline = query.deadline;
        connection.progress_handler(1_000, Some(move || Instant::now() >= deadline));
        let documents_result = (|| -> rusqlite::Result<Vec<IndexedDocument>> {
            if let Some(candidate) = query.candidate {
                let mut statement = connection.prepare(
                    "SELECT s.machine_id, d.session_id, s.source, s.harness, s.scope, s.cwd,
                            s.title, s.tags_json, s.waiting_on, d.ts_ms, d.kind, d.seq,
                            d.text, d.is_human, d.origin
                     FROM search_fts
                     JOIN search_document d ON d.rowid = search_fts.rowid
                     JOIN search_session s ON s.session_id = d.session_id
                     WHERE search_fts MATCH ?1
                       AND (?2 IS NULL OR s.scope = ?2)
                       AND (?3 IS NULL OR d.ts_ms >= ?3)
                       AND (?4 = 0 OR (d.is_human = 1 AND d.kind != 'action' AND (d.kind != 'user_message' OR d.origin IS NULL)))
                       AND (?6 = 0 OR s.source = 'team-machine')
                       AND (?7 IS NULL OR EXISTS (SELECT 1 FROM json_each(s.tags_json) WHERE value IN (SELECT value FROM json_each(?7))))
                       AND (?8 IS NULL OR s.waiting_on = ?8)
                       AND (?9 IS NULL OR d.session_id = ?9)
                     ORDER BY bm25(search_fts), d.ts_ms DESC
                     LIMIT ?5",
                )?;
                statement
                    .query_map(
                        params![
                            candidate,
                            scope,
                            since,
                            human_only,
                            limit,
                            tracked_only,
                            tags_json,
                            waiting_on,
                            session
                        ],
                        indexed_document_from_row,
                    )?
                    .collect()
            } else {
                let mut statement = connection.prepare(
                    "SELECT s.machine_id, d.session_id, s.source, s.harness, s.scope, s.cwd,
                            s.title, s.tags_json, s.waiting_on, d.ts_ms, d.kind, d.seq,
                            d.text, d.is_human, d.origin
                     FROM search_document d
                     JOIN search_session s ON s.session_id = d.session_id
                     WHERE (?1 IS NULL OR s.scope = ?1)
                       AND (?2 IS NULL OR d.ts_ms >= ?2)
                       AND (?3 = 0 OR (d.is_human = 1 AND d.kind != 'action' AND (d.kind != 'user_message' OR d.origin IS NULL)))
                       AND (?5 = 0 OR s.source = 'team-machine')
                       AND (?6 IS NULL OR EXISTS (SELECT 1 FROM json_each(s.tags_json) WHERE value IN (SELECT value FROM json_each(?6))))
                       AND (?7 IS NULL OR s.waiting_on = ?7)
                       AND (?8 IS NULL OR d.session_id = ?8)
                     ORDER BY d.ts_ms DESC
                     LIMIT ?4",
                )?;
                statement
                    .query_map(
                        params![
                            scope,
                            since,
                            human_only,
                            limit,
                            tracked_only,
                            tags_json,
                            waiting_on,
                            session
                        ],
                        indexed_document_from_row,
                    )?
                    .collect()
            }
        })();
        connection.progress_handler(0, None::<fn() -> bool>);
        let (mut documents, timed_out) = match documents_result {
            Ok(documents) => (documents, false),
            Err(error)
                if error.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted) =>
            {
                (Vec::new(), true)
            }
            Err(error) => return Err(error.into()),
        };
        let truncated = documents.len() > query.row_limit;
        documents.truncate(query.row_limit);
        let team_machine_quarantine = quarantine_entries_in(connection);
        let team_machine_quarantine_count = team_machine_quarantine.len();
        Ok(SearchQueryResult {
            documents,
            truncated,
            team_machine_index_complete: meta_is_true(connection, "team_machine_complete")?,
            external_index_complete: meta_is_true(connection, "external_complete")?,
            team_machine_quarantine_count,
            team_machine_quarantine,
            timed_out,
        })
    }

    pub(crate) fn set_team_machine_complete(&self, complete: bool) -> Result<()> {
        self.set_meta("team_machine_complete", if complete { "1" } else { "0" })
    }

    /// Persist one repair pass's quarantine list (sample-capped; failures are
    /// rare, so the cap is a backstop, not a budget).
    fn set_quarantine(&self, entries: &[QuarantinedSource]) -> Result<()> {
        const PERSIST_LIMIT: usize = 128;
        let sample: Vec<&QuarantinedSource> = entries.iter().take(PERSIST_LIMIT).collect();
        let connection = self.connection.lock().expect("search index lock poisoned");
        set_meta_in(
            &connection,
            QUARANTINE_META_KEY,
            &serde_json::to_string(&sample)?,
        )?;
        self.quarantine_nonempty
            .store(!entries.is_empty(), std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    pub(crate) fn session_events_current(
        &self,
        session: &SessionRecord,
        fingerprint: &str,
    ) -> Result<bool> {
        let connection = self.connection.lock().expect("search index lock poisoned");
        event_source_is_current(
            &connection,
            &format!("team-machine:event:{}", session.id),
            fingerprint,
            true,
        )
    }

    pub(crate) fn session_summaries_current(
        &self,
        session_id: &str,
        fingerprint: &str,
    ) -> Result<bool> {
        self.source_current(&format!("team-machine:summary:{session_id}"), fingerprint)
    }

    fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        let connection = self.connection.lock().expect("search index lock poisoned");
        set_meta_in(&connection, key, value)?;
        Ok(())
    }

    fn source_current(&self, source_id: &str, fingerprint: &str) -> Result<bool> {
        let connection = self.connection.lock().expect("search index lock poisoned");
        source_is_current(&connection, source_id, fingerprint)
    }
}

fn meta_is_true(connection: &Connection, key: &str) -> rusqlite::Result<bool> {
    Ok(connection
        .query_row(
            "SELECT value FROM search_meta WHERE key = ?1",
            [key],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .is_some_and(|value| value == "1"))
}

/// one bounded fts5 merge step of about `pages` pages; returns the rows it changed, under 2 when there was nothing to merge.
fn fts_merge_step(connection: &Connection, pages: i64) -> Result<i64> {
    let total_changes =
        || connection.query_row("SELECT total_changes()", [], |row| row.get::<_, i64>(0));
    let before = total_changes()?;
    connection.execute(
        "INSERT INTO search_fts(search_fts, rank) VALUES ('merge', ?1)",
        [pages],
    )?;
    Ok(total_changes()? - before)
}

fn set_meta_in(connection: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT INTO search_meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

const QUARANTINE_META_KEY: &str = "team_machine_quarantine";
const REBUILD_CURSOR_META_KEY: &str = "team_machine_rebuild_cursor";

/// A non-empty stored meta value; an unreadable or cleared key reads as none.
fn meta_value_in(connection: &Connection, key: &str) -> Option<String> {
    connection
        .query_row(
            "SELECT value FROM search_meta WHERE key = ?1",
            [key],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .unwrap_or(None)
        .filter(|value| !value.is_empty())
}

/// The persisted quarantine list. Fail-open to empty: a coverage counter must
/// never fail a search.
fn quarantine_entries_in(connection: &Connection) -> Vec<QuarantinedSource> {
    let json: Option<String> = connection
        .query_row(
            "SELECT value FROM search_meta WHERE key = ?1",
            [QUARANTINE_META_KEY],
            |row| row.get(0),
        )
        .optional()
        .unwrap_or(None);
    json.and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

/// Heal helper for the live writer path: once a session's file indexes, its
/// quarantine entries are stale. Takes the already-held connection (no
/// re-lock) and no-ops on one relaxed load while the list is empty.
fn clear_quarantine_in(
    connection: &Connection,
    nonempty: &std::sync::atomic::AtomicBool,
    session_id: &str,
    corpus: &str,
) {
    if !nonempty.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let mut entries = quarantine_entries_in(connection);
    let before = entries.len();
    entries.retain(|entry| !(entry.session_id == session_id && entry.corpus == corpus));
    if entries.len() == before {
        return;
    }
    if let Ok(json) = serde_json::to_string(&entries) {
        let _ = set_meta_in(connection, QUARANTINE_META_KEY, &json);
    }
    if entries.is_empty() {
        nonempty.store(false, std::sync::atomic::Ordering::Relaxed);
    }
}

fn install_schema(connection: &mut Connection) -> Result<()> {
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version > SCHEMA_VERSION {
        bail!("search index schema {version} is newer than supported {SCHEMA_VERSION}");
    }
    if version == SCHEMA_VERSION {
        return Ok(());
    }
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS search_session (
             session_id TEXT PRIMARY KEY,
             machine_id TEXT,
             source TEXT NOT NULL,
             harness TEXT NOT NULL,
             scope TEXT NOT NULL,
             cwd TEXT NOT NULL,
             title TEXT,
             tags_json TEXT NOT NULL DEFAULT '[]',
             waiting_on TEXT NOT NULL DEFAULT '',
             updated_at_ms INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS search_document (
             id TEXT PRIMARY KEY,
             session_id TEXT NOT NULL,
             source_id TEXT NOT NULL,
             corpus TEXT NOT NULL,
             ts_ms INTEGER NOT NULL,
             kind TEXT NOT NULL,
             seq INTEGER,
             text TEXT NOT NULL,
             is_human INTEGER NOT NULL,
             origin TEXT
         );
         CREATE INDEX IF NOT EXISTS idx_search_document_session_corpus
             ON search_document(session_id, corpus);
         CREATE INDEX IF NOT EXISTS idx_search_document_source
             ON search_document(source_id);
         CREATE INDEX IF NOT EXISTS idx_search_document_time
             ON search_document(ts_ms DESC);
         CREATE TABLE IF NOT EXISTS search_source (
             source_id TEXT PRIMARY KEY,
             session_id TEXT NOT NULL,
             corpus TEXT NOT NULL,
             fingerprint TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS search_meta (
             key TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );
         CREATE VIRTUAL TABLE IF NOT EXISTS search_fts USING fts5(
             text,
             content='search_document',
             content_rowid='rowid',
             tokenize='unicode61 remove_diacritics 2',
             prefix='2 3'
         );
         CREATE TRIGGER IF NOT EXISTS search_document_ai AFTER INSERT ON search_document BEGIN
             INSERT INTO search_fts(rowid, text) VALUES (new.rowid, new.text);
         END;
         CREATE TRIGGER IF NOT EXISTS search_document_ad AFTER DELETE ON search_document BEGIN
             INSERT INTO search_fts(search_fts, rowid, text)
             VALUES ('delete', old.rowid, old.text);
         END;
         CREATE TRIGGER IF NOT EXISTS search_document_au AFTER UPDATE OF text ON search_document BEGIN
             INSERT INTO search_fts(search_fts, rowid, text)
             VALUES ('delete', old.rowid, old.text);
             INSERT INTO search_fts(rowid, text) VALUES (new.rowid, new.text);
         END;",
    )?;
    connection.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    Ok(())
}

fn indexed_document_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<IndexedDocument> {
    let tags_json: String = row.get(7)?;
    Ok(IndexedDocument {
        machine_id: row.get(0)?,
        session_id: row.get(1)?,
        source: row.get(2)?,
        harness: row.get(3)?,
        scope: row.get(4)?,
        cwd: row.get(5)?,
        title: row.get(6)?,
        tags: serde_json::from_str(&tags_json).unwrap_or_default(),
        waiting_on: row.get(8)?,
        ts_ms: row.get::<_, i64>(9)?.max(0) as u64,
        kind: row.get(10)?,
        seq: row
            .get::<_, Option<i64>>(11)?
            .map(|value| value.max(0) as u64),
        text: row.get(12)?,
        is_human: row.get::<_, i64>(13)? != 0,
        origin: row.get(14)?,
    })
}

fn send_document_id(session_id: &str, message_id: &str) -> String {
    format!("team-machine:{session_id}:send:{message_id}")
}

fn user_document_id(session_id: &str, message_id: &str) -> String {
    format!("team-machine:{session_id}:user:{message_id}")
}

fn event_documents(
    session: &SessionRecord,
    events: &[(u64, Event)],
    previous_senders: &HashMap<&str, bool>,
) -> Vec<Document> {
    // a delivered send and the harness's user turn for it share a message id;
    // the send's actor says who wrote the turn (an agent's `tm send` or launch
    // brief arrives as a plain user turn).
    let send_is_human: HashMap<&str, bool> = previous_senders
        .iter()
        .map(|(id, human)| (*id, *human))
        .chain(events.iter().filter_map(|(_, event)| match event {
            Event::Send {
                message_id: Some(id),
                actor,
                ..
            } => Some((
                id.as_str(),
                event.is_human_send() || actor.as_ref().is_some_and(|actor| actor.is_human()),
            )),
            _ => None,
        }))
        .collect();
    // an internal workflow (a Model API conversation) is driven by its API
    // caller, so none of its user turns were typed by a person.
    let api_driven = session
        .workflow_for_display()
        .is_some_and(|workflow| workflow.workflow_id.starts_with("internal:"));
    // a plain command's "assistant" text is its raw terminal output (build
    // logs, bundles); its header already makes it findable.
    let terminal_output = session.harness.assistant_text_is_terminal_output();
    events
        .iter()
        .filter_map(|(seq, event)| {
            if terminal_output
                && matches!(
                    event,
                    Event::Activity {
                        activity: Activity::AssistantMessage { .. },
                        ..
                    }
                )
            {
                return None;
            }
            let (ts_ms, kind, text, is_human, origin) = match event {
                Event::Activity {
                    ts_ms, activity, ..
                } => match activity {
                    Activity::UserMessage {
                        text, message_id, ..
                    } => {
                        let linked_send = message_id
                            .as_deref()
                            .and_then(|id| send_is_human.get(id).copied());
                        match (linked_send != Some(true)
                            && (message_id.is_none() || linked_send.is_some()))
                        .then(|| crate::title::strip_relay_envelope(text))
                        .flatten()
                        {
                            Some(mail) => (
                                *ts_ms,
                                "user_message",
                                mail.payload.to_string(),
                                true,
                                Some(mail.from.to_string()),
                            ),
                            None => (
                                *ts_ms,
                                "user_message",
                                text.clone(),
                                !api_driven
                                    && linked_send.unwrap_or_else(|| {
                                        !message_id.as_deref().is_some_and(|id| {
                                            id.starts_with(
                                                crate::events::INJECTION_MESSAGE_ID_PREFIX,
                                            )
                                        }) && !crate::title::is_injected_system_text(text)
                                    }),
                                None,
                            ),
                        }
                    }
                    Activity::AssistantMessage { text, .. } => {
                        (*ts_ms, "assistant_message", text.clone(), false, None)
                    }
                    Activity::Question { prompt, .. } => {
                        (*ts_ms, "question", prompt.clone(), false, None)
                    }
                    Activity::ToolCall {
                        tool, args_preview, ..
                    } => (
                        *ts_ms,
                        "tool_call",
                        format!("{tool}: {args_preview}"),
                        false,
                        None,
                    ),
                    Activity::FileChange { path, diff, .. } => (
                        *ts_ms,
                        "file_change",
                        diff.as_ref()
                            .map(|diff| format!("{path}\n{diff}"))
                            .unwrap_or_else(|| path.clone()),
                        false,
                        None,
                    ),
                    Activity::SessionDiff { files, .. } => (
                        *ts_ms,
                        "session_diff",
                        files
                            .iter()
                            .map(|file| file.path.as_str())
                            .collect::<Vec<_>>()
                            .join("\n"),
                        false,
                        None,
                    ),
                    Activity::AccountQuotaRefusal { message } => (
                        *ts_ms,
                        "account_quota_refusal",
                        message.clone(),
                        false,
                        None,
                    ),
                    Activity::ModelUsage { .. } | Activity::Plan { .. } => return None,
                },
                Event::Send {
                    ts_ms, text, actor, ..
                } => {
                    let is_human =
                        event.is_human_send() || actor.as_ref().is_some_and(|a| a.is_human());
                    let origin = actor.as_ref().map(|a| a.to_string());
                    (*ts_ms, "send", text.clone(), is_human, origin)
                }
                Event::Command {
                    ts_ms, text, actor, ..
                } => {
                    let is_human = actor.as_ref().is_some_and(|a| a.is_human());
                    let origin = actor.as_ref().map(|a| a.to_string());
                    (*ts_ms, "command", text.clone(), is_human, origin)
                }
                Event::Answer {
                    ts_ms, text, actor, ..
                } => {
                    let is_human = actor.as_ref().is_some_and(|a| a.is_human());
                    let origin = actor.as_ref().map(|a| a.to_string());
                    (*ts_ms, "answer", text.clone(), is_human, origin)
                }
                Event::Action {
                    ts_ms,
                    action,
                    actor,
                    cause,
                    detail,
                } => {
                    let is_human = actor.is_human();
                    let origin = Some(actor.to_string());
                    let mut text = format!("action {action} by {actor}");
                    match cause {
                        crate::events::ActionCause::Direct { reason: Some(r) } => {
                            text.push_str(&format!(": {r}"));
                        }
                        crate::events::ActionCause::Cascade {
                            ancestor_id,
                            root_actor,
                            reason,
                        } => {
                            text.push_str(&format!(
                                " (cascade from {ancestor_id} by {root_actor})"
                            ));
                            if let Some(r) = reason {
                                text.push_str(&format!(": {r}"));
                            }
                        }
                        crate::events::ActionCause::TerminalClosed { grace_ms } => {
                            text.push_str(&format!(
                                " (terminal closed, grace {}s expired)",
                                grace_ms / 1000
                            ));
                        }
                        crate::events::ActionCause::IdleTimeout { idle_duration_ms } => {
                            text.push_str(&format!(" (idle timeout {}s)", idle_duration_ms / 1000));
                        }
                        crate::events::ActionCause::OrphanReaper => {
                            text.push_str(" (orphan reaper)");
                        }
                        crate::events::ActionCause::ProcessExit { exit_code } => {
                            text.push_str(&format!(" (process exited with code {exit_code})"));
                        }
                        crate::events::ActionCause::ExternalSignal { signal } => {
                            text.push_str(&format!(" (signal {signal})"));
                        }
                        crate::events::ActionCause::Unknown => {
                            text.push_str(" (origin unknown)");
                        }
                        _ => {}
                    }
                    if let Some(d) = detail {
                        text.push_str(&format!(" detail: {d}"));
                    }
                    (*ts_ms, "action", text, is_human, origin)
                }
                _ => return None,
            };
            Some(Document {
                id: match event {
                    Event::Send {
                        message_id: Some(id),
                        ..
                    } => send_document_id(&session.id, id),
                    Event::Activity {
                        activity:
                            Activity::UserMessage {
                                message_id: Some(id),
                                ..
                            },
                        ..
                    } => user_document_id(&session.id, id),
                    _ => format!("team-machine:{}:event:{seq}", session.id),
                },
                ts_ms,
                kind: kind.to_string(),
                seq: Some(*seq),
                text,
                is_human,
                origin,
            })
        })
        .collect()
}

// make `source_id`'s documents exactly `documents`: unchanged ones stay (the upsert writes nothing for them) and only ids the source no longer produces are deleted. deleting and reinserting everything rewrote a session's whole history and fts entries on every refold, which dirtied 2 GB of search.sqlite after a reboot.
fn replace_documents(
    transaction: &Transaction<'_>,
    session_id: &str,
    corpus: &str,
    source_id: &str,
    documents: &[Document],
) -> Result<()> {
    insert_documents(transaction, session_id, corpus, source_id, documents)?;
    let current: HashSet<&str> = documents
        .iter()
        .map(|document| document.id.as_str())
        .collect();
    let stale = transaction
        .prepare_cached("SELECT id FROM search_document WHERE source_id = ?1")?
        .query_map([source_id], |row| row.get::<_, String>(0))?
        .filter_map(|id| id.ok().filter(|id| !current.contains(id.as_str())))
        .collect::<Vec<_>>();
    let mut delete = transaction.prepare_cached("DELETE FROM search_document WHERE id = ?1")?;
    for id in stale {
        delete.execute([id])?;
    }
    Ok(())
}

fn insert_documents(
    transaction: &Transaction<'_>,
    session_id: &str,
    corpus: &str,
    source_id: &str,
    documents: &[Document],
) -> Result<()> {
    let mut statement = transaction.prepare_cached(
        "INSERT INTO search_document (
             id, session_id, source_id, corpus, ts_ms, kind, seq, text, is_human, origin
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(id) DO UPDATE SET
             session_id = excluded.session_id,
             source_id = excluded.source_id,
             corpus = excluded.corpus,
             ts_ms = excluded.ts_ms,
             kind = excluded.kind,
             seq = excluded.seq,
             text = excluded.text,
             is_human = excluded.is_human,
             origin = excluded.origin
         WHERE search_document.session_id IS NOT excluded.session_id
            OR search_document.source_id IS NOT excluded.source_id
            OR search_document.corpus IS NOT excluded.corpus
            OR search_document.ts_ms IS NOT excluded.ts_ms
            OR search_document.kind IS NOT excluded.kind
            OR search_document.seq IS NOT excluded.seq
            OR search_document.text IS NOT excluded.text
            OR search_document.is_human IS NOT excluded.is_human
            OR search_document.origin IS NOT excluded.origin",
    )?;
    for document in documents {
        let text = if document.text.len() <= MAX_INDEXED_TEXT_BYTES {
            document.text.as_str()
        } else {
            let boundary = document
                .text
                .char_indices()
                .map(|(index, _)| index)
                .take_while(|index| *index <= MAX_INDEXED_TEXT_BYTES)
                .last()
                .unwrap_or(0);
            &document.text[..boundary]
        };
        statement.execute(params![
            document.id,
            session_id,
            source_id,
            corpus,
            document.ts_ms as i64,
            document.kind,
            document.seq.map(|seq| seq as i64),
            text,
            if document.is_human { 1_i64 } else { 0_i64 },
            document.origin,
        ])?;
    }
    Ok(())
}

pub(crate) fn source_fingerprint(path: &Path, len: Option<u64>) -> String {
    let Ok(metadata) = std::fs::metadata(path) else {
        return "missing".to_string();
    };
    let modified_ns = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("{}:{modified_ns}", len.unwrap_or(metadata.len()))
}

fn source_is_current(connection: &Connection, source_id: &str, fingerprint: &str) -> Result<bool> {
    Ok(connection
        .query_row(
            "SELECT fingerprint FROM search_source WHERE source_id = ?1",
            [source_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .is_some_and(|stored| stored == fingerprint))
}

fn event_source_is_current(
    connection: &Connection,
    source_id: &str,
    fingerprint: &str,
    complete_fold: bool,
) -> Result<bool> {
    // only a complete fold can repair attribution left by earlier index versions.
    Ok(source_is_current(connection, source_id, fingerprint)?
        && (!complete_fold || !event_source_has_stale_attribution(connection, source_id)?))
}

/// leading `human-attribution-*:` segments a migration stamped on a source
/// fingerprint to reopen it. fresh fingerprints are `{len}:{mtime_ns}` or
/// `missing`, so any such segment is a pending repair, never file state.
fn stale_attribution_marker(fingerprint: &str) -> &str {
    let mut end = 0;
    let mut rest = fingerprint;
    while let Some(after) = rest.strip_prefix("human-attribution-") {
        match after.find(':') {
            Some(version_end) => {
                end += "human-attribution-".len() + version_end + 1;
                rest = &after[version_end + 1..];
            }
            None => break,
        }
    }
    &fingerprint[..end]
}

/// whether an event source still holds a row current attribution can never write: a daemon-minted daemon-client send that reads human (only a `local:` id proves a person), or an unlinked codex harness context turn that reads human. a user turn linked to a send takes attribution from the send. any match is pre-migration output an incremental fold cannot rewrite.
fn event_source_has_stale_attribution(connection: &Connection, source_id: &str) -> Result<bool> {
    Ok(connection
        .query_row(
            "SELECT 1 FROM search_document WHERE source_id = ?1 AND is_human != 0 AND (
                 (kind = 'send' AND origin LIKE 'service:daemon-client@%' AND id LIKE '%:send:%'
                  AND id NOT LIKE '%:send:tm:injection:%' AND id NOT LIKE '%:send:local:%')
                 OR (kind = 'user_message' AND origin IS NULL
                     AND (ltrim(text) LIKE '<environment\\_context>%' ESCAPE '\\'
                          OR ltrim(text) LIKE '<codex\\_internal\\_context%' ESCAPE '\\')
                     AND NOT EXISTS (
                         SELECT 1 FROM search_document AS send
                         WHERE send.source_id = search_document.source_id
                           AND send.kind = 'send'
                           AND send.id = REPLACE(search_document.id, ':user:', ':send:')
                     ))
             ) LIMIT 1",
            [source_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

fn record_source(
    transaction: &Transaction<'_>,
    source_id: &str,
    session_id: &str,
    corpus: &str,
    fingerprint: &str,
) -> Result<()> {
    transaction.execute(
        "INSERT INTO search_source (source_id, session_id, corpus, fingerprint)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(source_id) DO UPDATE SET
             session_id = excluded.session_id,
             corpus = excluded.corpus,
             fingerprint = excluded.fingerprint",
        params![source_id, session_id, corpus, fingerprint],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_index_prunes_retention_without_losing_source_identity() {
        {
            let dir = tempfile::tempdir().unwrap();
            let index = SearchIndex::open(&dir.path().join("search.sqlite")).unwrap();
            {
                let mut connection = index.connection.lock().unwrap();
                let transaction = connection.transaction().unwrap();
                for (id, source, ts) in [
                    ("tracked", "team-machine", 1),
                    ("native", "codex_native", 2),
                ] {
                    transaction
                        .execute(
                            "INSERT INTO search_session (session_id, source, harness, scope, cwd,
                     tags_json, waiting_on, updated_at_ms) VALUES (?1, ?2, 'codex', 'repo',
                     '/tmp/repo', '[]', '', ?3)",
                            params![id, source, ts],
                        )
                        .unwrap();
                    replace_documents(
                        &transaction,
                        id,
                        "event",
                        id,
                        &[Document {
                            id: id.to_string(),
                            ts_ms: ts,
                            kind: "user_message".to_string(),
                            seq: Some(1),
                            text: "needle".to_string(),
                            is_human: true,
                            origin: None,
                        }],
                    )
                    .unwrap();
                }
                transaction.commit().unwrap();
            }
            index.set_team_machine_complete(true).unwrap();
            for candidate in [Some("\"needle\""), None] {
                let query = |tracked_only| {
                    index
                        .query(SearchQuery {
                            session: None,
                            candidate,
                            scope: None,
                            since_ms: None,
                            human_only: false,
                            tracked_only,
                            tags: &[],
                            waiting_on: None,
                            row_limit: 1,
                            deadline: Instant::now() + std::time::Duration::from_secs(1),
                        })
                        .unwrap()
                };
                let all = query(false);
                assert_eq!(all.documents[0].session_id, "native");
                assert!(all.truncated);
                let tracked = query(true);
                assert_eq!(tracked.documents[0].session_id, "tracked");
                assert!(!tracked.truncated);
                assert!(tracked.team_machine_index_complete);
                assert!(!tracked.external_index_complete);
            }
        }

        {
            let session: SessionRecord = serde_json::from_str(
                r#"{"id": "ab-one", "pid": 1, "command": ["codex"], "cwd": "/tmp/repo",
                "scope": "repo", "harness": "codex", "state": "running",
                "awaiting_answer": false, "started_at_ms": 1,
                "socket_path": "/tmp/ab-one.sock", "pty_log_path": "/tmp/ab-one.pty.log",
                "events_path": "/tmp/ab-one.events.jsonl", "summary_path": "/tmp/ab-one.md"}"#,
            )
            .unwrap();
            let send = |id: &str, actor_kind: &str| {
                format!(
                    r#"{{"kind":"send","ts_ms":1,"text":"t","enter":true,"message_id":"{id}","actor":{{"kind":"principal","actor_kind":"{actor_kind}","id":"x","machine_id":"m"}}}}"#
                )
            };
            let turn = |text: &str, id: Option<&str>| {
                serde_json::json!({"kind":"activity", "ts_ms":2,
                "source":"codex_session_log", "confidence":"exact",
                "type":"user_message", "text":text, "message_id":id})
                .to_string()
            };
            let quoted_relay = "[team-machine] agent mail from ab-peer\nplease investigate this message\n[team-machine] end agent mail";
            let shell = crate::cli_send_id("mc-a", Some("cli@builder"));
            let verified = crate::cli_send_id("mc-a", None);
            let daemon_send = |id: &str| {
                send(id, "service").replace("\"id\":\"x\"", "\"id\":\"daemon-client@mc-a\"")
            };
            let lines = [
                send("agent-msg", "agent_session"),
                send("human-msg", "human_device"),
                daemon_send(&shell),
                send("human-quote", "human_device"),
                send("human-relay-quote", "local_cli"),
                turn("brief from the launching agent", Some("agent-msg")),
                turn("typed on the phone", Some("human-msg")),
                turn("automated load notice", Some(&shell)),
                turn(
                    "# AGENTS.md instructions for /tmp/repo",
                    Some("human-quote"),
                ),
                turn("unresolved delivery", Some("missing-send")),
                turn(quoted_relay, Some("human-relay-quote")),
                turn("typed at the terminal", None),
                turn("# AGENTS.md instructions for /tmp/repo", None),
                turn("<turn_aborted>", None),
                daemon_send("local:app:1"),
                daemon_send("wait-wake:w-1:2"),
                daemon_send(&verified),
                turn("verified CLI send", Some(&verified)),
                turn("typed in the app", Some("local:app:1")),
                turn("wait job w-1 finished", Some("wait-wake:w-1:2")),
            ];
            let events: Vec<(u64, Event)> = lines
                .iter()
                .enumerate()
                .map(|(seq, line)| (seq as u64, serde_json::from_str(line).unwrap()))
                .collect();
            let human: Vec<(String, bool)> = event_documents(&session, &events, &HashMap::new())
                .into_iter()
                .filter(|document| document.kind == "user_message")
                .map(|document| (document.text, document.is_human))
                .collect();
            assert_eq!(
                human,
                vec![
                    ("brief from the launching agent".to_string(), false),
                    ("typed on the phone".to_string(), true),
                    ("automated load notice".to_string(), false),
                    ("# AGENTS.md instructions for /tmp/repo".to_string(), true),
                    ("unresolved delivery".to_string(), true),
                    (quoted_relay.to_string(), true),
                    ("typed at the terminal".to_string(), true),
                    ("# AGENTS.md instructions for /tmp/repo".to_string(), false),
                    ("<turn_aborted>".to_string(), false),
                    ("verified CLI send".to_string(), true),
                    ("typed in the app".to_string(), true),
                    ("wait job w-1 finished".to_string(), false),
                ]
            );

            let mut conversation = session.clone();
            conversation.cwd =
                "/tmp/state/model-api/server-12-abcdef/tmconv_0123456789abcdef01234567".to_string();
            let api_turns: Vec<bool> = event_documents(&conversation, &events, &HashMap::new())
                .into_iter()
                .filter(|document| document.kind == "user_message")
                .map(|document| document.is_human)
                .collect();
            assert!(!api_turns.is_empty() && api_turns.iter().all(|human| !human));

            // persist the sends, reopen the disposable index, and only then fold
            // the harness observations. this is the delayed native-capture path.
            let dir = tempfile::tempdir().unwrap();
            for reverse in [false, true] {
                let path = dir.path().join(format!("search-{reverse}.sqlite"));
                let (first, last) = if reverse {
                    (&events[5..], &events[..5])
                } else {
                    (&events[..5], &events[5..])
                };
                let index = SearchIndex::open(&path).unwrap();
                index.index_session_header(&session).unwrap();
                index
                    .index_session_events(&session, first, true, "first")
                    .unwrap();
                if reverse {
                    let pending = index
                        .query(SearchQuery {
                            session: None,
                            candidate: Some("\"automated\""),
                            scope: None,
                            since_ms: None,
                            human_only: true,
                            tracked_only: false,
                            tags: &[],
                            waiting_on: None,
                            row_limit: 100,
                            deadline: Instant::now() + std::time::Duration::from_secs(1),
                        })
                        .unwrap();
                    assert!(
                        pending.documents.is_empty(),
                        "an internal identity without its sender must not claim human input"
                    );
                }
                drop(index);
                let index = SearchIndex::open(&path).unwrap();
                index
                    .index_session_events(&session, last, false, "last")
                    .unwrap();
                for candidate in [None, Some("\"automated\"")] {
                    let query = |human_only| {
                        index
                            .query(SearchQuery {
                                session: None,
                                candidate,
                                scope: None,
                                since_ms: None,
                                human_only,
                                tracked_only: false,
                                tags: &[],
                                waiting_on: None,
                                row_limit: 100,
                                deadline: Instant::now() + std::time::Duration::from_secs(1),
                            })
                            .unwrap()
                    };
                    let all = query(false);
                    let humans = query(true);
                    assert!(
                        all.documents
                            .iter()
                            .any(|d| d.text == "automated load notice")
                    );
                    assert!(
                        !humans
                            .documents
                            .iter()
                            .any(|d| d.text == "automated load notice")
                    );
                    if candidate.is_none() {
                        let indexed: Vec<_> = all
                            .documents
                            .iter()
                            .filter(|d| d.kind == "user_message")
                            .map(|d| (d.seq.unwrap(), d.text.clone(), d.is_human))
                            .collect();
                        let mut expected: Vec<_> =
                            event_documents(&session, &events, &HashMap::new())
                                .into_iter()
                                .filter(|d| d.kind == "user_message")
                                .map(|d| (d.seq.unwrap(), d.text, d.is_human))
                                .collect();
                        let mut indexed = indexed;
                        indexed.sort();
                        expected.sort();
                        assert_eq!(indexed, expected);
                    }
                }
            }
        }

        {
            let dir = tempfile::tempdir().unwrap();
            let index = SearchIndex::open(&dir.path().join("search.sqlite")).unwrap();
            {
                let mut connection = index.connection.lock().unwrap();
                let transaction = connection.transaction().unwrap();
                transaction
                    .execute(
                        "INSERT INTO search_session (
                         session_id, machine_id, source, harness, scope, cwd, title,
                         tags_json, waiting_on, updated_at_ms
                     ) VALUES ('ab-one', 'machine-one', 'team-machine', 'codex', 'repo',
                               '/tmp/repo', 'Smoke work', '[]', '', 1)",
                        [],
                    )
                    .unwrap();
                replace_documents(
                    &transaction,
                    "ab-one",
                    "event",
                    "team-machine:event:ab-one",
                    &[Document {
                        id: "event-one".to_string(),
                        ts_ms: 1,
                        kind: "user_message".to_string(),
                        seq: Some(1),
                        text: "make src/app.ts emit darker smoke".to_string(),
                        is_human: true,
                        origin: None,
                    }],
                )
                .unwrap();
                transaction.commit().unwrap();
            }

            let smoke = index
                .query(SearchQuery {
                    session: None,
                    candidate: Some("\"smoke\""),
                    scope: Some("repo"),
                    since_ms: None,
                    human_only: true,
                    tracked_only: false,
                    tags: &[],
                    waiting_on: None,
                    row_limit: 10,
                    deadline: Instant::now() + std::time::Duration::from_secs(1),
                })
                .unwrap();
            assert_eq!(smoke.documents.len(), 1);
            assert!(smoke.documents[0].text.contains("src/app.ts"));
            let darker = index
                .query(SearchQuery {
                    session: None,
                    candidate: Some("\"dark\"*"),
                    scope: Some("repo"),
                    since_ms: None,
                    human_only: true,
                    tracked_only: false,
                    tags: &[],
                    waiting_on: None,
                    row_limit: 10,
                    deadline: Instant::now() + std::time::Duration::from_secs(1),
                })
                .unwrap();
            assert_eq!(darker.documents.len(), 1);
            let two_character_prefix = index
                .query(SearchQuery {
                    session: None,
                    candidate: Some("\"da\"*"),
                    scope: Some("repo"),
                    since_ms: None,
                    human_only: true,
                    tracked_only: false,
                    tags: &[],
                    waiting_on: None,
                    row_limit: 10,
                    deadline: Instant::now() + std::time::Duration::from_secs(1),
                })
                .unwrap();
            assert_eq!(two_character_prefix.documents.len(), 1);

            {
                let mut connection = index.connection.lock().unwrap();
                let transaction = connection.transaction().unwrap();
                replace_documents(
                    &transaction,
                    "ab-one",
                    "event",
                    "team-machine:event:ab-one",
                    &[Document {
                        id: "event-two".to_string(),
                        ts_ms: 2,
                        kind: "assistant_message".to_string(),
                        seq: Some(2),
                        text: "the glass layer is ready".to_string(),
                        is_human: false,
                        origin: None,
                    }],
                )
                .unwrap();
                transaction.commit().unwrap();
            }

            let smoke = index
                .query(SearchQuery {
                    session: None,
                    candidate: Some("\"smoke\""),
                    scope: None,
                    since_ms: None,
                    human_only: false,
                    tracked_only: false,
                    tags: &[],
                    waiting_on: None,
                    row_limit: 10,
                    deadline: Instant::now() + std::time::Duration::from_secs(1),
                })
                .unwrap();
            assert!(smoke.documents.is_empty());
            let glass = index
                .query(SearchQuery {
                    session: None,
                    candidate: Some("\"glass\""),
                    scope: None,
                    since_ms: None,
                    human_only: false,
                    tracked_only: false,
                    tags: &[],
                    waiting_on: None,
                    row_limit: 10,
                    deadline: Instant::now() + std::time::Duration::from_secs(1),
                })
                .unwrap();
            assert_eq!(glass.documents[0].seq, Some(2));
        }
    }

    #[test]
    fn retention_removes_expired_sessions_and_old_events_and_vacuums() {
        let dir = tempfile::tempdir().unwrap();
        let day = DAY_MS;
        let index = SearchIndex::open_with_retention(
            &dir.path().join("search.sqlite"),
            Some(SearchRetention {
                agent_ms: 10 * day,
                job_ms: 2 * day,
            }),
        )
        .unwrap();
        let now = crate::session::now_ms();
        let document = |session: &str, n: u64, ts_ms: u64| Document {
            id: format!("{session}:doc-{n}"),
            ts_ms,
            kind: "user_message".to_string(),
            seq: Some(n),
            text: format!("retention line {n} about glass {}", "padding ".repeat(10)),
            is_human: true,
            origin: None,
        };
        // (session, harness, last active): a live agent with old and fresh events, a fresh job, and an expired job and agent.
        let sessions = [
            ("ab-agent", "claude", now - day),
            ("ab-job", "shell", now - day),
            ("ab-old-job", "shell", now - 5 * day),
            ("ab-old-agent", "codex", now - 30 * day),
        ];
        {
            let mut connection = index.connection.lock().unwrap();
            let transaction = connection.transaction().unwrap();
            for (session, harness, updated) in sessions {
                transaction
                    .execute(
                        "INSERT INTO search_session (session_id, source, harness, scope, cwd,
                         updated_at_ms) VALUES (?1, 'team-machine', ?2, 'repo', '/tmp/repo', ?3)",
                        params![session, harness, updated as i64],
                    )
                    .unwrap();
                // enough aged events to cross the fts compaction threshold.
                let old_events = if session == "ab-agent" { 12_000 } else { 0 };
                let events: Vec<Document> = (0..old_events)
                    .map(|n| document(session, n, now - 30 * day))
                    .chain((20_000..20_010).map(|n| document(session, n, updated)))
                    .collect();
                for (corpus, documents) in [
                    ("event", events),
                    ("header", vec![document(session, 9000, 0)]),
                    ("summary", vec![document(session, 9001, updated)]),
                ] {
                    let source = format!("team-machine:{corpus}:{session}");
                    insert_documents(&transaction, session, corpus, &source, &documents).unwrap();
                    record_source(&transaction, &source, session, corpus, "fp").unwrap();
                }
            }
            transaction.commit().unwrap();
        }

        index
            .prune_expired(std::time::Duration::from_secs(30))
            .unwrap();

        let connection = index.connection.lock().unwrap();
        let count = |sql: &str| -> i64 { connection.query_row(sql, [], |row| row.get(0)).unwrap() };
        assert_eq!(
            count("SELECT count(*) FROM search_session WHERE session_id IN ('ab-agent', 'ab-job')"),
            2
        );
        assert_eq!(count("SELECT count(*) FROM search_session"), 2);
        assert_eq!(
            count(
                "SELECT count(*) FROM search_source
                 WHERE session_id NOT IN ('ab-agent', 'ab-job')"
            ),
            0,
            "expired sessions must leave every source"
        );
        assert_eq!(count("SELECT count(*) FROM search_source"), 6);
        assert_eq!(
            count(
                "SELECT count(*) FROM search_document
                 WHERE session_id NOT IN ('ab-agent', 'ab-job')"
            ),
            0,
            "expired sessions must leave every corpus"
        );
        // kept sessions keep header, summary and fresh events; the agent loses only its aged events.
        assert_eq!(count("SELECT count(*) FROM search_document"), 24);
        assert_eq!(
            count("SELECT count(*) FROM search_fts WHERE search_fts MATCH 'glass'"),
            24,
            "fts compaction must keep every live document and drop the pruned ones"
        );
        assert_eq!(
            meta_value_in(&connection, FTS_PRUNED_META).as_deref(),
            Some("0"),
            "the prune must have started a compaction"
        );
        assert!(!meta_is_true(&connection, FTS_COMPACTING_META).unwrap());
        assert_eq!(
            count("PRAGMA freelist_count"),
            0,
            "freed pages must be vacuumed"
        );
    }
}
