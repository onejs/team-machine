import { One } from 'one'
import { zero } from './core'
import { clearSessionCache } from '../sessionCache'
import { requestZeroClientReMint, ZERO_MANUAL_RESET_REASON } from '../zeroClient'
import { clearNativeZeroLocalState } from './nativeLocalState.native'
import { clearAllPersistedComposerDrafts } from '~/interface/tm/composerDraftStore'

// native counterpart of resetLocalState (web). the persisted store here is
// sqlite. clearing it has to remove both the per-client dag and replicache's
// registry/profile database; leaving the registry behind can preserve stale
// client metadata across "Clear State" and replay already-accepted mutations.
// composer drafts go too — they live in their own sqlite db, outside zero's.
export async function resetLocalState(): Promise<void> {
  const reloads = __DEV__ || One.Updates.isEnabled
  if (reloads) await clearNativeZeroLocalState(() => zero.delete())
  await clearSessionCache()
  await clearAllPersistedComposerDrafts()

  if (reloads) {
    // not reloadApp: its exit flush would write back the drafts cleared above.
    await One.Updates.reload()
  } else if (!(await requestZeroClientReMint(ZERO_MANUAL_RESET_REASON))) {
    throw new Error('Cannot restart sync before the Zero provider is mounted.')
  }
}
