import { expect, test } from 'bun:test'
import { Database } from 'bun:sqlite'

import {
  TEAM_MACHINE_CLOUD_COLUMNS,
  teamMachineCloudEdgeSchema,
  createCloudEdgeSchema,
  initializeTeamMachineCloudSchema,
  rotateCloudTablesAside,
} from './schema'
import { teamMachineZeroSchema } from '../../../features/tm/zeroSchema'

const cloudSourceTables = teamMachineZeroSchema.tables as unknown as Parameters<
  typeof createCloudEdgeSchema
>[0]

function syncSql(database: Database) {
  return {
    exec(sql: string, params: readonly unknown[] = []) {
      database.run(sql, [...params])
      return {} as never
    },
    query<T>(sql: string, params: readonly unknown[] = []) {
      return database.query(sql).all(...params) as T[]
    },
  }
}

test('a column added to a synced table is refused until it is classified', () => {
  const withNewColumn = {
    ...cloudSourceTables,
    session: {
      ...cloudSourceTables.session,
      columns: {
        ...cloudSourceTables.session.columns,
        prompt_preview: { type: 'string', optional: true },
      },
    },
  }

  expect(() => createCloudEdgeSchema(withNewColumn, TEAM_MACHINE_CLOUD_COLUMNS)).toThrow(
    /session\.prompt_preview is unclassified/,
  )

  // classifying it as clear is an explicit decision, and only then does it sync
  const classifiedClear = createCloudEdgeSchema(withNewColumn, {
    ...TEAM_MACHINE_CLOUD_COLUMNS,
    session: {
      encrypted: TEAM_MACHINE_CLOUD_COLUMNS.session.encrypted,
      clear: [...TEAM_MACHINE_CLOUD_COLUMNS.session.clear, 'prompt_preview'],
      local: TEAM_MACHINE_CLOUD_COLUMNS.session.local,
    },
  })
  expect(classifiedClear.tables.session.columns.prompt_preview).toEqual({ type: 'string' })

  const classifiedEncrypted = createCloudEdgeSchema(withNewColumn, {
    ...TEAM_MACHINE_CLOUD_COLUMNS,
    session: {
      encrypted: [...TEAM_MACHINE_CLOUD_COLUMNS.session.encrypted, 'prompt_preview'],
      clear: TEAM_MACHINE_CLOUD_COLUMNS.session.clear,
      local: TEAM_MACHINE_CLOUD_COLUMNS.session.local,
    },
  })
  expect(classifiedEncrypted.tables.session.columns.prompt_preview).toEqual({
    type: 'string',
    encrypted: true,
  })

  const classifiedLocal = createCloudEdgeSchema(withNewColumn, {
    ...TEAM_MACHINE_CLOUD_COLUMNS,
    session: {
      encrypted: TEAM_MACHINE_CLOUD_COLUMNS.session.encrypted,
      clear: TEAM_MACHINE_CLOUD_COLUMNS.session.clear,
      local: [...TEAM_MACHINE_CLOUD_COLUMNS.session.local, 'prompt_preview'],
    },
  })
  expect(classifiedLocal.tables.session.columns).not.toHaveProperty('prompt_preview')
})

test('the classification cannot name a column the table does not have', () => {
  expect(() =>
    createCloudEdgeSchema(cloudSourceTables, {
      ...TEAM_MACHINE_CLOUD_COLUMNS,
      session: {
        encrypted: [...TEAM_MACHINE_CLOUD_COLUMNS.session.encrypted, 'removed_column'],
        clear: TEAM_MACHINE_CLOUD_COLUMNS.session.clear,
        local: TEAM_MACHINE_CLOUD_COLUMNS.session.local,
      },
    }),
  ).toThrow(/session columns that do not exist: removed_column/)
})

test('every synced column carries a classification the edge schema honors', () => {
  for (const [tableName, table] of Object.entries(teamMachineCloudEdgeSchema.tables)) {
    const classification =
      TEAM_MACHINE_CLOUD_COLUMNS[tableName as keyof typeof TEAM_MACHINE_CLOUD_COLUMNS]
    const encrypted = new Set<string>(classification.encrypted)
    for (const [columnName, column] of Object.entries(table.columns)) {
      expect({ [`${tableName}.${columnName}`]: Boolean(column.encrypted) }).toEqual({
        [`${tableName}.${columnName}`]: encrypted.has(columnName),
      })
    }
    for (const columnName of classification.local) {
      expect(table.columns).not.toHaveProperty(columnName)
    }
  }
})

