// the Zero schema, and the SQLite DDL derived from it.
//
// `gui/features/tm/zeroSchema.ts` is the single source of truth for the
// data model. `gui/scripts/generate-team-machine-zero-schema.ts` serializes it into
// `zero-schema.json` next to this file, and BOTH the engine's table metadata
// (`Tables::from_zero_schema`) and every `CREATE TABLE` / `ADD COLUMN` below
// are derived from that one document. No column name is restated in Rust, so
// the two cannot drift.
//
// key order in that file is load-bearing: `sync-native` enables serde_json's
// `preserve_order` and cargo unifies features across the build, so a
// `serde_json::Value` object iterates in FILE order, and `Tables` preserves
// that order deliberately for snapshot row and column emission. Sorting the
// generated file would silently reorder every table and column away from the
// TypeScript declaration order.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use serde_json::Value;

use sync_core::{SqlValue, SyncDb};

pub const ZERO_SCHEMA_JSON: &str = include_str!("zero-schema.json");

const EXITED_TIMELINE_DDL: &str = "CREATE TABLE IF NOT EXISTS _tm_exited_timeline (
    session_id TEXT PRIMARY KEY,
    exited_at_ms INTEGER NOT NULL,
    fingerprint TEXT NOT NULL
) WITHOUT ROWID";

const SESSION_RETENTION_DDL: [&str; 4] = [
    "CREATE TABLE IF NOT EXISTS _tm_archived_worker (
        id TEXT PRIMARY KEY, parent_id TEXT NOT NULL, started_at_ms INTEGER
    ) WITHOUT ROWID",
    "CREATE INDEX IF NOT EXISTS _tm_worker_parent ON _tm_archived_worker(parent_id)",
    "CREATE TABLE IF NOT EXISTS _tm_session_retention (initialized INTEGER PRIMARY KEY)",
    "CREATE TABLE IF NOT EXISTS _tm_session_retention_prune (id INTEGER PRIMARY KEY, finished_ms INTEGER NOT NULL)",
];

const MUTATION_JOURNAL_DDL: &str = "CREATE TABLE IF NOT EXISTS _tm_mutation_journal (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    actor TEXT NOT NULL,
    name TEXT NOT NULL,
    args TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'queued'
)";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CloudColumnRole {
    Cloud,
    Local,
}

struct CloudColumnRoles {
    cloud: HashSet<String>,
    local: HashSet<String>,
}

static CLOUD_COLUMN_ROLES: OnceLock<Result<HashMap<String, CloudColumnRoles>, String>> =
    OnceLock::new();

/// Classify one projected column from the generated copy of
/// `TEAM_MACHINE_CLOUD_COLUMNS`.
///
/// The TypeScript manifest stays the only handwritten list. The daemon reads
/// its generated copy here so local-only fields never enter the outbox or its
/// published-row hash, while an unknown producer column fails closed.
pub(super) fn cloud_column_role(table: &str, column: &str) -> Result<CloudColumnRole, String> {
    let roles = CLOUD_COLUMN_ROLES
        .get_or_init(parse_cloud_column_roles)
        .as_ref()
        .map_err(Clone::clone)?;
    let table_roles = roles
        .get(table)
        .ok_or_else(|| format!("zero-schema.json: cloud table `{table}` is unclassified"))?;
    if table_roles.cloud.contains(column) {
        return Ok(CloudColumnRole::Cloud);
    }
    if table_roles.local.contains(column) {
        return Ok(CloudColumnRole::Local);
    }
    Err(format!(
        "zero-schema.json: cloud column `{table}.{column}` is unclassified"
    ))
}

