import { reloadBrowser } from "../browserLocation"
import { dropAllDatabases } from 'limesync/zero'
import { createKVStore } from './kvStore'

// Drop the persisted Zero client store and re-mint a fresh client by reloading.
// The store is just a local cache/projection of the daemon's data, so this is
// non-destructive: a fresh launch creates a new client group + CVR and re-syncs
// everything. It's the recovery path when a synced query errored mid-deploy and
// got stuck in the local store (e.g. a validator change rejecting an in-flight
// client) — reconnecting alone doesn't clear that, but a fresh store does.
//
// createKVStore() returns the same provider the live client uses ('idb' on web),
// so dropAllDatabases targets exactly the databases we created.
export async function resetLocalState(): Promise<void> {
  try {
    await dropAllDatabases({ kvStore: createKVStore() })
  } catch (err) {
    console.error('[team-machine] resetLocalState: dropAllDatabases failed', err)
  }
  reloadBrowser()
}
