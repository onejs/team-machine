import { One } from 'one'

// read before the store evaluates, so Explore Demo takes effect on the reload it triggers.
// scoped by app id: Mac apps share one storage directory.
const key = () => `${One.AppInfo.applicationId}:demoLaunch`

export const storedDemoLaunch = () => One.Storage.getItem(key()) === '1'

export function setStoredDemoLaunch(enabled: boolean) {
  if (enabled) One.Storage.setItem(key(), '1')
  else One.Storage.removeItem(key())
}
