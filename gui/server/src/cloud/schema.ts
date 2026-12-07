import type { ZeroSchemaConfig } from 'limesync'
import type { SyncSql } from 'limesync/cloudflare/sync'

import {
  canonicalCloudManifestJSON,
  TEAM_MACHINE_CLOUD_COLUMNS,
  TEAM_MACHINE_CLOUD_SCHEMA_ID,
} from '../../../features/tm/encryption/cloudManifestColumns'
import {
  retiredCloudColumns,
  createTeamMachineCloudManifest,
} from '../../../features/tm/encryption/cloudManifestRuntime'
import { teamMachineZeroSchema } from '../../../features/tm/zeroSchema'
import { CLOUD_MACHINE_LEASE_INTERVAL_MS } from '../../../features/tm/cloud/controlProtocol'
import { initializeCloudSpendGuard } from './spend-guard'

export {
  TEAM_MACHINE_CLOUD_COLUMNS,
  TEAM_MACHINE_CLOUD_SCHEMA_ID,
  canonicalCloudManifestJSON,
} from '../../../features/tm/encryption/cloudManifestColumns'
export { createTeamMachineCloudManifest } from '../../../features/tm/encryption/cloudManifestRuntime'

/**
 * The manifest hash the network mutator serves at `GET /<networkID>/cloud-manifest` and the
 * deploy gate compares against the build. SHA-256 hex over
 * `canonicalCloudManifestJSON`, via WebCrypto so it runs in workerd without a
 * Node import. The deploy's local hash uses `node:crypto` over the same bytes;
 * the isolated-edge manifest test pins that agreement.
 */
export async function teamMachineCloudManifestHash(): Promise<string> {
  const digest = await crypto.subtle.digest(
    'SHA-256',
    new TextEncoder().encode(canonicalCloudManifestJSON()),
  )
  return [...new Uint8Array(digest)].map((byte) => byte.toString(16).padStart(2, '0')).join('')
}

// evaluated at module load, so an unclassified column takes the edge Worker
// down at startup instead of shipping plaintext to Cloudflare.
export const teamMachineCloudEdgeSchema = createCloudEdgeSchema(
  teamMachineZeroSchema.tables as unknown as Readonly<Record<string, SourceTable>>,
  TEAM_MACHINE_CLOUD_COLUMNS,
)

// Every machine writer holds the fleet queries in
// MACHINE_WRITER_FLEET_STANDING_QUERIES live, and each one is `ORDER BY <ts column> DESC LIMIT n`. Without an index on
// that column SQLite reads the whole table and sorts it into a temp B-tree
// before applying the LIMIT, so an evaluation bills every row in the table
// rather than the n it returns. These indexes let the ordered walk stop at the
// LIMIT. Every writer re-evaluates its standing queries on each relevant edge
// write, so one missing index is paid once per writer per write, which is how
// the Agentbus guard run 37530621214 billed 1.3B rowsRead against 840k rowsWritten.
//
// Deliberately absent: `worktree.last_active_ms`. fleetWorktrees is
// `LIMIT 8_192` against 29 rows, so the limit never binds, the index would never
// let the walk stop early, and it would only add write cost on every worktree
// update. Add it if worktree ever approaches the limit.
//
// Deliberately absent: `session.last_state_change_ms` alone. Every session
// query filters on state, and fleetSessions reads live rows as two state
// ranges. Given an ordered index, SQLite walks it to skip the sort and visits
// every exited row too, because LIMIT 4096 never binds; each pull after a live
// session change then billed the whole session history (about 1.15 rows per
// session). The composite below seeks only live rows and sorts those.
const CLOUD_FLEET_QUERY_INDEXES = Object.freeze([
  // session.fleetSessions seeks the two live state ranges; fleetRecentExitedSessions
  // seeks `state = 'exited'` then ranges and orders on last_state_change_ms.
  Object.freeze({ table: 'session', columns: Object.freeze(['state', 'last_state_change_ms']) }),
  // session_roster is not a standing fleet query, but remote readers pull the
  // same state-filtered recency ordering (mobileSessionRoster), so its pulls
  // seek and stop at the limit instead of sorting the whole roster per pull.
  Object.freeze({
    table: 'session_roster',
    columns: Object.freeze(['state', 'last_state_change_ms']),
  }),
  // machine.fleetMachines orders by recency; without this the evaluation sorts
  // the whole machine table per writer per machine write.
  Object.freeze({ table: 'machine', columns: Object.freeze(['last_seen_ms']) }),
  // cloudMachineRoute.fleetMachineRoutes is re-evaluated on every route
  // heartbeat (one per machine per 15s), so the sort is paid fleet-wide.
  Object.freeze({ table: 'cloud_machine_route', columns: Object.freeze(['updated_at_ms']) }),
  // fleetLoop.fleetLoops has no LIMIT at all, so the temp B-tree sort is paid
  // in full on every loop claim, heartbeat, and finish.
  Object.freeze({ table: 'fleet_loop', columns: Object.freeze(['title']) }),
  Object.freeze({ table: 'fleet_task', columns: Object.freeze(['updated_at']) }),
  // fleetTask.fleetTasksPage walks one project's tasks by id.
  Object.freeze({ table: 'fleet_task', columns: Object.freeze(['project', 'id']) }),
  // cloudCommand.pendingCloudCommandsByMachine filters one machine's pending
  // commands then orders them. The composite seeks the filter and walks the
  // order; without it every command write sorts the whole command history
  // (terminal rows are retained) per subscribed writer.
  Object.freeze({
    table: 'cloud_command',
    columns: Object.freeze(['machine_id', 'state', 'created_at_ms', 'command_id']),
  }),
])

