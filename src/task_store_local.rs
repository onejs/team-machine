use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::BufReader;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, TransactionBehavior, params};
use serde::de::{Error as _, SeqAccess, Visitor};
use tokio::sync::watch;

use crate::fleet::{
    FleetTask, TaskGetQuery, TaskListQuery, TaskListResponse, TaskPutOutcome, TaskPutRequest,
};

const DB_NAME: &str = "fleet-tasks.sqlite3";
const PAGE_ROWS: usize = 24;
const PAGE_BYTES: usize = 3 * 1024 * 1024;
const COLUMNS: &str = "id, project, version, status, claimed_by, updated_at, record";
const UPSERT: &str = "INSERT INTO fleet_task
    (id, project, version, status, claimed_by, updated_at, record) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
    ON CONFLICT(id) DO UPDATE SET project = excluded.project, version = excluded.version,
        status = excluded.status, claimed_by = excluded.claimed_by, updated_at = excluded.updated_at,
        record = excluded.record";

pub(crate) struct LocalTaskStore {
    db: Mutex<TaskDatabase>,
    changed: watch::Sender<()>,
    instance_id: String,
}

struct TaskDatabase {
    connection: Connection,
    custody: HashMap<String, Vec<String>>,
    custody_version: Option<i64>,
}

pub(crate) fn local_store() -> Result<Arc<LocalTaskStore>> {
    type CachedStore = Option<(std::path::PathBuf, Arc<LocalTaskStore>)>;
    static STORE: LazyLock<Mutex<CachedStore>> = LazyLock::new(|| Mutex::new(None));
    let path = database_path()?;
    let mut store = STORE.lock().expect("local task store initialization");
    if let Some((cached_path, opened)) = store.as_ref()
        && *cached_path == path
    {
        return Ok(Arc::clone(opened));
    }
    let opened = Arc::new(LocalTaskStore::open(&path)?);
    *store = Some((path, Arc::clone(&opened)));
    Ok(opened)
}

fn database_path() -> Result<std::path::PathBuf> {
    Ok(crate::paths::state_dir()?.join(DB_NAME))
}

fn connect(path: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .with_context(|| format!("open {}", path.display()))?;
    db.busy_timeout(Duration::from_secs(2))?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.pragma_update(None, "synchronous", "FULL")?;
    Ok(db)
}

pub(crate) fn import(source: Option<&Path>) -> Result<usize> {
    ensure!(
        crate::federation::Network::load()?.is_none(),
        "initialize the task store on the coordinator"
    );
    ensure!(
        !crate::task_store::uses_local_authority()?,
        "initialize the task store before enabling tasks.store: zero"
    );
    let input = source
        .map(|path| File::open(path).with_context(|| format!("open {}", path.display())))
        .transpose()?;
    initialize(&database_path()?, input.map(BufReader::new))
}

fn initialize(path: &Path, input: Option<impl std::io::Read>) -> Result<usize> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("create {}", path.display()))?;
    let mut db = connect(path)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: u32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    ensure!(version <= 1, "unknown local task database format {version}");
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS fleet_task (
                id TEXT PRIMARY KEY NOT NULL,
                project TEXT NOT NULL,
                version INTEGER NOT NULL,
                status TEXT NOT NULL,
                claimed_by TEXT,
                updated_at INTEGER NOT NULL,
                record TEXT NOT NULL
            );",
    )?;
    let count = if let Some(input) = input {
        let mut decoder = serde_json::Deserializer::from_reader(input);
        let count = serde::de::Deserializer::deserialize_seq(&mut decoder, ImportTasks(&tx))?;
        decoder.end()?;
        ensure!(
            count > 0,
            "cloud task export is empty; use --empty for a new board"
        );
        let stored: usize =
            tx.query_row("SELECT count(*) FROM fleet_task", [], |row| row.get(0))?;
        ensure!(
            count == stored,
            "cloud task export does not cover the whole local store"
        );
        count
    } else {
        ensure!(version == 0, "local task store is already initialized");
        0
    };
    tx.pragma_update(None, "user_version", 1)?;
    tx.commit()?;
    Ok(count)
}

struct ImportTasks<'a>(&'a Connection);

