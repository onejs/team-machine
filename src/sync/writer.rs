//! The daemon's write surface over the embedded sync engine.
//!
//! ## What the seam dictates
//!
//! - **One executed statement per dispatch.** rusqlite runs only the first
//!   statement of a query string and `extra_check` is off, so `UPDATE a;
//!   UPDATE b` would run `a` and drop `b` silently. [`SyncEngine::sql`]
//!   refuses an embedded separator; nothing here builds one.
//! - **Set-based over looping.** Every prune is one statement, and its keep set
//!   rides as a single JSON array through `json_each` rather than one
//!   placeholder per id, so a reconcile over thousands of rows is still one
//!   dispatch and can never reach SQLite's bound-parameter ceiling.
//! - **Heterogeneous work uses the transaction seam.** A timeline tick upserts
//!   rows and then deletes the ones that fell out of the retention window;
//!   those must land together or not at all, so they share one `transactionId`.
//!
//! ## What is deliberately not ported
//!
//! - `write_mail_insert` — it wrote to a `mail` table that exists in neither
//!   the schema nor the Zero publication. `plans/orez-lite-migration.md` says
//!   do not port it.
//! - `cleanup_stale_activity_rows` — a one-time sweep of `kind = 'tool_call'`
//!   and `:activity:` group ids left by a projection two shapes ago. The
//!   SQLite store is built fresh by this migration and the current projection
//!   emits only `message`/`question`/`activity_group`, so those rows cannot
//!   exist here.
//! - `VACUUM FULL` of the churn tables — a PGlite dead-tuple workaround whose
//!   symptom (zero-cache's change-streamer timing out) evaporates with the
//!   engine.
//!
//! Every upsert below builds one logical row. SQLite and the cloud outbox render
//! that same row, while [`CloudAuthority`] remains non-rendered metadata. A
//! cloud failure stops the SQLite write so the caller's shared cursor cannot
//! advance until both durable lanes agree.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;
use sync_core::SqlValue;
use tokio::sync::Mutex;

use super::machine_resources::{FleetResourceHistory, ResourceSample};
use super::schema::quoted;
use super::{NAMESPACE, SyncEngine};
use crate::projection::{
    FederatedBoundarySeed, MESSAGE_MIRROR_WINDOW, MessageInsertRow, MirrorSeq, MirrorWrite,
    PrunePlan, event_file_fingerprint, event_file_fingerprint_through,
    message_insert_rows_for_entries, message_insert_rows_for_entries_with_boundary,
    mirror_should_scan, prune_plan, trim_federated_timeline,
};

/// Rows per `INSERT ... VALUES (…),(…)`. The widest batched row is a message
/// at nine columns, so 100 rows is 900 bound parameters — comfortably inside
/// SQLite's floor of 999.
const UPSERT_BATCH_ROWS: usize = 100;
const TASK_BODY_SYNC_BYTES: usize = 4_000;
/// the range form the state index answers; `<>` falls back to a table scan.
const NOT_EXITED: &str = "\"state\" < 'exited' OR \"state\" > 'exited'";

/// Bound payload per `INSERT ... VALUES (…),(…)`.
///
/// the parameter ceiling above says nothing about how big a row is. message
/// bodies, activity details, summary chunks, and other JSON fields vary in
/// size, so batching on both bounds keeps a single dispatched statement the
/// same size whatever its rows hold.
pub(super) const UPSERT_BATCH_BYTES: usize = 512 * 1024;

/// Federation delivers one event at a time, so the coordinator keeps a bounded
/// folded window per session to update the same activity burst row the local
/// event-log mirror would.
const FEDERATED_TIMELINE_MAX: usize = 2_000;

/// Condensed context is deliberately small enough to replicate. Keeping the
/// same 50-chunk window the former REST reader requested bounds every session.
const SUMMARY_CHUNK_MIRROR_WINDOW: usize = 50;

/// open session views receive new events through the live WebSocket. The Zero
/// mirror is the bounded persistence and offline-read path, so coalesce a busy
/// transcript instead of rebuilding its message window every two seconds. the
/// first fold and failed retries remain immediate, and session exit always
/// performs an ungated final fold.
const LIVE_TIMELINE_MIRROR_INTERVAL: Duration = Duration::from_secs(10);

/// Presence timestamps are bucketed before projection so a machine or dev
/// server row only rewrites on a meaningful change, not on every tick's
/// millisecond jitter.
const PRESENCE_TICK_MS: u64 = 30_000;

/// A dev server's `last_seen_ms` is coarser than a machine's because nothing
/// compares it against the clock: a server that goes away is removed by the
/// reconcile prune, not by aging out. The machine tick stays at
/// [`PRESENCE_TICK_MS`] because machine liveness does read presence.
const LOCAL_SERVER_PRESENCE_TICK_MS: u64 = 5 * 60_000;

/// The roster row's activity times (last action, and the lifecycle time) move
/// with every tool call, and the phone list is their only reader. Bucketing them
/// to two minutes rewrites a working row once per bucket instead of once per
/// presence tick. The agent message time stays exact: unread compares it with
/// the viewed cursor, and a coarse one would hide a message inside the bucket.
const ROSTER_ACTIVITY_TICK_MS: u64 = 2 * 60_000;

/// Load is quantized in the space its reader actually sees, which is normalized
/// by core count, not raw load.
///
/// Rounding raw load to half units was still republishing the machine row in
/// 199 of 246 consecutive ticks measured from this machine's outbox, because
/// half a load unit is a thirty-second of a normalized unit on sixteen cores —
/// far finer than anything downstream resolves. The consumer divides by `cores`
/// and then either rounds to a whole number for display or compares against 0.5
/// and 1.5 (`normalizedMachineLoad` / `machineLoadStatus` in
/// gui/interface/tm/overviewModel.ts). The narrowest band a reader can see is
/// the 0.5 gray/yellow gap, so the grid is half of that: threshold error stays
/// within 0.125 normalized, and the rounded badge digit cannot move at all.
///
/// Finer grids were measured and do not work. At 0.05 the same busy machine
/// still straddled buckets on ordinary wander (12.83 to 14.0 raw inside one
/// minute), which is the whole failure being fixed — load never repeats a
/// value, so any grid it can cross on jitter republishes the row forever.
const NORMALIZED_LOAD_TICK: f64 = 0.25;

/// How many published rows [`CloudSent`] remembers before it starts over.
///
/// suppression only ever helps a row that repeats, and most rows never do.
/// remembering one-shot rows costs memory forever, so the bound keeps that
/// flat. tripping it republishes the few dozen rows that do repeat exactly
/// once, which is far cheaper than the timer this replaced.
const CLOUD_SENT_MAX: usize = 20_000;

/// How many share rows go into one upsert statement.
///
/// Twelve bound values per row, so 75 rows use the same 900-parameter budget as
/// the other batched upserts and remain inside SQLite's floor of 999.
const SHARE_UPSERT_CHUNK_ROWS: usize = 75;

/// drop message rows for sessions that exited more than this long ago.
/// Exited sessions fall out of the client's 24h session window, so their
/// timeline rows are unreadable weight. Search and attribution retain their own history.
pub const EXITED_HISTORY_RETENTION_MS: u64 = 24 * 60 * 60 * 1000;

/// Local and cloud `session` rows for sessions that exited more than this long ago are
/// deleted: the cloud copy is a cache of durable local records. The GUI lists
/// exited sessions for 24h back from the start of the current hour
/// (`RECENT_EXITED_WINDOW_MS` in `gui/features/tm/data/session/queries.ts`),
/// so a row is readable for up to 25h after exit; this is that bound. Without
/// it the outbox projection kept every session this machine ever ran (18.7k
/// rows, most of the daemon's cloud memory).
pub const EXITED_SESSION_ROW_RETENTION_MS: u64 = EXITED_HISTORY_RETENTION_MS + 60 * 60 * 1000;
const EXITED_HISTORY_PRUNE_INTERVAL: Duration = Duration::from_secs(600);

fn coarse_ms(ms: u64, tick: u64) -> u64 {
    (ms / tick) * tick
}

fn coarse_presence_ms(ms: u64) -> u64 {
    coarse_ms(ms, PRESENCE_TICK_MS)
}

fn coarse_roster_activity_ms(ms: u64) -> u64 {
    coarse_ms(ms, ROSTER_ACTIVITY_TICK_MS)
}

/// Order sessions most-recently-active first, before anything enters the cloud
/// lane.
///
/// Position in the outbox is latency. It drains in enqueue order at 32 rows a
/// batch, so on alpha-24 the live session's rows sat behind 113,100 queued
/// records — about 3,500 sequential round trips, of which twelve minutes of
/// draining had acked 1.2%. Filtering the archive out shrinks that queue but
/// says nothing about who is at the front of what remains, and the session
/// someone is watching must never be at the back. Durable enumeration order is
/// directory order, which carries no recency at all.
///
/// The key is [`crate::session`]'s existing definition of recency, so "newest"
/// means here what it means in the overview the user is reading.
pub fn order_newest_first(records: &mut [crate::session::SessionRecord]) {
    records.sort_by_key(|record| {
        std::cmp::Reverse(record.last_state_change_ms.max(record.started_at_ms))
    });
}

/// The daemon's writer: the engine, plus the small amount of per-session
/// bookkeeping a projection tick needs.
///
/// Keeping cursor state on the writer means a test can stand up an isolated
/// store without inheriting another test's cursors.
pub struct SyncWriter {
    engine: Arc<SyncEngine>,
    search_index: Option<crate::search_index::SearchIndex>,
    cloud: CloudLane,
    /// Set while [`super::bootstrap::rebuild`] refolds durable history, so a
    /// cold boot fills the local store completely and enqueues nothing to the
    /// cloud. See [`SyncWriter::pause_cloud_lane`].
    cloud_paused: std::sync::atomic::AtomicBool,
    /// Set once a reconcile has repaired exited rows that still claim live or
    /// lack an exit time, so later passes read only the unexited rows.
    exited_flags_repaired: std::sync::atomic::AtomicBool,
    /// Per-session high-water mark for what the store durably holds. The rule
    /// that it may only advance past a landed write lives in
    /// [`MirrorSeq::advanced`], with the production incident that produced it.
    mirror: Mutex<HashMap<String, LocalTimelineState>>,
    summary_mirror: Mutex<HashMap<String, Option<crate::projection::EventFileFingerprint>>>,
    /// Per-session discovered skills plus the fingerprint they were read at,
    /// so ticks re-stat the skill dirs but re-read their files only on change.
    session_skills: Mutex<HashMap<String, (u64, Vec<crate::session_skills::SessionSkill>)>>,
    federated: Mutex<HashMap<String, Arc<Mutex<FederatedTimelineState>>>>,
    /// What this process has already published, so a reconcile tick that finds
    /// nothing changed enqueues nothing. See [`CloudSent`].
    cloud_sent: Mutex<CloudSent>,
    /// Held shared by every session-keyed upsert from its retirement check
    /// through its local write, and exclusively while a retired session's
    /// local rows are dropped, so no upsert that passed the check before the
    /// retirement can land a row after the drop.
    retirement: tokio::sync::RwLock<()>,
}

/// The last cloud row published per `(table, key)`, as a content hash.
///
/// The reconcile tick rewrites every machine, local_server and worktree row on a
/// timer whether or not anything changed, and the cloud lane charges one write
/// unit per ROW. On this machine that was 116,160 rows/day against a fleet-wide
/// cap of 100,000/day, so one machine's idle churn exceeded the whole fleet's
/// budget and the edge closed writes for everyone — which also takes out
/// cross-machine `send`, because a closed circuit stops the sidecar that serves
/// it. Callers already coarsen the fields that jitter (`coarse_presence_ms`, and
/// `load_1m` rounded to two decimals) precisely so an unchanged row is
/// byte-identical; nothing was acting on that.
///
/// This lives here rather than in each caller so a new writer inherits it: the
/// rule is that a row is published when its content changes, and the one thing
/// that carries liveness on a timer is the machine route heartbeat, which is a
/// dedicated single-unit mutator and does not pass through here.
#[derive(Default)]
struct CloudSent {
    /// Bumped by the outbox when this machine's numbering restarts. The edge
    /// drops its cursor then, so everything must be republished.
    generation: u64,
    /// Bumped when the cloud writer starts, stops, or transitions configuration.
    lifecycle_generation: u64,
    /// Keyed by [`crate::cloud_row::CloudRowOp::identity`], which is
    /// `table:key`.
    hashes: HashMap<String, u64>,
}

fn hash_cloud_op(op: &crate::cloud_row::CloudRowOp) -> u64 {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    // Hash the serialized op rather than its fields so a new variant or column
    // is covered without anyone remembering to extend this.
    match serde_json::to_string(op) {
        Ok(encoded) => encoded.hash(&mut hasher),
        // Unserializable ops are published unconditionally by the caller; this
        // arm only keeps the hash total.
        Err(_) => op.table().hash(&mut hasher),
    }
    hasher.finish()
}

/// Holds the cloud lane paused; resuming is the drop, so an early return or a
/// panic in the middle of a rebuild cannot leave the lane off.
pub(crate) struct CloudLanePause<'a>(&'a SyncWriter);

impl Drop for CloudLanePause<'_> {
    fn drop(&mut self) {
        self.0
            .cloud_paused
            .store(false, std::sync::atomic::Ordering::Release);
    }
}

pub(crate) static CLOUD_LIFECYCLE_GENERATION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

/// lifecycle transitions invalidate producers in this process. separate CLI
/// processes are observed through the same bounded configuration re-check.
pub fn bump_cloud_lifecycle_generation() {
    CLOUD_LIFECYCLE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Release);
}

pub fn cloud_lifecycle_generation() -> u64 {
    CLOUD_LIFECYCLE_GENERATION.load(std::sync::atomic::Ordering::Acquire)
}

#[derive(Debug)]
struct GlobalCloudState {
    configured: bool,
    network_authority: bool,
    generation: u64,
    last_checked: Instant,
}

pub(crate) struct GlobalCloudLane {
    state: std::sync::Mutex<GlobalCloudState>,
    source_id: std::sync::OnceLock<String>,
}

impl GlobalCloudLane {
    #[cfg(not(test))]
    fn new(configured: bool, network_authority: bool) -> Self {
        Self {
            state: std::sync::Mutex::new(GlobalCloudState {
                configured,
                network_authority,
                generation: cloud_lifecycle_generation(),
                last_checked: Instant::now(),
            }),
            source_id: std::sync::OnceLock::new(),
        }
    }

    fn source_id(&self) -> anyhow::Result<String> {
        if let Some(id) = self.source_id.get() {
            return Ok(id.clone());
        }
        let id = crate::machine::Machine::load_or_init()?.id;
        let _ = self.source_id.set(id.clone());
        Ok(id)
    }

    /// read (configured, network_authority), checking configuration at most once
    /// per 100ms unless this process's lifecycle generation changed.
    fn current(&self) -> (bool, bool) {
        let mut state = self.state.lock().unwrap();
        let current_gen = cloud_lifecycle_generation();
        if state.generation == current_gen
            && state.last_checked.elapsed() < Duration::from_millis(100)
        {
            return (state.configured, state.network_authority);
        }
        state.last_checked = Instant::now();
        state.generation = current_gen;
        let (configured, network_authority) = match crate::cloud_outbox::CloudWriterConfig::load() {
            Ok(Some(config)) => (true, config.approves_device_enrollments),
            Ok(None) => (false, false),
            Err(error) => {
                tracing::error!("sync writer: cloud authority config failed: {error:#}");
                (false, false)
            }
        };
        let transitioned_to_configured = !state.configured && configured;
        state.configured = configured;
        state.network_authority = network_authority;
        if transitioned_to_configured {
            bump_cloud_lifecycle_generation();
            state.generation = cloud_lifecycle_generation();
        }
        (configured, network_authority)
    }
}

enum CloudLane {
    #[cfg_attr(test, allow(dead_code))]
    Global(GlobalCloudLane),
    #[cfg(test)]
    Disabled,
    #[cfg(test)]
    Fixed {
        outbox: Arc<Mutex<crate::cloud_outbox::CloudOutbox>>,
        source_id: String,
        network_authority: bool,
    },
}

#[derive(Default)]
struct FederatedTimelineState {
    entries: Vec<crate::turns::TimelineEntry>,
    initial_seed: Option<FederatedBoundarySeed>,
    loaded: bool,
}

#[derive(Clone, Default)]
struct LocalTimelineState {
    cursor: MirrorSeq,
    initialized: bool,
    next_live_mirror_at: Option<Instant>,
    /// Whether the fold that advanced [`Self::cursor`] also reached the cloud.
    ///
    /// The cursor is shared by both durable lanes, so a fold that ran while the
    /// cloud lane was not recording still marks the session done and every
    /// later tick runs incrementally against an empty cloud. The session then
    /// never reaches the cloud at all: locally complete, remotely absent, with
    /// nothing anywhere reporting an error. Measured on alpha-24, where the one
    /// live session stayed unreadable from another machine across a restart
    /// with the writer healthy and the outbox quiet.
    cloud_folded: bool,
    /// A rebuild advanced the projection cursor without settling owner updates.
    owner_updates_pending: bool,
    event_offset: u64,
    event_seq: u64,
    fold_events: Vec<(u64, crate::events::Event)>,
    fold_bytes: Vec<usize>,
    replay_on_change: bool,
    dedup_before: crate::events::UserMessageDedup,
    message_keep: Vec<RetainedTimelineRow>,
    item_sources: crate::projection::TimelineItemSources,
    timeline_items: Vec<crate::turns::TimelineEntry>,
    #[cfg(test)]
    last_decoded_events: usize,
}

#[derive(Clone)]
struct RetainedTimelineRow {
    id: String,
    seq: u64,
    ts_ms: i64,
}

impl SyncWriter {
    pub fn new(engine: Arc<SyncEngine>) -> Self {
        #[cfg(not(test))]
        let (network_authority, cloud_configured) =
            match crate::cloud_outbox::CloudWriterConfig::load() {
                Ok(Some(config)) => (config.approves_device_enrollments, true),
                Ok(None) => (false, false),
                Err(error) => {
                    tracing::error!("sync writer: cloud authority config failed: {error:#}");
                    (false, false)
                }
            };
        Self {
            engine,
            search_index: None,
            #[cfg(not(test))]
            cloud: CloudLane::Global(GlobalCloudLane::new(cloud_configured, network_authority)),
            #[cfg(test)]
            cloud: CloudLane::Disabled,
            cloud_paused: std::sync::atomic::AtomicBool::new(false),
            exited_flags_repaired: std::sync::atomic::AtomicBool::new(false),
            mirror: Mutex::new(HashMap::new()),
            summary_mirror: Mutex::new(HashMap::new()),
            session_skills: Mutex::new(HashMap::new()),
            federated: Mutex::new(HashMap::new()),
            cloud_sent: Mutex::new(CloudSent::default()),
            retirement: tokio::sync::RwLock::new(()),
        }
    }

    pub fn new_with_search_index(
        engine: Arc<SyncEngine>,
        search_index: crate::search_index::SearchIndex,
    ) -> Self {
        let mut writer = Self::new(engine);
        writer.search_index = Some(search_index);
        writer
    }

    pub fn set_search_index_complete(&self, complete: bool) {
        if let Some(index) = &self.search_index
            && let Err(error) = index.set_team_machine_complete(complete)
        {
            tracing::error!("search index: completeness update failed: {error:#}");
        }
    }

    pub(crate) fn search_index(&self) -> Option<&crate::search_index::SearchIndex> {
        self.search_index.as_ref()
    }

    /// Whether the persistent derived store already has its session floor.
    ///
    /// Cold bootstrap is a recovery path for a new or replaced store. Running
    /// it over an existing store turns every ordinary daemon restart into a
    /// full replay of durable history, even though every write is an upsert.
    /// Keep the emptiness decision on the same engine seam as the rebuild so a
    /// read failure stops startup instead of being mistaken for an empty store.
    pub(crate) async fn local_store_has_sessions(&self) -> Result<bool, super::SyncError> {
        self.engine
            .sql(
                NAMESPACE,
                "SELECT 1 AS present FROM session UNION ALL SELECT initialized FROM _tm_session_retention LIMIT 1",
                &[],
            )
            .await
            .map(|rows| !rows.is_empty())
    }