const CLOUD_SCHEMA_MIGRATIONS_TABLE = '_agentbus_cloud_schema_migration'
export const CLOUD_TASK_WRITE_PAUSE_TABLE = '_agentbus_cloud_task_write_pause'
const ENCRYPTED_PROJECTION_REBUILD_MIGRATION = '2026-08-14-encrypted-projection-rebuild-v2'
const OWNED_SITE_PROJECTION_REBUILD_MIGRATION = '2026-08-15-owned-site-projection-rebuild-v1'

// every statement here that is not a CREATE or an index makes the host scan all
// number cells in the database twice (see rotateCloudTablesAside). add new
// migrations that rewrite or rename populated tables there, not here.
const CLOUD_COLUMN_DEFAULTS: Readonly<Record<string, string>> = {
  'cloud_machine_route.tailscale_origins': " DEFAULT '[]'",
  'cloud_machine_route.interval_ms': ` DEFAULT ${CLOUD_MACHINE_LEASE_INTERVAL_MS}`,
  'machine_agent.label': " DEFAULT ''",
  'machine_agent.adapter': " DEFAULT ''",
  'machine_agent.runners': " DEFAULT '[]'",
  'machine_agent.config_revision': " DEFAULT ''",
}

export function initializeTeamMachineCloudSchema(sql: SyncSql) {
  sql.exec(`CREATE TABLE IF NOT EXISTS ${CLOUD_TASK_WRITE_PAUSE_TABLE}
    (id INTEGER PRIMARY KEY CHECK (id = 1))`)
  sql.exec(
    `CREATE TABLE IF NOT EXISTS ${quoteIdentifier(CLOUD_SCHEMA_MIGRATIONS_TABLE)} (` +
      'id TEXT PRIMARY KEY)',
  )
  const encryptedProjectionRebuildApplied = sql.query<{ id: string }>(
    `SELECT id FROM ${quoteIdentifier(CLOUD_SCHEMA_MIGRATIONS_TABLE)} WHERE id = ?`,
    [ENCRYPTED_PROJECTION_REBUILD_MIGRATION],
  )
  if (encryptedProjectionRebuildApplied.length === 0) {
    // These tables are mirrors of durable machine state. Rebuilding them is a
    // constant-size DDL operation; deleting every poisoned row exceeded the
    // Durable Object CPU limit before the migration could commit.
    sql.exec('DROP TABLE IF EXISTS "session"')
    sql.exec('DROP TABLE IF EXISTS "machine"')
    sql.exec(
      `INSERT INTO ${quoteIdentifier(CLOUD_SCHEMA_MIGRATIONS_TABLE)} (id) VALUES (?)`,
      [ENCRYPTED_PROJECTION_REBUILD_MIGRATION],
    )
  }
  const ownedSiteProjectionRebuildApplied = sql.query<{ id: string }>(
    `SELECT id FROM ${quoteIdentifier(CLOUD_SCHEMA_MIGRATIONS_TABLE)} WHERE id = ?`,
    [OWNED_SITE_PROJECTION_REBUILD_MIGRATION],
  )
  if (ownedSiteProjectionRebuildApplied.length === 0) {
    // early site projections could omit machine_id. such a row cannot pass
    // ownership validation even for deletion, so it permanently blocks the
    // machine writer's ordered outbox. sites mirror live daemon state and are
    // republished after the table is rebuilt.
    sql.exec('DROP TABLE IF EXISTS "site"')
    sql.exec(
      `INSERT INTO ${quoteIdentifier(CLOUD_SCHEMA_MIGRATIONS_TABLE)} (id) VALUES (?)`,
      [OWNED_SITE_PROJECTION_REBUILD_MIGRATION],
    )
  }
  for (const [tableName, table] of Object.entries(teamMachineCloudEdgeSchema.tables)) {
    const source = teamMachineZeroSchema.tables[
      tableName as keyof typeof teamMachineZeroSchema.tables
    ] as unknown as SourceTable
    const columns = Object.entries(table.columns).map(([columnName, column]) => {
      const sourceColumn = source.columns[columnName as keyof typeof source.columns]
      const physicalType =
        column.type === 'number' ? 'REAL' : column.type === 'boolean' ? 'INTEGER' : 'TEXT'
      const required = sourceColumn && !sourceColumn.optional ? ' NOT NULL' : ''
      const primary = table.primaryKey.includes(columnName) ? ' PRIMARY KEY' : ''
      return {
        name: columnName,
        create: `${quoteIdentifier(columnName)} ${physicalType}${required}${primary}`,
        add: `${quoteIdentifier(columnName)} ${physicalType}${required}`,
        encrypted: column.encrypted === true,
      }
    })
    const createTable =
      `CREATE TABLE IF NOT EXISTS ${quoteIdentifier(tableName)} (` +
      `${columns.map((column) => column.create).join(', ')})`
    sql.exec(createTable)
    const existingColumns = new Set(
      sql
        .query<{ name: string }>(`PRAGMA table_info(${quoteIdentifier(tableName)})`)
        .map((column) => column.name),
    )
    // a newly-added encrypted column would materialize NULL over every sealed
    // row, and the column codec rejects a stored NULL as plaintext. the table
    // is rotated aside before the host starts (rotateCloudTablesAside); reaching
    // here means that step did not run.
    const unrotated = columns.filter((column) => column.encrypted && !existingColumns.has(column.name))
    if (unrotated.length > 0) {
      throw new Error(
        `cloud table ${tableName} lacks encrypted columns ${unrotated.map((column) => column.name).join(', ')}; rotateCloudTablesAside must run before initialization`,
      )
    }
    const classification = TEAM_MACHINE_CLOUD_COLUMNS[
      tableName as keyof typeof TEAM_MACHINE_CLOUD_COLUMNS
    ]
    for (const columnName of [
      ...classification.local,
      ...retiredCloudColumns(classification),
    ]) {
      if (!existingColumns.has(columnName)) continue
      sql.exec(
        `ALTER TABLE ${quoteIdentifier(tableName)} DROP COLUMN ${quoteIdentifier(columnName)}`,
      )
      existingColumns.delete(columnName)
    }
    for (const column of columns) {
      if (existingColumns.has(column.name)) continue
      if (table.primaryKey.includes(column.name)) {
        throw new Error(
          `cloud table ${tableName} is missing primary key column ${column.name}; rebuild it explicitly`,
        )
      }
      const defaultValue = CLOUD_COLUMN_DEFAULTS[`${tableName}.${column.name}`] ?? ''
      sql.exec(`ALTER TABLE ${quoteIdentifier(tableName)} ADD COLUMN ${column.add}${defaultValue}`)
      existingColumns.add(column.name)
    }
  }
  for (const { table, columns } of CLOUD_FLEET_QUERY_INDEXES) {
    const name = `${table}_${columns.join('_')}_idx`
    const ordered = columns.map((column) => `${quoteIdentifier(column)} DESC`).join(', ')
    sql.exec(
      `CREATE INDEX IF NOT EXISTS ${quoteIdentifier(name)} ON ${quoteIdentifier(table)} (${ordered})`,
    )
  }
  initializeCloudSpendGuard(sql)
}

