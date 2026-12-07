import { Database } from 'bun:sqlite'
import { expect, test } from 'bun:test'

import {
  initializeCloudSpendGuard,
  inspectCloudSpendBudget,
  reserveCloudSpendBudget,
  resetCloudSpendOverride,
  setCloudSpendOverride,
} from './spend-guard'
import { teamMachineCloudEdgeMutators } from './edge-mutators'
import { initializeTeamMachineCloudSchema } from './schema'

const limits = {
  windowMs: 300,
  windowUnits: 5,
  dayMs: 1_200,
  dayUnits: 8,
}

test('the durable cloud spend guard closes both windows without consuming refused work', async () => {
  const database = new Database(':memory:', { strict: true })
  try {
    initializeCloudSpendGuard(syncSql(database))
    const sql = asyncSql(database)

    await reserveCloudSpendBudget(sql, 3, 10, limits)
    await reserveCloudSpendBudget(sql, 2, 20, limits)
    await expect(reserveCloudSpendBudget(sql, 1, 30, limits)).rejects.toMatchObject({
      name: 'CloudSpendBudgetExceededError',
      details: {
        error: 'cloudSpendBudgetExceeded',
        window: 'fiveMinutes',
        used: 5,
        attempted: 1,
        limit: 5,
        retryAtMs: 300,
      },
    })

    await reserveCloudSpendBudget(sql, 3, 310, limits)
    await expect(reserveCloudSpendBudget(sql, 1, 320, limits)).rejects.toMatchObject({
      details: {
        window: 'day',
        used: 8,
        attempted: 1,
        limit: 8,
        retryAtMs: 1_200,
      },
    })

    await reserveCloudSpendBudget(sql, 5, 1_210, limits)
    const persisted = database
      .query<
        {
          window_units: number
          day_units: number
        },
        []
      >(`SELECT window_units, day_units FROM _agentbus_cloud_spend_guard WHERE id = 1`)
      .get()
    expect(persisted).toEqual({ window_units: 5, day_units: 5 })
  } finally {
    database.close()
  }
})

test('an operator override changes limits without resetting usage', async () => {
  const database = new Database(':memory:', { strict: true })
  try {
    initializeCloudSpendGuard(syncSql(database))
    const sql = asyncSql(database)
    await reserveCloudSpendBudget(sql, 3, 10, limits)
    await setCloudSpendOverride(sql, {
      windowUnits: 7,
      dayUnits: 11,
      updatedAtMs: 20,
      updatedBy: 'owner-machine',
    })
    expect(await inspectCloudSpendBudget(sql, 30)).toMatchObject({
      source: 'operator-override',
      limits: { windowUnits: 7, dayUnits: 11 },
      usage: { windowUnits: 3, dayUnits: 3 },
      updatedAtMs: 20,
      updatedBy: 'owner-machine',
    })
    await reserveCloudSpendBudget(sql, 4, 40)
    await expect(reserveCloudSpendBudget(sql, 1, 50)).rejects.toMatchObject({
      details: { window: 'fiveMinutes', used: 7, limit: 7 },
    })

    await resetCloudSpendOverride(sql)
    expect(await inspectCloudSpendBudget(sql, 60)).toMatchObject({
      source: 'compiled-default',
      limits: { windowUnits: 10_000, dayUnits: 100_000 },
      usage: { windowUnits: 7, dayUnits: 7 },
      updatedAtMs: null,
      updatedBy: null,
    })
  } finally {
    database.close()
  }
})

test('a corrupt spend counter fails closed', async () => {
  const database = new Database(':memory:', { strict: true })
  try {
    database.run(`CREATE TABLE _agentbus_cloud_spend_guard (
      id INTEGER PRIMARY KEY,
      window_started_ms INTEGER NOT NULL,
      window_units INTEGER NOT NULL,
      day_started_ms INTEGER NOT NULL,
      day_units INTEGER NOT NULL
    )`)
    database.run(`INSERT INTO _agentbus_cloud_spend_guard VALUES (1, 0, -1, 0, 0)`)
    const sql = asyncSql(database)
    await expect(reserveCloudSpendBudget(sql, 1, 10, limits)).rejects.toThrow(
      'invalid window_units',
    )
  } finally {
    database.close()
  }
})

