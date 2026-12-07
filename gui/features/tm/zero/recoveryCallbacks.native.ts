import { makeZeroRecovery, type ZeroRecoveryDeps } from 'limesync/data'
import { zero, zeroEvents } from './core'
import { reloadApp } from '~/interface/platform/reloadApp'
import { clearNativeZeroLocalState } from './nativeLocalState.native'

export { completeNativeZeroReset as completeZeroLocalReset } from './nativeLocalState.native'

const recoveryDeps: ZeroRecoveryDeps = {
  // Native Zero state spans the live client plus sqlite databases and
  // Replicache's registry. If the server rejects the client group after a daemon
  // or orez reset, dropping only the live client can leave stale registry rows
  // behind and reload into the same broken state.
  deleteLocalState: () => clearNativeZeroLocalState(() => zero.delete()),
  zeroEvents,
  reload: () => {
    reloadApp().catch((err) => {
      console.error('[team-machine] native reload after Zero recovery failed', err)
    })
  },
}

const recovery = makeZeroRecovery(recoveryDeps)

export function zeroRecoveryCallbacks() {
  return {
    // logSink + onClientStateNotFound are OWNED by ProvideZero (zeroClient): its
    // logSink adds benign-error console downgrade and drives the in-place remint(),
    // and onClientStateNotFound self-heals a wedged ClientNotFound by re-minting the
    // client IN PLACE, not by the limesync default (deleteLocalState +
    // One.Updates.reload), whose prod reload can fail and leave the client deleted
    // + recovery permanently disabled. onUpdateNeeded needs NEW code, so it reloads.
    onUpdateNeeded: recovery.onUpdateNeeded,
  }
}

// drop the rejected local Zero state (live client + native sqlite + replicache
// registry). Exported so the in-place re-mint recovery in ProvideZero can clear
// state BEFORE re-minting — `zero.delete()` also clears limesync's module-level
// instance cache, so the subsequent remount constructs a genuinely fresh client.
export function deleteZeroLocalState(): Promise<void> {
  return clearNativeZeroLocalState(() => zero.delete())
}

// last resort ONLY: a full native reload, used if an in-place re-mint itself
// throws (so we never leave the client deleted-but-not-recreated).
export function reloadZeroAppLastResort(): void {
  recoveryDeps.reload?.()
}
