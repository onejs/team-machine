import { One } from 'one'
import { connectionConfig } from './features/tm/connectionConfig'
import { holdLaunchSplash } from './features/tm/macLaunchState'
import { prepareLiveZero } from './features/tm/zeroClient'
import { fixtureRowsEnabled } from './features/tm/zeroClientHelpers'

if (!fixtureRowsEnabled()) holdLaunchSplash(One.LaunchScreen)
void connectionConfig.hydrate().catch((error) => {
  console.error('[team-machine] Could not load Mac connection settings', error)
})
prepareLiveZero()
