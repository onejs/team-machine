import { flushWarmState, One } from 'one'
import { flushPersistedState } from '~/interface/tm/persistLifecycle'

// the one way to reload the app in place (an update, Restart, a debug toggle).
// a reload ends the js context without running pending debounced writes, so the
// open chat, PiP deck, scroll positions and drafts are saved first.
export async function reloadApp(): Promise<void> {
  await flushPersistedState()
  flushWarmState()
  // builds without the update runtime (the App Store build, debug builds) reload through the host.
  if (One.Updates.isEnabled) await One.Updates.reload()
  else One.AppInfo.reload()
}