test('cloud schema initialization migrates an existing machine route table', () => {
  const database = new Database(':memory:')
  try {
    database.run(`
      CREATE TABLE cloud_machine_route (
        machine_id TEXT PRIMARY KEY,
        tunnel_origin TEXT NOT NULL,
        lan_origins TEXT NOT NULL,
        machine_public_key TEXT NOT NULL,
        encryption_key_fingerprint TEXT NOT NULL,
        online_until_ms REAL NOT NULL,
        updated_at_ms REAL NOT NULL
      )
    `)
    database.run(`
      INSERT INTO cloud_machine_route (
        machine_id,
        tunnel_origin,
        lan_origins,
        machine_public_key,
        encryption_key_fingerprint,
        online_until_ms,
        updated_at_ms
      ) VALUES ('machine-1', 'https://machine.example.com', '[]', 'key', 'fingerprint', 1, 1)
    `)
    initializeTeamMachineCloudSchema(syncSql(database))

    const columns = database
      .query<{ name: string }, []>('PRAGMA table_info("cloud_machine_route")')
      .all()
      .map((column) => column.name)
    expect(columns).not.toContain('lan_origins')
    expect(columns).toContain('tailscale_origins')
    expect(
      database
        .query<{ tailscale_origins: string }, []>(
          'SELECT tailscale_origins, source_head_seq, source_sequence_epoch FROM cloud_machine_route',
        )
        .get(),
    ).toEqual({ tailscale_origins: '[]', source_head_seq: null, source_sequence_epoch: null })
  } finally {
    database.close()
  }
})

test('cloud schema initialization drops local and retired columns from existing tables', () => {
  const database = new Database(':memory:')
  try {
    database.run(`
      CREATE TABLE session (
        id TEXT PRIMARY KEY,
        activity_status TEXT,
        last_action TEXT,
        last_action_ts_ms REAL
      )
    `)
    database.run(`
      CREATE TABLE machine (
        machine_id TEXT PRIMARY KEY,
        context_status TEXT
      )
    `)

    initializeTeamMachineCloudSchema(syncSql(database))

    const sessionColumns = database
      .query<{ name: string }, []>('PRAGMA table_info("session")')
      .all()
      .map((column) => column.name)
    const machineColumns = database
      .query<{ name: string }, []>('PRAGMA table_info("machine")')
      .all()
      .map((column) => column.name)
    expect(sessionColumns).not.toContain('activity_status')
    expect(sessionColumns).not.toContain('last_action')
    expect(sessionColumns).not.toContain('last_action_ts_ms')
    expect(machineColumns).not.toContain('context_status')
  } finally {
    database.close()
  }
})

test('cloud schema initialization rotates a populated projection aside before adding encrypted columns', () => {
  const database = new Database(':memory:')
  try {
    // the one-time projection rebuilds have already run, as in production, so
    // only the new-column path can fire below.
    initializeTeamMachineCloudSchema(syncSql(database))
    // simulate the pre-column shape: the table once lacked these sealed cells.
    database.run('ALTER TABLE machine DROP COLUMN speech_config')
    database.run('ALTER TABLE machine DROP COLUMN messenger_overview')
    database.run(`
      INSERT INTO machine (machine_id, label, online, last_seen_ms, role, load_1m, cores)
      VALUES ('machine-before', 'Before', 1, 1, 'self', 1.5, 8)
    `)

    rotateCloudTablesAside(syncSql(database))
    initializeTeamMachineCloudSchema(syncSql(database))

    // the populated table is preserved verbatim under an archive name instead
    // of dropped: exited history beyond the daemon window cannot be
    // re-mirrored, and dropping it is unrecoverable.
    const archives = database
      .query<{ name: string }, []>(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'machine_archive_%'",
      )
      .all()
      .map((table) => table.name)
    expect(archives).toHaveLength(1)
    expect(
      database.query<{ machine_id: string }, []>(`SELECT machine_id FROM "${archives[0]}"`).all(),
    ).toEqual([{ machine_id: 'machine-before' }])

    database.run(`
      INSERT INTO machine (
        machine_id,
        label,
        online,
        last_seen_ms,
        role,
        battery_percent,
        memory_pressure
      ) VALUES ('machine-after', 'After', 1, 2, 'peer', 73, 'warning')
    `)
    expect(
      database
        .query<
          { machine_id: string; battery_percent: number | null; memory_pressure: string | null },
          []
        >('SELECT machine_id, battery_percent, memory_pressure FROM machine ORDER BY machine_id')
        .all(),
    ).toEqual([
      {
        machine_id: 'machine-after',
        battery_percent: 73,
        memory_pressure: 'warning',
      },
    ])
    // a second initialization is a no-op: the archive is kept, not rotated again.
    initializeTeamMachineCloudSchema(syncSql(database))
    expect(
      database
        .query<{ name: string }, []>(
          "SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'machine_archive_%'",
        )
        .all(),
    ).toHaveLength(1)
  } finally {
    database.close()
  }
})

