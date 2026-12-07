import { Database, type SQLQueryBindings, type Statement } from 'bun:sqlite'
import { chmodSync, mkdirSync, rmSync } from 'node:fs'

import {
  dropStore,
  SQLiteStore,
  type PreparedStatement,
  type SQLiteDatabase,
  type SQLiteStoreOptions,
} from 'limesync/zero/sqlite'

const STORE_OPTIONS = Object.freeze({
  busyTimeout: 5_000,
  journalMode: 'WAL',
  synchronous: 'FULL',
} satisfies Omit<SQLiteStoreOptions, 'directory'>)

export function createSQLiteKVStoreProvider(root: string) {
  mkdirSync(root, { recursive: true, mode: 0o700 })
  chmodSync(root, 0o700)
  const options = Object.freeze({ ...STORE_OPTIONS, directory: root })
  return {
    create: (name: string) => new SQLiteStore(name, createDatabase, options),
    drop: (name: string) => dropStore(name, createDatabase, options),
  }
}

function createDatabase(filename: string): SQLiteDatabase {
  return new BunSQLiteDatabase(filename)
}

class BunSQLiteDatabase implements SQLiteDatabase {
  private readonly database: Database
  private closed = false

  constructor(private readonly filename: string) {
    this.database = new Database(filename, { create: true, strict: true })
    chmodSync(filename, 0o600)
  }

  close() {
    if (this.closed) return
    this.closed = true
    this.database.close()
  }

  destroy() {
    this.close()
    for (const path of [this.filename, `${this.filename}-shm`, `${this.filename}-wal`]) {
      rmSync(path, { force: true })
    }
  }

  prepare(sql: string): PreparedStatement {
    return new BunSQLitePreparedStatement(this.database.query(sql))
  }

  async exec(sql: string) {
    this.database.exec(sql)
  }
}

class BunSQLitePreparedStatement implements PreparedStatement {
  constructor(private readonly statement: Statement<unknown, SQLQueryBindings[]>) {}

  async exec(params: (string | null)[]) {
    this.statement.run(...params)
  }

  async all(params: (string | null)[]) {
    return this.statement.values(...params) as unknown[][]
  }

  async *iterate(params: (string | null)[]) {
    yield* await this.all(params)
  }

  async batch(rows: string[][]) {
    for (const params of rows) this.statement.run(...params)
  }
}
