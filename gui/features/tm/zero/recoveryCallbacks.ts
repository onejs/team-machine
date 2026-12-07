import { reloadBrowser } from "../browserLocation"
import { makeZeroRecovery, type ZeroRecoveryDeps } from 'limesync/data'
import { zero, zeroEvents } from './core'
import { createKVStore } from './kvStore'
import { dropAllDatabases } from 'limesync/zero'

const recoveryDeps: ZeroRecoveryDeps = {
  // desktop/web Zero state lives in the live client plus IndexedDB. If the server
  // rejects the client group after a daemon or orez reset, dropping the live client
  // then clearing the persisted databases lets the next reload start fresh.
  deleteLocalState: async () => {
    await zero.delete()
    try {
      await dropAllDatabases({ kvStore: createKVStore() })
    } catch (err) {
      console.error('[team-machine] recovery: dropAllDatabases failed', err)
    }
  },
  zeroEvents,
  reload: reloadBrowser,
}

const recovery = makeZeroRecovery(recoveryDeps)

export function completeZeroLocalReset(): void {}

export function zeroRecoveryCallbacks() {
  return {
    // logSink + onClientStateNotFound are OWNED by ProvideZero (zeroClient): its
    // logSink adds benign-error console downgrade and drives the in-place remint(),
    // and onClientStateNotFound self-heals a wedged ClientNotFound by re-minting the
    // client IN PLACE rather than the limesync default reload (a single failed reload
    // can't brick the client). onUpdateNeeded needs NEW code, so a reload is correct.
    onUpdateNeeded: recovery.onUpdateNeeded,
  }
}

// drop the rejected local Zero state (live client + IndexedDB). Exported so the
// in-place re-mint recovery in ProvideZero can clear state BEFORE re-minting —
// `zero.delete()` also clears limesync's module-level instance cache, so the
// subsequent remount constructs a genuinely fresh client.
export function deleteZeroLocalState(): Promise<void> {
  return recoveryDeps.deleteLocalState() as Promise<void>
}

// last resort ONLY: a full reload, used if an in-place re-mint itself throws.
export function reloadZeroAppLastResort(): void {
  recoveryDeps.reload?.()
}