test('cloud schema initialization preserves message history when the sender column lands', () => {
  const database = new Database(':memory:')
  try {
    database.run(`
      CREATE TABLE message (
        id TEXT PRIMARY KEY,
        session_id TEXT NOT NULL,
        seq REAL NOT NULL,
        kind TEXT NOT NULL,
        title TEXT NOT NULL,
        body TEXT,
        options TEXT,
        status TEXT,
        ts_ms REAL NOT NULL
      )
    `)
    database.run(`
      INSERT INTO message (id, session_id, seq, kind, title, body, options, ts_ms)
      VALUES ('s-old:m1', 's-old', 1, 'message', 'orez-e1.title', 'orez-e1.body', 'orez-e1.options', 1)
    `)

    rotateCloudTablesAside(syncSql(database))
    initializeTeamMachineCloudSchema(syncSql(database))

    const archives = database
      .query<{ name: string }, []>(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'message_archive_%'",
      )
      .all()
      .map((table) => table.name)
    expect(archives).toEqual(['message_archive_sender'])
    // every sealed cell survives verbatim: the archive holds the title, body
    // and options envelopes the old rows carried.
    expect(
      database
        .query<{ id: string; title: string; body: string }, []>(
          `SELECT id, title, body FROM "${archives[0]}"`,
        )
        .all(),
    ).toEqual([{ id: 's-old:m1', title: 'orez-e1.title', body: 'orez-e1.body' }])
    // the live table carries the sender column with no NULL-poisoned rows.
    const liveColumns = database
      .query<{ name: string }, []>('PRAGMA table_info("message")')
      .all()
      .map((column) => column.name)
    expect(liveColumns).toContain('sender')
    expect(database.query('SELECT count(*) AS n FROM message').get()).toEqual({ n: 0 })
  } finally {
    database.close()
  }
})

test('cloud schema initialization migrates the populated pre-config-engine tables', () => {
  const database = new Database(':memory:')
  try {
    initializeTeamMachineCloudSchema(syncSql(database))
    database.run('ALTER TABLE session DROP COLUMN runner_options')
    database.run(`
      INSERT INTO session (
        id,
        machine_id,
        pid,
        command,
        cwd,
        scope,
        harness,
        kind,
        headless,
        state,
        awaiting_answer,
        awaiting_answer_has_options,
        summarize_available
      ) VALUES ('session-before', 'machine-1', 1, '[]', '/tmp', 'test', 'codex', 'worker', 0, 'idle', 0, 0, 1)
    `)
    database.run('DROP TABLE machine_agent')
    database.run(`
      CREATE TABLE machine_agent (
        machine_agent_id TEXT PRIMARY KEY,
        machine_id TEXT NOT NULL,
        agent_key TEXT NOT NULL,
        harness TEXT NOT NULL,
        available INTEGER NOT NULL,
        default_model TEXT,
        default_effort TEXT,
        active_account TEXT,
        default_account TEXT,
        account_ids TEXT NOT NULL
      )
    `)
    database.run(`
      INSERT INTO machine_agent (
        machine_agent_id,
        machine_id,
        agent_key,
        harness,
        available,
        account_ids
      ) VALUES ('machine-1:codex', 'machine-1', 'codex', 'codex', 1, '[]')
    `)

    rotateCloudTablesAside(syncSql(database))
    initializeTeamMachineCloudSchema(syncSql(database))

    expect(
      database.query<{ id: string }, []>(
        "SELECT id FROM session WHERE id = 'session-before'",
      ).get(),
    ).toBeNull()
    expect(
      database.query<
        {
          label: string
          adapter: string
          runners: string
          config_revision: string
        },
        []
      >(`
        SELECT label, adapter, runners, config_revision
        FROM machine_agent
        WHERE machine_agent_id = 'machine-1:codex'
      `).get(),
    ).toEqual({ label: '', adapter: '', runners: '[]', config_revision: '' })
    const machineAgentColumns = database
      .query<{ name: string }, []>('PRAGMA table_info("machine_agent")')
      .all()
      .map((column) => column.name)
    expect(machineAgentColumns).not.toContain('harness')
    expect(machineAgentColumns).not.toContain('account_ids')
  } finally {
    database.close()
  }
})