export type CloudColumnClassification = Readonly<
  Record<
    string,
    {
      readonly encrypted: readonly string[]
      readonly clear: readonly string[]
      readonly local: readonly string[]
      readonly retired?: readonly string[]
    }
  >
>

/**
 * Builds the edge schema from an explicit per-column classification. A column
 * the classification does not mention is a hard failure: silently treating it
 * as clear would ship it to Cloudflare in plaintext.
 */
export function createCloudEdgeSchema(
  source: Readonly<Record<string, SourceTable>>,
  classification: CloudColumnClassification,
): ZeroSchemaConfig {
  const tables: Record<string, ZeroSchemaConfig['tables'][string]> = {}
  for (const [tableName, columnRoles] of Object.entries(classification)) {
    const sourceTable = source[tableName]
    if (!sourceTable) {
      throw new Error(`cloud schema table ${tableName} is missing from Team Machine Zero`)
    }
    const encrypted = new Set(columnRoles.encrypted)
    const clear = new Set(columnRoles.clear)
    const local = new Set(columnRoles.local)
    const retired = new Set(retiredCloudColumns(columnRoles))
    const unclassified = Object.keys(sourceTable.columns).filter(
      (columnName) =>
        !encrypted.has(columnName) && !clear.has(columnName) && !local.has(columnName),
    )
    if (unclassified.length > 0) {
      throw new Error(
        `cloud column ${tableName}.${unclassified.join(`, ${tableName}.`)} is unclassified: ` +
          'add it to the encrypted, clear, or local list in cloudManifestColumns.ts. ' +
          'An unclassified column is never shipped to the cloud in the clear.',
      )
    }
    const missing = [...encrypted, ...clear, ...local].filter(
      (columnName) => !(columnName in sourceTable.columns),
    )
    if (missing.length > 0) {
      throw new Error(
        `cloud classification names ${tableName} columns that do not exist: ${missing.join(', ')}`,
      )
    }
    const stillPresent = [...retired].filter(
      (columnName) => columnName in sourceTable.columns,
    )
    if (stillPresent.length > 0) {
      throw new Error(
        `cloud classification retires ${tableName} columns that still exist: ${stillPresent.join(', ')}`,
      )
    }
    // A local-only Zero table still belongs in the client publication and the
    // owner store, but it has no cloud projection at all. Keeping it out of
    // the edge schema also preserves the rule that every cloud table has a
    // routable primary key and at least one projected column.
    if (Object.keys(sourceTable.columns).every((columnName) => local.has(columnName))) {
      continue
    }
    const localPrimaryKeys = sourceTable.primaryKey.filter((columnName) => local.has(columnName))
    if (localPrimaryKeys.length > 0) {
      throw new Error(
        `cloud table ${tableName} cannot keep primary key columns local: ${localPrimaryKeys.join(', ')}`,
      )
    }
    tables[tableName] = {
      columns: Object.fromEntries(
        Object.entries(sourceTable.columns)
          .filter(([columnName]) => !local.has(columnName))
          .map(([columnName, column]) => [
            columnName,
            {
              type: column.type,
              ...(encrypted.has(columnName) ? { encrypted: true as const } : {}),
            },
          ]),
      ),
      primaryKey: sourceTable.primaryKey,
    }
  }
  return { schemaID: TEAM_MACHINE_CLOUD_SCHEMA_ID, tables }
}

