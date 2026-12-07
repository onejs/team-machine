const SQLITE_SIDECAR_SUFFIXES = ['-wal', '-shm', '-journal'] as const

const REPLICACHE_REGISTRY_DB = 'replicache-dbs-v0'
const REPLICACHE_REGISTRY_SQLITE_DB = 'replicache_dbs_v0'

export type NativeSQLiteStorageLocation = {
  source: 'expo-default' | 'document' | 'cache'
  databaseDirectory: string
  fileSystemDirectory: string
}

// keptDatabases still hold unacknowledged writes; their files and the registry
// that lets mutation recovery find them must survive the sweep.
export function nativeZeroSQLiteFileNames(
  names: readonly string[],
  keptDatabases: readonly string[] = []
): string[] {
  const kept = new Set(keptDatabases.map(nativeSQLiteFileBaseName))
  if (kept.size) {
    kept.add(REPLICACHE_REGISTRY_DB)
    kept.add(REPLICACHE_REGISTRY_SQLITE_DB)
  }
  const zeroNames = new Set<string>()
  for (const name of names) {
    const base = nativeSQLiteBaseName(name)
    if (isNativeZeroSQLiteDatabaseName(base) && !kept.has(base)) {
      zeroNames.add(name)
    }
  }
  return [...zeroNames]
}

// the SQLite kv store names its file after the database with every
// non-alphanumeric character replaced (kvStore.native.ts).
export function nativeSQLiteFileBaseName(databaseName: string): string {
  return databaseName.replace(/[^a-zA-Z0-9]/g, '_')
}

export function nativeSQLiteDatabaseNames(
  names: readonly string[]
): Set<string> {
  const databaseNames = new Set<string>()
  for (const name of names) {
    if (!SQLITE_SIDECAR_SUFFIXES.some((suffix) => name.endsWith(suffix))) {
      databaseNames.add(name)
    }
  }
  return databaseNames
}

export function nativeSQLiteStorageLocations({
  defaultDatabaseDirectory,
  documentDirectory,
  cacheDirectory,
}: {
  defaultDatabaseDirectory?: string | null
  documentDirectory?: string | null
  cacheDirectory?: string | null
}): NativeSQLiteStorageLocation[] {
  const locations: NativeSQLiteStorageLocation[] = []
  const seen = new Set<string>()

  const add = (location: NativeSQLiteStorageLocation | null) => {
    if (!location) return
    const key = normalizeNativeDirectory(location.databaseDirectory)
    if (!key || seen.has(key)) return
    seen.add(key)
    locations.push({
      ...location,
      databaseDirectory: key,
      fileSystemDirectory: normalizeFileUriDirectory(location.fileSystemDirectory),
    })
  }

  add(nativeSQLiteDefaultLocation(defaultDatabaseDirectory))
  add(nativeSQLiteDocumentLocation(documentDirectory))
  add(nativeSQLiteCacheLocation(cacheDirectory))

  return locations
}

function isNativeZeroSQLiteDatabaseName(name: string): boolean {
  const lower = name.toLowerCase()
  if (lower.startsWith('team-machine-local') || lower.startsWith('limesync-local')) {
    return false
  }
  return (
    lower === REPLICACHE_REGISTRY_DB ||
    lower === REPLICACHE_REGISTRY_SQLITE_DB ||
    lower.startsWith('rep:') ||
    lower.startsWith('rep_') ||
    lower.includes('replicache') ||
    lower.includes('zero') ||
    /^team[_-]machine[_-][0-9a-f]{64}(?:\.db)?$/.test(lower)
  )
}

function nativeSQLiteDefaultLocation(defaultDatabaseDirectory?: string | null): NativeSQLiteStorageLocation | null {
  if (!defaultDatabaseDirectory) return null
  const databaseDirectory = normalizeNativeDirectory(defaultDatabaseDirectory)
  if (!databaseDirectory) return null
  return {
    source: 'expo-default',
    databaseDirectory,
    fileSystemDirectory: nativePathToFileUri(databaseDirectory),
  }
}

function nativeSQLiteDocumentLocation(documentDirectory?: string | null): NativeSQLiteStorageLocation | null {
  return nativeSQLiteFileSystemLocation('document', documentDirectory)
}

function nativeSQLiteCacheLocation(cacheDirectory?: string | null): NativeSQLiteStorageLocation | null {
  return nativeSQLiteFileSystemLocation('cache', cacheDirectory)
}

function nativeSQLiteFileSystemLocation(
  source: 'document' | 'cache',
  baseDirectory?: string | null
): NativeSQLiteStorageLocation | null {
  if (!baseDirectory) return null
  const fileSystemDirectory = `${normalizeFileUriDirectory(baseDirectory)}/SQLite`
  const databaseDirectory = fileUriToNativePath(fileSystemDirectory)
  if (!databaseDirectory) return null
  return { source, databaseDirectory, fileSystemDirectory }
}

function nativeSQLiteBaseName(name: string): string {
  for (const suffix of SQLITE_SIDECAR_SUFFIXES) {
    if (name.endsWith(suffix)) return name.slice(0, -suffix.length)
  }
  return name
}

function normalizeNativeDirectory(path: string): string {
  return path.replace(/\/+$/, '')
}

function normalizeFileUriDirectory(uri: string): string {
  return uri.replace(/\/+$/, '')
}

function fileUriToNativePath(uri: string): string {
  const stripped = uri.startsWith('file://') ? uri.slice('file://'.length) : uri
  try {
    return normalizeNativeDirectory(decodeURI(stripped))
  } catch {
    return normalizeNativeDirectory(stripped)
  }
}

function nativePathToFileUri(path: string): string {
  return encodeURI(`file://${normalizeNativeDirectory(path)}`)
}
