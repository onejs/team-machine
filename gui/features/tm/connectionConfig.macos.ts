import { One } from 'one'
import { UserDefaults } from 'one/macos/Foundation'
import { localConnectionConfig } from './connectionConfigLocal'
import {
  STORAGE_PIN_KEY,
  STORAGE_PROFILE_KEY,
  STORAGE_TOKEN_KEY,
  STORAGE_URL_KEY,
} from './connectionConfigShared'
import { hydrateLaunchConnection } from '~/macos/launchConnection'
import { isFixtureLaunch } from './env'
import { isLoopbackDaemonUrl } from './localDaemonToken'

export * from './connectionConfigShared'

const values = new Map<string, string>()
const fixtureLaunch = isFixtureLaunch()
let hydrated = fixtureLaunch
let storagePrefix: string | undefined
const keys = [STORAGE_URL_KEY, STORAGE_TOKEN_KEY, STORAGE_PIN_KEY, STORAGE_PROFILE_KEY]

function hydrateSettings() {
  if (storagePrefix !== undefined) return storagePrefix
  const bundleId = One.AppInfo.applicationId
  if (!bundleId) throw new Error('Missing Mac application bundle identifier')
  // one storage shares a directory across mac apps. keep the old per-bundle scope.
  const prefix = bundleId + ':'
  const defaults = UserDefaults.standard
  // a remote address saved without its bearer or tunnel pin can only answer 401; this Mac's daemon serves instead
  const savedUrl = One.Storage.getItem(prefix + STORAGE_URL_KEY)
  const strandedSavedUrl =
    savedUrl !== null &&
    !isLoopbackDaemonUrl(savedUrl) &&
    !One.Storage.getItem(prefix + STORAGE_TOKEN_KEY) &&
    !One.Storage.getItem(prefix + STORAGE_PIN_KEY)
  if (strandedSavedUrl) One.Storage.removeItem(prefix + STORAGE_URL_KEY)
  const legacyUrl = defaults.string(STORAGE_URL_KEY)
  const strandedUrl =
    legacyUrl !== null &&
    !isLoopbackDaemonUrl(legacyUrl) &&
    !defaults.string(STORAGE_TOKEN_KEY) &&
    !defaults.string(STORAGE_PIN_KEY)
  for (const key of keys) {
    const saved = key === STORAGE_URL_KEY && strandedSavedUrl ? null : One.Storage.getItem(prefix + key)
    const legacy = key === STORAGE_URL_KEY && strandedUrl ? null : defaults.string(key)
    if (legacy !== null && saved === null) One.Storage.setItem(prefix + key, legacy)
    defaults.removeObject(key)
    const value = saved ?? legacy
    if (value !== null) values.set(key, value)
  }
  storagePrefix = prefix
  return prefix
}

const storage = {
  getItem(key: string) {
    return values.get(key) ?? null
  },
  setItem(key: string, value: string) {
    if (!fixtureLaunch) One.Storage.setItem(hydrateSettings() + key, value)
    values.set(key, value)
  },
  removeItem(key: string) {
    if (!fixtureLaunch) One.Storage.removeItem(hydrateSettings() + key)
    values.delete(key)
  },
}

export const connectionConfig = {
  ...localConnectionConfig(() => storage),
  async hydrate() {
    if (hydrated) return
    hydrateSettings()
    hydrateLaunchConnection()
    hydrated = true
  },
  isHydrated: () => hydrated,
}