    /// fill the readable roster floor from the session rows already in SQLite.
    /// an upgraded populated store skips cold bootstrap, and quiet peer rows
    /// may never be upserted again. these are derived rows, so this repairs the
    /// missing projection without replaying durable history or publishing peers
    /// as this machine's own cloud source. it repairs only a session known to
    /// be visible: a row written before `roster_hidden` existed holds null,
    /// and its owner's next publication (a bootstrap upsert here, a peer's
    /// mirror, a cloud fleet row) states the flag and projects the roster.
    pub(crate) async fn ensure_session_roster_floor(&self) -> anyhow::Result<usize> {
        let cutoff = crate::events::now_ms().saturating_sub(EXITED_SESSION_ROW_RETENTION_MS);
        let keep = match self.parked_keep_sessions().await {
            Ok(keep) => keep,
            Err(error) => {
                tracing::error!(
                    "sync writer: parked keep lookup failed, flooring the window only: {error:#}"
                );
                Vec::new()
            }
        };
        let mut cursor = 0;
        let mut repaired = 0;
        let mut reported = Instant::now();
        let mut schema = None;
        loop {
            let missing = self
                .engine
                .sql(
                    NAMESPACE,
                    "WITH eligible(rowid) AS (
                         SELECT rowid FROM session WHERE rowid > ?1 AND state < 'exited'
                         UNION ALL
                         SELECT rowid FROM session WHERE rowid > ?1 AND state > 'exited'
                         UNION ALL
                         SELECT rowid FROM session WHERE rowid > ?1 AND state = 'exited'
                           AND last_state_change_ms >= ?2
                         UNION ALL
                         SELECT s.rowid FROM json_each(?3) k CROSS JOIN session s ON s.id = k.value
                         WHERE s.rowid > ?1 AND (s.state IS NULL OR (s.state = 'exited'
                           AND (s.last_state_change_ms < ?2 OR s.last_state_change_ms IS NULL)))
                     )
                     SELECT s.*, s.rowid AS repair_rowid FROM eligible e
                     CROSS JOIN session s ON s.rowid = e.rowid
                     WHERE s.kind != 'summarizer' AND s.roster_hidden = 0
                       AND NOT EXISTS (SELECT 1 FROM session_roster r WHERE r.id = s.id)
                     ORDER BY s.rowid LIMIT 128",
                    &[sql_int(cursor), sql_int(cutoff as i64), json_array(&keep)],
                )
                .await?;
            let Some(last) = missing.last() else {
                break;
            };
            cursor = last["repair_rowid"]
                .as_i64()
                .ok_or_else(|| anyhow::anyhow!("session SQL row lacks repair_rowid"))?;
            let schema = schema
                .get_or_insert_with(super::schema::parse)
                .as_ref()
                .map_err(|error| anyhow::anyhow!("{error}"))?;
            let columns = schema["tables"]["session"]["columns"]
                .as_object()
                .ok_or_else(|| anyhow::anyhow!("session schema has no columns"))?;
            let mut rosters = Vec::with_capacity(missing.len());
            for row in &missing {
                let row = row
                    .as_object()
                    .ok_or_else(|| anyhow::anyhow!("session SQL row is not an object"))?;
                // additive migrations retain retired columns in SQLite. only the
                // current schema defines the canonical session projection.
                let mut values = Vec::with_capacity(columns.len());
                for (name, column) in columns {
                    let value = row
                        .get(name)
                        .ok_or_else(|| anyhow::anyhow!("session SQL row lacks {name}"))?;
                    let value = match column["type"].as_str() {
                        Some("json") if value.is_string() => {
                            serde_json::from_str(value.as_str().expect("string checked"))
                                .map_err(|error| anyhow::anyhow!("session {name} JSON: {error}"))?
                        }
                        Some("boolean") if value.is_number() => Value::Bool(
                            value.as_i64().ok_or_else(|| {
                                anyhow::anyhow!("session {name} is not an integer")
                            })? != 0,
                        ),
                        _ => value.clone(),
                    };
                    // the upsert states pause columns only when the pause
                    // projection exists, so a null stays absent here too.
                    if value.is_null() && matches!(name.as_str(), "paused" | "held_mail") {
                        continue;
                    }
                    values.push((name.as_str(), value));
                }
                rosters.push(session_roster_row(&values));
            }
            for batch in upsert_batches(&rosters) {
                let mut rows = Upsert {
                    table: "session_roster",
                    key: "id",
                    cloud_authority: CloudAuthority::SourceOwned,
                    insert_only: &[],
                    frozen_by: None,
                    rows: batch.to_vec(),
                };
                self.project_cloud_rows(&mut rows, "repair session roster floor")
                    .await;
                let (statement, params) = rows.compile();
                self.engine.sql(NAMESPACE, &statement, &params).await?;
            }
            repaired += rosters.len();
            if reported.elapsed() >= Duration::from_secs(1) {
                crate::startup_progress::publish(
                    crate::startup_progress::Phase::Starting,
                    Some(format!(
                        "checked session roster through row {cursor}, repaired {repaired}"
                    )),
                );
                reported = Instant::now();
            }
        }
        Ok(repaired)
    }

    /// empty the retired projections without touching their durable source.
    ///
    /// `turn` and `transcript_part` stay in the published schema during the
    /// compatibility window, but no reader consumes them and no current tick
    /// writes them. this startup operation is deliberately idempotent: it
    /// clears local cache rows and drains turn rows queued by older cloud
    /// writers, while session records and event logs remain the sole authority
    /// for every turn and transcript consumer. transcript parts were store-only,
    /// so the cloud never held any.
    pub(crate) async fn retire_projection_caches(&self) -> Result<(), super::SyncError> {
        match self.cloud_reconcile_table("turn", &[]).await {
            Ok(()) => self.forget_cloud_rows_outside("turn", "id", &[]).await,
            Err(error) => {
                tracing::error!("sync writer: cloud turn-cache retirement failed: {error:#}")
            }
        }
        for table in ["turn", "transcript_part"] {
            let table = quoted(table);
            let statement = format!(
                "DELETE FROM {table} WHERE \"id\" IN \
                 (SELECT \"id\" FROM {table} LIMIT 100) RETURNING \"id\""
            );
            let mut retired = 0;
            loop {
                let rows = self.engine.sql(NAMESPACE, &statement, &[]).await?;
                if rows.is_empty() {
                    break;
                }
                retired += rows.len();
            }
            if retired != 0 {
                tracing::info!(table, retired, "retired projection cache");
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn new_with_cloud(
        engine: Arc<SyncEngine>,
        outbox: Arc<Mutex<crate::cloud_outbox::CloudOutbox>>,
        source_id: String,
        network_authority: bool,
    ) -> Self {
        Self {
            engine,
            search_index: None,
            cloud: CloudLane::Fixed {
                outbox,
                source_id,
                network_authority,
            },
            cloud_paused: std::sync::atomic::AtomicBool::new(false),
            exited_flags_repaired: std::sync::atomic::AtomicBool::new(false),
            mirror: Mutex::new(HashMap::new()),
            summary_mirror: Mutex::new(HashMap::new()),
            session_skills: Mutex::new(HashMap::new()),
            federated: Mutex::new(HashMap::new()),
            cloud_sent: Mutex::new(CloudSent::default()),
            retirement: tokio::sync::RwLock::new(()),
        }
    }

    // ── the seam ────────────────────────────────────────────────────────────

    /// Run one statement, reporting whether it landed. The engine is
    /// in-process, so a failure here is logged loudly.
    async fn run(&self, statement: &str, params: &[SqlValue], label: &str) -> bool {
        match self.engine.sql(NAMESPACE, statement, params).await {
            Ok(_) => true,
            Err(error) => {
                tracing::error!("sync writer: {label} failed: {error}");
                false
            }
        }
    }

    async fn read(&self, statement: &str, params: &[SqlValue], label: &str) -> Option<Vec<Value>> {
        match self.engine.sql(NAMESPACE, statement, params).await {
            Ok(rows) => Some(rows),
            Err(error) => {
                tracing::error!("sync writer: {label} failed: {error}");
                None
            }
        }
    }

    async fn upsert(&self, mut rows: Upsert<'_>, label: &str) -> bool {
        let _retirement = self.retirement.read().await;
        // a session finalized away owns nothing here; there is nothing owed.
        if upsert_session_retired(&rows) {
            return true;
        }
        // The daemon's Zero store is the local source for direct and tunneled
        // clients. A failed cloud enqueue must remain retryable, but it cannot
        // prevent that local source from advancing.
        self.project_cloud_rows(&mut rows, label).await;
        let (statement, params) = rows.compile();
        self.run(&statement, &params, label).await
    }

    /// Upsert locally while preserving whether the matching cloud enqueue
    /// landed. Most projections only need the local result; bounded mirrors
    /// also use the cloud result to decide whether an unchanged file may be
    /// memoized or still needs a retry on the next reconcile tick.
    async fn upsert_with_cloud_status(&self, mut rows: Upsert<'_>, label: &str) -> (bool, bool) {
        let _retirement = self.retirement.read().await;
        if upsert_session_retired(&rows) {
            return (true, true);
        }
        let cloud_required = self.cloud_destination();
        let cloud_available = self.cloud_configured();
        let cloud_landed = self.project_cloud_rows(&mut rows, label).await;
        let (statement, params) = rows.compile();
        let local_landed = self.run(&statement, &params, label).await;
        // `project_cloud_rows` treats an unavailable lane as a successful
        // no-op so ordinary local writes keep moving. For a bounded mirror,
        // however, a configured-but-paused lane remains unpaid and must retry
        // after bootstrap drops its pause guard.
        let cloud_folded = cloud_landed && (!cloud_required || cloud_available);
        (local_landed, cloud_folded)
    }

    /// Delete every row of `table` outside `keep`, in one statement.
    ///
    /// An empty `keep` deletes the whole table. Callers that must not do that
    /// consult [`prune_plan`] first. See the reconcile-authority contract in
    /// `src/projection.rs`.
    async fn prune_to(
        &self,
        table: &str,
        key: &str,
        keep: &[String],
        cloud_keep: &[String],
        label: &str,
    ) -> bool {
        // A successful reconcile deletes rows outside `cloud_keep`, so forget
        // those memoized hashes too. A failed reconcile keeps the memo intact
        // for the next tick, while the local authoritative prune still runs.
        match self.cloud_reconcile_table(table, cloud_keep).await {
            Ok(()) => self.forget_cloud_rows_outside(table, key, cloud_keep).await,
            Err(error) => tracing::error!("sync writer: cloud {label} failed: {error:#}"),
        }
        self.run(&prune_statement(table, key), &[json_array(keep)], label)
            .await
    }

    /// [`Self::prune_to`] for a table that mirrors peers' rows, keeping every
    /// local row owned by a machine in `preserved`: a coordinator that has not
    /// yet heard a peer's inventory must not treat its silence as an empty
    /// one. The edge needs no such care, since it refuses deletes of rows
    /// another machine owns.
    async fn prune_to_preserving(
        &self,
        table: &str,
        key: &str,
        keep: &[String],
        preserved: &[String],
        label: &str,
    ) -> bool {
        match self.cloud_reconcile_table(table, keep).await {
            Ok(()) => self.forget_cloud_rows_outside(table, key, keep).await,
            Err(error) => tracing::error!("sync writer: cloud {label} failed: {error:#}"),
        }
        self.run(
            &prune_preserving_statement(table, key),
            &[json_array(keep), json_array(preserved)],
            label,
        )
        .await
    }

    /// Drop memoized rows of `table` that a reconcile just deleted at the edge.
    ///
    /// Over-forgetting is safe (it republishes), under-forgetting is not, so a
    /// key this cannot reconstruct is dropped from the memo rather than kept.
    async fn forget_cloud_rows_outside(&self, table: &str, key_column: &str, keep: &[String]) {
        let retained: std::collections::HashSet<String> = keep
            .iter()
            .filter_map(|value| {
                let mut key = crate::cloud_row::CloudKey::new();
                key.insert(key_column.to_string(), Value::String(value.clone()));
                serde_json::to_string(&key)
                    .ok()
                    .map(|encoded| format!("{table}:{encoded}"))
            })
            .collect();
        let prefix = format!("{table}:");
        let mut sent = self.cloud_sent.lock().await;
        sent.hashes
            .retain(|identity, _| !identity.starts_with(&prefix) || retained.contains(identity));
    }

    /// Stop the cloud lane recording until the returned guard drops.
    ///
    /// A cold boot refolds every durable session — 2929 of them on the largest
    /// machine in the fleet — and each one enqueued its metadata plus up to a
    /// 500-message and 500-turn window under the old projection. that produced
    /// a 159 MB outbox in one boot, and the single live session the user was
    /// actually trying to read
    /// on their phone sat behind all of it. The local store still wants that
    /// complete history, so the pause covers the cloud lane only: the reconcile
    /// tick becomes the first cloud producer and seeds from the live set.
    ///
    /// It is a guard rather than a set/clear pair because leaving the lane
    /// paused would silently stop cloud replication for the whole daemon
    /// incarnation, with a healthy-looking daemon and a quiet outbox — the
    /// failure mode this module keeps relearning.
    pub(crate) fn pause_cloud_lane(&self) -> CloudLanePause<'_> {
        self.cloud_paused
            .store(true, std::sync::atomic::Ordering::Release);
        CloudLanePause(self)
    }

    pub(crate) fn network_authority(&self) -> bool {
        match &self.cloud {
            CloudLane::Global(lane) => lane.current().1,
            #[cfg(test)]
            CloudLane::Disabled => false,
            #[cfg(test)]
            CloudLane::Fixed {
                network_authority, ..
            } => *network_authority,
        }
    }

    pub(crate) fn cloud_configured(&self) -> bool {
        if self.cloud_paused.load(std::sync::atomic::Ordering::Acquire) {
            return false;
        }
        self.cloud_lane_configured()
    }

    pub(crate) fn cloud_destination(&self) -> bool {
        match &self.cloud {
            CloudLane::Global(_) => true,
            #[cfg(test)]
            CloudLane::Disabled => false,
            #[cfg(test)]
            CloudLane::Fixed { .. } => true,
        }
    }

    /// Whether this writer has a cloud destination at all, independent of a
    /// temporary bootstrap pause. A paused lane still owes the cloud its fold;
    /// callers must not memoize local-only work as globally complete.
    fn cloud_lane_configured(&self) -> bool {
        match &self.cloud {
            CloudLane::Global(lane) => lane.current().0,
            #[cfg(test)]
            CloudLane::Disabled => false,
            #[cfg(test)]
            CloudLane::Fixed { .. } => true,
        }
    }

    fn cloud_source_id(&self) -> anyhow::Result<String> {
        match &self.cloud {
            CloudLane::Global(lane) => lane.source_id(),
            #[cfg(test)]
            CloudLane::Disabled => anyhow::bail!("cloud lane is disabled"),
            #[cfg(test)]
            CloudLane::Fixed { source_id, .. } => Ok(source_id.clone()),
        }
    }

    async fn cloud_append_batch(
        &self,
        ops: Vec<crate::cloud_row::CloudRowOp>,
    ) -> anyhow::Result<Vec<u64>> {
        match &self.cloud {
            CloudLane::Global(lane) if lane.current().0 => {
                crate::cloud_outbox::append_batch(ops).await
            }
            CloudLane::Global(_) => Ok(Vec::new()),
            #[cfg(test)]
            CloudLane::Disabled => Ok(Vec::new()),
            #[cfg(test)]
            CloudLane::Fixed { outbox, .. } => outbox.lock().await.append_batch(ops),
        }
    }

    async fn cloud_reconcile_table(&self, table: &str, keep: &[String]) -> anyhow::Result<()> {
        match &self.cloud {
            CloudLane::Global(lane) if lane.current().0 => {
                crate::cloud_outbox::reconcile_table(table, keep).await?;
            }
            CloudLane::Global(_) => {}
            #[cfg(test)]
            CloudLane::Disabled => {}
            #[cfg(test)]
            CloudLane::Fixed { outbox, .. } => {
                outbox.lock().await.reconcile_table(table, keep)?;
            }
        }
        Ok(())
    }

    async fn cloud_reconcile_partition(
        &self,
        table: &str,
        partition_column: &str,
        partition_value: &str,
        keep: &[String],
    ) -> anyhow::Result<()> {
        match &self.cloud {
            CloudLane::Global(lane) if lane.current().0 => {
                crate::cloud_outbox::reconcile_partition(
                    table,
                    partition_column,
                    partition_value,
                    keep,
                )
                .await?;
            }
            CloudLane::Global(_) => {}
            #[cfg(test)]
            CloudLane::Disabled => {}
            #[cfg(test)]
            CloudLane::Fixed { outbox, .. } => {
                outbox.lock().await.reconcile_partition(
                    table,
                    partition_column,
                    partition_value,
                    keep,
                )?;
            }
        }
        Ok(())
    }

    async fn cloud_patch_row(
        &self,
        table: &str,
        key: crate::cloud_row::CloudKey,
        patch: crate::cloud_row::CloudValue,
    ) -> anyhow::Result<Option<crate::cloud_row::CloudValue>> {
        match &self.cloud {
            CloudLane::Global(lane) if lane.current().0 => {
                crate::cloud_outbox::patch_row(table, key, patch).await
            }
            CloudLane::Global(_) => Ok(None),
            #[cfg(test)]
            CloudLane::Disabled => Ok(None),
            #[cfg(test)]
            CloudLane::Fixed { outbox, .. } => outbox.lock().await.patch_row(table, key, patch),
        }
    }

    async fn cloud_reconcile_sessions(
        &self,
        self_machine: &str,
        keep_machines: &[String],
        live_ids: &[String],
        now_ms: u64,
    ) -> anyhow::Result<()> {
        match &self.cloud {
            CloudLane::Global(lane) if lane.current().0 => {
                crate::cloud_outbox::reconcile_sessions(
                    self_machine,
                    keep_machines,
                    live_ids,
                    now_ms,
                )
                .await
            }
            CloudLane::Global(_) => Ok(()),
            #[cfg(test)]
            CloudLane::Disabled => Ok(()),
            #[cfg(test)]
            CloudLane::Fixed { outbox, .. } => outbox.lock().await.reconcile_sessions(
                self_machine,
                keep_machines,
                live_ids,
                now_ms,
            ),
        }
    }

    async fn cloud_prune_exited_history(
        &self,
        cutoff_ms: u64,
        session_cutoff_ms: u64,
        keep_session_ids: &std::collections::HashSet<String>,
    ) -> anyhow::Result<()> {
        match &self.cloud {
            CloudLane::Global(lane) if lane.current().0 => {
                crate::cloud_outbox::prune_exited_history(
                    cutoff_ms,
                    session_cutoff_ms,
                    keep_session_ids,
                )
                .await
            }
            CloudLane::Global(_) => Ok(()),
            #[cfg(test)]
            CloudLane::Disabled => Ok(()),
            #[cfg(test)]
            CloudLane::Fixed { outbox, .. } => outbox.lock().await.prune_exited_history(
                cutoff_ms,
                session_cutoff_ms,
                keep_session_ids,
            ),
        }
    }

    // ── sessions ────────────────────────────────────────────────────────────

    /// Local worker descendants, including links kept after a session ages out.
    pub async fn session_descendant_depths(
        &self,
        root_id: &str,
        machine_id: &str,
    ) -> anyhow::Result<Vec<(String, usize)>> {
        let rows = self
            .engine
            .sql(
                NAMESPACE,
                // walk archived links through their parent index: building every
                // edge first scanned all archived workers per call, holding the
                // serial sync worker for 40 ms warm and seconds cold.
                "WITH RECURSIVE live(id, parent_id, started_at_ms) AS MATERIALIZED (
                SELECT id, parent_id, started_at_ms FROM session
                WHERE kind = 'worker' AND parent_id IS NOT NULL
                AND (machine_id = ?1 OR machine_id IS NULL)
            ), tree(id) AS (
                VALUES (?2)
                UNION SELECT l.id FROM tree JOIN live l ON l.parent_id = tree.id
                UNION SELECT a.id FROM tree JOIN _tm_archived_worker a ON a.parent_id = tree.id
                WHERE NOT EXISTS (SELECT 1 FROM session s WHERE s.id = a.id)
            ) SELECT id, parent_id FROM (
                SELECT l.id, l.parent_id, l.started_at_ms FROM tree JOIN live l ON l.id = tree.id
                UNION ALL
                SELECT a.id, a.parent_id, a.started_at_ms FROM tree
                JOIN _tm_archived_worker a ON a.id = tree.id
                WHERE NOT EXISTS (SELECT 1 FROM session s WHERE s.id = a.id)
            ) ORDER BY started_at_ms, id",
                &[sql_text(machine_id), sql_text(root_id)],
            )
            .await?;
        let relationships = rows
            .into_iter()
            .filter_map(|row| {
                Some((
                    row.get("id")?.as_str()?.to_string(),
                    row.get("parent_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                ))
            })
            .collect::<Vec<_>>();
        let edges = relationships
            .iter()
            .map(|(id, parent_id)| (id.as_str(), parent_id.as_deref()))
            .collect::<Vec<_>>();
        Ok(crate::session::descendant_depths(root_id, &edges))
    }

    /// Skills this session's harness exposes, re-read only when the skill
    /// dirs change. Discovery stats a bounded dir list per tick; the file
    /// reads happen only on a fingerprint miss.
    pub(crate) async fn session_skills_for(
        &self,
        session: &crate::session::SessionRecord,
    ) -> Vec<crate::session_skills::SessionSkill> {
        if session
            .machine_id
            .as_deref()
            .is_some_and(|id| Some(id) != self.cloud_source_id().ok().as_deref())
        {
            return Vec::new();
        }
        let account_home = session
            .launch_account
            .as_ref()
            .and_then(|account| account.home.as_deref());
        let dirs = crate::session_skills::skill_dirs(
            session.harness,
            account_home,
            session.claude_config_dir.as_deref(),
            &session.cwd,
        );
        if dirs.is_empty() {
            return Vec::new();
        }
        let fingerprint = crate::session_skills::fingerprint(&dirs);
        if let Some((known, skills)) = self.session_skills.lock().await.get(&session.id)
            && *known == fingerprint
        {
            return skills.clone();
        }
        let skills = crate::session_skills::discover(&dirs);
        self.session_skills
            .lock()
            .await
            .insert(session.id.clone(), (fingerprint, skills.clone()));
        skills
    }

    /// Upsert a session row.
    ///
    /// The record's `latest_summary` must already be enriched or the structured
    /// summary columns write NULL.
    pub async fn write_session_upsert(&self, session: &crate::session::SessionRecord) -> bool {
        // does the pending question carry selectable options?
        let pending_question = session.pending_question.as_ref();
        let awaiting_answer_has_options = pending_question
            .and_then(|question| question.options.as_ref())
            .is_some_and(|options| !options.is_empty());
        let summary = session.latest_summary.as_ref();
        let workflow = session.workflow_for_display();
        let skills = self.session_skills_for(session).await;
        let owns_cause = session
            .machine_id
            .as_deref()
            .is_none_or(|id| Some(id) == self.cloud_source_id().ok().as_deref());
        let cause_history = owns_cause
            .then(|| {
                crate::events::read_cause_history(&session.events_path)
                    .ok()
                    .flatten()
            })
            .flatten();
        let lifecycle_cause = cause_history
            .as_ref()
            .and_then(|history| history.display_cause().map(|receipt| receipt.summary()));
        let lifecycle_events = cause_history.as_ref().map(|history| {
            history
                .timeline()
                .into_iter()
                .map(|receipt| serde_json::json!({ "ts_ms": receipt.ts_ms, "text": receipt.summary() }))
                .collect::<Vec<_>>()
        });
        let mut row = vec![
            ("id", text(&session.id)),
            ("project_id", opt_text(session.project_id.as_deref())),
            ("worktree_id", opt_text(session.worktree_id.as_deref())),
            ("pid", int(session.pid as i64)),
            ("command", json(&session.command)),
            ("launch_account", opt_json(session.launch_account.as_ref())),
            ("cwd", text(&session.cwd)),
            ("scope", text(&session.scope)),
            ("harness", text(session.harness.as_str())),
            ("kind", text(session.kind.as_str())),
            ("headless", flag(session.headless)),
            ("agent", opt_text(session.agent.as_deref())),
            ("permissions", opt_text(session.permissions.as_deref())),
            ("runner", opt_text(session.runner.as_deref())),
            (
                "execution_target",
                opt_text(
                    session
                        .execution_target
                        .as_ref()
                        .map(|target| target.id.as_str()),
                ),
            ),
            (
                "runner_mode",
                opt_text(session.runner_mode.map(|mode| mode.as_str())),
            ),
            ("runner_options", json(&session.runner_options)),
            ("runner_schema", opt_json(session.runner_schema.as_ref())),
            ("agent_commands", json(&session.agent_commands)),
            ("launch_receipt", opt_json(session.launch_receipt.as_ref())),
            (
                "config_revision",
                opt_text(session.config_revision.as_deref()),
            ),
            ("parent_id", opt_text(session.parent_id.as_deref())),
            ("successor_id", opt_text(session.successor_id.as_deref())),
            ("workflow", opt_json(workflow.as_ref())),
            ("state", text(session.state.as_str())),
            ("live", flag(crate::session::is_record_live(session))),
            ("awaiting_answer", flag(session.awaiting_answer)),
            (
                "pending_question",
                pending_question
                    .filter(|_| session.awaiting_answer)
                    .and_then(|question| {
                        let request_id = question.request_id.as_deref()?;
                        let mut question = serde_json::to_value(question).ok()?;
                        crate::redaction::redact_json_value(&mut question);
                        question["request_id"] = Value::String(request_id.to_string());
                        Some(question)
                    })
                    .unwrap_or(Value::Null),
            ),
            (
                "awaiting_answer_has_options",
                flag(awaiting_answer_has_options),
            ),
            // retired columns that released apps still declare
            ("summarize_available", flag(false)),
            ("summarizer_status", opt_text(None)),
            ("title", opt_text(session.title.as_deref())),
            ("slug", opt_text(session.slug.as_deref())),
            ("model", opt_text(session.model.as_deref())),
            ("effort", opt_text(session.effort.as_deref())),
            (
                "activity_status",
                opt_text(session.activity_status.map(|status| status.as_str())),
            ),
            ("last_action", opt_text(session.last_action.as_deref())),
            (
                "last_action_ts_ms",
                opt_int(session.last_action_ts_ms.map(|ms| ms as i64)),
            ),
            (
                "last_agent_message_ts_ms",
                opt_int(session.last_agent_message_ts_ms.map(|ms| ms as i64)),
            ),
            ("started_at_ms", int(session.started_at_ms as i64)),
            (
                "exited_at_ms",
                opt_int(session.exited_at_ms.map(|ms| ms as i64)),
            ),
            (
                "last_state_change_ms",
                int(session.last_state_change_ms as i64),
            ),
            (
                "latest_summary_headline",
                opt_text(summary.map(|s| s.headline.as_str())),
            ),
            (
                "latest_summary_slug",
                opt_text(summary.map(|s| s.slug.as_str())),
            ),
            (
                "latest_summary_body",
                opt_text(summary.map(|s| s.body.as_str())),
            ),
            ("latest_summary_seq", opt_int(summary.map(|s| s.seq as i64))),
            (
                "latest_summary_ts_ms",
                opt_int(summary.map(|s| s.ts_ms as i64)),
            ),
            (
                "latest_summary_delta_title",
                opt_text(summary.map(|s| s.delta_title.as_str())),
            ),
            (
                "latest_summary_suggested_replies",
                opt_json(summary.map(|s| &s.suggested_replies)),
            ),
            (
                "latest_summary_status",
                opt_text(summary.map(|s| s.status.as_str())),
            ),
            (
                "latest_summary_status_confidence",
                match summary {
                    Some(summary) => Value::from(summary.status_confidence as f64),
                    None => Value::Null,
                },
            ),
            (
                "latest_summary_waiting_on",
                opt_text(summary.map(|s| s.waiting_on.as_str())),
            ),
        ];
        if owns_cause {
            row.push(("skills", opt_json((!skills.is_empty()).then_some(&skills))));
            row.push(("lifecycle_cause", opt_text(lifecycle_cause.as_deref())));
            row.push(("lifecycle_events", opt_json(lifecycle_events.as_ref())));
        }
        // published, so the roster floor after a restart and a machine that
        // mirrors this session from the cloud both know it is hidden. an
        // unknown flag (a cloud row from before the column) leaves the stored
        // one alone.
        if let Some(hidden) = session.roster_hidden {
            row.push(("roster_hidden", flag(hidden)));
        }
        // The owner is stated only when the durable record knows it, and it is
        // no longer insert-only, so a row branded with the wrong machine is
        // corrected by the next ordinary write while a record that has not
        // learned its owner yet never erases one already stored. Both halves
        // matter: the cloud projection used to stamp a null owner in place and
        // that brand, being insert-only, outlived the bug that wrote it.
        if let Some(machine_id) = session.machine_id.as_deref() {
            row.push(("machine_id", text(machine_id)));
        }
        if let Some(pause) = crate::pause::projection(session) {
            row.push(("paused", flag(pause.paused)));
            row.push(("held_mail", int(i64::from(pause.held_mail))));
        }
        if session.kind == crate::session::SessionKind::Worker
            && session.harness != crate::harness::Harness::Shell
        {
            let inbox = if owns_cause && session.chat_controls.throttle_ms.is_none() {
                crate::delivery::agent_inbox(session)
                    .ok()
                    .flatten()
                    .filter(|inbox| inbox.interval > 0)
            } else {
                None
            };
            let next_wake = if owns_cause {
                inbox.as_ref().is_some_and(|inbox| {
                    inbox.release == crate::config_engine::InboxRelease::NextWake
                })
            } else {
                session.chat_controls.next_wake
            };
            row.push((
                "chat_controls",
                serde_json::json!({
                    "throttle_ms": session.chat_controls.throttle_ms
                        .or(inbox.as_ref().map(|inbox| inbox.interval))
                        .or(session.throttle_interval_ms)
                        .unwrap_or(0),
                    "next_wake": next_wake,
                    "restart_policy": session.chat_controls.restart_policy,
                    "final_updates": session.sends_final_messages().unwrap_or(false),
                    "attention_settled_ms": session.chat_controls.attention_settled_ms,
                    "attention_snooze_until_ms": session.chat_controls.attention_snooze_until_ms,
                }),
            ));
        }
        // the roster derives from this same row vec, so every upsert caller —
        // live ticks, exited passes, peer mirrors, fleet mirrors, bootstrap —
        // projects both tables from one canonical producer. the roster goes
        // first and the canonical session row closes the batch: a dismissed
        // session's relaunch must land its session put last in the cloud lane.
        // same authority, same freeze: the roster never publishes what the
        // session withholds, and a tick cannot repaint a stopping roster row.
        // the change-aware upsert keeps detail-only churn (activity, actions,
        // receipts) from rewriting this row at all. a fleet utility session
        // gets no roster row: the phone list never shows it. a session whose
        // flag is unknown neither gains nor loses one; a row it already has
        // keeps tracking it.
        let roster_landed = match session.roster_hidden {
            Some(true) => self.drop_hidden_session_roster(&session.id).await,
            None if !self.session_roster_present(&session.id).await => true,
            _ => {
                self.upsert(
                    Upsert {
                        table: "session_roster",
                        key: "id",
                        cloud_authority: CloudAuthority::SourceOwned,
                        insert_only: &[],
                        frozen_by: Some(("state", crate::sync::mutation::SESSION_STOPPING)),
                        rows: vec![session_roster_row(&row)],
                    },
                    &format!("upsert session roster {}", session.id),
                )
                .await
            }
        };
        let session_landed = self
            .upsert(
                Upsert {
                    table: "session",
                    key: "id",
                    cloud_authority: CloudAuthority::SourceOwned,
                    // Sessions with fixed or reused IDs (e.g. the coordinator,
                    // adopted sessions, or relaunched workers) update their
                    // runner, harness, pid, command, and launch receipts on
                    // subsequent launches. Unchanged columns perform no-op writes
                    // via `WHERE <col> IS NOT excluded.<col>`.
                    insert_only: &[],
                    // a stop the user asked for holds the row at `stopping`
                    // (`sync::mutation::seed_rows`) until the stop dismisses
                    // it or fails and restores it, so a tick that notices the
                    // record changing mid-stop cannot repaint it live.
                    frozen_by: Some(("state", crate::sync::mutation::SESSION_STOPPING)),
                    rows: vec![row],
                },
                &format!("upsert session {}", session.id),
            )
            .await;
        let landed = session_landed && roster_landed;
        let index_landed = if landed {
            match &self.search_index {
                Some(index) => match index.index_session_header(session) {
                    Ok(()) => true,
                    Err(error) => {
                        tracing::error!(
                            session_id = session.id,
                            "search index: session header failed: {error:#}"
                        );
                        false
                    }
                },
                None => true,
            }
        } else {
            false
        };
        landed && index_landed
    }

    /// Mark a session exited.
    pub async fn write_session_stopped(&self, session_id: &str, exited_at_ms: u64) -> bool {
        // the session's own exit, which its record upsert already published,
        // is its one exit time. restamping it from the caller's clock moved
        // the row, the next boot's exited pass moved it back, and each move
        // made every fleet reader recompute its recent-exited window.
        if self.session_exit_published(session_id).await {
            return true;
        }
        let key = crate::cloud_row::CloudKey::from([(
            "id".to_string(),
            Value::String(session_id.to_string()),
        )]);
        let patch = crate::cloud_row::CloudValue::from([
            ("state".to_string(), Value::String("exited".to_string())),
            ("live".to_string(), Value::Bool(false)),
            ("exited_at_ms".to_string(), Value::from(exited_at_ms)),
            // the cloud copy buckets this timestamp like every session put, so
            // the record upsert of the same exit compares equal and the outbox
            // drops it instead of publishing the row twice.
            (
                "last_state_change_ms".to_string(),
                Value::from(coarse_presence_ms(exited_at_ms)),
            ),
        ]);
        // a session mid-move keeps its stop local too: the edge still holds
        // the other side's row, so even an exited patch is refused.
        if !crate::session_move::cloud_publish_withheld(session_id) {
            match self.cloud_patch_row("session", key, patch).await {
                Ok(Some(_)) => {}
                Ok(None) if !self.cloud_configured() => {}
                Ok(None) => {
                    tracing::error!(
                        "sync writer: cloud session stop is missing canonical row {session_id}"
                    );
                }
                Err(error) => {
                    tracing::error!("sync writer: cloud session stop failed: {error:#}");
                }
            }
        }
        // the roster's cloud row carries the same lifecycle inside its metadata
        // blob, so patch it from the stored blob: the stop path holds no
        // record to rebuild it from.
        let roster_metadata = self
            .read(
                "SELECT \"metadata\" FROM \"session_roster\" WHERE \"id\" = ?",
                &[sql_text(session_id)],
                "read roster metadata for stop",
            )
            .await
            .and_then(|rows| rows.into_iter().next())
            .and_then(|row| {
                row.get("metadata")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .and_then(|encoded| roster_metadata_marked_exited(&encoded, exited_at_ms));
        if !crate::session_move::cloud_publish_withheld(session_id) {
            match roster_metadata {
                Some(metadata) => {
                    let key = crate::cloud_row::CloudKey::from([(
                        "id".to_string(),
                        Value::String(session_id.to_string()),
                    )]);
                    let patch = crate::cloud_row::CloudValue::from([
                        ("state".to_string(), Value::String("exited".to_string())),
                        (
                            "last_state_change_ms".to_string(),
                            Value::from(coarse_roster_activity_ms(exited_at_ms) as i64),
                        ),
                        ("metadata".to_string(), coarsen_roster_metadata(&metadata)),
                    ]);
                    match self.cloud_patch_row("session_roster", key, patch).await {
                        Ok(Some(_)) => {}
                        Ok(None) if !self.cloud_configured() => {}
                        Ok(None) => {
                            tracing::error!(
                                "sync writer: cloud session roster stop is missing canonical row {session_id}"
                            );
                        }
                        Err(error) => {
                            tracing::error!(
                                "sync writer: cloud session roster stop failed: {error:#}"
                            );
                        }
                    }
                }
                None if !self.session_roster_known_visible(session_id).await => {}
                None => {
                    tracing::error!(
                        "sync writer: local session roster row is missing for stop {session_id}"
                    );
                }
            }
        }
        let exited_at_ms = exited_at_ms as i64;
        let session_stopped = self
            .run(
                "UPDATE \"session\" SET \"state\" = 'exited', \"live\" = 0, \"exited_at_ms\" = ?, \
             \"last_state_change_ms\" = ? WHERE \"id\" = ? \
            AND (\"state\" IS NOT 'exited' OR \"live\" IS NOT 0 OR \"exited_at_ms\" IS NOT ? \
                  OR \"last_state_change_ms\" IS NOT ?)",
                &[
                    sql_int(exited_at_ms),
                    sql_int(exited_at_ms),
                    sql_text(session_id),
                    sql_int(exited_at_ms),
                    sql_int(exited_at_ms),
                ],
                &format!("mark session {session_id} stopped"),
            )
            .await;
        // the scalar guard carries the no-op suppression: an already-exited
        // roster row is not rewritten, so the stop wakes no roster reader
        // twice. the blob follows the scalars in the same statement.
        let roster_stopped = self
            .run(
                "UPDATE \"session_roster\" SET \"state\" = 'exited', \"last_state_change_ms\" = ?, \
             \"metadata\" = json_set(\"metadata\", '$.state', 'exited', '$.live', json('false'), \
             '$.exited_at_ms', ?, '$.last_state_change_ms', ?) \
             WHERE \"id\" = ? AND (\"state\" IS NOT 'exited' OR \"last_state_change_ms\" IS NOT ?)",
                &[
                    sql_int(exited_at_ms),
                    sql_int(exited_at_ms),
                    sql_int(exited_at_ms),
                    sql_text(session_id),
                    sql_int(exited_at_ms),
                ],
                &format!("mark session roster {session_id} stopped"),
            )
            .await;
        session_stopped && roster_stopped
    }

    /// reconcile the `session` table (and its projected children) to reality.
    ///
    /// Stale rows accumulate two ways, because the upsert never deletes and a
    /// session is only marked exited when this daemon was actively fanning it
    /// out as it left the live set:
    ///  1. sessions for machine ids the daemon no longer knows — dead ephemeral
    ///     test serves that minted a fresh machine id. Pure garbage, deleted
    ///     with their message and summary rows.
    ///  2. sessions on this machine that are not live — written by a previous
    ///     daemon incarnation, whose agent then died during downtime so they
    ///     were never marked exited. Flagged exited (kept as history) so they
    ///     drop out of the live overview instead of showing forever as phantom
    ///     "warming up" rows.
    ///
    /// `keep_machines` is self + connected peers; `live_ids` is this machine's
    /// currently-live session ids. An empty machine set means the scan failed,
    /// not that the fleet is empty, so it skips rather than wiping the store.
    /// All four statements share one transaction: a partial reconcile that
    /// deleted a session's timeline but not the session would leave a row the
    /// client renders as an empty conversation.
    pub async fn write_sessions_reconcile(
        &self,
        self_machine: &str,
        keep_machines: &[String],
        live_ids: &[String],
        fresh_machines: &[String],
        now_ms: u64,
    ) -> bool {
        let PrunePlan::PruneTo(keep_machines) = prune_plan(keep_machines) else {
            return false;
        };
        if let Err(error) = self
            .cloud_reconcile_sessions(self_machine, keep_machines, live_ids, now_ms)
            .await
        {
            tracing::error!("sync writer: cloud session reconciliation failed: {error:#}");
        }
        let mut transaction = Transaction::default();
        // seek over each machine's rows in the index. the live set changes
        // often, but there are few machine ids across all session history.
        let stale_session_machines = "WITH RECURSIVE machines(id) AS (\
                 SELECT min(\"machine_id\") FROM \"session\" WHERE \"machine_id\" IS NOT NULL \
                 UNION ALL \
                 SELECT (SELECT min(\"machine_id\") FROM \"session\" WHERE \"machine_id\" > machines.id) \
                 FROM machines WHERE id IS NOT NULL\
             ) SELECT id FROM machines WHERE id IS NOT NULL \
               AND id NOT IN (SELECT value FROM json_each(?))";
        let stale_session = format!(
            "SELECT \"id\" FROM \"session\" WHERE \"machine_id\" IN ({stale_session_machines})"
        );
        let keep_machines = [json_array(keep_machines)];
        for child in ["message", "summary_chunk", "_tm_exited_timeline"] {
            let statement = format!(
                "DELETE FROM {} WHERE \"session_id\" IN ({stale_session})",
                quoted(child)
            );
            if !run_in(
                &mut transaction,
                &statement,
                &keep_machines,
                &format!("delete stale {child} rows"),
            ) {
                return false;
            }
        }
        if !run_in(
            &mut transaction,
            &format!("DELETE FROM \"session\" WHERE \"machine_id\" IN ({stale_session_machines})"),
            &keep_machines,
            "delete stale sessions",
        ) {
            return false;
        }
        // the roster drops the same unknown-machine rows in the same
        // transaction: a roster row without its session is undiscoverable, and
        // a session without its roster row is invisible to the roster reads.
        if !run_in(
            &mut transaction,
            "DELETE FROM \"session_roster\" WHERE \"machine_id\" IS NOT NULL \
             AND \"machine_id\" NOT IN (SELECT value FROM json_each(?))",
            &keep_machines,
            "delete stale session roster rows",
        ) {
            return false;
        }
        // Only machines with fresh data may mark rows exited. A paired peer
        // whose link is down contributes no live ids; letting it mark would
        // flip its whole last-known lane to exited on every flap, which is
        // what flattened the phone's session trees. Its rows stay as-is until
        // it reconnects (authoritative prune) or is unpaired (deleted above).
        // older exited rows may still claim live; the first pass after start
        // repairs that flag across every row, and later passes read only the
        // unexited rows through the state index. the flag scans read every
        // row of the machine on each live-set change (about 1.3s of CPU on a
        // 640k-row store). the id probe keeps the machine test off the machine
        // index (unary plus) so that scan cannot return. a marked row keeps
        // its original exit and last-change timestamps.
        let candidates = if self
            .exited_flags_repaired
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            NOT_EXITED
        } else {
            "1"
        };
        if !run_in(
            &mut transaction,
            &format!(
                "UPDATE \"session\" SET \"state\" = 'exited', \"live\" = 0, \
             \"last_state_change_ms\" = CASE WHEN \"exited_at_ms\" IS NULL \
                 THEN ? ELSE \"last_state_change_ms\" END, \
             \"exited_at_ms\" = COALESCE(\"exited_at_ms\", ?) \
             WHERE \"id\" IN (SELECT \"id\" FROM \"session\" WHERE {candidates}) \
             AND (+\"machine_id\" = ? OR +\"machine_id\" IN (SELECT value FROM json_each(?))) \
             AND (\"exited_at_ms\" IS NULL OR \"live\" IS NOT 0) \
             AND \"id\" NOT IN (SELECT value FROM json_each(?))"
            ),
            &[
                sql_int(now_ms as i64),
                sql_int(now_ms as i64),
                sql_text(self_machine),
                json_array(fresh_machines),
                json_array(live_ids),
            ],
            "mark stale sessions exited",
        ) {
            return false;
        }
        // the same exited mark, on the roster's scalars and inside its blob.
        // the exit timestamp lives in the metadata, so the guards read it back
        // out; a row already carrying an exit keeps its recorded time, exactly
        // like the session mark above.
        if !run_in(
            &mut transaction,
            &format!(
                "UPDATE \"session_roster\" SET \"state\" = 'exited', \
             \"last_state_change_ms\" = CASE WHEN json_extract(\"metadata\", '$.exited_at_ms') IS NULL \
                 THEN ? ELSE \"last_state_change_ms\" END, \
             \"metadata\" = json_set(\"metadata\", '$.state', 'exited', '$.live', json('false'), \
                 '$.exited_at_ms', COALESCE(json_extract(\"metadata\", '$.exited_at_ms'), ?), \
                 '$.last_state_change_ms', CASE WHEN json_extract(\"metadata\", '$.exited_at_ms') IS NULL \
                     THEN ? ELSE \"last_state_change_ms\" END) \
             WHERE \"id\" IN (SELECT \"id\" FROM \"session_roster\" WHERE {candidates}) \
             AND (+\"machine_id\" = ? OR +\"machine_id\" IN (SELECT value FROM json_each(?))) \
             AND (json_extract(\"metadata\", '$.exited_at_ms') IS NULL \
                 OR json_extract(\"metadata\", '$.live') IS NOT 0) \
             AND \"id\" NOT IN (SELECT value FROM json_each(?))"
            ),
            &[
                sql_int(now_ms as i64),
                sql_int(now_ms as i64),
                sql_int(now_ms as i64),
                sql_text(self_machine),
                json_array(fresh_machines),
                json_array(live_ids),
            ],
            "mark stale session roster rows exited",
        ) {
            return false;
        }
        let committed = self.commit(transaction).await;
        if committed {
            self.exited_flags_repaired
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        committed
    }

    /// Settle the originating `message|send` row from its delivery receipt,
    /// including when a remote owner holds the text as durable pending mail.
    pub async fn write_message_send_status(
        &self,
        session_id: &str,
        message_id: &str,
        attempt_ts_ms: u64,
        status: &str,
    ) -> bool {
        // only the acknowledged attempt, still in flight: a delivered row or a
        // resend (same id, new ts) that landed meanwhile is newer and wins.
        self.run(
            "UPDATE \"message\" SET \"status\" = ? WHERE \"session_id\" = ? AND \"id\" = ? \
             AND \"status\" = 'sending' AND \"ts_ms\" = ?",
            &[
                sql_text(status),
                sql_text(session_id),
                sql_text(message_id),
                sql_int(attempt_ts_ms as i64),
            ],
            &format!("mark send {message_id} {status}"),
        )
        .await
    }

    /// Remove a queued app send the person took back out of the mailbox.
    pub async fn write_message_withdrawn(&self, session_id: &str, message_id: &str) -> bool {
        self.run(
            "DELETE FROM \"message\" WHERE \"session_id\" = ? AND \"id\" = ? \
             AND \"status\" = 'queued'",
            &[sql_text(session_id), sql_text(message_id)],
            &format!("delete withdrawn {message_id}"),
        )
        .await
    }

    /// Undo the `stopping` mark a failed `session|stop` seeded, putting back
    /// the lifecycle the durable record still holds. Only a row still holding
    /// the mark is touched: a stop that raced to a dismiss or an exit wins.
    pub async fn write_session_stop_failed(
        &self,
        session_id: &str,
        state: &str,
        last_state_change_ms: u64,
    ) -> bool {
        let session_restored = self
            .run(
                "UPDATE \"session\" SET \"state\" = ?, \"last_state_change_ms\" = ? \
             WHERE \"id\" = ? AND \"state\" = ?",
                &[
                    sql_text(state),
                    sql_int(last_state_change_ms as i64),
                    sql_text(session_id),
                    sql_text(crate::sync::mutation::SESSION_STOPPING),
                ],
                &format!("restore session {session_id} after a failed stop"),
            )
            .await;
        // local only, like the session restore: the cloud never saw the
        // `stopping` mark, so there is nothing to patch back.
        let roster_restored = self
            .run(
                "UPDATE \"session_roster\" SET \"state\" = ?, \"last_state_change_ms\" = ?, \
             \"metadata\" = json_set(\"metadata\", '$.state', ?, '$.last_state_change_ms', ?) \
             WHERE \"id\" = ? AND \"state\" = ?",
                &[
                    sql_text(state),
                    sql_int(last_state_change_ms as i64),
                    sql_text(state),
                    sql_int(last_state_change_ms as i64),
                    sql_text(session_id),
                    sql_text(crate::sync::mutation::SESSION_STOPPING),
                ],
                &format!("restore session roster {session_id} after a failed stop"),
            )
            .await;
        session_restored && roster_restored
    }

    pub async fn write_session_chat_controls_patch(
        &self,
        patch: &crate::sync::mutation::SessionChatControls,
    ) -> bool {
        let session_id = patch.id.as_str();
        let rows = match self
            .engine
            .sql(
                NAMESPACE,
                "SELECT \"chat_controls\" FROM \"session\" WHERE \"id\" = ?",
                &[sql_text(session_id)],
            )
            .await
        {
            Ok(rows) => rows,
            Err(_) => return false,
        };
        let Some(existing) = rows
            .first()
            .and_then(|row| row.get("chat_controls"))
            .and_then(Value::as_str)
        else {
            return false;
        };
        let Some(updated) = crate::sync::mutation::patch_chat_controls_json(existing, patch) else {
            return false;
        };
        let session_updated = self
            .run(
                "UPDATE \"session\" SET \"chat_controls\" = ? WHERE \"id\" = ?",
                &[sql_text(&updated), sql_text(session_id)],
                &format!("patch session chat_controls {session_id}"),
            )
            .await;
        let roster_updated = self
            .run(
                "UPDATE \"session_roster\" SET \"metadata\" = json_set(\"metadata\", '$.chat_controls', json(?)) \
                 WHERE \"id\" = ? AND json_type(\"metadata\", '$.chat_controls') = 'object'",
                &[sql_text(&updated), sql_text(session_id)],
                &format!("patch session roster chat_controls {session_id}"),
            )
            .await;
        session_updated && roster_updated
    }

    /// Drop a session's rows here and hand its cloud row back. `Err` means the
    /// cloud delete never reached the outbox, which `tm session respawn --resume --machine` must
    /// know before a target puts the row; `Ok(false)` is a local store failure.
    pub async fn write_session_dismiss(&self, session_id: &str) -> anyhow::Result<bool> {
        let is_owned = self.owns_session_row(session_id).await;
        self.dismiss_session(session_id, is_owned).await
    }

    /// `tm session respawn --resume --machine` letting go of a session. The local store may
    /// already name another machine (a failed import's target mirrors the
    /// source), but the move steps only reach here while the edge row is this
    /// machine's or absent, so the cloud delete always goes out.
    pub async fn write_session_hand_back(&self, session_id: &str) -> anyhow::Result<bool> {
        self.dismiss_session(session_id, true).await
    }

    /// drop a finalized move's local rows without touching the cloud: the
    /// target publishes the session now, so a delete from here would be
    /// refused or remove the target's row. The session must already be retired
    /// (`session_move::retire`); waiting out the in-flight upserts that passed
    /// their check before it is what makes the drop final.
    pub async fn forget_moved_session(&self, session_id: &str) -> anyhow::Result<bool> {
        anyhow::ensure!(
            crate::session_move::is_retired(session_id),
            "session `{session_id}` is not retired"
        );
        let dropped = {
            let _retirement = self.retirement.write().await;
            self.dismiss_session(session_id, false).await
        };
        self.forget_session_mirror(session_id).await;
        dropped
    }

    /// a fleet utility session keeps no roster row. one written before the
    /// session was hidden, or by an older roster floor, leaves here, at the
    /// edge too when this machine owns the session, so it cannot stick.
    async fn drop_hidden_session_roster(&self, session_id: &str) -> bool {
        let Some(rows) = self
            .read(
                "SELECT 1 AS present FROM \"session_roster\" WHERE \"id\" = ?",
                &[sql_text(session_id)],
                "read hidden session roster",
            )
            .await
        else {
            return false;
        };
        if rows.is_empty() {
            return true;
        }
        if self.owns_session_row(session_id).await {
            let key = crate::cloud_row::CloudKey::from([(
                "id".to_string(),
                Value::String(session_id.to_string()),
            )]);
            let deleted = match crate::cloud_row::CloudRowOp::del("session_roster", key) {
                Ok(op) => {
                    if let Ok(identity) = op.identity() {
                        self.cloud_sent.lock().await.hashes.remove(&identity);
                    }
                    self.cloud_append_batch(vec![op]).await.map(|_| ())
                }
                Err(error) => Err(error),
            };
            if let Err(error) = deleted {
                tracing::error!(
                    "sync writer: cloud hidden session roster delete for {session_id}: {error:#}"
                );
                return false;
            }
        }
        self.run(
            "DELETE FROM \"session_roster\" WHERE \"id\" = ?",
            &[sql_text(session_id)],
            &format!("delete hidden session roster {session_id}"),
        )
        .await
    }

    async fn session_roster_known_visible(&self, session_id: &str) -> bool {
        self.read(
            "SELECT 1 AS visible FROM \"session\" WHERE \"id\" = ? AND \"roster_hidden\" = 0",
            &[sql_text(session_id)],
            "read session roster visibility",
        )
        .await
        .is_some_and(|rows| !rows.is_empty())
    }

    async fn session_roster_present(&self, session_id: &str) -> bool {
        self.read(
            "SELECT 1 AS present FROM \"session_roster\" WHERE \"id\" = ?",
            &[sql_text(session_id)],
            "read session roster presence",
        )
        .await
        .is_some_and(|rows| !rows.is_empty())
    }

    async fn session_exit_published(&self, session_id: &str) -> bool {
        self.read(
            "SELECT 1 AS exited FROM \"session\" WHERE \"id\" = ? AND \"state\" = 'exited' \
             AND \"exited_at_ms\" IS NOT NULL",
            &[sql_text(session_id)],
            "read published session exit",
        )
        .await
        .is_some_and(|rows| !rows.is_empty())
    }

    async fn owns_session_row(&self, session_id: &str) -> bool {
        if let Ok(source_id) = self.cloud_source_id() {
            if let Some(rows) = self
                .read(
                    "SELECT \"machine_id\" FROM \"session\" WHERE \"id\" = ?",
                    &[sql_text(session_id)],
                    "read session owner for dismiss",
                )
                .await
                && let Some(row) = rows.first()
                && let Some(machine_id) = row.get("machine_id").and_then(Value::as_str)
            {
                machine_id == source_id
            } else {
                crate::session::is_session_owned_by_machine(session_id, &source_id)
            }
        } else {
            true
        }
    }

    async fn dismiss_session(&self, session_id: &str, is_owned: bool) -> anyhow::Result<bool> {
        let mut cloud_error = None;
        if is_owned {
            let key = crate::cloud_row::CloudKey::from([(
                "id".to_string(),
                Value::String(session_id.to_string()),
            )]);
            // the local rows go either way; the cloud failure is reported after.
            cloud_error = match crate::cloud_row::CloudRowOp::del("session", key.clone()) {
                Ok(op) => {
                    // forget the published row, or a relaunch that projects
                    // byte-identical (a failed move's rollback) is skipped as
                    // unchanged and the session stays deleted at the edge.
                    if let Ok(identity) = op.identity() {
                        self.cloud_sent.lock().await.hashes.remove(&identity);
                    }
                    self.cloud_append_batch(vec![op]).await.err()
                }
                Err(error) => Some(error),
            }
            .map(|error| anyhow::anyhow!("cloud session dismiss for {session_id}: {error:#}"));
            // the roster row leaves with its session: same key, same ownership,
            // same memo forget so a byte-identical relaunch republishes.
            if cloud_error.is_none() {
                cloud_error = match crate::cloud_row::CloudRowOp::del("session_roster", key) {
                    Ok(op) => {
                        if let Ok(identity) = op.identity() {
                            self.cloud_sent.lock().await.hashes.remove(&identity);
                        }
                        self.cloud_append_batch(vec![op]).await.err()
                    }
                    Err(error) => Some(error),
                }
                .map(|error| {
                    anyhow::anyhow!("cloud session roster dismiss for {session_id}: {error:#}")
                });
            }
        } else {
            tracing::debug!(
                "sync writer: skipping cloud session dismiss for foreign session {session_id}"
            );
        }

        let mut transaction = Transaction::default();
        for (child, key) in [
            ("message", "session_id"),
            ("summary_chunk", "session_id"),
            ("_tm_exited_timeline", "session_id"),
            ("_tm_archived_worker", "id"),
        ] {
            let statement = format!("DELETE FROM {} WHERE {key} = ?", quoted(child));
            if !run_in(
                &mut transaction,
                &statement,
                &[sql_text(session_id)],
                &format!("delete {child} rows on dismiss"),
            ) {
                return cloud_error.map_or(Ok(false), Err);
            }
        }
        if !run_in(
            &mut transaction,
            "DELETE FROM \"session\" WHERE \"id\" = ?",
            &[sql_text(session_id)],
            "delete session on dismiss",
        ) {
            return cloud_error.map_or(Ok(false), Err);
        }
        if !run_in(
            &mut transaction,
            "DELETE FROM \"session_roster\" WHERE \"id\" = ?",
            &[sql_text(session_id)],
            "delete session roster on dismiss",
        ) {
            return cloud_error.map_or(Ok(false), Err);
        }
        let committed = self.commit(transaction).await;
        cloud_error.map_or(Ok(committed), Err)
    }

    // ── the timeline mirror ─────────────────────────────────────────────────

    /// fold a live session when its persistence window is due. Live delivery
    /// does not wait for this path; subscribers consume event deltas directly.
    pub async fn mirror_live_session_if_due(&self, record: &crate::session::SessionRecord) {
        let now = Instant::now();
        let due = {
            let states = self.mirror.lock().await;
            states
                .get(&record.id)
                .is_none_or(|state| state.next_live_mirror_at.is_none_or(|next| next <= now))
        };
        if !due {
            return;
        }
        if self.mirror_session_timeline(record, false).await
            && let Some(state) = self.mirror.lock().await.get_mut(&record.id)
        {
            state.next_live_mirror_at = Some(Instant::now() + LIVE_TIMELINE_MIRROR_INTERVAL);
        }
    }

    /// release bounded fold state once a session no longer needs live updates.
    /// a later resume starts with a complete durable refold.
    pub async fn forget_session_mirror(&self, session_id: &str) {
        self.mirror.lock().await.remove(session_id);
        self.summary_mirror.lock().await.remove(session_id);
        self.federated.lock().await.remove(session_id);
        self.session_skills.lock().await.remove(session_id);
    }

    pub(crate) async fn mirror_exited_session_timeline(
        &self,
        record: &crate::session::SessionRecord,
    ) -> bool {
        let cutoff = crate::events::now_ms().saturating_sub(EXITED_HISTORY_RETENTION_MS);
        let Some(exited_at_ms) = record.exited_at_ms.filter(|at| *at >= cutoff) else {
            return self.mirror_session_timeline(record, false).await;
        };
        let Ok(Some(version @ (device, inode, len, modified))) =
            crate::session::file_version(&record.events_path)
        else {
            return self.mirror_session_timeline(record, false).await;
        };
        // bump the version when the projected timeline or its retention changes.
        let fingerprint = format!(
            "3:{device}:{inode}:{len}:{modified}:{}:{}:{}:{:?}",
            record.harness.as_str(),
            record.kind.as_str(),
            record.started_at_ms,
            crate::projection::TimelineItemSources::of(record),
        );
        let params = [
            sql_text(&record.id),
            sql_int(exited_at_ms as i64),
            sql_text(&fingerprint),
        ];
        let replayed = self
            .engine
            .sql(
                NAMESPACE,
                "SELECT 1 FROM _tm_exited_timeline \
                 WHERE session_id = ? AND exited_at_ms = ? AND fingerprint = ?",
                &params,
            )
            .await
            .is_ok_and(|rows| !rows.is_empty());
        if replayed
            && self.search_index.as_ref().is_none_or(|index| {
                let fingerprint =
                    crate::search_index::source_fingerprint(&record.events_path, None);
                index
                    .session_events_current(record, &fingerprint)
                    .unwrap_or(false)
            })
            && crate::session::file_version(&record.events_path)
                .is_ok_and(|now| now == Some(version))
        {
            let summary_landed = self.mirror_session_summary_chunks(record, false).await;
            self.reconcile_legacy_cloud_messages(&record.id).await;
            return summary_landed;
        }

        let replay = ExitedTimelineReplay {
            version,
            exited_at_ms,
            fingerprint,
        };
        self.mirror_session_timeline_with_replay(record, false, Some(replay))
            .await
    }

    async fn reconcile_legacy_cloud_messages(&self, session_id: &str) -> bool {
        if !self.cloud_configured() {
            return !self.cloud_destination();
        }
        match self
            .cloud_reconcile_partition("message", "session_id", session_id, &[])
            .await
        {
            Ok(()) => true,
            Err(error) => {
                tracing::error!(
                    "sync writer: cloud message partition reconciliation failed: {error:#}"
                );
                false
            }
        }
    }

    /// mirror a session's new chat rows.
    ///
    /// the first pass folds the complete durable log and retains the event
    /// horizon needed to reconstruct exactly the newest message window. Later
    /// passes decode only the appended suffix and refold that bounded horizon.
    /// bootstrap refolds the whole log to restore older rows and defers owner
    /// update delivery to the first live reconcile.
    ///
    /// reports whether the store now holds everything the durable log has for
    /// this session. `false` is either a durable read that failed or a
    /// projection write that did not commit; both leave the cursor where it was
    /// so the next tick still owes the fold. The cold bootstrap in
    /// [`super::bootstrap`] is the caller that must not claim a rebuild it did
    /// not achieve.
    pub async fn mirror_session_timeline(
        &self,
        record: &crate::session::SessionRecord,
        rebuild: bool,
    ) -> bool {
        self.mirror_session_timeline_with_replay(record, rebuild, None)
            .await
    }

    async fn mirror_session_timeline_with_replay(
        &self,
        record: &crate::session::SessionRecord,
        rebuild: bool,
        replay: Option<ExitedTimelineReplay>,
    ) -> bool {
        let (
            initialized,
            cloud_folded,
            owner_updates_pending,
            prev_cursor,
            prev_event_offset,
            prev_item_sources,
        ) = {
            let states = self.mirror.lock().await;
            states
                .get(&record.id)
                .map(|state| {
                    (
                        state.initialized,
                        state.cloud_folded,
                        state.owner_updates_pending,
                        state.cursor,
                        state.event_offset,
                        state.item_sources,
                    )
                })
                .unwrap_or_default()
        };
        let current_fingerprint = event_file_fingerprint(&record.events_path);
        let item_sources = crate::projection::TimelineItemSources::of(record);
        let read_items = || {
            crate::projection::read_timeline_items(record).map_err(|error| {
                tracing::error!(
                    session_id = record.id,
                    "read chat timeline items: {error:#}"
                );
            })
        };
        let refreshed_items = if initialized && !rebuild && prev_item_sources != item_sources {
            let Ok(items) = read_items() else {
                return false;
            };
            let mut states = self.mirror.lock().await;
            if let Some(state) = states.get_mut(&record.id)
                && state.item_sources == prev_item_sources
                && state.timeline_items.len() == items.len()
                && state
                    .timeline_items
                    .iter()
                    .zip(&items)
                    .all(|(previous, item)| {
                        previous.id == item.id
                            && previous.ts_ms == item.ts_ms
                            && previous.text == item.text
                    })
            {
                // a Markdown capture changes the share file but adds no timeline item.
                state.item_sources = item_sources;
                None
            } else {
                Some(items)
            }
        } else {
            None
        };
        let items_changed = refreshed_items.is_some();
        // The cloud owes this session everything the local store already has:
        // its cursor was advanced by a fold the cloud lane did not record. Only
        // a complete refold can repay that, and it has to beat the
        // nothing-changed skip below, which reads the cursor alone.
        let cloud_gap = initialized && !cloud_folded && self.cloud_configured();
        let summary_landed = self
            .mirror_session_summary_chunks(record, rebuild || cloud_gap)
            .await;
        if !rebuild
            && !cloud_gap
            && !owner_updates_pending
            && initialized
            && !items_changed
            && !mirror_should_scan(prev_cursor, current_fingerprint)
        {
            return summary_landed;
        }

        let rewritten_at_cursor = initialized
            && current_fingerprint.is_some_and(|fingerprint| {
                fingerprint.len < prev_event_offset
                    || (fingerprint.len == prev_event_offset
                        && prev_cursor.event_file != current_fingerprint)
            });
        let complete_fold = rebuild
            || cloud_gap
            || owner_updates_pending
            || !initialized
            || rewritten_at_cursor
            || items_changed;
        let mut candidate = if complete_fold {
            LocalTimelineState::default()
        } else {
            let states = self.mirror.lock().await;
            states.get(&record.id).cloned().unwrap_or_default()
        };
        if complete_fold {
            candidate.item_sources = item_sources;
            let Ok(items) = refreshed_items.map(Ok).unwrap_or_else(read_items) else {
                return false;
            };
            candidate.timeline_items = items;
        }
        let previous_seq = candidate.event_seq;
        let replay_from_disk = complete_fold || candidate.replay_on_change;
        let (start_offset, start_seq) = if replay_from_disk {
            (0, 0)
        } else {
            (candidate.event_offset, previous_seq)
        };
        #[cfg(test)]
        let previous_len = candidate.fold_events.len();
        let bound_terminal_output =
            replay_from_disk && record.harness.assistant_text_is_terminal_output();
        let mut terminal_rows = VecDeque::new();
        let (end_offset, end_seq) = match crate::events::visit_indexed_suffix(
            &record.events_path,
            start_offset,
            start_seq,
            |seq, mut event, mut bytes| {
                use crate::{activity::Activity, events::Event};
                // chat uses the path and counts. search indexes only a prefix.
                if let Event::Activity {
                    activity:
                        Activity::FileChange {
                            diff: Some(diff), ..
                        },
                    ..
                } = &mut event
                    && diff.len() > crate::search_index::MAX_INDEXED_TEXT_BYTES
                {
                    let end = diff.floor_char_boundary(crate::search_index::MAX_INDEXED_TEXT_BYTES);
                    bytes = bytes.saturating_sub(diff.len() - end);
                    *diff = diff[..end].to_owned();
                }
                if bound_terminal_output
                    && matches!(
                        event,
                        Event::Activity {
                            activity: Activity::AssistantMessage { .. },
                            ..
                        }
                    )
                {
                    terminal_rows.push_back(candidate.fold_events.len());
                    // older output is outside the message window and excluded from search,
                    // but its boundary still separates adjacent activity groups.
                    if terminal_rows.len() > MESSAGE_MIRROR_WINDOW as usize
                        && let Some(index) = terminal_rows.pop_front()
                        && let (
                            _,
                            Event::Activity {
                                activity: Activity::AssistantMessage { text, .. },
                                ..
                            },
                        ) = &mut candidate.fold_events[index]
                    {
                        candidate.fold_bytes[index] =
                            candidate.fold_bytes[index].saturating_sub(text.len());
                        *text = String::new();
                    }
                }
                candidate.fold_events.push((seq, event));
                candidate.fold_bytes.push(bytes);
            },
        ) {
            Ok(suffix) => suffix,
            Err(error) => {
                tracing::error!(
                    "sync writer: durable event log unreadable for {}: {error:#}",
                    record.id
                );
                return false;
            }
        };
        let indexed_event_start = candidate
            .fold_events
            .partition_point(|(seq, _)| *seq <= previous_seq);
        let suffix_events = &candidate.fold_events[indexed_event_start..];
        #[cfg(test)]
        let decoded_events = candidate.fold_events.len() - previous_len;
        candidate.event_offset = end_offset;
        candidate.event_seq = end_seq;
        // a held or rejected send settles the row `message|send` seeded at push
        // time. only the events this tick read can carry a new outcome, and a
        // complete refold re-reads every one, so the settled state is rebuilt
        // rather than remembered.
        let send_outcomes: Vec<(String, &'static str)> = suffix_events
            .iter()
            .filter_map(|(_, event)| match event {
                crate::events::Event::SendOutcome {
                    message_id,
                    delivery,
                    ..
                } => Some((message_id.clone(), delivery.row_status())),
                _ => None,
            })
            .collect();
        let fold_from = if complete_fold {
            MirrorSeq::default()
        } else {
            prev_cursor
        };
        let mut message_dedup = candidate.dedup_before.clone();
        let entries =
            crate::turns::build_timeline_with_dedup(&candidate.fold_events, 0, &mut message_dedup);
        let first_update = entries
            .iter()
            .position(|entry| {
                entry.seq > previous_seq
                    && entry.kind == crate::turns::TimelineKind::TurnMarker
                    && matches!(
                        entry.marker.as_deref(),
                        Some("completed" | "interrupted" | "errored")
                    )
            })
            .filter(|_| record.harness.has_conversation_turns());
        candidate.owner_updates_pending = rebuild && first_update.is_some();
        if !rebuild && let Some(first_update) = first_update {
            let turn_start = entries[..first_update]
                .iter()
                .rposition(|entry| entry.kind == crate::turns::TimelineKind::TurnMarker)
                .unwrap_or(0);
            let turn_entries: Vec<_> = entries[turn_start..]
                .iter()
                .filter(|entry| {
                    matches!(
                        entry.kind,
                        crate::turns::TimelineKind::TurnMarker
                            | crate::turns::TimelineKind::ToolCall
                            | crate::turns::TimelineKind::Question
                    ) || (entry.kind == crate::turns::TimelineKind::Message
                        && entry.role == crate::turns::TimelineRole::Assistant)
                })
                .cloned()
                .collect();
            let owner = record.clone();
            match tokio::task::spawn_blocking(move || {
                crate::inbox::deliver_final_messages(&owner, &turn_entries)
            })
            .await
            {
                Ok(Ok(())) => {}
                error => {
                    tracing::error!(
                        session_id = record.id,
                        "owner update delivery failed: {error:?}"
                    );
                    return false;
                }
            }
        }
        let (mut message_rows, max_message_seq) =
            message_insert_rows_for_entries(&record.id, &entries, fold_from.last_message_seq);
        let previous_positions: Vec<_> = candidate
            .timeline_items
            .iter()
            .map(|item| item.seq)
            .collect();
        crate::projection::anchor_timeline_items(
            &mut candidate.timeline_items,
            &candidate.fold_events,
        );
        let updates: Vec<_> = candidate
            .timeline_items
            .iter()
            .zip(previous_positions)
            .filter(|(item, previous)| complete_fold || item.seq != *previous)
            .map(|(item, _)| item.clone())
            .collect();
        let (item_rows, _) = message_insert_rows_for_entries(&record.id, &updates, 0);
        message_rows.extend(item_rows);
        if complete_fold && message_rows.len() > MESSAGE_MIRROR_WINDOW as usize {
            message_rows.sort_by(|left, right| {
                right
                    .seq
                    .cmp(&left.seq)
                    .then_with(|| right.ts_ms.cmp(&left.ts_ms))
                    .then_with(|| left.id.cmp(&right.id))
            });
            message_rows.truncate(MESSAGE_MIRROR_WINDOW as usize);
        }
        if complete_fold {
            candidate.message_keep.clear();
        }
        update_retained_rows(
            &mut candidate.message_keep,
            message_rows.iter().map(|row| RetainedTimelineRow {
                id: row.id.clone(),
                seq: row.seq as u64,
                ts_ms: row.ts_ms,
            }),
            MESSAGE_MIRROR_WINDOW as usize,
        );
        let retained_message_ids: HashSet<&str> = candidate
            .message_keep
            .iter()
            .map(|row| row.id.as_str())
            .collect();
        message_rows.retain(|row| retained_message_ids.contains(row.id.as_str()));

        if record.harness.has_conversation_turns()
            && message_rows
                .iter()
                .any(is_chat_row_with_markdown_attachment_candidate)
        {
            let owner = record.clone();
            message_rows = match tokio::task::spawn_blocking(move || {
                for row in message_rows
                    .iter_mut()
                    .filter(|row| is_chat_row_with_markdown_attachment_candidate(row))
                {
                    if let Some(body) = &mut row.body {
                        crate::projection::project_markdown_attachments(
                            &owner,
                            row.seq as u64,
                            row.ts_ms as u64,
                            body,
                        );
                    }
                }
                message_rows
            })
            .await
            {
                Ok(rows) => rows,
                Err(error) => {
                    tracing::error!(
                        session_id = record.id,
                        "chat attachment projection failed: {error}"
                    );
                    return false;
                }
            };
        }

        let message_keep: Vec<String> = candidate
            .message_keep
            .iter()
            .map(|row| row.id.clone())
            .collect();
        let replay = replay.filter(|replay| {
            candidate.event_offset == replay.version.2
                && crate::session::file_version(&record.events_path)
                    .is_ok_and(|now| now == Some(replay.version))
        });
        let landed = self
            .write_timeline_tick(TimelineTick {
                session_id: &record.id,
                message_rows: &message_rows,
                message_keep: &message_keep,
                send_outcomes: &send_outcomes,
                max_message_seq,
                previous: fold_from,
                complete_fold,
                replay: replay.as_ref(),
                timeline_item_keep: None,
            })
            .await;

        // timeline bodies stay on their owner. this drains rows from older builds.
        let cloud_folded = landed && self.reconcile_legacy_cloud_messages(&record.id).await;

        // The watermark rule lives in `projection`, engine-neutral, with the
        // incident that produced it: a cursor that advances past a dropped
        // write is permanent history loss.
        candidate.cursor = fold_from.advanced(MirrorWrite {
            max_message_seq,
            messages_landed: landed,
            event_file: event_file_fingerprint_through(
                &record.events_path,
                Some(candidate.event_offset),
            ),
        });
        let index_landed = if landed {
            match &self.search_index {
                Some(index) => match index.index_session_events(
                    record,
                    &candidate.fold_events[indexed_event_start..],
                    complete_fold,
                    &crate::search_index::source_fingerprint(
                        &record.events_path,
                        Some(candidate.event_offset),
                    ),
                ) {
                    Ok(()) => true,
                    Err(error) => {
                        tracing::error!(
                            session_id = record.id,
                            "search index: event fold failed: {error:#}"
                        );
                        false
                    }
                },
                None => true,
            }
        } else {
            false
        };
        if landed && index_landed {
            candidate.initialized = true;
            // Records which lanes this cursor is paid up with, so a later tick
            // can tell "already folded" from "already folded, but only
            // locally".
            candidate.cloud_folded = cloud_folded;
            trim_local_fold_state(&mut candidate, &entries);
            #[cfg(test)]
            {
                candidate.last_decoded_events = decoded_events;
            }
            self.mirror
                .lock()
                .await
                .insert(record.id.clone(), candidate);
        }
        landed && index_landed && summary_landed
    }

    /// reports whether the in-memory mirror cursors already cover these exact
    /// durable files. The daemon fingerprints the files while enriching the
    /// same record, so its fast reconcile can avoid repeating file metadata and
    /// search-index reads for every idle session.
    pub(crate) async fn session_mirror_is_current(
        &self,
        record: &crate::session::SessionRecord,
        event_fingerprint: Option<crate::projection::EventFileFingerprint>,
        summary_fingerprint: Option<crate::projection::EventFileFingerprint>,
    ) -> bool {
        let session_id = &record.id;
        let item_sources = crate::projection::TimelineItemSources::of(record);
        let timeline_current = {
            let states = self.mirror.lock().await;
            states.get(session_id).is_some_and(|previous| {
                previous.initialized
                    && (previous.cloud_folded || !self.cloud_configured())
                    && !previous.owner_updates_pending
                    && previous.item_sources == item_sources
                    && !mirror_should_scan(previous.cursor, event_fingerprint)
            })
        };
        if !timeline_current {
            return false;
        }
        self.summary_mirror
            .lock()
            .await
            .get(session_id)
            .is_some_and(|seen| *seen == summary_fingerprint)
    }

    /// Mirror the bounded summarizer log into Zero. The file fingerprint keeps
    /// the ordinary two-second reconcile at one stat call for idle sessions;
    /// a changed file republishes only content whose encoded row changed.
    async fn mirror_session_summary_chunks(
        &self,
        record: &crate::session::SessionRecord,
        force: bool,
    ) -> bool {
        let chunks_path = crate::chunks::chunks_path_from_summary_path(&record.summary_path);
        let fingerprint = event_file_fingerprint(&chunks_path);
        {
            let state = self.summary_mirror.lock().await;
            if !force
                && state
                    .get(&record.id)
                    .is_some_and(|seen| *seen == fingerprint)
            {
                return true;
            }
        }
        let search_fingerprint = crate::search_index::source_fingerprint(&chunks_path, None);
        let search_needs_refresh = match &self.search_index {
            Some(index) => match index.session_summaries_current(&record.id, &search_fingerprint) {
                Ok(current) => !current,
                Err(error) => {
                    tracing::error!(
                        session_id = record.id,
                        "search index: summary fingerprint check failed: {error:#}"
                    );
                    true
                }
            },
            None => false,
        };

        let (chunks, all_chunks) = if fingerprint.is_some() {
            let log = match crate::chunks::ChunkLog::open(chunks_path) {
                Ok(log) => log,
                Err(error) => {
                    tracing::error!(
                        session_id = record.id,
                        "sync writer: durable summary log unreadable: {error:#}"
                    );
                    return false;
                }
            };
            if search_needs_refresh {
                match log.read_all() {
                    Ok(all) => {
                        let tail_start = all.len().saturating_sub(SUMMARY_CHUNK_MIRROR_WINDOW);
                        (all[tail_start..].to_vec(), Some(all))
                    }
                    Err(error) => {
                        tracing::error!(
                            session_id = record.id,
                            "sync writer: durable summary log unreadable: {error:#}"
                        );
                        return false;
                    }
                }
            } else {
                match log.read_tail(SUMMARY_CHUNK_MIRROR_WINDOW) {
                    Ok(tail) => (tail, None),
                    Err(error) => {
                        tracing::error!(
                            session_id = record.id,
                            "sync writer: durable summary log unreadable: {error:#}"
                        );
                        return false;
                    }
                }
            }
        } else {
            (Vec::new(), search_needs_refresh.then(Vec::new))
        };
        let (local_landed, cloud_folded) =
            self.write_summary_chunks_replace(&record.id, &chunks).await;
        let index_landed = if local_landed {
            match (&self.search_index, all_chunks.as_deref()) {
                (Some(index), Some(all_chunks)) => {
                    match index.index_session_summaries(record, all_chunks, &search_fingerprint) {
                        Ok(()) => true,
                        Err(error) => {
                            tracing::error!(
                                session_id = record.id,
                                "search index: summary fold failed: {error:#}"
                            );
                            false
                        }
                    }
                }
                _ => true,
            }
        } else {
            false
        };
        if local_landed && cloud_folded && index_landed {
            self.summary_mirror
                .lock()
                .await
                .insert(record.id.clone(), fingerprint);
        }
        local_landed && index_landed
    }

    async fn write_summary_chunks_replace(
        &self,
        session_id: &str,
        chunks: &[crate::chunks::SummaryChunk],
    ) -> (bool, bool) {
        let keep = chunks
            .iter()
            .map(|chunk| format!("{session_id}:{}", chunk.seq))
            .collect::<Vec<_>>();
        let mut cloud_folded = !self.cloud_destination();
        if !chunks.is_empty() {
            let rows = chunks
                .iter()
                .zip(keep.iter())
                .map(|(chunk, id)| {
                    vec![
                        ("id", text(id)),
                        ("session_id", text(session_id)),
                        ("seq", int(chunk.seq as i64)),
                        ("ts_ms", int(chunk.ts_ms as i64)),
                        ("chunk", json(chunk)),
                    ]
                })
                .collect();
            let (local_landed, cloud_landed) = self
                .upsert_with_cloud_status(
                    Upsert {
                        table: "summary_chunk",
                        key: "id",
                        insert_only: &["session_id", "seq"],
                        frozen_by: None,
                        rows,
                        cloud_authority: CloudAuthority::Authoritative,
                    },
                    &format!("upsert summary chunks for {session_id}"),
                )
                .await;
            if !local_landed {
                return (false, false);
            }
            cloud_folded = cloud_landed;
        }
        if self.cloud_configured() {
            match self
                .cloud_reconcile_partition("summary_chunk", "session_id", session_id, &keep)
                .await
            {
                // With no rows there was no cloud upsert to establish success;
                // the empty partition reconcile is the complete cloud fold.
                Ok(()) if chunks.is_empty() => cloud_folded = true,
                Ok(()) => {}
                Err(error) => {
                    tracing::error!(
                        "sync writer: cloud summary partition reconciliation failed for {session_id}: {error:#}"
                    );
                    cloud_folded = false;
                }
            }
        }
        let local_landed = self
            .run(
                "DELETE FROM \"summary_chunk\" WHERE \"session_id\" = ? \
                 AND \"id\" NOT IN (SELECT value FROM json_each(?))",
                &[sql_text(session_id), json_array(&keep)],
                &format!("prune summary chunks for {session_id}"),
            )
            .await;
        (local_landed, cloud_folded)
    }

    /// One tick's writes, as one transaction.
    ///
    /// The upserts and the retention prune share a transaction because the
    /// prune deletes rows the same fold is responsible for having written. If
    /// the inserts were rolled back and the delete were not, the session's
    /// history floor would climb with nothing to refill it — the shape of the
    /// `313f95d8` incident. Sharing the transaction makes "never prune behind a
    /// failed write" structural instead of a rule the caller has to remember.
    ///
    /// The transaction reaches the engine as one request and runs as one
    /// worker job, so it holds the namespace only while its statements execute.
    async fn write_timeline_tick(&self, tick: TimelineTick<'_>) -> bool {
        let TimelineTick {
            session_id,
            message_rows,
            message_keep,
            send_outcomes,
            max_message_seq,
            previous,
            complete_fold,
            replay,
            timeline_item_keep,
        } = tick;
        if message_rows.is_empty()
            && send_outcomes.is_empty()
            && max_message_seq <= previous.last_message_seq
            && !complete_fold
            && replay.is_none()
            && timeline_item_keep.is_none()
        {
            return true;
        }

        let mut message_upsert = message_upsert(message_rows);
        message_upsert.cloud_authority = CloudAuthority::StoreOnly;
        let mut transaction = Transaction::default();

        // outcomes first: a send that was held and then delivered in the same
        // tick ends on the delivered row the upsert below writes, not on
        // `queued`. a row that was never seeded (a CLI send with no Zero row)
        // matches nothing and is left alone.
        for (message_id, status) in send_outcomes {
            if !run_in(
                &mut transaction,
                "UPDATE \"message\" SET \"status\" = ? WHERE \"session_id\" = ? AND \"id\" = ?",
                &[sql_text(status), sql_text(session_id), sql_text(message_id)],
                &format!("settle send {message_id} as {status}"),
            ) {
                return false;
            }
        }

        for chunk in upsert_batches(&message_upsert.rows) {
            if !upsert_in(
                &mut transaction,
                Upsert {
                    table: "message",
                    key: "id",
                    insert_only: &[],
                    frozen_by: None,
                    rows: chunk.to_vec(),
                    cloud_authority: CloudAuthority::StoreOnly,
                },
                &format!("insert {} message rows", chunk.len()),
            ) {
                return false;
            }
        }
        if let Some(keep) = timeline_item_keep
            && !run_in(
                &mut transaction,
                "DELETE FROM \"message\" WHERE \"session_id\" = ? AND \"kind\" IN ('share', 'notice') \
                 AND \"id\" NOT IN (SELECT value FROM json_each(?))",
                &[sql_text(session_id), json_array(keep)],
                &format!("reconcile share and notice rows for {session_id}"),
            )
        {
            return false;
        }

        // keep the store bounded, but only when something advanced this tick
        // and the window is actually exceeded, so idle sessions issue no
        // deletes at all.
        if complete_fold {
            if !run_in(
                &mut transaction,
                "DELETE FROM \"message\" WHERE \"session_id\" = ? \
                 AND (\"kind\" <> 'message' OR COALESCE(\"status\", '') NOT IN ('sending', 'queued', 'failed')) \
                 AND \"id\" NOT IN (SELECT value FROM json_each(?))",
                &[sql_text(session_id), json_array(message_keep)],
                &format!("reconcile message rows for {session_id}"),
            ) {
                return false;
            }
        } else if (timeline_item_keep.is_some()
            || message_rows
                .iter()
                .any(|row| matches!(row.kind.as_str(), "share" | "notice"))
            || (max_message_seq > previous.last_message_seq
                && max_message_seq > MESSAGE_MIRROR_WINDOW))
            && !run_in(
                &mut transaction,
                // by count, not by seq distance: a long tool-heavy turn
                // collapses into one stored `activity_group` row, so raw
                // seq-distance would erase the prompt that opened it.
                "DELETE FROM \"message\" WHERE \"id\" IN \
                 (SELECT \"id\" FROM \"message\" WHERE \"session_id\" = ? \
                  ORDER BY \"seq\" DESC, \"ts_ms\" DESC, \"id\" ASC LIMIT -1 OFFSET ?)",
                &[sql_text(session_id), sql_int(MESSAGE_MIRROR_WINDOW as i64)],
                &format!("prune message rows for {session_id}"),
            )
        {
            return false;
        }
        if let Some(replay) = replay
            && !run_in(
                &mut transaction,
                "INSERT OR REPLACE INTO _tm_exited_timeline (session_id, exited_at_ms, fingerprint) \
                 SELECT ?1, ?2, ?3 FROM session WHERE id = ?1 AND state = 'exited' AND exited_at_ms = ?2",
                &[
                    sql_text(session_id),
                    sql_int(replay.exited_at_ms as i64),
                    sql_text(&replay.fingerprint),
                ],
                "record exited timeline replay",
            )
        {
            return false;
        }

        self.commit(transaction).await
    }

    /// Write already-folded timeline entries for a session.
    ///
    /// The shared path for non-local event sources — federation frames — which
    /// carry stable per-session sequence numbers but have no local event file
    /// for [`Self::mirror_session_timeline`] to read.
    pub(crate) async fn write_timeline_entries_for_session(
        &self,
        session_id: &str,
        entries: &[crate::turns::TimelineEntry],
        timeline_items: Option<&[crate::turns::TimelineEntry]>,
    ) -> bool {
        if entries.is_empty() && timeline_items.is_none() {
            return true;
        }
        // serialize through a per-session lock so an older frame cannot
        // overwrite a newer burst count, while unrelated sessions keep flowing.
        let timeline = {
            let mut timelines = self.federated.lock().await;
            Arc::clone(
                timelines
                    .entry(session_id.to_string())
                    .or_insert_with(|| Arc::new(Mutex::new(FederatedTimelineState::default()))),
            )
        };
        let mut state = timeline.lock().await;
        for entry in entries {
            match state
                .entries
                .iter_mut()
                .find(|existing| existing.seq == entry.seq)
            {
                Some(existing) => *existing = entry.clone(),
                None => state.entries.push(entry.clone()),
            }
        }
        state.entries.sort_by_key(|entry| entry.seq);
        trim_federated_timeline(&mut state.entries, FEDERATED_TIMELINE_MAX);
        if !state.loaded && !state.entries.is_empty() {
            let first_seq = state
                .entries
                .iter()
                .map(|entry| entry.seq)
                .min()
                .unwrap_or(1);
            let Some(seed) = self
                .load_federated_boundary_seed(session_id, first_seq)
                .await
            else {
                return false;
            };
            state.initial_seed = seed;
            state.loaded = true;
        }
        let since = entries
            .iter()
            .map(|entry| entry.seq)
            .min()
            .unwrap_or(1)
            .saturating_sub(1);
        let (mut rows, max_message_seq) = if entries.is_empty() {
            (Vec::new(), 0)
        } else {
            message_insert_rows_for_entries_with_boundary(
                session_id,
                &state.entries,
                since,
                state.initial_seed.as_ref(),
            )
        };
        let timeline_item_keep = timeline_items.map(|items| {
            let (item_rows, _) = message_insert_rows_for_entries(session_id, items, 0);
            let keep: Vec<_> = item_rows.iter().map(|row| row.id.clone()).collect();
            rows.extend(item_rows);
            keep
        });
        let message_keep: Vec<String> = rows.iter().map(|row| row.id.clone()).collect();
        self.write_timeline_tick(TimelineTick {
            session_id,
            message_rows: &rows,
            message_keep: &message_keep,
            send_outcomes: &[],
            max_message_seq,
            // federation has no cursor of its own: each frame carries the
            // sequence numbers, so the window prune runs on the folded window.
            previous: MirrorSeq::default(),
            complete_fold: false,
            replay: None,
            timeline_item_keep: timeline_item_keep.as_deref(),
        })
        .await
    }

    /// Where the last chat row and the open activity burst sat before
    /// `before_seq`, so a resumed federated stream keeps updating the same
    /// burst row instead of minting a second one beside it.
    ///
    /// `None` inside the `Some` means the store has no earlier rows;
    /// `None` outside means the read failed and the caller must not guess.
    async fn load_federated_boundary_seed(
        &self,
        session_id: &str,
        before_seq: u64,
    ) -> Option<Option<FederatedBoundarySeed>> {
        let before_seq = before_seq as i64;
        let params = [
            sql_text(session_id),
            sql_int(before_seq),
            sql_text(session_id),
            sql_int(before_seq),
            sql_text(session_id),
            sql_int(before_seq),
        ];
        let rows = self
            .read(
                "SELECT \
                   (SELECT MAX(CASE WHEN \"id\" LIKE '%:fleet:%' \
                       THEN CAST(substr(\"id\", instr(\"id\", ':fleet:') + 7) AS INTEGER) \
                       ELSE \"seq\" END) FROM \"message\" WHERE \"session_id\" = ? \
                     AND (\"kind\" IN ('message', 'question') OR \"id\" LIKE '%:fleet:%') \
                     AND \"seq\" < ?) AS boundary_seq, \
                   (SELECT \"id\" FROM \"message\" WHERE \"session_id\" = ? \
                     AND \"kind\" = 'activity_group' AND \"id\" NOT LIKE '%:fleet:%' \
                     AND \"seq\" < ? \
                     ORDER BY \"seq\" DESC, \"id\" ASC LIMIT 1) AS group_id, \
                   (SELECT \"seq\" FROM \"message\" WHERE \"session_id\" = ? \
                     AND \"kind\" = 'activity_group' AND \"id\" NOT LIKE '%:fleet:%' \
                     AND \"seq\" < ? \
                     ORDER BY \"seq\" DESC, \"id\" ASC LIMIT 1) AS group_seq",
                &params,
                &format!("load federated chat boundary for {session_id}"),
            )
            .await?;
        let row = rows.first()?;
        let boundary_seq = row["boundary_seq"].as_u64().unwrap_or_default();
        let group_seq = row["group_seq"].as_u64().unwrap_or_default();
        if boundary_seq == 0 && group_seq == 0 {
            return Some(None);
        }
        Some(Some(FederatedBoundarySeed {
            boundary_seq,
            // only a burst that opened AFTER the last chat row is still the
            // open one; an older id would resurrect a closed group.
            group_id: (group_seq > boundary_seq)
                .then(|| row["group_id"].as_str().map(str::to_string))
                .flatten(),
        }))
    }

    /// Latest session id per parked agent, from the published agent
    /// catalogs: these rows stay readable past the exited window instead of
    /// pruning, so a parked agent's card and chat survive indefinitely.
    /// Errors fail the prune pass instead of pruning without the keep set.
    pub(crate) async fn parked_keep_sessions(&self) -> anyhow::Result<Vec<String>> {
        let catalogs = self
            .engine
            .sql(
                NAMESPACE,
                "SELECT \"agent_catalog\" FROM \"machine_config_catalog\"",
                &[],
            )
            .await?;
        let mut parked = std::collections::HashSet::new();
        for row in catalogs {
            let catalog = match row.get("agent_catalog") {
                Some(value) if value.is_object() => value.clone(),
                Some(value) => value
                    .as_str()
                    .and_then(|text| serde_json::from_str(text).ok())
                    .unwrap_or(serde_json::Value::Null),
                None => continue,
            };
            let agents = catalog
                .get("agents")
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default();
            for agent in agents {
                let is_parked = agent
                    .get("presentation")
                    .and_then(|presentation| presentation.get("parked"))
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                if is_parked && let Some(id) = agent.get("id").and_then(serde_json::Value::as_str) {
                    parked.insert(id.to_string());
                }
            }
        }
        if parked.is_empty() {
            return Ok(Vec::new());
        }
        let agents = parked.into_iter().collect::<Vec<_>>();
        let rows = self
            .engine
            .sql(
                NAMESPACE,
                "SELECT id, max(last_state_change_ms) FROM session
             WHERE agent IN (SELECT value FROM json_each(?)) GROUP BY agent",
                &[json_array(&agents)],
            )
            .await?;
        Ok(rows
            .iter()
            .filter_map(|row| row["id"].as_str().map(str::to_owned))
            .collect())
    }

    async fn prune_session_batch(
        &self,
        machine_id: &str,
        cutoff: u64,
        keep: &[String],
    ) -> anyhow::Result<usize> {
        // every statement re-selects the same ordered page inside the one
        // transaction, and the session rows go last, so each step sees it.
        let page = "SELECT id FROM session WHERE state = 'exited' AND exited_at_ms < ?1 \
            AND id NOT IN (SELECT value FROM json_each(?2)) ORDER BY id LIMIT 128";
        let params = [
            sql_int(cutoff as i64),
            json_array(keep),
            sql_text(machine_id),
        ];
        let mut batch = super::SyncBatch::default();
        batch.push(
            &format!("DELETE FROM _tm_archived_worker WHERE id IN ({page})"),
            &params[..2],
        )?;
        batch.push(
            &format!(
                "INSERT INTO _tm_archived_worker (id, parent_id, started_at_ms) \
                SELECT id, parent_id, started_at_ms FROM session \
                WHERE id IN ({page}) AND kind = 'worker' \
                AND parent_id IS NOT NULL AND (machine_id = ?3 OR machine_id IS NULL)"
            ),
            &params,
        )?;
        for (table, key) in [
            ("message", "session_id"),
            ("summary_chunk", "session_id"),
            ("session_roster", "id"),
        ] {
            batch.push(
                &format!("DELETE FROM {table} WHERE {key} IN ({page})"),
                &params[..2],
            )?;
        }
        batch.push(
            &format!("INSERT OR IGNORE INTO _tm_session_retention SELECT 1 WHERE EXISTS ({page})"),
            &params[..2],
        )?;
        batch.push(
            &format!("DELETE FROM session WHERE id IN ({page}) RETURNING id"),
            &params[..2],
        )?;
        let results = self.engine.commit(NAMESPACE, batch).await?;
        Ok(results.last().map_or(0, Vec::len))
    }

    pub(crate) async fn exited_history_prune_loop(&self, machine_id: &str) {
        match self
            .engine
            .sql(
                NAMESPACE,
                "SELECT finished_ms FROM _tm_session_retention_prune WHERE id = 1",
                &[],
            )
            .await
        {
            Ok(rows) => {
                let now = crate::events::now_ms();
                if let Some(finished) = rows
                    .first()
                    .and_then(|row| row["finished_ms"].as_u64())
                    .filter(|finished| *finished <= now)
                {
                    let remaining = EXITED_HISTORY_PRUNE_INTERVAL
                        .saturating_sub(Duration::from_millis(now - finished));
                    tokio::time::sleep(remaining).await;
                }
            }
            Err(error) => tracing::warn!("read exited history prune time: {error:#}"),
        }
        loop {
            if self
                .prune_exited_session_history(machine_id, crate::events::now_ms())
                .await
            {
                self.run(
                    "INSERT INTO _tm_session_retention_prune (id, finished_ms) VALUES (1, ?)
                     ON CONFLICT(id) DO UPDATE SET finished_ms = excluded.finished_ms",
                    &[sql_int(crate::events::now_ms() as i64)],
                    "record exited history prune time",
                )
                .await;
            }
            tokio::time::sleep(EXITED_HISTORY_PRUNE_INTERVAL).await;
        }
    }

    pub async fn prune_exited_session_history(&self, machine_id: &str, now_ms: u64) -> bool {
        let cutoff = now_ms.saturating_sub(EXITED_HISTORY_RETENTION_MS) as i64;
        let session_cutoff = now_ms.saturating_sub(EXITED_SESSION_ROW_RETENTION_MS);
        let keep = match self.parked_keep_sessions().await {
            Ok(keep) => keep,
            Err(error) => {
                tracing::error!(
                    "sync writer: parked keep lookup failed, skipping exited-history prune: {error:#}"
                );
                return false;
            }
        };
        let keep_set: std::collections::HashSet<String> = keep.iter().cloned().collect();
        if let Err(error) = self
            .cloud_prune_exited_history(cutoff as u64, session_cutoff, &keep_set)
            .await
        {
            tracing::error!("sync writer: cloud exited-history prune failed: {error:#}");
        }
        loop {
            match self
                .prune_session_batch(machine_id, session_cutoff, &keep)
                .await
            {
                Ok(0) => break,
                Ok(_) => tokio::task::yield_now().await,
                Err(error) => {
                    tracing::error!("sync writer: session retention failed: {error:#}");
                    return false;
                }
            }
        }
        let long_exited = "SELECT \"id\" FROM \"session\" WHERE \"state\" = 'exited' \
             AND \"exited_at_ms\" IS NOT NULL AND \"exited_at_ms\" < ?";
        if !self
            .run(
                "DELETE FROM _tm_exited_timeline WHERE exited_at_ms < ?",
                &[sql_int(cutoff)],
                "prune exited timeline receipts",
            )
            .await
        {
            return false;
        }
        let mut ok = true;
        for child in ["message", "summary_chunk"] {
            let statement = format!(
                "DELETE FROM {} WHERE \"session_id\" IN ({long_exited}) \
                 AND \"session_id\" NOT IN (SELECT value FROM json_each(?))",
                quoted(child)
            );
            ok &= self
                .run(
                    &statement,
                    &[sql_int(cutoff), json_array(&keep)],
                    &format!("prune exited {child} history"),
                )
                .await;
        }
        // check the cap with the session index. only overflowing histories need
        // the first excess row, whose sequence and id bound the delete range.
        ok &= self
            .run(
                "WITH overflow AS MATERIALIZED (\
                    SELECT (SELECT m.\"rowid\" FROM \"message\" AS m WHERE m.\"session_id\" = s.\"id\" \
                            ORDER BY m.\"seq\" DESC, m.\"ts_ms\" DESC, m.\"id\" ASC LIMIT 1 OFFSET ?2) AS boundary \
                    FROM \"session\" AS s WHERE s.\"state\" = 'exited' \
                    AND s.\"id\" NOT IN (SELECT value FROM json_each(?1)) \
                    AND EXISTS (SELECT 1 FROM \"message\" WHERE \"session_id\" = s.\"id\" LIMIT 1 OFFSET ?2)\
                 ) \
                 DELETE FROM \"message\" WHERE \"id\" IN (\
                    SELECT m.\"id\" FROM overflow \
                    CROSS JOIN \"message\" AS b ON b.\"rowid\" = overflow.boundary \
                    CROSS JOIN \"message\" AS m ON m.\"session_id\" = b.\"session_id\" AND m.\"seq\" <= b.\"seq\" \
                    WHERE m.\"seq\" < b.\"seq\" OR m.\"ts_ms\" < b.\"ts_ms\" \
                       OR (m.\"ts_ms\" = b.\"ts_ms\" AND m.\"id\" >= b.\"id\")\
                 )",
                &[json_array(&keep), sql_int(MESSAGE_MIRROR_WINDOW as i64)],
                "trim exited message rows to the window",
            )
            .await;
        ok
    }

    // ── projects, worktrees, machines ───────────────────────────────────────

    pub async fn write_project_upsert(&self, project: ProjectUpsert<'_>) -> bool {
        self.upsert(
            Upsert {
                table: "project",
                key: "project_id",
                cloud_authority: CloudAuthority::SourceOwned,
                // an inventory refresh updates metadata without reassigning the
                // canonical row's durable colour.
                insert_only: &["color_slot"],
                frozen_by: None,
                rows: vec![vec![
                    ("project_id", text(project.project_id)),
                    ("color_slot", int(project.color_slot as i64)),
                    ("machine_id", text(project.machine_id)),
                    ("name", text(project.name)),
                    ("cwd", text(project.cwd)),
                    ("git_root", opt_text(project.git_root)),
                    ("root_commit", opt_text(project.root_commit)),
                    ("branch", opt_text(project.branch)),
                    ("head", opt_text(project.head)),
                    ("scope", text(project.scope)),
                ]],
            },
            &format!("upsert project {}", project.project_id),
        )
        .await
    }

    /// Reconcile the `project` table to the current combined set (this daemon's
    /// projects plus its peers'). Stale ids accumulate whenever a project's
    /// derived id changes — a machine re-init, a dead test machine, a
    /// derivation change across versions — because the upsert never deletes.
    pub async fn write_projects_prune(&self, keep: &[String], preserved: &[String]) -> bool {
        let PrunePlan::PruneTo(keep) = prune_plan(keep) else {
            return false;
        };
        let overview_changed = self
            .prune_to_preserving(
                "project_git_overview",
                "project_id",
                keep,
                preserved,
                "prune project git overviews",
            )
            .await;
        let project_changed = self
            .prune_to_preserving("project", "project_id", keep, preserved, "prune projects")
            .await;
        overview_changed || project_changed
    }

    pub(crate) async fn peer_git_overview_checks(
        &self,
        machine_id: &str,
        checked_after_ms: u64,
    ) -> HashMap<String, u64> {
        let rows = self
            .engine
            .sql(
                NAMESPACE,
                "SELECT repo_id, MAX(checked_at_ms) AS checked_at_ms FROM project_git_overview
                 WHERE machine_id <> ? AND checked_at_ms > ? GROUP BY repo_id",
                &[sql_text(machine_id), sql_int(checked_after_ms as i64)],
            )
            .await
            .unwrap_or_default();
        rows.into_iter()
            .filter_map(|row| {
                Some((
                    row.get("repo_id")?.as_str()?.to_owned(),
                    row.get("checked_at_ms")?.as_u64()?,
                ))
            })
            .collect()
    }

    pub async fn write_project_git_overview(
        &self,
        project_id: &str,
        machine_id: &str,
        repo_id: &str,
        overview: &crate::worktrees::WorktreeGitOverview,
    ) -> bool {
        self.store_project_git_overview(
            project_id,
            machine_id,
            repo_id,
            overview,
            CloudAuthority::SourceOwned,
        )
        .await
    }

    pub(crate) async fn reuse_project_git_overview(
        &self,
        project_id: &str,
        machine_id: &str,
        repo_id: &str,
        overview: &crate::worktrees::WorktreeGitOverview,
    ) -> bool {
        self.store_project_git_overview(
            project_id,
            machine_id,
            repo_id,
            overview,
            CloudAuthority::StoreOnly,
        )
        .await
    }

    async fn store_project_git_overview(
        &self,
        project_id: &str,
        machine_id: &str,
        repo_id: &str,
        overview: &crate::worktrees::WorktreeGitOverview,
        cloud_authority: CloudAuthority,
    ) -> bool {
        let checked_at_ms = overview
            .remote
            .as_ref()
            .map(|r| r.checked_at_ms)
            .unwrap_or_else(crate::session::now_ms);
        self.upsert(
            Upsert {
                table: "project_git_overview",
                key: "project_id",
                insert_only: &[],
                frozen_by: None,
                cloud_authority,
                rows: vec![vec![
                    ("project_id", text(project_id)),
                    ("machine_id", text(machine_id)),
                    ("repo_id", text(repo_id)),
                    ("branch", text(&overview.branch)),
                    ("head", text(&overview.head)),
                    ("checked_at_ms", int(checked_at_ms as i64)),
                    ("commits", json(&overview.commits)),
                    ("pace", json(&overview.pace)),
                ]],
            },
            "upsert project git overview",
        )
        .await
    }

    /// Upsert a derived worktree row. Identity only: dirty state and git status
    /// stay an on-demand fetch.
    pub async fn write_worktree_upsert(&self, worktree: &crate::worktrees::WorktreeRecord) -> bool {
        use crate::worktrees::{WorktreeKind, WorktreeState};
        let kind = match worktree.kind {
            WorktreeKind::Primary => "primary",
            WorktreeKind::Task => "task",
            WorktreeKind::Plain => "plain",
        };
        let state = match worktree.state {
            WorktreeState::Active => "active",
            WorktreeState::Paused => "paused",
        };
        self.upsert(
            Upsert {
                table: "worktree",
                key: "worktree_id",
                cloud_authority: CloudAuthority::SourceOwned,
                insert_only: &["created_at_ms"],
                frozen_by: None,
                rows: vec![vec![
                    ("worktree_id", text(&worktree.worktree_id)),
                    ("project_id", text(&worktree.project_id)),
                    ("machine_id", opt_text(worktree.machine_id.as_deref())),
                    ("kind", text(kind)),
                    ("state", text(state)),
                    ("path", text(&worktree.path)),
                    ("git_root", opt_text(worktree.git_root.as_deref())),
                    ("branch", opt_text(worktree.branch.as_deref())),
                    ("target_branch", opt_text(worktree.target_branch.as_deref())),
                    ("head", opt_text(worktree.head.as_deref())),
                    ("hidden", flag(worktree.hidden)),
                    ("worktree_deleted", flag(worktree.worktree_deleted)),
                    ("created_at_ms", int(worktree.created_at_ms as i64)),
                    (
                        // Bucketed like every other presence timestamp. Left raw
                        // it moved on 522 of 525 consecutive republishes of the
                        // same worktree measured from this machine's outbox, so
                        // it alone rewrote the row on essentially every tick.
                        //
                        // This keeps the machine presence tick rather than the
                        // much coarser local_server one, because unlike a dev
                        // server's this column IS compared across rows: mobile
                        // Projects sorts on it directly (ProjectsScreen.native
                        // .tsx) and workspaceModel falls back to it for tree
                        // recency. Half a minute cannot reorder trees a user can
                        // tell apart; five minutes could.
                        "last_active_ms",
                        int(coarse_roster_activity_ms(worktree.last_active_ms.unwrap_or(0)) as i64),
                    ),
                    ("managed", flag(worktree.managed)),
                    ("locked_by", opt_text(worktree.locked_by.as_deref())),
                    (
                        "last_owner_session_id",
                        opt_text(worktree.last_owner_session_id.as_deref()),
                    ),
                    (
                        "remove_after_ms",
                        opt_int(worktree.remove_after_ms.map(|value| value as i64)),
                    ),
                ]],
            },
            &format!("upsert worktree {}", worktree.worktree_id),
        )
        .await
    }

    /// Reconcile the `worktree` table. Every local project has at least its
    /// primary worktree, so an empty derivation means the blocking walk failed
    /// this tick rather than that the machine has no trees.
    pub async fn write_worktrees_prune(&self, keep: &[String], preserved: &[String]) -> bool {
        let PrunePlan::PruneTo(keep) = prune_plan(keep) else {
            return false;
        };
        self.prune_to_preserving(
            "worktree",
            "worktree_id",
            keep,
            preserved,
            "prune worktrees",
        )
        .await
    }

    /// context status stays on the daemon API until the enrolled codec and edge
    /// schema rotate together. adding it to this cloud row alone changes the
    /// codec manifest and wedges every existing writer before it can sync.
    pub async fn write_machine_upsert(&self, machine: MachineUpsert<'_>) -> bool {
        let retention = machine.retention;
        let machine_changed = self
            .upsert(
                Upsert {
                    table: "machine",
                    key: "machine_id",
                    insert_only: &[],
                    frozen_by: None,
                    cloud_authority: CloudAuthority::SourceOwned,
                    rows: vec![vec![
                        ("machine_id", text(machine.machine_id)),
                        ("label", text(machine.label)),
                        ("online", flag(machine.online)),
                        (
                            "last_seen_ms",
                            int(coarse_presence_ms(machine.last_seen_ms) as i64),
                        ),
                        ("role", text(machine.role)),
                        (
                            // Load moves continuously, and quantizing it in raw
                            // units does not stop it: half a load unit is far finer
                            // than the normalized value any reader resolves, so the
                            // row still rewrote nearly every tick and `machine`
                            // stayed among the largest consumers of the cloud write
                            // budget. Quantize in normalized space instead — see
                            // [`NORMALIZED_LOAD_TICK`].
                            //
                            // The result is rounded to three decimals so the same
                            // bucket always serializes to the same bytes; the hash
                            // that suppresses a republish compares the encoded op.
                            "load_1m",
                            match machine.load.as_ref() {
                                Some(load) => {
                                    let step = load.cores.max(1) as f64 * NORMALIZED_LOAD_TICK;
                                    let quantized = (load.load_1m / step).round() * step;
                                    Value::from((quantized * 1000.0).round() / 1000.0)
                                }
                                None => Value::Null,
                            },
                        ),
                        (
                            "cores",
                            opt_int(machine.load.as_ref().map(|load| load.cores as i64)),
                        ),
                        (
                            "battery_percent",
                            opt_int(
                                machine
                                    .load
                                    .as_ref()
                                    .and_then(|load| load.battery_percent)
                                    .map(i64::from),
                            ),
                        ),
                        (
                            "memory_pressure",
                            opt_text(
                                machine
                                    .load
                                    .as_ref()
                                    .and_then(|load| load.memory_pressure)
                                    .map(|pressure| match pressure {
                                        crate::machine::MemoryPressureLevel::Normal => "normal",
                                        crate::machine::MemoryPressureLevel::Warning => "warning",
                                        crate::machine::MemoryPressureLevel::Critical => "critical",
                                    }),
                            ),
                        ),
                        (
                            "cpu_idle_percent",
                            machine
                                .load
                                .as_ref()
                                .and_then(|load| load.cpu_idle_percent)
                                .map_or(Value::Null, |value| {
                                    Value::from((value / 5.0).round() * 5.0)
                                }),
                        ),
                        (
                            "gpu_busy_percent",
                            machine
                                .load
                                .as_ref()
                                .and_then(|load| load.gpu_busy_percent)
                                .map_or(Value::Null, |value| {
                                    Value::from((value / 5.0).round() * 5.0)
                                }),
                        ),
                        (
                            "memory_available_bytes",
                            opt_int(
                                machine
                                    .load
                                    .as_ref()
                                    .and_then(|load| load.memory_available_bytes)
                                    .map(|bytes| {
                                        ((bytes / (256 * 1024 * 1024)) * (256 * 1024 * 1024)) as i64
                                    }),
                            ),
                        ),
                        (
                            "disk_free_bytes",
                            opt_int(
                                machine
                                    .load
                                    .as_ref()
                                    .and_then(|load| load.disk_free_bytes)
                                    .map(|bytes| {
                                        // whole GiB avoids publishing every small filesystem write.
                                        ((bytes / (1024 * 1024 * 1024)) * (1024 * 1024 * 1024))
                                            as i64
                                    }),
                            ),
                        ),
                        (
                            "home_disk_free_bytes",
                            opt_int(
                                machine
                                    .load
                                    .as_ref()
                                    .and_then(|load| load.home_disk_free_bytes)
                                    .map(|bytes| {
                                        // whole GiB avoids publishing every small filesystem write.
                                        ((bytes / (1024 * 1024 * 1024)) * (1024 * 1024 * 1024))
                                            as i64
                                    }),
                            ),
                        ),
                        (
                            "windows",
                            opt_json(machine.load.as_ref().and_then(|load| load.windows.as_ref())),
                        ),
                        (
                            "live_sessions",
                            opt_int(
                                machine
                                    .load
                                    .as_ref()
                                    .and_then(|load| load.live_sessions)
                                    .map(i64::from),
                            ),
                        ),
                        (
                            "sampled_at_ms",
                            opt_int(
                                machine
                                    .load
                                    .as_ref()
                                    .and_then(|load| load.sampled_at_ms)
                                    .map(|time| coarse_presence_ms(time) as i64),
                            ),
                        ),
                        (
                            "retention_armed",
                            match retention {
                                Some(report) => flag(report.armed),
                                None => Value::Null,
                            },
                        ),
                        (
                            "retention_over_budget_bytes",
                            opt_int(retention.map(|report| report.over_budget_bytes as i64)),
                        ),
                        (
                            "retention_planned_reclaim_bytes",
                            opt_int(retention.map(|report| report.planned_reclaim_bytes as i64)),
                        ),
                        (
                            "retention_planned_victim_count",
                            opt_int(retention.map(|report| report.planned_victim_count as i64)),
                        ),
                        (
                            "retention_last_error",
                            opt_text(retention.and_then(|report| report.last_error.as_deref())),
                        ),
                        (
                            "coordinator_enabled",
                            match machine.legacy_inbox {
                                Some(inbox) => flag(inbox.enabled),
                                None => Value::Null,
                            },
                        ),
                        (
                            "coordinator_session_id",
                            opt_text(machine.legacy_inbox.and_then(|value| value.session_id)),
                        ),
                        (
                            "coordinator_agent_id",
                            opt_text(machine.legacy_inbox.and_then(|value| value.agent_id)),
                        ),
                        ("speech_config", opt_json(machine.speech_config)),
                        ("messenger_overview", opt_json(machine.messenger_overview)),
                        ("task_counts", opt_json(machine.task_counts.as_ref())),
                        (
                            "launch_admission",
                            opt_json(machine.launch_admission.as_ref()),
                        ),
                    ]],
                },
                &format!("upsert machine {}", machine.machine_id),
            )
            .await;
        let storage_changed = self
            .upsert(
                Upsert {
                    table: "machine_storage",
                    key: "machine_id",
                    insert_only: &[],
                    frozen_by: None,
                    cloud_authority: CloudAuthority::SourceOwned,
                    rows: vec![vec![
                        ("machine_id", text(machine.machine_id)),
                        (
                            "volumes",
                            opt_json(
                                machine
                                    .load
                                    .as_ref()
                                    .and_then(|load| {
                                        load.storage_volumes.as_ref().map(|volumes| {
                                            volumes
                                                .iter()
                                                .map(|volume| tm_machine::storage::StorageVolume {
                                                    mount_path: volume.mount_path.clone(),
                                                    filesystem_id: volume.filesystem_id.clone(),
                                                    total_bytes: volume.total_bytes
                                                        / (1024 * 1024 * 1024)
                                                        * (1024 * 1024 * 1024),
                                                    free_bytes: volume.free_bytes
                                                        / (1024 * 1024 * 1024)
                                                        * (1024 * 1024 * 1024),
                                                })
                                                .collect::<Vec<_>>()
                                        })
                                    })
                                    .as_ref(),
                            ),
                        ),
                    ]],
                },
                &format!("upsert machine storage {}", machine.machine_id),
            )
            .await;
        machine_changed || storage_changed
    }

    pub async fn write_machine_dashboard(
        &self,
        machine_id: &str,
        updated_at_ms: u64,
        metrics: &[DashboardMetric],
    ) -> bool {
        self.upsert(
            Upsert {
                table: "machine_dashboard",
                key: "machine_id",
                insert_only: &[],
                frozen_by: None,
                cloud_authority: CloudAuthority::SourceOwned,
                rows: vec![vec![
                    ("machine_id", text(machine_id)),
                    ("updated_at_ms", int(updated_at_ms as i64)),
                    ("metrics", json(&metrics)),
                ]],
            },
            "upsert machine dashboard",
        )
        .await
    }

    pub(crate) async fn read_machine_resources(&self) -> FleetResourceHistory {
        let rows = self
            .engine
            .sql(
                NAMESPACE,
                "SELECT machine_id, points FROM machine_resource_history",
                &[],
            )
            .await
            .unwrap_or_default();
        let mut history = FleetResourceHistory::default();
        for row in rows {
            if let Some(id) = row["machine_id"].as_str()
                && let Some(points) = row["points"].as_str()
                && let Ok(samples) = serde_json::from_str(points)
            {
                history.restore(id.to_owned(), samples);
            }
        }
        history
    }

    pub(super) async fn write_machine_resources(
        &self,
        machine_id: &str,
        samples: &VecDeque<ResourceSample>,
        publish: bool,
    ) -> bool {
        self.upsert_with_cloud_status(
            Upsert {
                table: "machine_resource_history",
                key: "machine_id",
                insert_only: &[],
                frozen_by: None,
                cloud_authority: if publish {
                    CloudAuthority::SourceOwned
                } else {
                    CloudAuthority::StoreOnly
                },
                rows: vec![vec![
                    ("machine_id", text(machine_id)),
                    ("points", json(&samples)),
                ]],
            },
            "upsert machine resource history",
        )
        .await
        .1
    }

    /// The provider accounts and installed harness versions for this machine.
    pub async fn write_machine_accounts(
        &self,
        machine_id: &str,
        providers: &serde_json::Value,
        harness_versions: &Option<crate::scripts::HarnessVersions>,
    ) -> bool {
        self.upsert(
            Upsert {
                table: "machine_account",
                key: "machine_id",
                insert_only: &[],
                frozen_by: None,
                cloud_authority: CloudAuthority::SourceOwned,
                rows: vec![vec![
                    ("machine_id", text(machine_id)),
                    ("providers", json(providers)),
                    ("harness_versions", json(harness_versions)),
                ]],
            },
            "upsert machine accounts",
        )
        .await
    }

    pub(crate) async fn write_machine_task_slots(
        &self,
        machine_id: &str,
        lanes: &std::collections::BTreeMap<String, crate::task_slots::LivePreview>,
    ) -> bool {
        self.upsert(
            Upsert {
                table: "machine_task_slots",
                key: "machine_id",
                insert_only: &[],
                frozen_by: None,
                cloud_authority: CloudAuthority::SourceOwned,
                rows: vec![vec![
                    ("machine_id", text(machine_id)),
                    ("lanes", json(lanes)),
                ]],
            },
            "upsert machine task slots",
        )
        .await
    }

    pub(crate) async fn write_session_waits(
        &self,
        machine_id: &str,
        waits: &[crate::commands::wait::ActiveWait],
    ) -> bool {
        let ids: Vec<_> = waits
            .iter()
            .map(|wait| format!("{machine_id}:{}", wait.id))
            .collect();
        let rows: Vec<_> = waits
            .iter()
            .zip(&ids)
            .map(|(wait, id)| {
                vec![
                    ("id", text(id)),
                    ("machine_id", text(machine_id)),
                    ("session_id", text(&wait.session_id)),
                    ("label", text(&wait.label)),
                    ("started_at_ms", int(wait.started_at_ms as i64)),
                ]
            })
            .collect();
        let mut projected = true;
        for batch in upsert_batches(&rows) {
            let (local, cloud) = self
                .upsert_with_cloud_status(
                    Upsert {
                        table: "session_wait",
                        key: "id",
                        insert_only: &[],
                        frozen_by: None,
                        cloud_authority: CloudAuthority::SourceOwned,
                        rows: batch.to_vec(),
                    },
                    "upsert active session waits",
                )
                .await;
            projected &= local && (cloud || !self.cloud_lane_configured());
        }
        let pruned = self
            .prune_to(
                "session_wait",
                "id",
                &ids,
                &ids,
                "prune settled session waits",
            )
            .await;
        projected && pruned
    }

    /// Reconcile the `machine` table to what the daemon currently knows (self
    /// plus known peers, flap-down ones kept as offline rows). Without it,
    /// every ephemeral process that ever wrote here leaves a dead "online"
    /// machine row forever, and one per stale
    /// machine id multiplies every project in the trees picker.
    pub async fn write_machines_prune(&self, keep: &[String]) -> bool {
        let PrunePlan::PruneTo(keep) = prune_plan(keep) else {
            return false;
        };
        let storage_changed = self
            .prune_to(
                "machine_storage",
                "machine_id",
                keep,
                keep,
                "prune machine storage",
            )
            .await;
        let resources_changed = self
            .prune_to(
                "machine_resource_history",
                "machine_id",
                keep,
                keep,
                "prune machine resource history",
            )
            .await;
        let dashboard_changed = self
            .prune_to(
                "machine_dashboard",
                "machine_id",
                keep,
                keep,
                "prune machine dashboard",
            )
            .await;
        let accounts_changed = self
            .prune_to(
                "machine_account",
                "machine_id",
                keep,
                keep,
                "prune machine accounts",
            )
            .await;
        let slots_changed = self
            .prune_to(
                "machine_task_slots",
                "machine_id",
                keep,
                keep,
                "prune machine task slots",
            )
            .await;
        self.prune_to("machine", "machine_id", keep, keep, "prune machines")
            .await
            || storage_changed
            || resources_changed
            || dashboard_changed
            || accounts_changed
            || slots_changed
    }

    /// Upsert a machine's canonical agent availability. Metadata only: no
    /// prompts, paths, environment values, or credentials cross the boundary.
    pub async fn write_machine_agent_upsert(&self, agent: MachineAgentUpsert<'_>) -> bool {
        self.upsert(
            Upsert {
                table: "machine_agent",
                key: "machine_agent_id",
                insert_only: &[],
                frozen_by: None,
                cloud_authority: CloudAuthority::SourceOwned,
                rows: vec![vec![
                    ("machine_agent_id", text(agent.machine_agent_id)),
                    ("machine_id", text(agent.machine_id)),
                    ("project_id", opt_text(agent.project_id)),
                    ("agent_key", text(agent.agent_key)),
                    ("label", text(agent.label)),
                    ("adapter", text(agent.adapter)),
                    ("runners", json(&agent.runners)),
                    ("available", flag(agent.available)),
                    ("config_revision", text(agent.config_revision)),
                ]],
            },
            &format!("upsert machine_agent {}", agent.machine_agent_id),
        )
        .await
    }

    /// Replace agent availability with a successfully loaded fleet catalog.
    /// A valid empty catalog is authoritative and therefore clears stale rows;
    /// callers must skip this method entirely when any catalog failed to load.
    pub async fn write_machine_agents_replace(
        &self,
        keep: &[String],
        preserved: &[String],
    ) -> bool {
        self.prune_to_preserving(
            "machine_agent",
            "machine_agent_id",
            keep,
            preserved,
            "prune machine_agents",
        )
        .await
    }

    /// Upsert the complete, public create-session catalog for one machine and
    /// project. The catalog contains presentation and launch metadata only;
    /// secret environment values and prompt bodies never enter this shape.
    pub async fn write_machine_config_catalog_upsert(
        &self,
        target: MachineConfigCatalogUpsert<'_>,
    ) -> bool {
        let mut row = vec![
            (
                "machine_config_catalog_id",
                text(target.machine_config_catalog_id),
            ),
            ("machine_id", text(target.machine_id)),
            ("project_id", opt_text(target.project_id)),
            ("agent_catalog", json(target.agent_catalog)),
            ("workflow_catalog", json(target.workflow_catalog)),
        ];
        if let Some(configuration) = target.fleet_configuration {
            row.push(("fleet_configuration", json(configuration)));
        }
        self.upsert(
            Upsert {
                table: "machine_config_catalog",
                key: "machine_config_catalog_id",
                insert_only: &[],
                frozen_by: None,
                cloud_authority: CloudAuthority::SourceOwned,
                rows: vec![row],
            },
            &format!(
                "upsert machine_config_catalog {}",
                target.machine_config_catalog_id
            ),
        )
        .await
    }

    pub async fn write_machine_config_catalogs_replace(
        &self,
        keep: &[String],
        preserved: &[String],
    ) -> bool {
        self.prune_to_preserving(
            "machine_config_catalog",
            "machine_config_catalog_id",
            keep,
            preserved,
            "prune machine_config_catalogs",
        )
        .await
    }

    // ── sites, shares, dev servers, tasks ───────────────────────────────────

    pub async fn write_site_upsert(&self, site: SiteUpsert<'_>) -> bool {
        self.upsert(
            Upsert {
                table: "site",
                key: "site_id",
                insert_only: &["created_at_ms"],
                frozen_by: None,
                cloud_authority: CloudAuthority::SourceOwned,
                rows: vec![vec![
                    ("site_id", text(site.site_id)),
                    ("session_id", opt_text(site.session_id)),
                    ("machine_id", opt_text(site.machine_id)),
                    ("name", text(site.name)),
                    ("url", text(site.url)),
                    ("origin", text(site.origin)),
                    ("status", text(site.status)),
                    ("created_at_ms", int(site.created_at_ms as i64)),
                ]],
            },
            &format!("upsert site {}", site.site_id),
        )
        .await
    }

    /// Reconcile the originating machine's site rows only, so a coordinator's
    /// mirrors of other machines' sites survive its own scan.
    pub async fn write_sites_prune_owned(&self, source_id: &str, keep: &[String]) -> bool {
        if let Err(error) = self.cloud_reconcile_table("site", keep).await {
            tracing::error!("sync writer: cloud site prune failed: {error:#}");
        }
        self.run(
            "DELETE FROM \"site\" WHERE \"machine_id\" = ? \
             AND \"site_id\" NOT IN (SELECT value FROM json_each(?))",
            &[sql_text(source_id), json_array(keep)],
            "prune owned sites",
        )
        .await
    }

    /// Upsert explicit share metadata. File and folder bodies stay on-demand
    /// via `/api/share/item/{id}/…`; this store carries only the list index.
    ///
    /// Each pair carries the row's durable owner when it is known. The local
    /// store retains peer ownership for routing, while the cloud projection
    /// emits the row only when this writer is that owner — a pair with no
    /// owner is published nowhere, which is what `project_cloud_rows` already
    /// does with a null `machine_id`.
    ///
    /// Batched deliberately. This machine holds 1540 shares, and one statement
    /// per row meant a single new share paid for every share already on the
    /// machine: 1548 dispatches serialized behind every other writer on the
    /// namespace worker, measured at 22.6s and 29.8s before the new row
    /// reached the daemon's own replica.
    pub async fn write_share_items_upsert(
        &self,
        items: &[(crate::share::ShareItem, Option<String>)],
    ) -> bool {
        let mut landed = true;
        for chunk in items.chunks(SHARE_UPSERT_CHUNK_ROWS) {
            let rows = chunk
                .iter()
                .map(|(item, machine_id)| {
                    let kind = match item.kind {
                        crate::share::ShareKind::Url => "url",
                        crate::share::ShareKind::File => "file",
                        crate::share::ShareKind::Folder => "folder",
                        crate::share::ShareKind::Session => "session",
                    };
                    vec![
                        ("share_id", text(&item.share_id)),
                        ("machine_id", opt_text(machine_id.as_deref())),
                        ("kind", text(kind)),
                        ("title", text(&item.title)),
                        ("subtitle", opt_text(item.subtitle.as_deref())),
                        ("path", opt_text(item.path.as_deref())),
                        ("url", opt_text(item.url.as_deref())),
                        ("mime_type", opt_text(item.mime_type.as_deref())),
                        ("image_dimensions", opt_json(item.image_dimensions.as_ref())),
                        ("project_id", opt_text(item.project_id.as_deref())),
                        ("session_id", opt_text(item.session_id.as_deref())),
                        ("auto_open", flag(item.auto_open)),
                        ("created_at_ms", int(item.created_at_ms as i64)),
                    ]
                })
                .collect::<Vec<_>>();
            landed &= self
                .upsert(
                    Upsert {
                        table: "share_item",
                        key: "share_id",
                        insert_only: &[],
                        frozen_by: None,
                        cloud_authority: CloudAuthority::SourceOwned,
                        rows,
                    },
                    &format!("upsert {} share_items", chunk.len()),
                )
                .await;
        }
        landed
    }

    /// Upsert one inbox item. Unlike every other table here this carries the
    /// BODY, because the inbox is read offline and an item is capped at one
    /// page (`inbox::MAX_BODY_BYTES`) with `inbox.max_items` eviction behind
    /// it. See `plans/inbox.md` before widening either bound.
    pub async fn write_inbox_item_upsert(&self, item: &crate::inbox::InboxItem) -> bool {
        self.upsert(
            Upsert {
                table: "inbox_item",
                key: "item_id",
                insert_only: &[],
                frozen_by: None,
                cloud_authority: CloudAuthority::SourceOwned,
                rows: vec![vec![
                    ("item_id", text(&item.item_id)),
                    ("kind", text(item.kind.as_str())),
                    ("thread_key", text(&item.thread_key)),
                    ("thread_title", text(&item.thread_title)),
                    ("session_id", opt_text(item.session_id.as_deref())),
                    ("machine_id", opt_text(item.machine_id.as_deref())),
                    ("project_id", opt_text(item.project_id.as_deref())),
                    ("title", text(&item.title)),
                    ("body", text(&item.body)),
                    ("severity", opt_text(item.severity.as_deref())),
                    ("payload", opt_json(item.payload.as_ref())),
                    ("created_at_ms", int(item.created_at_ms as i64)),
                    ("read_at_ms", opt_int(item.read_at_ms.map(|ms| ms as i64))),
                    (
                        "answered_at_ms",
                        opt_int(item.answered_at_ms.map(|ms| ms as i64)),
                    ),
                    ("answer", opt_text(item.answer.as_deref())),
                    ("answer_data", opt_json(item.answer_data.as_ref())),
                    ("muted", flag(item.muted)),
                    ("repeat_count", int(item.repeat_count as i64)),
                    ("last_repeat_ms", int(item.last_repeat_ms as i64)),
                ]],
            },
            &format!("upsert inbox_item {}", item.item_id),
        )
        .await
    }

    /// Reconcile the local inbox mirror to the files on disk. The keep set
    /// comes from the local store, which holds federated replicas as files
    /// too, so the delete is intentionally not scoped by machine: scoping it
    /// left every evicted replica behind as a ghost row the app kept syncing
    /// (588 fileless share rows after one cap eviction). Empty keep is a real
    /// empty inbox and wipes the mirror. The cloud lane stays source-scoped:
    /// this outbox only unpublishes what it published.
    pub async fn write_inbox_items_prune(&self, keep: &[String]) -> bool {
        if let Err(error) = self.cloud_reconcile_table("inbox_item", keep).await {
            tracing::error!("sync writer: cloud inbox_item prune failed: {error:#}");
        }
        self.run(
            "DELETE FROM \"inbox_item\" WHERE \"item_id\" NOT IN (SELECT value FROM json_each(?))",
            &[json_array(keep)],
            "prune inbox_items to the local store",
        )
        .await
    }

    /// Reconcile share rows to the retained registry. Empty is a real answer
    /// here: no retained shares means the mobile app must stop showing stale
    /// picture-in-picture items.
    pub async fn write_share_items_prune(&self, keep: &[String], cloud_keep: &[String]) -> bool {
        self.prune_to(
            "share_item",
            "share_id",
            keep,
            cloud_keep,
            "prune share_items",
        )
        .await
    }

    /// Every `share_item` row in the local Zero store: this machine's rows
    /// plus whatever the cloud sync and federated pushes filed from other
    /// machines. The share list serves the fleet view from these rows (plus
    /// local explicit shares) so the CLI never needs a coordinator
    /// connection. Undecodable rows are skipped, never fatal.
    pub async fn read_share_items(&self) -> Vec<crate::share::ShareItem> {
        let rows = self
            .engine
            .sql(
                NAMESPACE,
                "SELECT \"share_id\", \"machine_id\", \"kind\", \"title\", \
                 \"subtitle\", \"path\", \"url\", \"mime_type\", \"image_dimensions\", \"project_id\", \
                 \"session_id\", \"auto_open\", \"created_at_ms\" \
                 FROM \"share_item\" ORDER BY \"share_id\"",
                &[],
            )
            .await
            .unwrap_or_default();
        rows.into_iter().filter_map(decode_share_item_row).collect()
    }

    /// Every `inbox_item` row in the local Zero store: this machine's rows plus
    /// federated and cloud-synced rows from other machines, including recorded
    /// answers. Undecodable rows are skipped, never fatal.
    pub async fn read_inbox_items(&self) -> Vec<crate::inbox::InboxItem> {
        let rows = self
            .engine
            .sql(
                NAMESPACE,
                "SELECT \"item_id\", \"kind\", \"thread_key\", \"thread_title\", \
                 \"session_id\", \"machine_id\", \"project_id\", \"title\", \"body\", \
                 \"severity\", \"payload\", \"created_at_ms\", \"read_at_ms\", \
                 \"answered_at_ms\", \"answer\", \"answer_data\", \"muted\", \
                 \"repeat_count\", \"last_repeat_ms\" \
                 FROM \"inbox_item\" ORDER BY \"created_at_ms\" DESC",
                &[],
            )
            .await
            .unwrap_or_default();
        rows.into_iter().filter_map(decode_inbox_item_row).collect()
    }

    /// Mirror a detected local dev server. `framework` is written as its serde
    /// repr (`vite`/`next`/`one`) so this store and the REST record carry the
    /// same string.
    pub async fn write_local_server_upsert(
        &self,
        server: &crate::local_servers::LocalServerRecord,
    ) -> bool {
        let framework = serde_json::to_value(server.framework)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default();
        self.upsert(
            Upsert {
                table: "local_server",
                key: "server_id",
                insert_only: &[],
                frozen_by: None,
                cloud_authority: CloudAuthority::SourceOwned,
                rows: vec![vec![
                    ("server_id", text(&server.server_id)),
                    ("machine_id", opt_text(server.machine_id.as_deref())),
                    ("project_id", opt_text(server.project_id.as_deref())),
                    ("pid", int(server.pid as i64)),
                    ("cwd", opt_text(server.cwd.as_deref())),
                    ("scheme", text(&server.scheme)),
                    ("host", text(&server.host)),
                    ("port", int(server.port as i64)),
                    ("framework", text(&framework)),
                    ("name", opt_text(server.name.as_deref())),
                    ("url", text(&server.url)),
                    ("bundle_url", opt_text(server.bundle_url.as_deref())),
                    ("hmr_url", opt_text(server.hmr_url.as_deref())),
                    (
                        // A dev server's liveness comes from the prune below,
                        // which drops any server missing from the scan set, so
                        // nothing reads this against the clock. At the shared
                        // 30s presence tick it was the ONLY field that changed
                        // between consecutive rows, republishing every server
                        // twice a minute for a timestamp no consumer looks at.
                        "last_seen_ms",
                        int(coarse_ms(server.last_seen_ms, LOCAL_SERVER_PRESENCE_TICK_MS) as i64),
                    ),
                ]],
            },
            &format!("upsert local_server {}", server.server_id),
        )
        .await
    }

    /// Drop dev servers that are no longer in the live scan, so a stopped
    /// server reactively disappears. An empty scan is a real answer: no dev
    /// servers are running.
    pub async fn write_local_servers_prune(&self, keep: &[String]) -> bool {
        self.prune_to(
            "local_server",
            "server_id",
            keep,
            keep,
            "prune local_servers",
        )
        .await
    }

    /// Mirror a task. `machine_id` scopes the row to the daemon that owns the
    /// store; array and object fields ride as JSON text.
    pub async fn write_task_upsert(
        &self,
        task: &crate::tasks::TaskRecord,
        machine_id: Option<&str>,
    ) -> bool {
        self.write_task_upsert_with_authority(
            task,
            machine_id,
            task.is_cloud_authority() && self.task_cloud_authority(),
            None,
        )
        .await
    }

    pub(crate) fn task_cloud_authority(&self) -> bool {
        self.network_authority() && crate::task_store::cloud_projection_allowed()
    }

    /// `authoritative` includes both lane ownership and network authority.
    /// Callers that cache projections must use the same value for the cache key.
    pub async fn write_task_upsert_with_authority(
        &self,
        task: &crate::tasks::TaskRecord,
        machine_id: Option<&str>,
        authoritative: bool,
        flags: Option<TaskListFlags>,
    ) -> bool {
        let mut extra = task.public_extra();
        extra.insert("activity".to_string(), task.activity());
        // the compact row every task list reads: who filed it, the owner report's
        // state, slot rules, worker placement and queue position. claim history, notes and the body stay
        // on the detail row.
        let mut list_extra = serde_json::Map::new();
        if let Some(placement) = &task.placement {
            list_extra.insert("placement".to_string(), Value::from(placement.as_str()));
        }
        for key in ["created_by", "slots"] {
            if let Some(value) = extra.get(key).filter(|value| !value.is_null()) {
                list_extra.insert(key.to_string(), value.clone());
            }
        }
        if let Some(order) = task.queue_order() {
            list_extra.insert("queue_order".to_string(), Value::from(order));
        }
        // lists and badges read only the report's state; its text is detail.
        let owner_state = &extra["activity"]["owner_status"]["state"];
        if !owner_state.is_null() {
            list_extra.insert(
                "activity".to_string(),
                serde_json::json!({ "owner_status": { "state": owner_state } }),
            );
        }
        // ledger tasks grow to megabytes; only this detail row carries the body
        let mut body_end = task.body.len().min(TASK_BODY_SYNC_BYTES);
        while !task.body.is_char_boundary(body_end) {
            body_end -= 1;
        }
        if body_end < task.body.len() {
            extra.insert("body_truncated".to_string(), Value::Bool(true));
        }
        let authority = if authoritative {
            CloudAuthority::Authoritative
        } else {
            CloudAuthority::StoreOnly
        };
        let (detail_written, detail_cloud) = self
            .upsert_with_cloud_status(
                Upsert {
                    table: "task",
                    key: "id",
                    insert_only: &[],
                    frozen_by: None,
                    cloud_authority: authority,
                    rows: vec![vec![
                        ("id", text(&task.id)),
                        ("machine_id", opt_text(machine_id)),
                        ("project", opt_text(task.project.as_deref())),
                        ("title", text(&task.title)),
                        ("status", text(task.status.as_str())),
                        ("body", text(&task.body[..body_end])),
                        ("active_form", opt_text(task.active_form.as_deref())),
                        ("assignees", json(&task.assignees)),
                        ("labels", json(&task.labels)),
                        ("priority", opt_int(task.priority.map(|value| value as i64))),
                        ("parent_id", opt_text(task.parent_id.as_deref())),
                        ("blocked_by", json(&task.blockers())),
                        (
                            "placement",
                            opt_text(task.placement.as_ref().map(|p| p.as_str())),
                        ),
                        ("backend", text(&task.backend)),
                        ("claimed_by", opt_text(task.claimed_by.as_deref())),
                        (
                            "claimed_at",
                            opt_int(task.claimed_at.map(|value| value as i64)),
                        ),
                        ("sessions", json(&task.sessions)),
                        ("commits", json(&task.commits)),
                        ("recovery_ref", opt_text(task.recovery_ref.as_deref())),
                        ("evidence", opt_json(Some(&task.evidence))),
                        ("links", json(&task.links)),
                        ("extra", json(&extra)),
                        ("created_at", int(task.created_at as i64)),
                        ("updated_at", int(task.updated_at as i64)),
                    ]],
                },
                &format!("upsert task {}", task.id),
            )
            .await;
        if !detail_written {
            return false;
        }
        let mut assignment = vec![
            ("id", text(&task.id)),
            ("machine_id", opt_text(machine_id)),
            ("title", text(&task.title)),
            ("status", text(task.status.as_str())),
            ("project", opt_text(task.project.as_deref())),
            ("priority", opt_int(task.priority.map(|value| value as i64))),
            ("parent_id", opt_text(task.parent_id.as_deref())),
            ("claimed_by", opt_text(task.claimed_by.as_deref())),
            ("assignees", json(&task.assignees)),
            ("labels", json(&task.labels)),
            ("blocked_by", json(&task.blockers())),
            ("sessions", json(&task.sessions)),
            ("extra", json(&list_extra)),
            ("created_at", int(task.created_at as i64)),
            ("updated_at", int(task.updated_at as i64)),
        ];
        if let Some(flags) = flags {
            assignment.push(("active_ancestor", Value::Bool(flags.active_ancestor)));
            assignment.push(("hot", Value::Bool(flags.hot)));
        }
        let (assignment_written, assignment_cloud) = self
            .upsert_with_cloud_status(
                Upsert {
                    table: "task_assignment",
                    key: "id",
                    insert_only: &[],
                    frozen_by: None,
                    cloud_authority: authority,
                    rows: vec![assignment],
                },
                &format!("upsert task assignment {}", task.id),
            )
            .await;
        assignment_written && (!authoritative || (detail_cloud && assignment_cloud))
    }

    /// Drop task rows no longer present in the live scan, so a deleted task
    /// file reactively disappears.
    ///
    /// OPEN QUESTION, escalated and not settled here: this has no empty-keep
    /// guard, so an empty scan deletes every task row — unlike machines,
    /// projects and worktrees, where an empty scan is read as a failed scan. A
    /// repo that genuinely has no tasks *should* prune to empty, and a task
    /// scan that failed looks identical. Today's behaviour is mirrored
    /// deliberately; changing it is a product decision, not this slice's.
    pub async fn write_tasks_prune(&self, keep: &[String], cloud_keep: &[String]) -> bool {
        if !crate::task_store::cloud_projection_allowed() {
            let details = self
                .run(
                    &prune_statement("task", "id"),
                    &[json_array(keep)],
                    "prune tasks",
                )
                .await;
            let assignments = self
                .run(
                    &prune_statement("task_assignment", "id"),
                    &[json_array(keep)],
                    "prune task assignments",
                )
                .await;
            return details && assignments;
        }
        let cloud_keep = if self.network_authority() {
            cloud_keep
        } else {
            keep
        };
        let details_pruned = self
            .prune_to("task", "id", keep, cloud_keep, "prune tasks")
            .await;
        let assignments_pruned = self
            .prune_to(
                "task_assignment",
                "id",
                keep,
                cloud_keep,
                "prune task assignments",
            )
            .await;
        details_pruned && assignments_pruned
    }

    // ── transaction plumbing ────────────────────────────────────────────────

    async fn commit(&self, transaction: Transaction) -> bool {
        if transaction.batch.is_empty() {
            return true;
        }
        match self.engine.commit(NAMESPACE, transaction.batch).await {
            Ok(_) => true,
            Err(error) => {
                let step = match &error {
                    super::SyncError::Engine {
                        statement: Some(index),
                        ..
                    } => transaction.labels.get(*index).map(String::as_str),
                    _ => None,
                };
                tracing::error!(
                    "sync writer: transaction failed at {}: {error}",
                    step.unwrap_or("commit")
                );
                false
            }
        }
    }

    #[cfg(test)]
    pub(super) async fn mirror_decoded_events(&self, session_id: &str) -> usize {
        self.mirror
            .lock()
            .await
            .get(session_id)
            .map(|state| state.last_decoded_events)
            .unwrap_or_default()
    }
}

/// One mirror tick's projected rows and the watermarks they claim.
struct TimelineTick<'a> {
    session_id: &'a str,
    message_rows: &'a [MessageInsertRow],
    message_keep: &'a [String],
    send_outcomes: &'a [(String, &'static str)],
    max_message_seq: u64,
    previous: MirrorSeq,
    complete_fold: bool,
    replay: Option<&'a ExitedTimelineReplay>,
    timeline_item_keep: Option<&'a [String]>,
}

struct ExitedTimelineReplay {
    version: crate::session::FileVersion,
    exited_at_ms: u64,
    fingerprint: String,
}

fn update_retained_rows(
    retained: &mut Vec<RetainedTimelineRow>,
    rows: impl IntoIterator<Item = RetainedTimelineRow>,
    limit: usize,
) {
    for row in rows {
        match retained.iter_mut().find(|existing| existing.id == row.id) {
            Some(existing) => *existing = row,
            None => retained.push(row),
        }
    }
    retained.sort_by(|left, right| {
        right
            .seq
            .cmp(&left.seq)
            .then_with(|| right.ts_ms.cmp(&left.ts_ms))
            .then_with(|| left.id.cmp(&right.id))
    });
    retained.truncate(limit);
}

fn is_chat_row_with_markdown_attachment_candidate(row: &MessageInsertRow) -> bool {
    row.kind == "message"
        && row.title == "assistant"
        && row
            .body
            .as_deref()
            .is_some_and(crate::projection::has_markdown_attachment_candidate)
}

fn trim_local_fold_state(state: &mut LocalTimelineState, entries: &[crate::turns::TimelineEntry]) {
    const FOLD_CACHE_BYTES: usize = 16 * 1024 * 1024;

    let keep_from = state
        .message_keep
        .iter()
        .map(|row| row.seq)
        .min()
        .and_then(|first_retained| {
            entries
                .iter()
                .filter(|entry| entry.seq <= first_retained)
                .filter(|entry| {
                    matches!(
                        entry.kind,
                        crate::turns::TimelineKind::Message | crate::turns::TimelineKind::Question
                    )
                })
                .map(|entry| entry.seq)
                .max()
                .or(Some(first_retained))
        });
    let trim = keep_from.map_or(state.fold_events.len(), |keep_from| {
        state
            .fold_events
            .partition_point(|(seq, _)| *seq < keep_from)
    });
    for (_, event) in &state.fold_events[..trim] {
        if let crate::events::Event::Activity {
            ts_ms,
            activity: crate::activity::Activity::UserMessage { text, .. },
            ..
        } = event
        {
            state.dedup_before.admit(*ts_ms, text);
        }
    }
    state.fold_events.drain(..trim);
    state.fold_bytes.drain(..trim);
    for ((_, event), bytes) in state.fold_events.iter_mut().zip(&mut state.fold_bytes) {
        if let crate::events::Event::Activity {
            activity: crate::activity::Activity::FileChange { diff, .. },
            ..
        } = event
            && let Some(diff) = diff.take()
        {
            *bytes = bytes.saturating_sub(diff.len());
        }
    }
    let retained_bytes = state.fold_bytes.iter().sum::<usize>()
        + state.fold_events.len() * std::mem::size_of::<(u64, crate::events::Event, usize)>()
        + state.dedup_before.retained_bytes();
    state.replay_on_change = retained_bytes > FOLD_CACHE_BYTES;
    if state.replay_on_change {
        // an activity burst can fold to one row however long it runs. keep its
        // durable watermark and recover the horizon only when the log changes.
        state.fold_events = Vec::new();
        state.fold_bytes = Vec::new();
        state.dedup_before = Default::default();
    } else if state.fold_events.capacity() / 2 > state.fold_events.len() {
        state.fold_events.shrink_to_fit();
        state.fold_bytes.shrink_to_fit();
    }
}

fn message_upsert<'a>(rows: &[MessageInsertRow]) -> Upsert<'a> {
    Upsert {
        table: "message",
        key: "id",
        insert_only: &[],
        frozen_by: None,
        cloud_authority: CloudAuthority::StoreOnly,
        rows: rows
            .iter()
            .map(|row| {
                vec![
                    ("id", text(&row.id)),
                    ("session_id", text(&row.session_id)),
                    ("seq", int(row.seq)),
                    ("kind", text(&row.kind)),
                    ("title", text(&row.title)),
                    ("body", opt_text(row.body.as_deref())),
                    ("sender", opt_json(row.sender.as_ref())),
                    ("status", opt_text(row.status.as_deref())),
                    ("options", opt_json(row.options.as_ref())),
                    ("ts_ms", int(row.ts_ms)),
                ]
            })
            .collect(),
    }
}

/// One transaction's statements, committed together in one engine request.
#[derive(Default)]
struct Transaction {
    batch: super::SyncBatch,
    labels: Vec<String>,
}

fn run_in(
    transaction: &mut Transaction,
    statement: &str,
    params: &[SqlValue],
    label: &str,
) -> bool {
    match transaction.batch.push(statement, params) {
        Ok(()) => {
            transaction.labels.push(label.to_string());
            true
        }
        Err(error) => {
            tracing::error!("sync writer: {label} failed: {error}");
            false
        }
    }
}

fn upsert_in(transaction: &mut Transaction, rows: Upsert<'_>, label: &str) -> bool {
    let (statement, params) = rows.compile();
    run_in(transaction, &statement, &params, label)
}

// ── row construction ────────────────────────────────────────────────────────

/// Split rows into batches bounded by both [`UPSERT_BATCH_ROWS`] and
/// [`UPSERT_BATCH_BYTES`].
///
/// A row wider than the byte budget gets a batch of its own. Splitting one row
/// is not something an upsert can do, and the row still has to land.
pub(super) fn upsert_batches<'r, 'a>(
    rows: &'r [Vec<(&'a str, Value)>],
) -> Vec<&'r [Vec<(&'a str, Value)>]> {
    let mut batches = Vec::new();
    let mut start = 0;
    let mut bytes = 0;
    for (index, row) in rows.iter().enumerate() {
        let row_bytes: usize = row.iter().map(|(_, value)| wire_bytes(value)).sum();
        if index > start
            && (index - start == UPSERT_BATCH_ROWS || bytes + row_bytes > UPSERT_BATCH_BYTES)
        {
            batches.push(&rows[start..index]);
            start = index;
            bytes = 0;
        }
        bytes += row_bytes;
    }
    if start < rows.len() {
        batches.push(&rows[start..]);
    }
    batches
}