impl<'de> Visitor<'de> for ImportTasks<'_> {
    type Value = usize;

    fn expecting(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        output.write_str("an exported array of fleet tasks")
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut rows: S) -> Result<usize, S::Error> {
        let mut count = 0;
        let mut previous_id = String::new();
        let mut upsert = self.0.prepare_cached(UPSERT).map_err(S::Error::custom)?;
        while let Some(task) = rows.next_element::<FleetTask>()? {
            if task.id <= previous_id || task.version == 0 || task.project.is_empty() {
                return Err(S::Error::custom(format!(
                    "invalid exported task {}",
                    task.id
                )));
            }
            let record = crate::tasks::parse(&task.record).map_err(S::Error::custom)?;
            if record.id != task.id {
                return Err(S::Error::custom(format!(
                    "task {} record id differs",
                    task.id
                )));
            }
            let current = read_task(self.0, &task.id).map_err(S::Error::custom)?;
            match current {
                Some(current) if current.version > task.version => {
                    return Err(S::Error::custom(format!(
                        "task {} is newer locally at version {}",
                        task.id, current.version
                    )));
                }
                Some(current) if current.version == task.version => {
                    if current != task {
                        return Err(S::Error::custom(format!(
                            "different records for {} at version {}",
                            task.id, task.version
                        )));
                    }
                }
                _ => {
                    upsert
                        .execute(params![
                            task.id,
                            task.project,
                            task.version,
                            task.status,
                            task.claimed_by,
                            task.updated_at,
                            task.record,
                        ])
                        .map_err(S::Error::custom)?;
                }
            }
            previous_id = task.id;
            count += 1;
        }
        Ok(count)
    }
}

impl LocalTaskStore {
    fn open(path: &Path) -> Result<Self> {
        let db = connect(path)?;
        let version: u32 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
        ensure!(
            version == 1,
            "local task store has not been initialized (format {version})"
        );
        // reject skipped rows from the index without reading their task bodies.
        db.execute_batch(
            "CREATE INDEX IF NOT EXISTS fleet_task_project_list
                 ON fleet_task (project, id, updated_at, status);
             DROP INDEX IF EXISTS fleet_task_project_id;",
        )?;
        Ok(Self {
            db: Mutex::new(TaskDatabase {
                connection: db,
                custody: HashMap::new(),
                custody_version: None,
            }),
            changed: watch::channel(()).0,
            instance_id: crate::headless_cli::generate_uuid_v4(),
        })
    }

    pub(crate) fn get_sync(&self, id: &str) -> Result<Option<FleetTask>> {
        let db = self.db.lock().expect("local task database");
        Ok(read_task(&db.connection, id)?)
    }

    pub(crate) async fn get(
        self: &Arc<Self>,
        query: TaskGetQuery,
        timeout: Duration,
    ) -> Result<Option<FleetTask>> {
        let mut changed = self.changed.subscribe();
        let wait = async {
            loop {
                let id = query.id.clone();
                let store = Arc::clone(self);
                let task = tokio::task::spawn_blocking(move || store.get_sync(&id)).await??;
                if query
                    .after_version
                    .is_none_or(|version| task.as_ref().is_some_and(|task| task.version > version))
                {
                    return Ok(task);
                }
                changed.changed().await?;
            }
        };
        match tokio::time::timeout(timeout, wait).await {
            Ok(result) => result,
            Err(_) if query.after_version.is_some() => Ok(None),
            Err(error) => Err(error).context("local task read timed out"),
        }
    }

    pub(crate) fn custody_paths(&self) -> Result<Vec<String>> {
        let mut db = self.db.lock().expect("local task database");
        let TaskDatabase {
            connection,
            custody,
            custody_version,
        } = &mut *db;
        // an import on another connection invalidates the whole projection.
        let data_version = connection.pragma_query_value(None, "data_version", |row| row.get(0))?;
        if *custody_version != Some(data_version) {
            let mut statement = connection.prepare(
                "SELECT id, record FROM fleet_task WHERE status NOT IN ('done', 'canceled')",
            )?;
            let mut rows = statement.query([])?;
            let mut by_task = HashMap::new();
            while let Some(row) = rows.next()? {
                let paths = crate::task_custody::declared_paths(row.get_ref(1)?.as_str()?);
                if !paths.is_empty() {
                    by_task.insert(row.get(0)?, paths);
                }
            }
            *custody = by_task;
            *custody_version = Some(data_version);
        }
        let mut paths: Vec<String> = custody.values().flatten().cloned().collect();
        paths.sort_unstable();
        paths.dedup();
        Ok(paths)
    }

