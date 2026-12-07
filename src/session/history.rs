use super::*;
use crate::home_layout::{HISTORY_INDEX, LivePaths};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::os::unix::fs::{DirEntryExt, MetadataExt};

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct HistoryRecord {
    pub path: PathBuf,
    pub archive_inode: Option<u64>,
    pub id: String,
    pub scope: String,
    pub kind: SessionKind,
    pub model: Option<String>,
    pub slug: Option<String>,
    pub harness_session_id: Option<String>,
    /// every native conversation id this session owns, for the native lookup.
    #[serde(default)]
    pub native_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    launch_token_hash: Option<String>,
    pub parent_id: Option<String>,
    pub pid: u32,
    pub started_at_ms: u64,
    pub last_state_change_ms: u64,
    pub exited: bool,
    pub exited_at_ms: Option<u64>,
    pub window_end: u64,
    pub sort_at_ms: u64,
    pub shadowed_wrapper_id: Option<String>,
}

impl HistoryRecord {
    pub fn from_record(record: &SessionRecord, path: PathBuf, archive_inode: Option<u64>) -> Self {
        Self {
            path,
            archive_inode,
            id: record.id.clone(),
            scope: record.scope.clone(),
            kind: record.kind,
            model: record.model.clone(),
            slug: record.slug.clone(),
            harness_session_id: record.harness_session_id.clone(),
            native_ids: native_ids(record),
            launch_token_hash: record
                .launch_token
                .as_ref()
                .filter(|_| archive_inode.is_some() && record.kind != SessionKind::Summarizer)
                .map(|token| crate::crypto::sha256_hex(token.as_bytes())),
            parent_id: record.parent_id.clone(),
            pid: record.pid,
            started_at_ms: record.started_at_ms,
            last_state_change_ms: record.last_state_change_ms,
            exited: matches!(record.state, State::Exited),
            exited_at_ms: record.exited_at_ms,
            window_end: record
                .exited_at_ms
                .unwrap_or(record.last_state_change_ms.max(record.started_at_ms)),
            sort_at_ms: record
                .terminal_detached_at_ms
                .or(record.exited_at_ms)
                .unwrap_or(record.last_state_change_ms.max(record.started_at_ms)),
            shadowed_wrapper_id: hook_settings_parent_id(&record.command),
        }
    }

    pub fn live(&self) -> Result<bool> {
        let path = paths::session_record_paths(&self.scope, &self.id)?.socket;
        Ok(control_socket_is_live(
            &path,
            CONTROL_SOCKET_LIVENESS_CACHE_TTL,
        ))
    }

