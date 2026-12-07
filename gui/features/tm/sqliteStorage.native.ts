import { One } from 'one'
import { Database } from 'one/database'

export function sqliteDirectory() {
  return new One.FileSystem.Directory(One.FileSystem.Paths.document, 'SQLite')
}

export function sqlitePathSync(filename: string) {
  const file = new One.FileSystem.File(sqliteDirectory(), filename)
  return decodeURIComponent(file.uri.replace(/^file:\/\//, ''))
}

async function sqlitePath(filename: string) {
  const directory = sqliteDirectory()
  await One.FileSystem.makeDirectory(directory.uri)
  return sqlitePathSync(filename)
}

export async function openSQLiteDatabaseAsync(filename: string) {
  return Database.openAsync(await sqlitePath(filename))
}

export type SyncSQLiteStatement = {
  all: (...args: unknown[]) => unknown[]
  run: (...args: unknown[]) => unknown
  finalize: () => void
}

export type SyncSQLiteDatabase = {
  exec: (sql: string) => void
  prepare: (sql: string) => SyncSQLiteStatement
  close: () => void
}

export function openSQLiteDatabaseSync(path: string): SyncSQLiteDatabase {
  const DatabaseCtor = Database as unknown as new (dbPath: string) => SyncSQLiteDatabase
  return new DatabaseCtor(path)
}