test('corrupt spend window boundaries fail closed before resetting counters', async () => {
  for (const column of ['window_started_ms', 'day_started_ms'] as const) {
    const database = new Database(':memory:', { strict: true })
    try {
      initializeCloudSpendGuard(syncSql(database))
      const sql = asyncSql(database)
      await reserveCloudSpendBudget(sql, 5, 10, limits)
      database.run(
        `UPDATE _agentbus_cloud_spend_guard
         SET ${column} = -1
         WHERE id = 1`,
      )

      await expect(reserveCloudSpendBudget(sql, 1, 10, limits)).rejects.toThrow(`invalid ${column}`)
      expect(
        database
          .query<
            {
              window_started_ms: number
              window_units: number
              day_started_ms: number
              day_units: number
            },
            []
          >(
            `SELECT window_started_ms, window_units, day_started_ms, day_units
             FROM _agentbus_cloud_spend_guard WHERE id = 1`,
          )
          .get(),
      ).toEqual({
        window_started_ms: column === 'window_started_ms' ? -1 : 0,
        window_units: 5,
        day_started_ms: column === 'day_started_ms' ? -1 : 0,
        day_units: 5,
      })
    } finally {
      database.close()
    }
  }
})

test('mutually impossible spend window boundaries fail closed before resetting counters', async () => {
  const rows = [
    {
      window_started_ms: 0,
      window_units: 5,
      day_started_ms: 1_200,
      day_units: 5,
    },
    {
      window_started_ms: 1_200,
      window_units: 0,
      day_started_ms: 0,
      day_units: 8,
    },
  ]

  for (const row of rows) {
    const database = new Database(':memory:', { strict: true })
    try {
      initializeCloudSpendGuard(syncSql(database))
      database.run(
        `INSERT INTO _agentbus_cloud_spend_guard (
           id, window_started_ms, window_units, day_started_ms, day_units
         ) VALUES (1, ?, ?, ?, ?)`,
        [row.window_started_ms, row.window_units, row.day_started_ms, row.day_units],
      )
      const sql = asyncSql(database)

      await expect(reserveCloudSpendBudget(sql, 1, 1_210, limits)).rejects.toThrow(
        'inconsistent window boundaries',
      )
      expect(
        database
          .query<
            {
              window_started_ms: number
              window_units: number
              day_started_ms: number
              day_units: number
            },
            []
          >(
            `SELECT window_started_ms, window_units, day_started_ms, day_units
             FROM _agentbus_cloud_spend_guard WHERE id = 1`,
          )
          .get(),
      ).toEqual(row)
    } finally {
      database.close()
    }
  }
})

test('the authoritative batch mutator charges both new work and a replay', async () => {
  const database = new Database(':memory:', { strict: true })
  try {
    initializeTeamMachineCloudSchema(syncSql(database))
    const sql = asyncSql(database)
    const batch = {
      version: 1 as const,
      networkID: 'network-1',
      schemaID: 'agentbus-cloud-v1',
      codecID: 'codec-1',
      sourceID: 'machine-1',
      ackedSeq: 0,
      sequenceEpoch: 1,
      fromSeq: 1,
      throughSeq: 1,
      rows: [
        {
          version: 1 as const,
          seq: 1,
          op: 'del' as const,
          table: 'session',
          key: { id: 'session-1' },
        },
      ],
    }
    const input = {
      args: batch,
      ctx: {
        claims: {
          userID: 'machine-1',
          networkID: 'network-1',
          deviceID: 'machine-1',
          role: 'machine-writer',
          sourceID: 'machine-1',
          codecID: 'codec-1',
        },
      },
      tx: {
        dbTransaction: { wrappedTransaction: sql },
      },
    }

    await teamMachineCloudEdgeMutators['cloud.applyBatch'](input as never)
    await teamMachineCloudEdgeMutators['cloud.applyBatch'](input as never)

    expect(
      database
        .query<{ window_units: number; day_units: number }, []>(
          `SELECT window_units, day_units FROM _agentbus_cloud_spend_guard WHERE id = 1`,
        )
        .get(),
    ).toEqual({ window_units: 2, day_units: 2 })
    expect(
      database
        .query<{ through_seq: number }, []>(
          `SELECT through_seq FROM cloud_source_cursor WHERE source_id = 'machine-1'`,
        )
        .get(),
    ).toEqual({ through_seq: 1 })
  } finally {
    database.close()
  }
})

function syncSql(database: Database) {
  return {
    exec(sql: string, params: readonly unknown[] = []) {
      const result = database.run(sql, params)
      return { changes: result.changes }
    },
    query(sql: string, params: readonly unknown[] = []) {
      return database.query(sql).all(...params) as Record<string, unknown>[]
    },
  }
}

function asyncSql(database: Database) {
  return {
    async exec(sql: string, params: readonly unknown[] = []) {
      const result = database.run(sql, params)
      return { changes: result.changes }
    },
    async query<Row extends Record<string, unknown>>(sql: string, params: readonly unknown[] = []) {
      return database.query(sql).all(...params) as Row[]
    },
  }
}