    pub fn read(&self) -> Result<Option<SessionRecord>> {
        let inode = self
            .archive_inode
            .context("history archive version missing")?;
        match read_record_file_at_inode(&self.path, Some(&self.id), Some(inode)) {
            Ok(record) => Ok(Some(record)),
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .map(std::io::Error::kind)
                    == Some(std::io::ErrorKind::NotFound) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }
}

fn native_ids(record: &SessionRecord) -> Vec<String> {
    let mut ids: Vec<String> = record
        .harness_session_id
        .iter()
        .chain(&record.claude_session_uuids)
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

struct HistoryIndex {
    connection: Connection,
    stamp: Option<ArchiveStamp>,
}

fn sync_indexed_file(
    connection: &Connection,
    directory: &Path,
    path: &Path,
    inode: u64,
    read_budget: Option<usize>,
    reads: &mut usize,
) -> Result<()> {
    *reads += 1;
    if read_budget.is_some_and(|budget| *reads > budget) {
        anyhow::bail!(
            "history index is more than {budget} records behind the archive",
            budget = read_budget.unwrap_or_default()
        );
    }
    let indexed = match read_record_file_at_inode(path, None, Some(inode)) {
        Ok(record) => Ok(HistoryRecord::from_record(
            &record,
            path.to_path_buf(),
            Some(inode),
        )),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
        {
            connection
                .prepare_cached("DELETE FROM archive WHERE path=?1")?
                .execute([path.to_string_lossy()])?;
            return Ok(());
        }
        Err(error) => Err((
            fs::metadata(path)
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(system_time_ms)
                .unwrap_or(u64::MAX),
            format!("{error:#}"),
        )),
    };
    let record = indexed.as_ref().ok();
    connection.prepare_cached(
        "INSERT INTO archive(path,directory,inode,unreadable,metadata,window_end,launch_token_hash)
         VALUES (?1,?2,?3,?4,?5,?6,?7)
         ON CONFLICT(path) DO UPDATE SET directory=excluded.directory,inode=excluded.inode,
           unreadable=excluded.unreadable,metadata=excluded.metadata,
           window_end=excluded.window_end,launch_token_hash=excluded.launch_token_hash",
    )?.execute(params![
        path.to_string_lossy(),
        directory.to_string_lossy(),
        inode as i64,
        indexed.is_err(),
        serde_json::to_string(&indexed)?,
        record.map(|record| sql_ms(record.window_end)),
        record.and_then(|record| record.launch_token_hash.as_deref()),
    ])?;
    connection
        .prepare_cached("DELETE FROM native WHERE path=?1")?
        .execute([path.to_string_lossy()])?;
    if let Some(record) = record {
        let mut insert = connection
            .prepare_cached("INSERT OR IGNORE INTO native(native_id,path) VALUES (?1,?2)")?;
        for native_id in &record.native_ids {
            insert.execute(params![native_id, path.to_string_lossy()])?;
        }
    }
    Ok(())
}

fn sync_directory(
    connection: &Connection,
    directory: &Path,
    journaled: Option<HashSet<PathBuf>>,
    read_budget: Option<usize>,
    reads: &mut usize,
) -> Result<()> {
    let name = directory.to_string_lossy();
    let metadata = match fs::metadata(directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            connection
                .prepare_cached("DELETE FROM directory WHERE path=?1")?
                .execute([name])?;
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    anyhow::ensure!(
        metadata.is_dir(),
        "{} is not a directory",
        directory.display()
    );
    let inode = metadata.ino() as i64;
    let previous: Option<(i64, i64)> = connection
        .prepare_cached("SELECT inode, modified_ns FROM directory WHERE path=?1")?
        .query_row([&name], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;

    if let Some(paths) = journaled
        && previous.is_some_and(|(old, _)| old == inode)
    {
        let mut indexed = connection
            .prepare_cached("SELECT 1 FROM archive WHERE path=?1 AND inode=?2 AND unreadable=0")?;
        let mut remove = connection.prepare_cached("DELETE FROM archive WHERE path=?1")?;
        for path in paths {
            match fs::symlink_metadata(&path) {
                Ok(metadata) => {
                    let inode = metadata.ino();
                    if !indexed.exists(params![path.to_string_lossy(), inode as i64])? {
                        sync_indexed_file(connection, directory, &path, inode, read_budget, reads)?;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    remove.execute([path.to_string_lossy()])?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        // keep the last full directory stamp so it can still detect unjournaled files.
        return Ok(());
    }

    let modified_ns = metadata
        .modified()?
        .duration_since(UNIX_EPOCH)?
        .as_nanos()
        .try_into()?;
    if previous == Some((inode, modified_ns))
        && !connection
            .prepare_cached("SELECT 1 FROM archive WHERE directory=?1 AND unreadable=1 LIMIT 1")?
            .exists([&name])?
    {
        return Ok(());
    }
    if previous.is_some_and(|(old, _)| old != inode) {
        connection
            .prepare_cached("DELETE FROM directory WHERE path=?1")?
            .execute([&name])?;
    }
    connection
        .prepare_cached(
            "INSERT INTO directory(path,inode,modified_ns) VALUES (?1,?2,?3)
         ON CONFLICT(path) DO UPDATE SET inode=excluded.inode,modified_ns=excluded.modified_ns",
        )?
        .execute(params![name, inode, modified_ns])?;
    let mut known = {
        let mut statement = connection.prepare_cached(
            "SELECT path, CASE WHEN unreadable=0 THEN inode END FROM archive WHERE directory=?1",
        )?;
        let rows = statement.query_map([&name], |row| {
            Ok((
                PathBuf::from(row.get::<_, String>(0)?),
                row.get::<_, Option<i64>>(1)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<HashMap<_, _>>>()?
    };
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "json")
            && known.remove(&path).flatten() != Some(entry.ino() as i64)
        {
            sync_indexed_file(
                connection,
                directory,
                &path,
                entry.ino(),
                read_budget,
                reads,
            )?;
        }
    }
    let mut remove = connection.prepare_cached("DELETE FROM archive WHERE path=?1")?;
    for path in known.into_keys() {
        remove.execute([path.to_string_lossy()])?;
    }
    Ok(())
}

fn parse_indexed(metadata: &str) -> Result<std::result::Result<HistoryRecord, (u64, String)>> {
    let record: std::result::Result<HistoryRecord, (u64, String)> = serde_json::from_str(metadata)?;
    if let Ok(record) = &record {
        paths::validate_session_id(&record.id)?;
        paths::validate_scope(&record.scope)?;
    }
    Ok(record)
}

/// the largest number of unseen records an identity lookup reads to catch the
/// index up. a bigger gap means the index is still being built; the lookup
/// answers unknown instead of reading the archive.
const LOOKUP_READ_BUDGET: usize = 256;

impl HistoryIndex {
    fn open(path: &Path) -> Result<Self> {
        let connection = Connection::open(path)?;
        connection.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS directory (
                 path TEXT PRIMARY KEY, inode INTEGER NOT NULL, modified_ns INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS archive (
                 path TEXT PRIMARY KEY,
                 directory TEXT NOT NULL REFERENCES directory(path) ON DELETE CASCADE,
                 inode INTEGER NOT NULL, unreadable INTEGER NOT NULL, metadata TEXT NOT NULL,
                 window_end INTEGER, launch_token_hash TEXT
             );
             CREATE INDEX IF NOT EXISTS archive_directory ON archive(directory);
             CREATE INDEX IF NOT EXISTS archive_unreadable ON archive(directory) WHERE unreadable=1;
             CREATE INDEX IF NOT EXISTS archive_window ON archive(window_end);
             CREATE INDEX IF NOT EXISTS archive_launch_token ON archive(launch_token_hash)
                 WHERE launch_token_hash IS NOT NULL;
             CREATE TABLE IF NOT EXISTS native (
                 native_id TEXT NOT NULL,
                 path TEXT NOT NULL REFERENCES archive(path) ON DELETE CASCADE,
                 PRIMARY KEY (native_id, path)
             ) WITHOUT ROWID;",
        )?;
        Ok(Self {
            connection,
            stamp: None,
        })
    }

    /// sessions that own `native_id`. unknown, never empty, when the index
    /// cannot prove it holds every archived record.
    fn native(&self, native_id: &str) -> Result<Vec<HistoryRecord>> {
        if let Some(directory) = self
            .connection
            .prepare_cached("SELECT directory FROM archive WHERE unreadable=1 LIMIT 1")?
            .query_row([], |row| row.get::<_, String>(0))
            .optional()?
        {
            anyhow::bail!(
                "archive index cannot prove ownership of `{native_id}`: unreadable records in {directory}"
            );
        }
        let mut statement = self.connection.prepare_cached(
            "SELECT archive.metadata FROM native JOIN archive ON archive.path = native.path
             WHERE native.native_id=?1",
        )?;
        let mut records = Vec::new();
        for row in statement.query_map([native_id], |row| row.get::<_, String>(0))? {
            if let Ok(record) = parse_indexed(&row?)? {
                let metadata = fs::metadata(&record.path);
                if !metadata.is_ok_and(|metadata| Some(metadata.ino()) == record.archive_inode) {
                    anyhow::bail!(
                        "archive index cannot prove ownership of `{native_id}`: {} changed",
                        record.path.display()
                    );
                }
                records.push(record);
            }
        }
        Ok(records)
    }

    fn launch(&self, token: &str, cutoff_ms: Option<u64>) -> Result<Option<SessionRecord>> {
        let mut statement = self
            .connection
            .prepare_cached("SELECT metadata FROM archive WHERE launch_token_hash=?1")?;
        let hash = crate::crypto::sha256_hex(token.as_bytes());
        let mut rows = statement.query([hash])?;
        while let Some(row) = rows.next()? {
            let indexed = parse_indexed(row.get_ref(0)?.as_str()?)?
                .ok()
                .context("launch token index points to an unreadable session record")?;
            let metadata =
                fs::metadata(&indexed.path).context("launch archive changed during lookup")?;
            anyhow::ensure!(
                Some(metadata.ino()) == indexed.archive_inode,
                "launch archive changed during lookup"
            );
            let modified = metadata.modified().ok().and_then(system_time_ms);
            if cutoff_ms
                .zip(modified)
                .is_some_and(|(cutoff, modified)| modified < cutoff)
            {
                continue;
            }
            let record = indexed
                .read()?
                .context("launch archive changed during lookup")?;
            anyhow::ensure!(
                record.launch_token.as_deref() == Some(token),
                "launch archive changed during lookup"
            );
            return Ok(Some(record));
        }
        let mut statement = self
            .connection
            .prepare_cached("SELECT metadata FROM archive WHERE unreadable=1")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            if let Err((modified_ms, error)) = parse_indexed(row.get_ref(0)?.as_str()?)?
                && cutoff_ms.is_none_or(|cutoff| modified_ms >= cutoff)
            {
                anyhow::bail!(
                    "cannot confirm launch token absence: unreadable session record: {error}"
                );
            }
        }
        Ok(None)
    }

    fn sync(&mut self, read_budget: Option<usize>) -> Result<()> {
        let root = paths::scopes_dir()?;
        let journal_path = archive_journal_path()?;
        let observed = ArchiveStamp::read(&root, &journal_path);
        let advanced = self
            .stamp
            .zip(observed)
            .and_then(|(previous, next)| previous.advance(next, &journal_path));
        if let Some((_, records)) = &advanced
            && records.is_empty()
            && !self
                .connection
                .prepare_cached("SELECT 1 FROM archive WHERE unreadable=1 LIMIT 1")?
                .exists([])?
        {
            return Ok(());
        }

        // acquire the SQLite writer before reading files, so CLI and daemon
        // scans cannot publish their filesystem snapshots out of order.
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut reads = 0;
        let next = if let Some((stamp, records)) = advanced {
            let mut changes: HashMap<PathBuf, HashSet<PathBuf>> = records
                .into_iter()
                .map(|(scope, ids)| {
                    let directory = root.join(scope).join("sessions");
                    let paths = ids
                        .into_iter()
                        .map(|id| directory.join(format!("{id}.json")))
                        .collect();
                    (directory, paths)
                })
                .collect();
            {
                let mut statement = transaction
                    .prepare_cached("SELECT directory, path FROM archive WHERE unreadable=1")?;
                let mut rows = statement.query([])?;
                while let Some(row) = rows.next()? {
                    let directory = PathBuf::from(row.get_ref(0)?.as_str()?);
                    let path = PathBuf::from(row.get_ref(1)?.as_str()?);
                    changes.entry(directory).or_default().insert(path);
                }
            }
            for (directory, paths) in changes {
                sync_directory(
                    &transaction,
                    &directory,
                    Some(paths),
                    read_budget,
                    &mut reads,
                )?;
            }
            Some(stamp)
        } else {
            let directories: HashSet<_> = archive_scope_dirs(&ScopeFilter {
                scope: None,
                all_scopes: true,
                include_exited: true,
            })?
            .into_iter()
            .map(|scope| scope.join("sessions"))
            .collect();
            let removed = {
                let mut statement = transaction.prepare_cached("SELECT path FROM directory")?;
                let paths =
                    statement.query_map([], |row| Ok(PathBuf::from(row.get::<_, String>(0)?)))?;
                paths.collect::<rusqlite::Result<Vec<_>>>()?
            };
            for directory in removed
                .into_iter()
                .filter(|path| !directories.contains(path))
            {
                transaction.execute(
                    "DELETE FROM directory WHERE path=?1",
                    [directory.to_string_lossy()],
                )?;
            }
            for directory in directories {
                sync_directory(&transaction, &directory, None, read_budget, &mut reads)?;
            }
            observed
        };
        transaction.commit()?;
        self.stamp = next;
        Ok(())
    }

    fn records(
        &mut self,
        filter: ScopeFilter,
        cutoff_ms: Option<u64>,
    ) -> Result<Vec<Arc<HistoryRecord>>> {
        let selected_directory = if !filter.all_scopes {
            filter
                .scope
                .map(|scope| {
                    paths::state_dir().map(|root| root.join("scopes").join(scope).join("sessions"))
                })
                .transpose()?
        } else {
            None
        };
        let mut statement = self.connection.prepare_cached(
            "SELECT metadata FROM archive
             WHERE (?1 IS NULL OR directory=?1)
               AND (unreadable=1 OR ?2 IS NULL OR window_end>=?2)",
        )?;
        let rows = statement.query_map(
            params![
                selected_directory.map(|directory| directory.to_string_lossy().into_owned()),
                cutoff_ms.map(sql_ms)
            ],
            |row| row.get::<_, String>(0),
        )?;
        let mut records = Vec::new();
        for metadata in rows {
            match parse_indexed(&metadata?)? {
                Ok(record)
                    if filter.all_scopes
                        || filter.scope.is_none_or(|scope| scope == record.scope) =>
                {
                    records.push(Arc::new(record))
                }
                Ok(_) => {}
                Err((modified_ms, error))
                    if cutoff_ms.is_none_or(|cutoff| modified_ms >= cutoff) =>
                {
                    anyhow::bail!("incomplete history index: {error}")
                }
                Err(_) => {}
            }
        }
        Ok(records)
    }
}

fn sql_ms(ms: u64) -> i64 {
    i64::try_from(ms).unwrap_or(i64::MAX)
}

static INDEX: LazyLock<Mutex<Option<(PathBuf, HistoryIndex)>>> = LazyLock::new(Default::default);

static PREPARING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn with_index<T>(
    read_budget: Option<usize>,
    read: impl FnOnce(&mut HistoryIndex) -> Result<T>,
) -> Result<T> {
    let layout = LivePaths::acquire()?;
    let path = layout.path(HISTORY_INDEX)?;
    let mut cached = INDEX.lock().expect("history index lock poisoned");
    if !layout.can_cache_database() {
        let mut index = HistoryIndex::open(&path)?;
        index.sync(read_budget)?;
        return read(&mut index);
    }
    if cached.as_ref().is_none_or(|(opened, _)| *opened != path) {
        *cached = Some((path.clone(), HistoryIndex::open(&path)?));
    }
    let index = &mut cached.as_mut().expect("history index initialized").1;
    index.sync(read_budget)?;
    read(index)
}

pub(crate) fn records(
    filter: ScopeFilter,
    cutoff_ms: Option<u64>,
) -> Result<Vec<Arc<HistoryRecord>>> {
    if PREPARING.load(std::sync::atomic::Ordering::Acquire) {
        anyhow::bail!("session history index is preparing; history is not available yet");
    }
    with_index(None, |index| index.records(filter, cutoff_ms))
}

/// archived sessions that own a harness-native conversation id, answered from
/// the index without reading the archive.
pub(crate) fn native_matches(native_id: &str) -> Result<Vec<HistoryRecord>> {
    if PREPARING.load(std::sync::atomic::Ordering::Acquire) {
        anyhow::bail!("session history index is preparing; native ownership is unknown");
    }
    with_index(Some(LOOKUP_READ_BUDGET), |index| index.native(native_id))
}

pub(super) fn launch_match(token: &str, cutoff_ms: Option<u64>) -> Result<Option<SessionRecord>> {
    if PREPARING.load(std::sync::atomic::Ordering::Acquire) {
        anyhow::bail!("session history index is preparing; launch outcome is unknown");
    }
    with_index(None, |index| index.launch(token, cutoff_ms))
}

pub(crate) fn prepare_in_background() {
    PREPARING.store(true, std::sync::atomic::Ordering::Release);
    tokio::spawn(async {
        let result = tokio::task::spawn_blocking(|| with_index(None, |_| Ok(()))).await;
        PREPARING.store(false, std::sync::atomic::Ordering::Release);
        match result {
            Ok(Ok(())) => tracing::info!("session history index is ready"),
            Ok(Err(error)) => tracing::error!("history index is unavailable: {error:#}"),
            Err(error) => tracing::error!("history index preparation failed: {error}"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_index_persists_and_tracks_rewrites_removals_and_unreadable_files() {
        let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        let root = paths::state_dir().unwrap();
        let record = |id: &str, scope: &str, ended: u64| -> SessionRecord {
            serde_json::from_value(serde_json::json!({
                "id": id, "pid": 1, "command": ["test"], "cwd": "/tmp/history-index",
                "scope": scope, "harness": "codex", "state": "exited", "started_at_ms": 1,
                "exited_at_ms": ended, "socket_path": "/tmp/unused.sock",
                "pty_log_path": "/tmp/unused.log", "events_path": "/tmp/unused.jsonl",
                "summary_path": "/tmp/unused.md"
            }))
            .unwrap()
        };
        let first = paths::archived_record_path("index-a", "history-first").unwrap();
        let second = paths::archived_record_path("index-b", "history-second").unwrap();
        let mut launched = record("history-first", "index-a", 100);
        launched.launch_token = Some("lt-history-first".into());
        write_record_at(&first, &launched).unwrap();
        write_record_at(&second, &record("history-second", "index-b", 200)).unwrap();
        let index_path = root.join("history-index.v3.sqlite");
        let count = |index: &mut HistoryIndex| {
            index
                .connection
                .query_row(
                    "SELECT COUNT(*) FROM archive WHERE unreadable=0",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap() as usize
        };
        let indexed = |index: &mut HistoryIndex, id: &str| {
            index
                .records(
                    ScopeFilter {
                        scope: None,
                        all_scopes: true,
                        include_exited: true,
                    },
                    None,
                )
                .unwrap()
                .into_iter()
                .find(|record| record.id == id)
                .unwrap()
        };
        let mut index = HistoryIndex::open(&index_path).unwrap();
        index.sync(None).unwrap();
        assert_eq!(count(&mut index), 2);
        let reads = record_file_reads_on_this_thread();
        index.sync(Some(0)).unwrap();
        assert!(index.launch("lt-no-session", None).unwrap().is_none());
        assert_eq!(record_file_reads_on_this_thread(), reads);
        drop(index);
        let mut index = HistoryIndex::open(&index_path).unwrap();
        index.sync(None).unwrap();
        assert_eq!(count(&mut index), 2);
        assert_eq!(record_file_reads_on_this_thread(), reads);
        assert_eq!(
            index.launch("lt-history-first", None).unwrap().unwrap().id,
            "history-first"
        );
        assert!(
            index
                .launch("lt-history-first", Some(u64::MAX))
                .unwrap()
                .is_none()
        );
        let snapshot = indexed(&mut index, "history-first");
        launched.exited_at_ms = Some(300);
        launched.launch_token = Some("lt-history-replacement".into());
        write_record_at(&first, &launched).unwrap();
        let reads = record_file_reads_on_this_thread();
        index.sync(Some(1)).unwrap();
        assert_eq!(record_file_reads_on_this_thread(), reads + 1);
        assert!(index.launch("lt-history-first", None).unwrap().is_none());
        assert_eq!(indexed(&mut index, "history-first").window_end, 300);
        assert!(snapshot.read().is_err());
        remove_archived_record("index-b", "history-second").unwrap();
        index.sync(None).unwrap();
        assert_eq!(count(&mut index), 1);
        let broken = first.with_file_name("history-broken.json");
        fs::write(&broken, b"{broken").unwrap();
        journal_archived_id("history-broken", Some("index-a")).unwrap();
        index.sync(None).unwrap();
        assert!(index.launch("lt-no-session", None).is_err());
        assert_eq!(
            index
                .launch("lt-history-replacement", None)
                .unwrap()
                .unwrap()
                .id,
            "history-first"
        );
        assert!(
            index
                .records(
                    ScopeFilter {
                        scope: None,
                        all_scopes: true,
                        include_exited: true
                    },
                    None
                )
                .is_err()
        );
        assert!(
            index
                .records(
                    ScopeFilter {
                        scope: None,
                        all_scopes: true,
                        include_exited: true
                    },
                    Some(u64::MAX)
                )
                .unwrap()
                .is_empty()
        );
        assert_eq!(count(&mut index), 1);
        fs::write(
            &broken,
            serde_json::to_vec(&record("history-broken", "index-a", 400)).unwrap(),
        )
        .unwrap();
        index.sync(None).unwrap();
        assert_eq!(count(&mut index), 2);
        drop(index);
        let mut index = HistoryIndex::open(&index_path).unwrap();
        index.sync(None).unwrap();
        assert_eq!(count(&mut index), 2);
        let mut owner = record("history-owner", "index-b", 500);
        owner.harness_session_id = Some(" native-one ".to_string());
        owner.claude_session_uuids = vec!["native-two".to_string()];
        write_record_at(
            &paths::archived_record_path("index-b", "history-owner").unwrap(),
            &owner,
        )
        .unwrap();
        assert!(index.sync(Some(0)).is_err());
        index.sync(Some(1)).unwrap();
        for id in ["native-one", "native-two"] {
            let found = index.native(id).unwrap();
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].id, "history-owner");
        }
        assert!(index.native("native-three").unwrap().is_empty());
        drop(index);
        let mut index = HistoryIndex::open(&index_path).unwrap();
        index.sync(Some(0)).unwrap();
        assert_eq!(index.native("native-one").unwrap().len(), 1);
        fs::write(
            broken.with_file_name("history-broken-again.json"),
            b"{broken",
        )
        .unwrap();
        index.stamp.as_mut().unwrap().scanned_at -= ARCHIVE_STAMP_REUSE;
        index.sync(Some(1)).unwrap();
        assert!(index.native("native-one").is_err());
    }
}