fn parse_cloud_column_roles() -> Result<HashMap<String, CloudColumnRoles>, String> {
    let schema = parse()?;
    let tables = schema
        .get("cloudColumns")
        .and_then(Value::as_object)
        .ok_or("zero-schema.json: `cloudColumns` must be an object")?;
    tables
        .iter()
        .map(|(table, roles)| {
            let read = |role: &str| -> Result<HashSet<String>, String> {
                roles
                    .get(role)
                    .and_then(Value::as_array)
                    .ok_or_else(|| {
                        format!("zero-schema.json: cloud table `{table}`.{role} must be an array")
                    })?
                    .iter()
                    .map(|column| {
                        column.as_str().map(str::to_string).ok_or_else(|| {
                            format!(
                                "zero-schema.json: cloud table `{table}`.{role} must name strings"
                            )
                        })
                    })
                    .collect()
            };
            let encrypted = read("encrypted")?;
            let clear = read("clear")?;
            let local = read("local")?;
            if encrypted
                .iter()
                .any(|column| clear.contains(column) || local.contains(column))
                || clear.iter().any(|column| local.contains(column))
            {
                return Err(format!(
                    "zero-schema.json: cloud table `{table}` assigns a column more than one role"
                ));
            }
            Ok((
                table.clone(),
                CloudColumnRoles {
                    cloud: encrypted.into_iter().chain(clear).collect(),
                    local,
                },
            ))
        })
        .collect()
}

/// The schema's identity, handed to the engine as its `initialize_version`.
///
/// The engine keeps this in a durable `_zsync_app_init` row and re-runs
/// `install` exactly when it changes, so a table or column added to
/// `zeroSchema.ts` can never be silently skipped on an existing store. That is
/// the failure mode of the abandoned `6ca50ac0` attempt, whose
/// `install_app_tables` returned early whenever the `session` table already
/// existed.
///
/// Hashes only the local schema id and tables from the parsed document. Cloud
/// column roles share the generated artifact with Rust but do not change local
/// SQLite DDL, so editing those roles must not rerun local store installation.
/// Reformatting the generated file also does not look like a schema change.
pub fn fingerprint(schema: &Value) -> String {
    let install_schema = serde_json::json!({
        "schemaID": schema.get("schemaID"),
        "tables": schema.get("tables"),
        "sqliteIndexes": schema.get("sqliteIndexes"),
        "localTimeline": EXITED_TIMELINE_DDL,
        "sessionRetention": SESSION_RETENTION_DDL,
        "mutationJournal": MUTATION_JOURNAL_DDL,
    });
    let canonical =
        serde_json::to_string(&install_schema).expect("a serde_json::Value always serializes");
    crate::crypto::sha256_hex(canonical.as_bytes())
}

pub fn parse() -> Result<Value, String> {
    serde_json::from_str(ZERO_SCHEMA_JSON)
        .map_err(|error| format!("src/sync/zero-schema.json is not valid json: {error}"))
}

pub fn health_payload() -> Result<Value, String> {
    let schema = parse()?;
    let fingerprint = schema
        .get("clientFingerprint")
        .and_then(Value::as_str)
        .ok_or("zero-schema.json: `clientFingerprint` must be a string")?;
    let tables = schema
        .get("publicationTables")
        .and_then(Value::as_array)
        .ok_or("zero-schema.json: `publicationTables` must be an array")?;

    Ok(serde_json::json!({
        "ok": true,
        "schema": {
            "fingerprint": fingerprint,
            "tables": tables,
            "publication": {
                "tables": tables,
                "extra_tables": [],
                "missing_tables": [],
                "missing_columns": [],
                "compatible": true,
                "error": null,
            },
        },
    }))
}

