import { closeSync, chmodSync, mkdirSync, openSync } from 'node:fs'
import { dirname, isAbsolute } from 'node:path'

import { Database } from 'bun:sqlite'

import {
  CAPABILITY_REPLAY_CAPACITY,
  parseCapabilityGrant,
  type CapabilityGrantV1,
  type CapabilityReplayStore,
} from '../../../features/tm/cloud/capabilityGrant'
import {
  CAPABILITY_GRANT_LEDGER_RETENTION_MS,
  type CapabilityGrantLedger,
} from '../../../features/tm/cloud/capabilityMiddleware'

export type SQLiteCapabilityStateStore = CapabilityReplayStore &
  CapabilityGrantLedger & {
    close(): void
  }

export function createSQLiteCapabilityStateStore(options: {
  path: string
  capacity?: number
  now?: () => number
}): SQLiteCapabilityStateStore {
  if (!isAbsolute(options.path)) throw new Error('capability replay database path must be absolute')
  const capacity = options.capacity ?? CAPABILITY_REPLAY_CAPACITY
  const now = options.now ?? Date.now
  if (!Number.isSafeInteger(capacity) || capacity < 1 || capacity > CAPABILITY_REPLAY_CAPACITY) {
    throw new Error('invalid capability replay database capacity')
  }

  mkdirSync(dirname(options.path), { recursive: true, mode: 0o700 })
  closeSync(openSync(options.path, 'a', 0o600))
  chmodSync(options.path, 0o600)

  const database = new Database(options.path, { create: true, strict: true })
  database.exec('PRAGMA busy_timeout = 5000')
  database.exec('PRAGMA synchronous = FULL')
  database.exec(`
    CREATE TABLE IF NOT EXISTS capability_replay (
      grant_mac TEXT NOT NULL,
      nonce TEXT NOT NULL,
      replay_until_ms INTEGER NOT NULL,
      PRIMARY KEY (grant_mac, nonce)
    ) WITHOUT ROWID
  `)
  const replayColumns = database
    .query('PRAGMA table_info(capability_replay)')
    .all() as Array<{ name: string }>
  if (!replayColumns.some(({ name }) => name === 'replay_until_ms')) {
    database.exec(`
      BEGIN IMMEDIATE;
      ALTER TABLE capability_replay RENAME TO capability_replay_legacy;
      CREATE TABLE capability_replay (
        grant_mac TEXT NOT NULL,
        nonce TEXT NOT NULL,
        replay_until_ms INTEGER NOT NULL,
        PRIMARY KEY (grant_mac, nonce)
      ) WITHOUT ROWID;
      INSERT INTO capability_replay (grant_mac, nonce, replay_until_ms)
        SELECT grant_mac, nonce, issued_at_ms + 120000 FROM capability_replay_legacy;
      DROP TABLE capability_replay_legacy;
      COMMIT;
    `)
  }
  database.exec(`
    CREATE TABLE IF NOT EXISTS capability_clock (
      singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
      high_water_ms INTEGER NOT NULL
    ) WITHOUT ROWID
  `)
  database.exec('INSERT OR IGNORE INTO capability_clock (singleton, high_water_ms) VALUES (1, 0)')
  database.exec(`
    CREATE TABLE IF NOT EXISTS capability_grant (
      command_id TEXT PRIMARY KEY,
      grant_json TEXT NOT NULL,
      retain_until_ms INTEGER NOT NULL
    ) WITHOUT ROWID
  `)

  const find = database.query(
    'SELECT 1 AS present FROM capability_replay WHERE grant_mac = ? AND nonce = ?',
  )
  const count = database.query('SELECT COUNT(*) AS count FROM capability_replay')
  const insert = database.query(
    'INSERT INTO capability_replay (grant_mac, nonce, replay_until_ms) VALUES (?, ?, ?)',
  )
  const prune = database.query('DELETE FROM capability_replay WHERE replay_until_ms <= ?')
  const readClock = database.query(
    'SELECT high_water_ms FROM capability_clock WHERE singleton = 1',
  )
  const writeClock = database.query(
    'UPDATE capability_clock SET high_water_ms = ? WHERE singleton = 1',
  )
  const findGrant = database.query(
    'SELECT grant_json FROM capability_grant WHERE command_id = ?',
  )
  const countGrants = database.query('SELECT COUNT(*) AS count FROM capability_grant')
  const insertGrant = database.query(
    'INSERT OR IGNORE INTO capability_grant (command_id, grant_json, retain_until_ms) VALUES (?, ?, ?)',
  )
  const pruneGrants = database.query(
    'DELETE FROM capability_grant WHERE retain_until_ms < ?',
  )

  function advanceClock(nowMs: number) {
    const row = readClock.get() as { high_water_ms: number | bigint } | null
    if (!row) throw new Error('capability verification clock is unavailable')
    const highWaterMs = Number(row.high_water_ms)
    if (!Number.isSafeInteger(highWaterMs) || highWaterMs < 0) {
      throw new Error('invalid persisted capability verification clock')
    }
    if (nowMs < highWaterMs) throw new Error('capability verification clock moved backward')
    if (nowMs > highWaterMs) writeClock.run(nowMs)
  }

  const consume = database.transaction(
    (entry: {
      readonly grantMac: string
      readonly nonce: string
      readonly issuedAtMs: number
      readonly nowMs: number
      readonly replayUntilMs: number
    }) => {
      validateReplayEntry(entry)
      advanceClock(entry.nowMs)
      prune.run(entry.nowMs)
      if (find.get(entry.grantMac, entry.nonce)) {
        throw new Error('capability proof nonce was already used')
      }
      const size = Number((count.get() as { count: number | bigint }).count)
      if (size >= capacity) throw new Error('capability replay store is at capacity')
      insert.run(entry.grantMac, entry.nonce, entry.replayUntilMs)
    },
  )

  const getGrant = database.transaction((commandID: string, nowMs: number) => {
    pruneGrants.run(nowMs)
    return findGrant.get(commandID) as { grant_json: string } | null
  })

  const putGrant = database.transaction(
    (commandID: string, grant: CapabilityGrantV1, retainUntil: number, nowMs: number) => {
      pruneGrants.run(nowMs)
      const existing = findGrant.get(commandID) as { grant_json: string } | null
      if (existing) return existing
      const size = Number((countGrants.get() as { count: number | bigint }).count)
      if (size >= capacity) throw new Error('capability grant ledger is at capacity')
      insertGrant.run(commandID, JSON.stringify(grant), retainUntil)
      const stored = findGrant.get(commandID) as { grant_json: string } | null
      if (!stored) throw new Error('capability grant ledger lost an atomic insert')
      return stored
    },
  )

  return {
    consume(entry) {
      consume.immediate(entry)
    },
    prune(nowMs) {
      if (!Number.isSafeInteger(nowMs) || nowMs < 1) {
        throw new Error('invalid capability replay prune timestamp')
      }
      database.transaction(() => {
        advanceClock(nowMs)
        prune.run(nowMs)
      }).immediate()
    },
    get(commandID) {
      validateCommandID(commandID)
      const stored = getGrant.immediate(commandID, currentTime(now))
      return stored ? parseStoredGrant(stored.grant_json) : undefined
    },
    putIfAbsent(commandID, grantValue) {
      validateCommandID(commandID)
      const grant = parseCapabilityGrant(grantValue)
      const retainUntil = grant.issued_at_ms + CAPABILITY_GRANT_LEDGER_RETENTION_MS
      if (!Number.isSafeInteger(retainUntil)) {
        throw new Error('capability grant retention timestamp is out of range')
      }
      const nowMs = currentTime(now)
      if (retainUntil < nowMs) {
        throw new Error('capability grant is past its ledger retention window')
      }
      const stored = putGrant.immediate(commandID, grant, retainUntil, nowMs)
      return parseStoredGrant(stored.grant_json)
    },
    close() {
      database.close()
    },
  }
}