/// What one bound value costs on the engine's JSON wire, closely enough to
/// batch on. Walking the value is far cheaper than serializing it, and the
/// dispatch that sends the batch serializes it once more anyway.
fn wire_bytes(value: &Value) -> usize {
    match value {
        Value::Null => 4,
        Value::Bool(_) => 5,
        Value::Number(_) => 20,
        // escaping can inflate a string past this, which the wide margin
        // between the batch budget and any destination's limit absorbs.
        Value::String(text) => text.len() + 2,
        Value::Array(items) => 2 + items.iter().map(|item| wire_bytes(item) + 1).sum::<usize>(),
        Value::Object(fields) => {
            2 + fields
                .iter()
                .map(|(name, value)| name.len() + 4 + wire_bytes(value))
                .sum::<usize>()
        }
    }
}

/// Detail columns the roster's metadata blob omits. They change constantly
/// (activity presence, last action) or are large (launch receipts, the loaded
/// skill list, lifecycle history), so they ride the selected/visible-row point
/// queries instead of the roster every phone hydrates on launch.
/// Everything else in `metadata` is the session row exactly.
const ROSTER_OMITTED_DETAIL_COLUMNS: [&str; 7] = [
    "activity_status",
    "agent_commands",
    "last_action",
    "runner_schema",
    "launch_receipt",
    "skills",
    "lifecycle_events",
];