/// Bring one namespace's application tables up to the declared schema.
///
/// Runs inside the engine's initialize transaction, before it installs its own
/// `_zsync_*` schema and the change-log triggers. Creates whatever is missing
/// and adds whatever columns a table has gained. It never drops or rewrites a
/// column. Most of the sync store is a derived read model, but pending account
/// actions in its journal must survive any rebuild.
pub fn install(db: &mut dyn SyncDb, schema: &Value) -> Result<(), String> {
    exec(db, EXITED_TIMELINE_DDL)?;
    exec(db, MUTATION_JOURNAL_DDL)?;
    for statement in SESSION_RETENTION_DDL {
        exec(db, statement)?;
    }
    let tables = schema
        .get("tables")
        .and_then(Value::as_object)
        .ok_or("zero-schema.json: `tables` must be an object")?;

    for (table, spec) in tables {
        let columns = declared_columns(table, spec)?;
        let existing = existing_columns(db, table)?;

        if existing.is_empty() {
            let primary_key = primary_key(table, spec)?;
            let body = columns
                .iter()
                .map(column_ddl)
                .chain(std::iter::once(format!(
                    "PRIMARY KEY ({})",
                    primary_key
                        .iter()
                        .map(|column| quoted(column))
                        .collect::<Vec<_>>()
                        .join(", ")
                )))
                .collect::<Vec<_>>()
                .join(", ");
            // deliberately not `IF NOT EXISTS`: this branch already proved the
            // table is absent, so a collision here is a real surprise and
            // should fail loudly rather than be swallowed.
            exec(db, &format!("CREATE TABLE {} ({body})", quoted(table)))?;
            continue;
        }

        for column in columns
            .iter()
            .filter(|column| !existing.iter().any(|name| name == column.name))
        {
            exec(
                db,
                &format!(
                    "ALTER TABLE {} ADD COLUMN {}",
                    quoted(table),
                    column_ddl(column)
                ),
            )?;
        }
    }

    let indexes = schema
        .get("sqliteIndexes")
        .and_then(Value::as_object)
        .ok_or("zero-schema.json: `sqliteIndexes` must be an object")?;
    for (table, definitions) in indexes {
        let spec = tables
            .get(table)
            .ok_or_else(|| format!("zero-schema.json: indexed table `{table}` is not declared"))?;
        let declared: HashSet<&str> = declared_columns(table, spec)?
            .into_iter()
            .map(|column| column.name)
            .collect();
        let definitions = definitions
            .as_array()
            .ok_or_else(|| format!("zero-schema.json: indexes for `{table}` must be an array"))?;
        for columns in definitions {
            let columns = columns.as_array().ok_or_else(|| {
                format!("zero-schema.json: each index for `{table}` must be an array")
            })?;
            if columns.is_empty() {
                return Err(format!(
                    "zero-schema.json: an index for `{table}` names no columns"
                ));
            }
            let columns = columns
                .iter()
                .map(|column| {
                    let column = column.as_str().ok_or_else(|| {
                        format!("zero-schema.json: an index for `{table}` must name strings")
                    })?;
                    if !declared.contains(column) {
                        return Err(format!(
                            "zero-schema.json: index for `{table}` names unknown column `{column}`"
                        ));
                    }
                    Ok(column)
                })
                .collect::<Result<Vec<_>, String>>()?;
            let name = format!("idx_{table}_{}", columns.join("_"));
            exec(
                db,
                &format!(
                    "CREATE INDEX IF NOT EXISTS {} ON {} ({})",
                    quoted(&name),
                    quoted(table),
                    columns
                        .iter()
                        .map(|column| quoted(column))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )?;
        }
    }

    Ok(())
}

struct Column<'a> {
    name: &'a str,
    ty: &'a str,
    optional: bool,
}

fn declared_columns<'a>(table: &str, spec: &'a Value) -> Result<Vec<Column<'a>>, String> {
    spec.get("columns")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("zero-schema.json: table `{table}`.columns must be an object"))?
        .iter()
        .map(|(name, column)| {
            Ok(Column {
                name,
                ty: column.get("type").and_then(Value::as_str).ok_or_else(|| {
                    format!("zero-schema.json: column `{table}.{name}`.type must be a string")
                })?,
                // an absent `optional` means required, matching Zero's own
                // column builder default.
                optional: column
                    .get("optional")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            })
        })
        .collect()
}