test('cloud schema initialization rebuilds the one-time unauthenticated encrypted projection', () => {
  const database = new Database(':memory:')
  try {
    initializeTeamMachineCloudSchema(syncSql(database))
    database.run('DELETE FROM _agentbus_cloud_schema_migration')
    const insertSession = database.prepare(`
      INSERT INTO session (
        id,
        machine_id,
        pid,
        command,
        cwd,
        scope,
        harness,
        kind,
        headless,
        state,
        awaiting_answer,
        awaiting_answer_has_options,
        summarize_available,
        runner_options,
        runner_schema
      ) VALUES (?, 'machine-1', 1, 'orez-e1.command', 'orez-e1.cwd', 'orez-e1.scope',
        'codex', 'worker', 0, 'idle', 0, 0, 1, ?, ?)
    `)
    insertSession.run('session-both-poisoned', null, null)
    insertSession.run('session-options-poisoned', null, 'orez-e1.schema')
    insertSession.run('session-schema-poisoned', 'orez-e1.options', null)
    insertSession.run('session-healthy', 'orez-e1.options', 'orez-e1.schema')

    const insertMachine = database.prepare(`
      INSERT INTO machine (
        machine_id,
        label,
        online,
        last_seen_ms,
        role,
        speech_config,
        messenger_overview
      ) VALUES (?, 'orez-e1.label', 1, 1, 'self', ?, ?)
    `)
    insertMachine.run('machine-both-poisoned', null, null)
    insertMachine.run('machine-speech-poisoned', null, 'orez-e1.overview')
    insertMachine.run('machine-overview-poisoned', 'orez-e1.speech', null)
    insertMachine.run('machine-healthy', 'orez-e1.speech', 'orez-e1.overview')

    initializeTeamMachineCloudSchema(syncSql(database))

    expect(database.query<{ id: string }, []>('SELECT id FROM session').all()).toEqual([])
    expect(
      database.query<{ machine_id: string }, []>('SELECT machine_id FROM machine').all(),
    ).toEqual([])
    const before = database.query<{ changes: number }, []>('SELECT total_changes() AS changes').get()
    initializeTeamMachineCloudSchema(syncSql(database))
    const after = database.query<{ changes: number }, []>('SELECT total_changes() AS changes').get()
    expect(after).toEqual(before)
  } finally {
    database.close()
  }
})

test('cloud schema initialization rebuilds the one-time unowned site projection', () => {
  const database = new Database(':memory:')
  try {
    initializeTeamMachineCloudSchema(syncSql(database))
    database.run(
      "DELETE FROM _agentbus_cloud_schema_migration WHERE id = '2026-08-15-owned-site-projection-rebuild-v1'",
    )
    database.run(`
      INSERT INTO site (
        site_id,
        session_id,
        name,
        url,
        origin,
        status,
        created_at_ms
      ) VALUES (
        'site-auto-local-5173',
        'auto-local',
        'orez-e1.name',
        'orez-e1.url',
        'orez-e1.origin',
        'active',
        1
      )
    `)

    initializeTeamMachineCloudSchema(syncSql(database))

    expect(database.query<{ site_id: string }, []>('SELECT site_id FROM site').all()).toEqual([])
    database.run(`
      INSERT INTO site (
        site_id,
        session_id,
        machine_id,
        name,
        url,
        origin,
        status,
        created_at_ms
      ) VALUES (
        'site-auto-machine-1-5173',
        'auto-local',
        'machine-1',
        'orez-e1.name',
        'orez-e1.url',
        'orez-e1.origin',
        'active',
        1
      )
    `)
    initializeTeamMachineCloudSchema(syncSql(database))
    expect(
      database.query<{ machine_id: string }, []>('SELECT machine_id FROM site').get(),
    ).toEqual({ machine_id: 'machine-1' })
  } finally {
    database.close()
  }
})