/// Derive the `session_roster` row from a session row built for the `session`
/// upsert. The scalars mirror the session row so the live/recent roster reads
/// filter and sort without touching the blob; `metadata` is that same row
/// with only the hot detail columns nulled. Built from the one row vec so the
/// two projections cannot drift field by field.
fn session_roster_row(session_row: &[(&str, Value)]) -> Vec<(&'static str, Value)> {
    let column = |name: &str| {
        session_row
            .iter()
            .find(|(column, _)| *column == name)
            .map(|(_, value)| value.clone())
            .unwrap_or(Value::Null)
    };
    let mut metadata = serde_json::Map::new();
    // a roster row exists only for a session that is not hidden, so the flag
    // says nothing to a roster reader and stays out of the cloud blob
    for (name, value) in session_row
        .iter()
        .filter(|(name, _)| *name != "roster_hidden")
    {
        metadata.insert((*name).to_string(), value.clone());
    }
    for omitted in ROSTER_OMITTED_DETAIL_COLUMNS {
        metadata.insert(omitted.to_string(), Value::Null);
    }
    // the session row carries no `machine_id` entry until its owner is known;
    // the metadata shape still names it, as null.
    if !metadata.contains_key("machine_id") {
        metadata.insert("machine_id".to_string(), Value::Null);
    }
    // the owner-only cause still has a null entry in rebuilt roster metadata.
    if !metadata.contains_key("lifecycle_cause") {
        metadata.insert("lifecycle_cause".to_string(), Value::Null);
    }
    // the roster feeds only the phone, which reads running and thinking as one
    // working state and shows activity age in whole minutes ("now" under 45s).
    // carried exactly, a working session's flips and per-tool action stamps
    // rewrote its row several times a minute; across a busy fleet that re-synced
    // the roster to every phone and re-rendered its overview about twice a
    // second. collapse the state and bucket the activity times to two minutes, so
    // a working row rewrites at most once a bucket. idle and exited keep
    // their exact transition time: idle age and the recent-exited window read it.
    if metadata.get("state").and_then(Value::as_str) == Some("thinking") {
        metadata.insert("state".to_string(), Value::String("running".to_string()));
    }
    let working = metadata.get("state").and_then(Value::as_str) == Some("running");
    for name in ["last_state_change_ms", "last_action_ts_ms"] {
        if name == "last_state_change_ms" && !working {
            continue;
        }
        if let Some(ms) = metadata.get(name).and_then(Value::as_u64) {
            metadata.insert(
                name.to_string(),
                Value::from(coarse_roster_activity_ms(ms) as i64),
            );
        }
    }
    let mut roster = vec![("id", column("id"))];
    // like the canonical row, the scalar is stated only when the record knows
    // its owner; `Upsert::compile` keeps the stored scalar and carries it into
    // the metadata blob inside the same statement.
    if session_row.iter().any(|(name, _)| *name == "machine_id") {
        roster.push(("machine_id", column("machine_id")));
    }
    roster.extend([
        (
            "state",
            metadata.get("state").cloned().unwrap_or(Value::Null),
        ),
        ("kind", column("kind")),
        ("agent", column("agent")),
        (
            "last_state_change_ms",
            metadata
                .get("last_state_change_ms")
                .cloned()
                .unwrap_or(Value::Null),
        ),
        ("metadata", Value::Object(metadata)),
    ]);
    roster
}