function validateCommandID(value: unknown): asserts value is string {
  if (
    typeof value !== 'string' ||
    value.length < 1 ||
    value.length > 256 ||
    !/^[A-Za-z0-9._:-]+$/.test(value)
  ) {
    throw new Error('invalid cloud command id')
  }
}

function currentTime(now: () => number): number {
  const value = now()
  if (!Number.isSafeInteger(value) || value < 1) {
    throw new Error('invalid capability ledger timestamp')
  }
  return value
}

function parseStoredGrant(value: string): CapabilityGrantV1 {
  try {
    return parseCapabilityGrant(JSON.parse(value))
  } catch {
    throw new Error('invalid persisted capability grant')
  }
}

function validateReplayEntry(entry: {
  readonly grantMac: string
  readonly nonce: string
  readonly issuedAtMs: number
  readonly nowMs: number
  readonly replayUntilMs: number
}) {
  if (!base64urlBytes(entry.grantMac, 32) || !base64urlBytes(entry.nonce, 16)) {
    throw new Error('invalid capability replay identity')
  }
  if (!Number.isSafeInteger(entry.issuedAtMs) || entry.issuedAtMs < 1) {
    throw new Error('invalid capability replay timestamp')
  }
  if (
    !Number.isSafeInteger(entry.nowMs) ||
    entry.nowMs < 1 ||
    !Number.isSafeInteger(entry.replayUntilMs) ||
    entry.replayUntilMs <= entry.nowMs
  ) {
    throw new Error('invalid capability replay clock')
  }
}

function base64urlBytes(value: string, expectedBytes: number) {
  if (!/^[A-Za-z0-9_-]+$/.test(value)) return false
  try {
    return Buffer.from(value, 'base64url').byteLength === expectedBytes
  } catch {
    return false
  }
}
