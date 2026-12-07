import {
  dropStore,
  SQLiteStore,
  type SQLiteDatabase,
  type StoreProvider,
} from 'limesync/zero/sqlite'
import { One } from 'one'
import { openSQLiteDatabaseAsync, sqliteDirectory } from '../sqliteStorage.native'

const reclaimBytes = 8 * 1024 * 1024

class OneSQLiteDatabase implements SQLiteDatabase {
  private database: ReturnType<typeof openSQLiteDatabaseAsync> | undefined

  constructor(private readonly filename: string) {}

  private open() {
    return (this.database ??= openSQLiteDatabaseAsync(this.filename).then(async (database) => {
      try {
        await database.exec('PRAGMA auto_vacuum = INCREMENTAL; PRAGMA journal_size_limit = 4194304')
        return database
      } catch (error) {
        await database.close()
        throw error
      }
    }))
  }

  async prepare(sql: string) {
    const statement = await (await this.open()).prepare(sql)
    return {
      async exec(params: (string | null)[]) {
        await statement.run(params)
      },
      all: (params: (string | null)[]) => statement.values(params),
      iterate: (params: (string | null)[]) => statement.iterateValues(params),
      batch: (rows: string[][]) => statement.runBatch(rows),
    }
  }

  async initialize() {
    const database = await this.open()
    const detachedHeads = `
      SELECT COUNT(*) = 2 AS detached
      FROM entry AS h
      WHERE h.key IN ('h/clients', 'h/client-groups')
        AND CASE WHEN json_valid(h.value) THEN
          json_type(h.value) = 'text'
          AND length(json_extract(h.value, '$')) = 22
          AND NOT EXISTS (
            SELECT 1 FROM entry WHERE key = 'c/' || json_extract(h.value, '$') || '/d'
          )
        END
    `
    const heads = await database.prepare(detachedHeads)
    try {
      if ((await heads.get())?.detached !== 1) return
    } finally {
      await heads.finalize()
    }
    // replicache v7 stores server snapshots in type 5 commits.
    const discard = await database.prepare(`
      DELETE FROM entry WHERE (${detachedHeads}) AND NOT EXISTS (
        SELECT 1 FROM entry
        WHERE CASE
          WHEN key IN ('h/clients', 'h/client-groups') THEN 0
          WHEN length(key) = 26 AND key GLOB 'c/*/[mr]' THEN 0
          WHEN length(key) = 26 AND key GLOB 'c/*/d' THEN
            CASE substr(value, 1, 1)
              WHEN '[' THEN CASE WHEN json_valid(value) THEN NOT COALESCE(
                  json_type(value, '$[0]') = 'integer' AND json_type(value, '$[1]') = 'array',
                  0
                ) ELSE 1 END
              WHEN '{' THEN CASE WHEN json_valid(value) THEN NOT COALESCE(
                  json_extract(value, '$.meta.type') = 5
                  AND json_type(value, '$.meta.lastMutationIDs') = 'object'
                  AND json_type(value, '$.valueHash') = 'text'
                  AND json_type(value, '$.indexes') = 'array',
                  0
                ) ELSE 1 END
              ELSE 1
            END
          ELSE 1
        END
      )
    `)
    let changes: number
    try {
      changes = (await discard.run()).changes
    } finally {
      await discard.finalize()
    }
    if (changes) await this.maintain()
  }

  async exec(sql: string) {
    await (await this.open()).exec(sql)
  }

  async close() {
    const database = await this.database?.catch(() => undefined)
    await database?.close()
  }

  async maintain() {
    const database = await this.open()
    const statement = await database.prepare(`
      SELECT page_count, freelist_count, page_size, auto_vacuum
      FROM pragma_page_count, pragma_freelist_count, pragma_page_size, pragma_auto_vacuum
    `)
    let stats
    try {
      stats = await statement.get()
    } finally {
      await statement.finalize()
    }
    if (!stats) throw new Error('SQLite page statistics are unavailable')
    const { page_count, freelist_count, page_size, auto_vacuum } = stats
    if (
      typeof page_count !== 'number' ||
      typeof freelist_count !== 'number' ||
      typeof page_size !== 'number' ||
      typeof auto_vacuum !== 'number'
    ) {
      throw new Error('SQLite page statistics are invalid')
    }
    if (freelist_count * page_size < reclaimBytes || freelist_count * 5 < page_count) return
    if (auto_vacuum === 0) {
      await database.exec('PRAGMA auto_vacuum = INCREMENTAL; VACUUM')
    } else if (auto_vacuum === 2) {
      await database.exec(`PRAGMA incremental_vacuum(${Math.floor(reclaimBytes / page_size)})`)
    }
    await database.exec('PRAGMA wal_checkpoint(TRUNCATE)')
  }

  async destroy() {
    const directory = sqliteDirectory()
    for (const suffix of ['', '-wal', '-shm', '-journal']) {
      const { uri } = new One.FileSystem.File(directory, `${this.filename}${suffix}`)
      if ((await One.FileSystem.getInfo(uri)).exists) await One.FileSystem.delete(uri)
    }
  }
}

const createDatabase = (filename: string) => new OneSQLiteDatabase(filename)

export function createKVStore(): StoreProvider {
  return {
    singleProcess: One.platform === 'ios',
    create: (name) => new SQLiteStore(name, createDatabase),
    drop: (name) => dropStore(name, createDatabase),
  }
}
