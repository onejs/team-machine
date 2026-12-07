// Plain-script test for the native Zero SQLite cleanup selector.
// Run: bun features/tm/zero/nativeLocalStateModel.test.ts

import {
  nativeSQLiteDatabaseNames,
  nativeSQLiteStorageLocations,
  nativeZeroSQLiteFileNames,
} from './nativeLocalStateModel'

function assert(cond: boolean, msg: string) {
  if (!cond) throw new Error(msg)
}

const files = [
  'replicache_dbs_v0',
  'rep_zero_team_machine_abc_7_51_hash',
  'rep_zero_team_machine_abc_7_51_hash-wal',
  'rep_zero_team_machine_abc_7_51_hash-shm',
  'rep_zero_team_machine_abc_7_51_hash-journal',
  'zero-team-machine-old',
  'zero-team-machine-old-wal',
  'team-machine-0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef',
  'team-machine-0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef-wal',
  'composer-drafts.db',
  'composer-drafts.db-wal',
  'team-machine-local.db',
  'team-machine-local.db-wal',
  'limesync-local-team-machine.db',
]

const zeroFiles = nativeZeroSQLiteFileNames(files)

// a store with unacknowledged writes survives with the registry that finds it
const pendingSweep = nativeZeroSQLiteFileNames(files, ['rep:zero-team-machine-abc:7:51.hash'])
assert(
  !pendingSweep.some((name) => name.startsWith('rep_zero_team_machine_abc_7_51_hash') || name === 'replicache_dbs_v0'),
  'keeps a pending store, its sidecars and the registry'
)
assert(pendingSweep.includes('zero-team-machine-old'), 'still clears stores without pending writes')

assert(
  zeroFiles.includes('replicache_dbs_v0'),
  'keeps the safe replicache registry file'
)
assert(
  zeroFiles.includes('rep_zero_team_machine_abc_7_51_hash'),
  'keeps the safe Zero dag file'
)
assert(
  zeroFiles.includes('rep_zero_team_machine_abc_7_51_hash-wal'),
  'keeps the Zero wal sidecar'
)
assert(
  zeroFiles.includes('rep_zero_team_machine_abc_7_51_hash-shm'),
  'keeps the Zero shm sidecar'
)
assert(
  zeroFiles.includes('rep_zero_team_machine_abc_7_51_hash-journal'),
  'keeps the Zero rollback-journal sidecar'
)
assert(zeroFiles.includes('zero-team-machine-old'), 'keeps legacy zero-named files')
assert(
  zeroFiles.includes('zero-team-machine-old-wal'),
  'keeps legacy zero sidecars'
)
assert(
  zeroFiles.includes('team-machine-0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef') &&
    zeroFiles.includes('team-machine-0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef-wal'),
  'clears native Zero sha256 sqlite stores and sidecars'
)
assert(
  !zeroFiles.includes('composer-drafts.db'),
  'preserves composer draft sqlite data'
)
assert(
  !zeroFiles.includes('composer-drafts.db-wal'),
  'preserves composer draft sqlite sidecars'
)
assert(
  !zeroFiles.includes('team-machine-local.db') &&
    !zeroFiles.includes('team-machine-local.db-wal') &&
    !zeroFiles.includes('limesync-local-team-machine.db'),
  'preserves shared local sqlite data and sidecars'
)

const databaseNames = nativeSQLiteDatabaseNames(zeroFiles)
assert(
  databaseNames.has('replicache_dbs_v0'),
  'registry database is deleted by base name'
)
assert(
  databaseNames.has('rep_zero_team_machine_abc_7_51_hash'),
  'dag database is deleted by base name'
)
assert(
  databaseNames.has('zero-team-machine-old'),
  'legacy database is deleted by base name'
)
assert(
  !databaseNames.has('rep_zero_team_machine_abc_7_51_hash-wal'),
  'wal suffix is not a database name'
)
assert(
  !databaseNames.has('rep_zero_team_machine_abc_7_51_hash-journal'),
  'journal suffix is not a database name'
)

const sidecarOnlyDatabaseNames = nativeSQLiteDatabaseNames([
  'rep_zero_team_machine_orphan-wal',
  'rep_zero_team_machine_orphan-shm',
])
assert(
  !sidecarOnlyDatabaseNames.has('rep_zero_team_machine_orphan'),
  'an orphaned sidecar does not schedule deletion of a missing database'
)

const locations = nativeSQLiteStorageLocations({
  defaultDatabaseDirectory: '/app/Documents/SQLite',
  documentDirectory: 'file:///app/Documents/',
  cacheDirectory: 'file:///app/Library/Caches/',
})

assert(locations.length === 2, `expected document/default dedupe plus cache, got ${locations.length}`)

const documentLocation = locations.find((location) => location.source === 'expo-default')
assert(!!documentLocation, 'keeps Expo SQLite default directory')
assert(
  documentLocation!.databaseDirectory === '/app/Documents/SQLite',
  `Expo default database directory should be native path, got ${documentLocation!.databaseDirectory}`
)
assert(
  documentLocation!.fileSystemDirectory === 'file:///app/Documents/SQLite',
  `Expo default file-system directory should be file URI, got ${documentLocation!.fileSystemDirectory}`
)

const cacheLocation = locations.find((location) => location.source === 'cache')
assert(!!cacheLocation, 'keeps legacy cache SQLite directory')
assert(
  cacheLocation!.databaseDirectory === '/app/Library/Caches/SQLite',
  `cache database directory should be native path, got ${cacheLocation!.databaseDirectory}`
)
console.log('nativeLocalStateModel.test passed')
