import { hydrateLaunchConnection } from 'tm-local-token'
import { connectionConfig as local } from './connectionConfigLocal'

export * from './connectionConfigShared'

let hydrated = false

export const connectionConfig = {
  ...local,
  async hydrate() {
    if (hydrated) return
    await hydrateLaunchConnection()
    hydrated = true
  },
  isHydrated: () => hydrated,
}