fn primary_key<'a>(table: &str, spec: &'a Value) -> Result<Vec<&'a str>, String> {
    let key: Vec<&str> = spec
        .get("primaryKey")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("zero-schema.json: table `{table}`.primaryKey must be an array"))?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    if key.is_empty() {
        return Err(format!(
            "zero-schema.json: table `{table}`.primaryKey must name at least one column"
        ));
    }
    Ok(key)
}

// one renderer for both `CREATE TABLE` and `ALTER TABLE ADD COLUMN`. the
// `DEFAULT` is what makes them the same statement fragment: SQLite refuses to
// add a NOT NULL column without one, and the type's zero value matches the
// convention the durable projection uses (`not null default ''`).
// a row that lands on a default is re-projected by the daemon on its next
// write, because the daemon is the write authority and this store is derived.
fn column_ddl(column: &Column<'_>) -> String {
    let mut ddl = format!("{} {}", quoted(column.name), sqlite_type(column.ty));
    if !column.optional {
        ddl.push_str(" NOT NULL DEFAULT ");
        ddl.push_str(zero_value(column.ty));
    }
    ddl
}

// unknown types fall to TEXT on purpose: `ZeroColumnType::from_type_str` maps
// anything it does not recognise to String, and the DDL has to agree with the
// engine's own reading of the same column rather than reject it separately.
fn sqlite_type(ty: &str) -> &'static str {
    match ty {
        "number" | "boolean" => "INTEGER",
        _ => "TEXT",
    }
}

fn zero_value(ty: &str) -> &'static str {
    match ty {
        "number" | "boolean" => "0",
        "json" => "'null'",
        _ => "''",
    }
}

fn existing_columns(db: &mut dyn SyncDb, table: &str) -> Result<Vec<String>, String> {
    Ok(db
        .query(
            "SELECT name FROM pragma_table_info(?)",
            &[SqlValue::Text(table.to_string())],
        )
        .map_err(|error| format!("reading columns of `{table}`: {}", error.0))?
        .iter()
        .filter_map(|row| match row.values.first() {
            Some(SqlValue::Text(name)) => Some(name.clone()),
            _ => None,
        })
        .collect())
}

fn exec(db: &mut dyn SyncDb, sql: &str) -> Result<(), String> {
    db.exec(sql, &[])
        .map_err(|error| format!("{sql}: {}", error.0))
}

// `Tables::from_zero_schema` rejects any name that is not a plain SQL
// identifier, and `SyncEngine::open` runs it before this module reaches any
// DDL. quoting is the barrier that does not depend on that ordering holding.
pub(super) fn quoted(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::fingerprint;

    #[test]
    fn local_store_fingerprint_ignores_cloud_classification_metadata() {
        let schema = serde_json::json!({
            "schemaID": "zero-schema-v1",
            "clientFingerprint": "client-a",
            "publicationTables": ["session"],
            "cloudColumns": { "session": { "clear": ["id"] } },
            "sqliteIndexes": {},
            "tables": {
                "session": {
                    "columns": { "id": { "type": "string" } },
                    "primaryKey": ["id"]
                }
            }
        });
        let different_cloud_roles = serde_json::json!({
            "schemaID": "zero-schema-v1",
            "clientFingerprint": "client-b",
            "publicationTables": ["session"],
            "cloudColumns": { "session": { "encrypted": ["id"] } },
            "sqliteIndexes": {},
            "tables": schema["tables"].clone()
        });
        assert_eq!(fingerprint(&schema), fingerprint(&different_cloud_roles));

        let mut different_local_schema = schema.clone();
        different_local_schema["tables"]["session"]["columns"]["title"] =
            serde_json::json!({ "type": "string", "optional": true });
        assert_ne!(fingerprint(&schema), fingerprint(&different_local_schema));

        let mut different_indexes = schema.clone();
        different_indexes["sqliteIndexes"]["session"] = serde_json::json!([["id"]]);
        assert_ne!(fingerprint(&schema), fingerprint(&different_indexes));
    }
}
