import { One } from 'one'
import { clearSessionCache } from '../sessionCache'
import { clearAllPersistedComposerDrafts } from '~/interface/tm/composerDraftStore'
import { requestNativeZeroReset } from './nativeLocalState.native'

export async function resetLocalState(): Promise<void> {
  requestNativeZeroReset()
  await clearSessionCache()
  await clearAllPersistedComposerDrafts()
  One.AppInfo.reload()
}
