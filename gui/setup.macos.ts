import { One } from 'one'
import { connectionConfig } from './features/tm/connectionConfig'
import { configureMacLaunchStorage, holdLaunchSplash } from './features/tm/macLaunchState'
import { prepareMacZero } from './features/tm/zeroClient'
import { fixtureRowsEnabled } from './features/tm/zeroClientHelpers'

configureMacLaunchStorage(One.Storage)
if (!fixtureRowsEnabled()) holdLaunchSplash(One.LaunchScreen)
void connectionConfig.hydrate().catch((error) => {
  console.error('[team-machine] Could not load Mac connection settings', error)
})
prepareMacZero()
