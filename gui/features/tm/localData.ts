import {
  isLocalRevisionConflict,
  LocalDataStore,
  type LocalPersistenceAdapter,
  type LocalTransaction,
} from 'limesync/data'
import {
  createTeamMachineLocalPersistence,
  migrateLegacyLocalStorage,
} from '~/features/tm/localPersistence'
import {
  teamMachineLocalQuery,
  teamMachineLocalSchema,
  type TeamMachineLocalSchema,
} from './localSchema'

export { isLocalRevisionConflict }
export {
  teamMachineLocalOneSchema,
  teamMachineLocalQuery,
  teamMachineLocalSchema,
  type TeamMachineLocalSchema,
} from './localSchema'

export function createTeamMachineLocalStore(
  persistence: LocalPersistenceAdapter = createTeamMachineLocalPersistence(),
): LocalDataStore<TeamMachineLocalSchema> {
  return new LocalDataStore(teamMachineLocalSchema, persistence)
}

/**
 * Team Machine's single shared local data store.
 * Backed by one shared SQLite database (`team-machine-local.db`) on native,
 * `bun:sqlite` WAL SQLite on Linux desktop, and isolated IndexedDB
 * (`limesync-local-team-machine`) with built-in cross-tab locking and conflict
 * rebasing on web.
 */
export const teamMachineLocalStore: LocalDataStore<TeamMachineLocalSchema> =
  createTeamMachineLocalStore()

export const localQuery = teamMachineLocalQuery
export const localMutate = teamMachineLocalStore.createMutators()

let legacyMigrated = false
let legacyMigrationInFlight: Promise<void> | null = null

async function ensureLegacyMigrated(
  store: LocalDataStore<TeamMachineLocalSchema>,
): Promise<void> {
  if (store !== teamMachineLocalStore || legacyMigrated) return
  if (!legacyMigrationInFlight) {
    legacyMigrationInFlight = migrateLegacyLocalStorage((work) => store.transaction(work))
      .then((completed) => {
        if (completed) legacyMigrated = true
      })
      .finally(() => {
        legacyMigrationInFlight = null
      })
  }
  await legacyMigrationInFlight
}

export async function openTeamMachineLocalStore(
  store: LocalDataStore<TeamMachineLocalSchema> = teamMachineLocalStore,
): Promise<void> {
  await store.open()
  await ensureLegacyMigrated(store)
}

/**
 * Execute a local transaction on the shared store, ensuring one-shot legacy
 * storage migration has run first. Cross-tab locking, peer invalidation, and
 * bounded revision-conflict rebasing are handled by LimeSync's LocalDataStore.
 */
export async function runLocalTransaction<T>(
  work: (tx: LocalTransaction<TeamMachineLocalSchema>) => Promise<T> | T,
  store: LocalDataStore<TeamMachineLocalSchema> = teamMachineLocalStore,
): Promise<T> {
  if (store === teamMachineLocalStore && !legacyMigrated) {
    await store.open()
    await ensureLegacyMigrated(store)
  }
  return store.transaction(work)
}