// A fleet query is `ORDER BY <ts column> DESC LIMIT n`. If the ordering column
// is unindexed SQLite reads the whole table into a temp B-tree to sort it, so
// each evaluation bills every row rather than the n it returns. Every machine
// writer holds these queries live, which is how a 25x cloud write/read step
// change landed on 2026-07-31. Assert the planner can stop at the LIMIT.
test('fleet query orderings plan without a sorting scan', () => {
  const database = new Database(':memory:')
  try {
    initializeTeamMachineCloudSchema(syncSql(database))
    const plan = (sql: string) =>
      database
        .query<{ detail: string }, []>(`EXPLAIN QUERY PLAN ${sql}`)
        .all()
        .map((row) => row.detail)
        .join(' | ')

    // fleetSessions' LIMIT never binds, so an ordered walk would visit every
    // exited row; it must seek only the live state ranges and sort those.
    const fleetSessions = plan(
      "SELECT * FROM session WHERE (state < 'exited' OR state > 'exited') ORDER BY last_state_change_ms DESC LIMIT 4096",
    )
    expect(fleetSessions).not.toContain('SCAN session')
    expect(fleetSessions).toContain('SEARCH session USING INDEX session_state_last_state_change_ms_idx (state<?)')
    expect(fleetSessions).toContain('SEARCH session USING INDEX session_state_last_state_change_ms_idx (state>?)')

    // the roster reads use the session lists' predicates against scalars. like
    // fleetSessions, the live read seeks only the live state ranges (sorting
    // those is accepted) instead of scanning every exited row; the exited read
    // seeks and orders without any sort.
    const rosterLive = plan(
      "SELECT * FROM session_roster WHERE (state < 'exited' OR state > 'exited') ORDER BY last_state_change_ms DESC LIMIT 4096",
    )
    expect(rosterLive).not.toContain('SCAN session_roster')
    expect(rosterLive).toContain(
      'SEARCH session_roster USING INDEX session_roster_state_last_state_change_ms_idx (state<?)',
    )
    expect(rosterLive).toContain(
      'SEARCH session_roster USING INDEX session_roster_state_last_state_change_ms_idx (state>?)',
    )
    const rosterExited = plan(
      "SELECT * FROM session_roster WHERE state = 'exited' AND last_state_change_ms >= 1 ORDER BY last_state_change_ms DESC LIMIT 40",
    )
    expect(`rosterExited: ${rosterExited}`).not.toContain('TEMP B-TREE')
    expect(`rosterExited: ${rosterExited}`).toContain('USING INDEX')

    for (const [label, sql] of [
      [
        'fleetRecentExitedSessions',
        "SELECT * FROM session WHERE state = 'exited' AND last_state_change_ms >= 1 ORDER BY last_state_change_ms DESC LIMIT 512",
      ],
      [
        'fleetMachines',
        'SELECT * FROM machine ORDER BY last_seen_ms DESC LIMIT 128',
      ],
      [
        'fleetMachineRoutes',
        'SELECT * FROM cloud_machine_route ORDER BY updated_at_ms DESC LIMIT 128',
      ],
      ['fleetLoops', 'SELECT * FROM fleet_loop ORDER BY title ASC'],
      [
        'pendingCloudCommandsByMachine',
        "SELECT * FROM cloud_command WHERE machine_id = 'm1' AND state = 'pending' ORDER BY created_at_ms ASC, command_id ASC",
      ],
      // worktree.fleetWorktrees is intentionally absent: LIMIT 8_192 never binds
      // against its ~29 rows (see CLOUD_FLEET_QUERY_INDEXES in schema.ts).
    ] as const) {
      const detail = plan(sql)
      expect(`${label}: ${detail}`).not.toContain('TEMP B-TREE')
      expect(`${label}: ${detail}`).toContain('USING INDEX')
    }
  } finally {
    database.close()
  }
})