/// Coarsen a roster metadata blob for the metered cloud lane, mirroring the
/// scalar collapse above: `thinking` reads as `running` and the lifecycle
/// timestamp is bucketed, so a flap inside the blob does not republish the
/// put. The local blob already collapses a working row's flaps (see
/// [`session_roster_row`]); the cloud lane also buckets idle transitions.
fn coarsen_roster_metadata(metadata: &Value) -> Value {
    let mut metadata = metadata.clone();
    if let Some(object) = metadata.as_object_mut() {
        if object.get("state").and_then(Value::as_str) == Some("thinking") {
            object.insert("state".to_string(), Value::String("running".to_string()));
        }
        if let Some(ms) = object.get("last_state_change_ms").and_then(Value::as_u64) {
            object.insert(
                "last_state_change_ms".to_string(),
                Value::from(coarse_roster_activity_ms(ms)),
            );
        }
    }
    metadata
}

/// Mark an already-stored roster metadata blob exited. The stop path holds no
/// record, only the id and timestamp, so the blob is patched from what the
/// store holds rather than rebuilt. Timestamps ride as i64, exactly like the
/// upsert writes them, so a later upsert of the same exit compares equal.
fn roster_metadata_marked_exited(metadata: &str, exited_at_ms: u64) -> Option<Value> {
    let mut parsed: Value = serde_json::from_str(metadata).ok()?;
    let object = parsed.as_object_mut()?;
    object.insert("state".to_string(), Value::String("exited".to_string()));
    object.insert("live".to_string(), Value::Bool(false));
    object.insert("exited_at_ms".to_string(), Value::from(exited_at_ms as i64));
    object.insert(
        "last_state_change_ms".to_string(),
        Value::from(exited_at_ms as i64),
    );
    Some(Value::Object(object.clone()))
}