function quoteIdentifier(value: string) {
  return `"${value.replaceAll('"', '""')}"`
}

/**
 * Moves a populated table aside when the edge schema gains an encrypted column,
 * so the new column never materializes NULLs over sealed history and history is
 * never deleted. The host's initialization cannot do this itself: any statement
 * in it that is not a CREATE or an index makes the host scan every number cell
 * in the database before and after (`engine_invalid_number_cells`), and at
 * production size that scan alone exceeded the Durable Object CPU limit and
 * wedged the object on every boot (a8a12ade, 2026-11-05; reproduced locally at
 * 330k rows: 53-100s of init versus 0.8s when only CREATE statements run).
 * Rename and trigger removal rewrite no cell, so they run on the raw storage
 * before the host constructor starts, and initialization then only creates the
 * fresh table. The rename is metadata-only and the archive keeps every sealed
 * cell verbatim for later recovery; nothing serves it (it is outside the client
 * schema, its indexes are detached so the fresh table reuses the fleet index
 * names, and its sync triggers are removed because trigger names are global
 * and engine initialization reinstalls tracking on the replacement).
 * Idempotent: a current table is untouched.
 */
export function rotateCloudTablesAside(sql: SyncSql) {
  // drop the obsolete index before host initialization can trigger a cell scan.
  sql.exec('DROP INDEX IF EXISTS "session_last_state_change_ms_idx"')
  const taken = new Set(
    sql
      .query<{ name: string }>(`SELECT name FROM sqlite_master WHERE type = 'table'`)
      .map((table) => table.name),
  )
  for (const [tableName, table] of Object.entries(teamMachineCloudEdgeSchema.tables)) {
    if (!taken.has(tableName)) continue
    const existingColumns = new Set(
      sql
        .query<{ name: string }>(`SELECT name FROM pragma_table_info(?)`, [tableName])
        .map((column) => column.name),
    )
    const addedColumns = Object.entries(table.columns)
      .filter(([columnName, column]) => column.encrypted === true && !existingColumns.has(columnName))
      .map(([columnName]) => columnName)
    if (addedColumns.length === 0) {
      // an ADD COLUMN inside host initialization also triggers the cell scan
      const source = teamMachineZeroSchema.tables[
        tableName as keyof typeof teamMachineZeroSchema.tables
      ] as unknown as SourceTable
      for (const [columnName, column] of Object.entries(table.columns)) {
        if (existingColumns.has(columnName) || table.primaryKey.includes(columnName)) continue
        const physicalType =
          column.type === 'number' ? 'REAL' : column.type === 'boolean' ? 'INTEGER' : 'TEXT'
        const sourceColumn = source.columns[columnName]
        const required = sourceColumn && !sourceColumn.optional ? ' NOT NULL' : ''
        const defaultValue = CLOUD_COLUMN_DEFAULTS[`${tableName}.${columnName}`] ?? ''
        sql.exec(
          `ALTER TABLE ${quoteIdentifier(tableName)} ADD COLUMN ${quoteIdentifier(columnName)} ${physicalType}${required}${defaultValue}`,
        )
      }
      continue
    }
    const stem = `${tableName}_archive_${addedColumns.join('_')}`
    let archive = stem
    for (let suffix = 2; taken.has(archive); suffix += 1) archive = `${stem}_${suffix}`
    taken.add(archive)
    sql.exec(`ALTER TABLE ${quoteIdentifier(tableName)} RENAME TO ${quoteIdentifier(archive)}`)
    const detached = sql.query<{ type: string; name: string }>(
      `SELECT type, name FROM sqlite_master WHERE tbl_name = ? AND ((type = 'index' AND name NOT LIKE 'sqlite_autoindex%') OR type = 'trigger')`,
      [archive],
    )
    for (const object of detached) {
      sql.exec(`DROP ${object.type === 'index' ? 'INDEX' : 'TRIGGER'} ${quoteIdentifier(object.name)}`)
    }
  }
}

type SourceTable = {
  readonly columns: Readonly<Record<string, { readonly type: string; readonly optional: boolean }>>
  readonly primaryKey: readonly string[]
}
