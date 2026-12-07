import { dropAllDatabases } from 'limesync/zero'
import { One } from 'one'
import { createKVStore } from './kvStore.native'
import { nativeSQLiteStorageLocations, nativeZeroSQLiteFileNames } from './nativeLocalStateModel'

const REPLICACHE_REGISTRY_DB = 'replicache-dbs-v0'
let resetRequested = false

function pendingZeroResetFile() {
  return new One.FileSystem.File(One.FileSystem.Paths.document, 'zero-reset-pending')
}

export function requestNativeZeroReset(): void {
  pendingZeroResetFile().create({ overwrite: true })
  resetRequested = true
}

export function completeNativeZeroReset(): void {
  // the new runtime removes the files before Zero opens SQLite.
  if (resetRequested) return
  const pending = pendingZeroResetFile()
  if (!pending.exists) return
  deleteNativeSQLiteStorage([])
  pending.delete()
}

export async function clearNativeZeroLocalState(
  deleteLiveZero?: () => Promise<{ errors?: unknown[] } | unknown>,
): Promise<void> {
  const kvStore = createKVStore()

  if (deleteLiveZero) {
    try {
      const result = await deleteLiveZero()
      const errors =
        result && typeof result === 'object' && 'errors' in result
          ? (result as { errors?: unknown[] }).errors
          : undefined
      if (errors?.length) {
        console.error('[team-machine] clearNativeZeroLocalState: zero.delete errors', errors)
      }
    } catch (err) {
      // "Zero instance not initialized" is the EXPECTED shape when the provider
      // is disabled (schema gate blocked / no server URL): there is no live
      // client to delete, and the sqlite sweep below still runs. logging it via
      // console.error opened dev LogBox on every recovery retry, which then ate
      // every tap on screen. real failures still surface.
      const message = err instanceof Error ? err.message : String(err)
      if (!message.includes('not initialized')) {
        console.error('[team-machine] clearNativeZeroLocalState: zero.delete failed', err)
      }
    }
  }

  // dropAllDatabases keeps any store with unacknowledged writes; mutation
  // recovery delivers them from there, so the registry and those files stay.
  // if registry inspection fails, abort before dropping the registry or
  // sweeping raw sqlite files so pending mutations are never lost.
  const result = await dropAllDatabases({ kvStore })
  const kept = result.kept
  if (result.errors.length) {
    console.error('[team-machine] clearNativeZeroLocalState: dropAllDatabases errors', result.errors)
    throw new Error(`Failed to inspect local Zero databases (${result.errors.length} error(s)).`)
  }

  if (!kept.length) {
    await kvStore.drop(REPLICACHE_REGISTRY_DB)
  }

  deleteNativeSQLiteStorage(kept)
}

function deleteNativeSQLiteStorage(kept: readonly string[]): void {
  const locations = nativeSQLiteStorageLocations({
    documentDirectory: One.FileSystem.Paths.document.uri,
    cacheDirectory: One.FileSystem.Paths.cache.uri,
  })
  for (const location of locations) {
    const directory = new One.FileSystem.Directory(location.fileSystemDirectory)
    if (!directory.exists) continue
    const files = directory.list().filter((entry) => entry instanceof One.FileSystem.File)
    const zeroNames = new Set(nativeZeroSQLiteFileNames(files.map((file) => file.name), kept))
    for (const file of files) {
      if (zeroNames.has(file.name)) file.delete()
    }
  }
}
