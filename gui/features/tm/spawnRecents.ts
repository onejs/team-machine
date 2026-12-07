import { createRecentsStore } from './spawnRecentsModel'

const store = createRecentsStore({
  webKey: 'agentbus:launch-target-recents',
  // SecureStore keys allow only [A-Za-z0-9.-_].
  nativeKey: 'agentbus.launchTargetRecents',
})

export const recordLaunchTargetUse = store.record
export const useLaunchTargetRecents = store.useRecents