/// A set of rows destined for one table, with the columns each carries.
///
/// Rows name their columns rather than relying on a separate column list, so a
/// value can never silently drift into a neighbouring column. Every row must
/// name the same columns in the same order — the first row's names build the
/// statement.
struct Upsert<'a> {
    table: &'a str,
    /// the table's primary key. Every table the Zero schema declares has a
    /// single-column key.
    key: &'a str,
    /// columns written on insert but never overwritten on conflict.
    insert_only: &'a [&'a str],
    /// `(column, mark)`: a stored row whose `column` holds `mark` is frozen
    /// against this upsert. The mark is set and cleared by explicit lifecycle
    /// writes only, so a projection tick that rewrites whole rows cannot undo it.
    frozen_by: Option<(&'a str, &'a str)>,
    rows: Vec<Vec<(&'a str, Value)>>,
    cloud_authority: CloudAuthority,
}

#[derive(Clone, Copy)]
enum CloudAuthority {
    StoreOnly,
    Authoritative,
    SourceOwned,
}

impl Upsert<'_> {
    /// The statement and its bound values.
    ///
    /// `ON CONFLICT … DO UPDATE … WHERE <anything actually differs>` matters:
    /// the engine wakes clients when a statement changes rows, so an unchanged
    /// upsert that still rewrote its row would push a no-op down to every
    /// connected client on every reconcile tick.
    fn compile(self) -> (String, Vec<SqlValue>) {
        let columns: Vec<&str> = self.rows[0].iter().map(|(name, _)| *name).collect();
        debug_assert!(
            self.rows.iter().all(|row| row
                .iter()
                .map(|(name, _)| *name)
                .eq(columns.iter().copied())),
            "every row of an upsert must name the same columns in the same order"
        );
        // an ownerless roster row names no `machine_id`, so the stored scalar
        // stays and the replaced metadata blob takes it, resolved by the
        // statement itself so a concurrent owner correction cannot be undone
        // by an owner captured earlier.
        let keeps_stored_owner = self.table == "session_roster"
            && columns.contains(&"metadata")
            && !columns.contains(&"machine_id");
        let incoming = |name: &str| {
            if keeps_stored_owner && name == "metadata" {
                format!(
                    "json_set(excluded.{0}, '$.machine_id', {1}.\"machine_id\")",
                    quoted(name),
                    quoted(self.table)
                )
            } else {
                format!("excluded.{}", quoted(name))
            }
        };
        let updated: Vec<&str> = columns
            .iter()
            .copied()
            .filter(|name| *name != self.key && !self.insert_only.contains(name))
            .collect();

        let placeholders = format!(
            "({})",
            std::iter::repeat_n("?", columns.len())
                .collect::<Vec<_>>()
                .join(", ")
        );
        let mut statement = format!(
            "INSERT INTO {} ({}) VALUES {}",
            quoted(self.table),
            columns
                .iter()
                .map(|name| quoted(name))
                .collect::<Vec<_>>()
                .join(", "),
            std::iter::repeat_n(placeholders.as_str(), self.rows.len())
                .collect::<Vec<_>>()
                .join(", "),
        );
        statement.push_str(&format!(" ON CONFLICT({}) DO ", quoted(self.key)));
        if updated.is_empty() {
            statement.push_str("NOTHING");
        } else {
            statement.push_str("UPDATE SET ");
            statement.push_str(
                &updated
                    .iter()
                    .map(|name| format!("{} = {}", quoted(name), incoming(name)))
                    .collect::<Vec<_>>()
                    .join(", "),
            );
            // `IS NOT` rather than `<>`: it is null-safe, so a column going
            // from NULL to a value counts as the change it is.
            statement.push_str(" WHERE (");
            statement.push_str(
                &updated
                    .iter()
                    .map(|name| {
                        format!(
                            "{}.{} IS NOT {}",
                            quoted(self.table),
                            quoted(name),
                            incoming(name)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" OR "),
            );
            statement.push(')');
            if self.table == "project_git_overview" {
                statement
                    .push_str(" AND project_git_overview.checked_at_ms <= excluded.checked_at_ms");
            }
            if let Some((column, mark)) = self.frozen_by {
                statement.push_str(&format!(
                    " AND {}.{} IS NOT '{}'",
                    quoted(self.table),
                    quoted(column),
                    mark.replace('\'', "''")
                ));
            }
        }
        let params = self
            .rows
            .into_iter()
            .flat_map(|row| row.into_iter().map(|(_, value)| sqlite_value(value)))
            .collect();
        (statement, params)
    }
}

impl SyncWriter {
    async fn project_cloud_rows(&self, rows: &mut Upsert<'_>, label: &str) -> bool {
        if matches!(rows.cloud_authority, CloudAuthority::StoreOnly) || !self.cloud_configured() {
            return true;
        }
        // A session mid-move stays local until the move lands: the edge still
        // holds the other side's row, so publishing this copy as this
        // machine's own is refused and wedges the writer. False retries on
        // the next tick rather than memoizing the row as published.
        if upsert_session_withheld(rows) {
            tracing::debug!("sync writer: cloud {label} withheld while its session is mid-move");
            return false;
        }

        let source_id = if matches!(rows.cloud_authority, CloudAuthority::SourceOwned) {
            match self.cloud_source_id() {
                Ok(source_id) => Some(source_id),
                Err(error) => {
                    tracing::error!("sync writer: cloud {label} source identity failed: {error:#}");
                    return false;
                }
            }
        } else {
            None
        };

        let mut ops = Vec::new();
        for row in &rows.rows {
            if let Some(source_id) = source_id.as_deref() {
                let Some((_, owner)) = row.iter().find(|(column, _)| *column == "machine_id")
                else {
                    // A row that does not state an owner cannot prove one.
                    // Skipping it leaves the local store authoritative and the
                    // row publishes as soon as a write carries its owner.
                    tracing::debug!("sync writer: cloud {label} states no owner; not published");
                    continue;
                };
                // Publish only what this machine can prove it owns.
                //
                // This used to take the row by `&mut` and stamp a null
                // `machine_id` with the source id in place. That mutation was
                // not confined to the cloud projection: `upsert` compiles the
                // SAME row into the authoritative local store afterwards, and
                // `machine_id` is `insert_only`, so a row that happened to
                // reach the writer before its owner was known got branded as
                // this machine's permanently. Three sessions that belong to
                // mc-demo00000014 and one with no owner at all were branded
                // that way here, and because the edge refuses a row it already
                // holds under another machine, and the writer treats a refused
                // batch as fatal, they wedged the whole cloud lane.
                //
                // A row whose owner is not yet known is skipped rather than
                // claimed. Every write re-upserts, and 34,194 of 34,208 durable
                // session records already carry an owner, so a row that really
                // is this machine's publishes on its next write instead.
                if owner.is_null() {
                    tracing::debug!("sync writer: cloud {label} skipped a row with no owner yet");
                    continue;
                }
                if owner.as_str() != Some(source_id) {
                    continue;
                }
            }
            // The projected op is built from a CLONE of the stored row, so this
            // is the one place a value can be coarser in the cloud than in the
            // store. Two lifecycle signals need it, and they only work
            // together, on the session row and on the roster row that mirrors
            // it: without the roster half, every flap republishes the roster
            // put and the 44.8% below evaporates for the second row.
            //
            // `running` and `thinking` alternate constantly — 1,694 of 2,064
            // measured state changes on this machine were that one pair — and
            // three of the four readers already map both to a single "working"
            // (`sessionView.ts:126`, `timelineModel.ts:31`,
            // `mobileChatStatus.ts:20`). The fourth,
            // `sessionListItemText.ts:37`, prints the literal word, so a remote
            // row that read "thinking" now reads "running". That is a deliberate
            // trade, not an oversight.
            //
            // Collapsing the state ALONE saves nothing, which is worth knowing
            // before anyone "simplifies" this: replayed against a real outbox it
            // suppressed 0 of 3,959 republishes, because every state change also
            // moves `last_state_change_ms`, so the row differs anyway. Bucketing
            // that timestamp alone only reached 7.2%. Together they reach 44.8%,
            // because the row has to be stable in both to be byte-identical.
            //
            // The session bucket is the same presence tick the machine and
            // worktree rows use. It orders the session list, and half a minute
            // cannot reorder sessions a user can tell apart. The roster copy
            // takes the wider activity bucket the phone list shows.
            //
            // Local state is untouched: this does not modify `row`, so the
            // store, `tm list` and every local view keep the full distinction
            // and the exact timestamp. The phone-only roster already collapses
            // a working row locally; its cloud copy also buckets idle
            // transitions, because the metered lane suppresses byte-identical
            // puts and an uncoarsened blob would republish on every flip.
            //
            // A fleet utility session (`roster_hidden`: a `tm exec` shell or a
            // deploy canary) stays in the cloud only so a remote `tm exec` can
            // resolve its owner and read that it exited. Nobody shows it, yet
            // its terminal summary, idle flaps and a final
            // `summarizer_status` rewrite republished it about five times per
            // command. Its cloud copy keeps identity and lifecycle: live reads
            // `running` since it started, and only the exit moves it again.
            // Replayed against primary-64's outbox this cut its puts from 768 to 385.
            let hidden = rows.table == "session"
                && row.iter().any(|(column, value)| {
                    *column == "roster_hidden" && value == &Value::Bool(true)
                });
            let live = row
                .iter()
                .any(|(column, value)| *column == "state" && value.as_str() != Some("exited"));
            let started = row
                .iter()
                .find(|(column, _)| *column == "started_at_ms")
                .map(|(_, value)| value.clone());
            let mut value = crate::cloud_row::CloudValue::new();
            for (column, column_value) in row.iter() {
                let role = match super::schema::cloud_column_role(rows.table, column) {
                    Ok(role) => role,
                    Err(error) => {
                        tracing::error!("sync writer: cloud {label} projection failed: {error}");
                        return false;
                    }
                };
                if role == super::schema::CloudColumnRole::Local {
                    continue;
                }
                let column_value = match (rows.table, *column) {
                    ("session", "state") if hidden && column_value.as_str() == Some("idle") => {
                        Value::String("running".to_string())
                    }
                    ("session", "last_state_change_ms") if hidden && live => {
                        started.clone().unwrap_or_else(|| column_value.clone())
                    }
                    ("session", "summarizer_status") if hidden => Value::Null,
                    ("session", column) if hidden && column.starts_with("latest_summary_") => {
                        Value::Null
                    }
                    ("session", "state") | ("session_roster", "state")
                        if column_value.as_str() == Some("thinking") =>
                    {
                        Value::String("running".to_string())
                    }
                    ("session", "last_state_change_ms") => match column_value.as_u64() {
                        Some(ms) => Value::from(coarse_presence_ms(ms)),
                        None => column_value.clone(),
                    },
                    ("session_roster", "last_state_change_ms") => match column_value.as_u64() {
                        Some(ms) => Value::from(coarse_roster_activity_ms(ms)),
                        None => column_value.clone(),
                    },
                    ("session_roster", "metadata") => coarsen_roster_metadata(column_value),
                    _ => column_value.clone(),
                };
                value.insert((*column).to_string(), column_value);
            }
            let op = match crate::cloud_row::CloudRowOp::put(rows.table, &[rows.key], value) {
                Ok(op) => op,
                Err(error) => {
                    tracing::error!("sync writer: cloud {label} projection failed: {error:#}");
                    return false;
                }
            };
            ops.push(op);
        }

        // Drop rows whose content is byte-identical to what this process last
        // published. The store still gets every write; only the metered cloud
        // lane is spared. `hash_cloud_op` covers the whole projected op, so a
        // change to any column republishes.
        let mut sent = self.cloud_sent.lock().await;
        let generation = crate::cloud_outbox::sequence_generation();
        let lifecycle_gen = cloud_lifecycle_generation();
        if sent.generation != generation || sent.lifecycle_generation != lifecycle_gen {
            sent.hashes.clear();
            sent.generation = generation;
            sent.lifecycle_generation = lifecycle_gen;
        }
        let mut published = Vec::with_capacity(ops.len());
        for op in ops {
            let Ok(identity) = op.identity() else {
                // An op whose identity will not serialize cannot be memoized
                // safely, so publish it rather than risk suppressing it.
                published.push((None, 0, op));
                continue;
            };
            let hash = hash_cloud_op(&op);
            if sent.hashes.get(&identity) == Some(&hash) {
                continue;
            }
            published.push((Some(identity), hash, op));
        }
        if published.is_empty() {
            return true;
        }
        let ops = published.iter().map(|(_, _, op)| op.clone()).collect();
        if let Err(error) = self.cloud_append_batch(ops).await {
            tracing::error!("sync writer: cloud {label} append failed: {error:#}");
            return false;
        }
        // Recorded only after the append lands, so a failed enqueue is retried
        // rather than remembered as published.
        if sent.hashes.len() >= CLOUD_SENT_MAX {
            sent.hashes.clear();
        }
        for (identity, hash, _) in published {
            if let Some(identity) = identity {
                sent.hashes.insert(identity, hash);
            }
        }
        true
    }
}

/// The sessions an upsert's rows belong to. `session` rows name theirs by
/// their key, timeline rows by `session_id`; every other table belongs to no
/// session a move touches. The roster keys by the session id exactly like the
/// session table, so a move covers both rows together.
fn upsert_session_ids<'a>(rows: &'a Upsert<'_>) -> impl Iterator<Item = &'a str> {
    let column = if rows.table == "session" || rows.table == "session_roster" {
        Some(rows.key)
    } else if matches!(
        rows.table,
        "message" | "transcript_part" | "turn" | "summary_chunk"
    ) {
        Some("session_id")
    } else {
        None
    };
    rows.rows
        .iter()
        .flat_map(|row| row.iter())
        .filter(move |(name, _)| Some(*name) == column)
        .filter_map(|(_, value)| value.as_str())
}

/// Whether an upsert carries rows for a session whose move has not landed.
/// Any match withholds the whole upsert: mirrors project one session per call,
/// and the safe direction is to keep a row local.
fn upsert_session_withheld(rows: &Upsert<'_>) -> bool {
    upsert_session_ids(rows).any(crate::session_move::cloud_publish_withheld)
}

/// Whether an upsert carries rows for a session this machine finalized away.
/// Those rows belong to the target now: they reach neither the cloud nor the
/// local store.
fn upsert_session_retired(rows: &Upsert<'_>) -> bool {
    upsert_session_ids(rows).any(crate::session_move::is_retired)
}

fn sqlite_value(value: Value) -> SqlValue {
    match value {
        Value::Null => SqlValue::Null,
        Value::Bool(value) => SqlValue::Integer(i64::from(value)),
        Value::Number(value) => value
            .as_i64()
            .map(SqlValue::Integer)
            .or_else(|| value.as_f64().map(SqlValue::Real))
            .unwrap_or(SqlValue::Null),
        Value::String(value) => SqlValue::Text(value),
        value @ (Value::Array(_) | Value::Object(_)) => {
            SqlValue::Text(serde_json::to_string(&value).unwrap_or_else(|_| "null".to_string()))
        }
    }
}

// the keep test runs over the key's covering index and deletes by rowid: a plain
// `DELETE ... WHERE key NOT IN` scans every table page (40 MB of tasks) each
// tick, and a cold scan stalls every pull queued behind it for about a second.
fn prune_statement(table: &str, key: &str) -> String {
    format!(
        "DELETE FROM {0} WHERE rowid IN \
         (SELECT rowid FROM {0} WHERE {1} NOT IN (SELECT value FROM json_each(?)))",
        quoted(table),
        quoted(key)
    )
}

fn prune_preserving_statement(table: &str, key: &str) -> String {
    format!(
        "DELETE FROM {0} WHERE rowid IN \
         (SELECT rowid FROM {0} WHERE {1} NOT IN (SELECT value FROM json_each(?))) \
         AND (machine_id IS NULL OR machine_id NOT IN (SELECT value FROM json_each(?)))",
        quoted(table),
        quoted(key)
    )
}

/// A keep set as one bound parameter. SQLite has no array type and a bound
/// parameter per id would both cap the set and rebuild the statement for every
/// distinct length; `json_each` over one JSON array is unbounded and lets the
/// statement text stay constant.
fn json_array(values: &[String]) -> SqlValue {
    SqlValue::Text(serde_json::to_string(values).unwrap_or_else(|_| "[]".to_string()))
}

fn sql_text(value: &str) -> SqlValue {
    SqlValue::Text(value.to_string())
}

fn sql_int(value: i64) -> SqlValue {
    SqlValue::Integer(value)
}

// The Zero column types the schema declares, in the SQLite representation the
// engine reads back (`sync_core`'s `to_zero_value`): booleans are 0/1
// integers, and a `json` column is JSON-encoded text so a scalar string stays
// distinguishable from a number, a boolean, or object-looking text.

fn text(value: &str) -> Value {
    Value::String(value.to_string())
}

fn opt_text(value: Option<&str>) -> Value {
    match value {
        Some(value) => Value::String(value.to_string()),
        None => Value::Null,
    }
}

fn int(value: i64) -> Value {
    Value::from(value)
}

fn opt_int(value: Option<i64>) -> Value {
    match value {
        Some(value) => Value::from(value),
        None => Value::Null,
    }
}

fn flag(value: bool) -> Value {
    Value::Bool(value)
}

fn decode_share_item_row(row: Value) -> Option<crate::share::ShareItem> {
    let kind = match row.get("kind")?.as_str()? {
        "url" => crate::share::ShareKind::Url,
        "file" => crate::share::ShareKind::File,
        "folder" => crate::share::ShareKind::Folder,
        "session" => crate::share::ShareKind::Session,
        _ => return None,
    };
    // booleans read back as 0/1 through the engine (`to_zero_value`), so
    // accept either shape rather than failing the row.
    let auto_open = match row.get("auto_open") {
        Some(value) => {
            value.as_bool().unwrap_or(false) || value.as_i64().is_some_and(|flag| flag != 0)
        }
        None => false,
    };
    Some(crate::share::ShareItem {
        share_id: row.get("share_id")?.as_str()?.to_string(),
        kind,
        title: row.get("title")?.as_str()?.to_string(),
        subtitle: row
            .get("subtitle")
            .and_then(Value::as_str)
            .map(str::to_string),
        path: row.get("path").and_then(Value::as_str).map(str::to_string),
        url: row.get("url").and_then(Value::as_str).map(str::to_string),
        mime_type: row
            .get("mime_type")
            .and_then(Value::as_str)
            .map(str::to_string),
        image_dimensions: row
            .get("image_dimensions")
            .and_then(Value::as_str)
            .and_then(|value| serde_json::from_str(value).ok()),
        project_id: row
            .get("project_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        session_id: row
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        machine_id: row
            .get("machine_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        created_at_ms: row.get("created_at_ms")?.as_i64()? as u64,
        auto_open,
    })
}

fn decode_inbox_item_row(row: Value) -> Option<crate::inbox::InboxItem> {
    let kind = match row.get("kind")?.as_str()? {
        "question" => crate::inbox::InboxKind::Question,
        "alert" => crate::inbox::InboxKind::Alert,
        "share" => crate::inbox::InboxKind::Share,
        "update" => crate::inbox::InboxKind::Update,
        _ => return None,
    };
    let muted = match row.get("muted") {
        Some(value) => {
            value.as_bool().unwrap_or(false) || value.as_i64().is_some_and(|flag| flag != 0)
        }
        None => false,
    };
    let payload = match row.get("payload") {
        Some(Value::String(raw)) => serde_json::from_str(raw).ok(),
        Some(value) if !value.is_null() => serde_json::from_value(value.clone()).ok(),
        _ => None,
    };
    let answer_data = match row.get("answer_data") {
        Some(Value::String(raw)) => serde_json::from_str(raw).ok(),
        Some(value) if !value.is_null() => Some(value.clone()),
        _ => None,
    };
    let created_at_ms = row.get("created_at_ms")?.as_i64()? as u64;
    Some(crate::inbox::InboxItem {
        item_id: row.get("item_id")?.as_str()?.to_string(),
        kind,
        thread_key: row
            .get("thread_key")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        thread_title: row
            .get("thread_title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        session_id: row
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        machine_id: row
            .get("machine_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        project_id: row
            .get("project_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        title: row
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        body: row
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        severity: row
            .get("severity")
            .and_then(Value::as_str)
            .map(str::to_string),
        payload,
        created_at_ms,
        read_at_ms: row
            .get("read_at_ms")
            .and_then(Value::as_i64)
            .map(|ms| ms as u64),
        answered_at_ms: row
            .get("answered_at_ms")
            .and_then(Value::as_i64)
            .map(|ms| ms as u64),
        answer: row
            .get("answer")
            .and_then(Value::as_str)
            .map(str::to_string),
        answer_data,
        withdrawn: None,
        muted,
        repeat_count: row.get("repeat_count").and_then(Value::as_i64).unwrap_or(0) as u32,
        last_repeat_ms: row
            .get("last_repeat_ms")
            .and_then(Value::as_i64)
            .map(|ms| ms as u64)
            .unwrap_or(created_at_ms),
        digest: String::new(),
        escalated_at_ms: None,
        escalated_kind: None,
        escalated_ok: None,
    })
}

fn json<T: Serialize>(value: &T) -> Value {
    match serde_json::to_value(value) {
        Ok(value) => value,
        Err(error) => {
            tracing::error!("sync writer: a json column failed to encode: {error}");
            Value::Null
        }
    }
}

fn opt_json<T: Serialize>(value: Option<&T>) -> Value {
    match value {
        Some(value) => json(value),
        None => Value::Null,
    }
}

// ── caller-supplied rows that have no record type of their own ──────────────

pub struct ProjectUpsert<'a> {
    pub project_id: &'a str,
    pub color_slot: i16,
    pub machine_id: &'a str,
    pub name: &'a str,
    pub cwd: &'a str,
    pub git_root: Option<&'a str>,
    pub root_commit: Option<&'a str>,
    pub branch: Option<&'a str>,
    pub head: Option<&'a str>,
    pub scope: &'a str,
}

pub struct MachineUpsert<'a> {
    pub machine_id: &'a str,
    pub label: &'a str,
    pub online: bool,
    pub last_seen_ms: u64,
    pub role: &'a str,
    pub load: Option<crate::machine::MachineLoad>,
    pub retention: Option<&'a crate::retention::RetentionReport>,
    pub legacy_inbox: Option<LegacyInboxProjection<'a>>,
    pub speech_config: Option<&'a crate::config::SpeechConfig>,
    pub messenger_overview: Option<&'a crate::commands::messenger::MessengerOverview>,
    pub task_counts: Option<TaskCounts>,
    pub(crate) launch_admission: Option<super::machine_resources::LaunchAdmission>,
}

/// active tasks by status across this machine's task view, so a board and its
/// badge show exact totals while a device loads only a window of the rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct TaskCounts {
    pub open: usize,
    pub in_progress: usize,
    pub blocked: usize,
    /// blocked, or reported by its owner as needing something or blocked.
    pub waiting_on_owner: usize,
}

/// what the compact task row says about where a task sits. bootstrap rewrites
/// every task before the mirror has computed these, so it passes none and the
/// stored flags stay until the mirror's first tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskListFlags {
    pub active_ancestor: bool,
    /// a device's launch surfaces need this task before any list is opened.
    pub hot: bool,
}

#[derive(serde::Deserialize, serde::Serialize)]
pub struct DashboardMetric {
    pub label: String,
    pub value: String,
}

#[derive(Clone, Copy)]
pub struct LegacyInboxProjection<'a> {
    pub enabled: bool,
    pub session_id: Option<&'a str>,
    pub agent_id: Option<&'a str>,
}

pub struct MachineAgentUpsert<'a> {
    pub machine_agent_id: &'a str,
    pub machine_id: &'a str,
    pub project_id: Option<&'a str>,
    pub agent_key: &'a str,
    pub label: &'a str,
    pub adapter: &'a str,
    pub runners: &'a [String],
    pub available: bool,
    pub config_revision: &'a str,
}

pub struct MachineConfigCatalogUpsert<'a> {
    pub machine_config_catalog_id: &'a str,
    pub machine_id: &'a str,
    pub project_id: Option<&'a str>,
    pub agent_catalog: &'a crate::agents::AgentCatalog,
    pub workflow_catalog: &'a crate::config_engine::WorkflowCatalog,
    pub fleet_configuration: Option<&'a crate::fleet_policies::FleetConfiguration>,
}

pub struct SiteUpsert<'a> {
    pub site_id: &'a str,
    pub session_id: Option<&'a str>,
    pub machine_id: Option<&'a str>,
    pub name: &'a str,
    pub url: &'a str,
    pub origin: &'a str,
    pub status: &'a str,
    pub created_at_ms: u64,
}