    pub(crate) fn list(&self, query: &TaskListQuery) -> Result<TaskListResponse> {
        let db = self.db.lock().expect("local task database");
        let project_filter = if query.project.is_some() {
            " AND project = ?5"
        } else {
            ""
        };
        let mut statement = db.connection.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM fleet_task
             WHERE id > ?1 AND (updated_at >= ?2 OR (?3 AND status NOT IN ('done', 'canceled'))){project_filter}
             ORDER BY id LIMIT ?4"
        ))?;
        let after = query.after.as_deref().unwrap_or_default();
        let limit = PAGE_ROWS + 1;
        let mut rows = match query.project.as_deref() {
            Some(project) => {
                statement.query(params![after, query.since, query.open, limit, project])?
            }
            None => statement.query(params![after, query.since, query.open, limit])?,
        };
        let mut tasks = Vec::new();
        let mut bytes = 0;
        let mut more = false;
        while let Some(row) = rows.next()? {
            let task = task_row(row)?;
            bytes += serde_json::to_vec(&task)?.len() + 1;
            if tasks.len() == PAGE_ROWS || (!tasks.is_empty() && bytes > PAGE_BYTES) {
                more = true;
                break;
            }
            tasks.push(task);
        }
        Ok(TaskListResponse {
            version: crate::fleet::VERSION,
            instance_id: self.instance_id.clone(),
            tasks,
            more,
        })
    }

    pub(crate) fn put(&self, request: &TaskPutRequest) -> Result<TaskPutOutcome> {
        ensure!(
            request.record.len() <= crate::task_store::MAX_RECORD_BYTES,
            "task record exceeds the size limit"
        );
        let record = crate::tasks::parse(&request.record)?;
        ensure!(
            !request.id.is_empty()
                && !request.project.is_empty()
                && record.id == request.id
                && record.status.as_str() == request.status
                && record.updated_at == request.updated_at
                && record.claimed_by == request.claimed_by,
            "task record does not match its metadata"
        );
        let mut db = self.db.lock().expect("local task database");
        let tx = db
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = read_task(&tx, &request.id)?;
        if current.as_ref().map_or(0, |task| task.version) != request.base_version {
            return Ok(TaskPutOutcome::Conflict { current });
        }
        let task_version = request
            .base_version
            .checked_add(1)
            .context("task version overflow")?;
        tx.execute(
            UPSERT,
            params![
                request.id,
                request.project,
                task_version,
                request.status,
                request.claimed_by,
                request.updated_at,
                request.record,
            ],
        )?;
        tx.commit()?;
        if db.custody_version.is_some() {
            let paths = if record.status.is_terminal() {
                Vec::new()
            } else {
                crate::task_custody::declared_paths(&request.record)
            };
            if paths.is_empty() {
                db.custody.remove(&request.id);
            } else {
                db.custody.insert(request.id.clone(), paths);
            }
        }
        self.changed.send_replace(());
        Ok(TaskPutOutcome::Committed { task_version })
    }
}

fn task_row(row: &Row<'_>) -> rusqlite::Result<FleetTask> {
    Ok(FleetTask {
        id: row.get(0)?,
        project: row.get(1)?,
        version: row.get(2)?,
        status: row.get(3)?,
        claimed_by: row.get(4)?,
        updated_at: row.get(5)?,
        record: row.get(6)?,
    })
}

fn read_task(db: &Connection, id: &str) -> rusqlite::Result<Option<FleetTask>> {
    db.prepare_cached(&format!("SELECT {COLUMNS} FROM fleet_task WHERE id = ?1"))?
        .query_row([id], task_row)
        .optional()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custody_paths_follow_committed_task_versions() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(DB_NAME);
        initialize(&path, None::<File>).unwrap();
        let store = LocalTaskStore::open(&path).unwrap();
        let put = |store: &LocalTaskStore, id: &str, base_version, status: &str, body: &str| {
            let updated_at = base_version + 1;
            store
                .put(&TaskPutRequest {
                    id: id.into(),
                    project: "project".into(),
                    base_version,
                    status: status.into(),
                    claimed_by: None,
                    updated_at,
                    record: format!(
                        "---\nid: {id}\ntitle: Example\nstatus: {status}\ncreated_at: 1\nupdated_at: {updated_at}\n---\n{body}\n"
                    ),
                })
                .unwrap()
        };
        put(
            &store,
            "task-a",
            0,
            "open",
            "/volume/task/original /volume/task/shared",
        );
        put(&store, "task-b", 0, "blocked", "/volume/task/shared");
        assert_eq!(
            store.custody_paths().unwrap(),
            ["/volume/task/original", "/volume/task/shared"]
        );
        assert!(matches!(
            put(&store, "task-a", 0, "done", ""),
            TaskPutOutcome::Conflict { .. }
        ));
        assert_eq!(
            store.custody_paths().unwrap(),
            ["/volume/task/original", "/volume/task/shared"]
        );
        put(&store, "task-a", 1, "open", "/volume/task/updated");
        assert_eq!(
            store.custody_paths().unwrap(),
            ["/volume/task/shared", "/volume/task/updated"]
        );
        put(&store, "task-b", 1, "done", "/volume/task/shared");
        assert_eq!(store.custody_paths().unwrap(), ["/volume/task/updated"]);
        let reopened = LocalTaskStore::open(&path).unwrap();
        assert_eq!(reopened.custody_paths().unwrap(), ["/volume/task/updated"]);
        put(&reopened, "task-a", 2, "open", "/volume/task/external");
        assert_eq!(store.custody_paths().unwrap(), ["/volume/task/external"]);
    }
}
