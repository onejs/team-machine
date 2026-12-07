import { One } from 'one'
import { hydrateLaunchConnection } from 'tm-local-token'
import { isolatedBackendUrl } from './isolatedBackend'
import { FIXTURE_ONLY } from './storeConfig'
import {
  type ConnectionConfigDriver,
  STORAGE_PIN_KEY,
  STORAGE_PROFILE_KEY,
  STORAGE_TOKEN_KEY,
  STORAGE_URL_KEY,
  type StoredConnection,
} from './connectionConfigShared'

// native connection-config driver — the daemon base URL + bearer token + tunnel
// PIN live in the iOS Keychain via One.SecureStore. getBaseUrl()/getToken()/
// getPin() are sync (api.ts reads them when constructing the TeamMachineClient), but
// Keychain is async, so we hydrate() the values into a sync cache once at boot
// before the first client. when nothing is stored, getBaseUrl() returns null and
// api.ts decides the platform default. production native has no default because
// loopback points at the phone, not the Mac; development native still uses
// loopback for simulator work.

// SecureStore keys allow only [A-Za-z0-9.-_], so map the shared 'agentbus:url' /
// 'agentbus:token' / 'agentbus:pin' keys to dotted variants for the Keychain.
const keychainKey = (key: string) => key.replace(/:/g, '.')
// A slow-but-eventually-valid Keychain read may fall back for this launch, but
// that is preferable to blocking the dev default URL indefinitely.
const SECURE_STORE_READ_TIMEOUT_MS = 750

let cache: StoredConnection = {}
let profileCache: string | undefined
let hydrated = false
let hydration: Promise<void> | undefined
let revision = 0

export const connectionConfig: ConnectionConfigDriver = {
  getBaseUrl() {
    if (isolatedBackendUrl) return isolatedBackendUrl
    return cache.baseUrl || null
  },
  getToken() {
    if (isolatedBackendUrl) return null
    return cache.token || null
  },
  getPin() {
    if (isolatedBackendUrl) return null
    return cache.pin || null
  },
  save(config) {
    if (isolatedBackendUrl) return
    const baseUrl = config.baseUrl?.trim() || undefined
    const token = config.token?.trim() || undefined
    const pin = config.pin?.trim() || undefined
    revision += 1
    cache = { baseUrl, token, pin }
    hydrated = true
    // write-through to the Keychain; the sync cache is the source of truth for
    // the rest of this session.
    return Promise.all([
      persist(STORAGE_URL_KEY, baseUrl),
      persist(STORAGE_TOKEN_KEY, token),
      persist(STORAGE_PIN_KEY, pin),
    ]).then(() => {})
  },
  getProfile() {
    if (isolatedBackendUrl) return null
    return profileCache || null
  },
  setProfile(json) {
    if (isolatedBackendUrl) return
    revision += 1
    profileCache = json || undefined
    hydrated = true
    void persist(STORAGE_PROFILE_KEY, profileCache)
  },
  hydrate() {
    if (isolatedBackendUrl || FIXTURE_ONLY) return Promise.resolve()
    if (hydrated) return Promise.resolve()
    return (hydration ??= hydrate().finally(() => { hydration = undefined }))
  },
  isHydrated() {
    if (isolatedBackendUrl || FIXTURE_ONLY) return true
    return hydrated
  },
}

async function hydrate() {
  const startRevision = revision
  await hydrateLaunchConnection()
  const [baseUrl, token, pin, profile] = await Promise.all([
    readStored(STORAGE_URL_KEY),
    readStored(STORAGE_TOKEN_KEY),
    readStored(STORAGE_PIN_KEY),
    readStored(STORAGE_PROFILE_KEY),
  ])
  if (startRevision === revision) {
    cache = {
      baseUrl: baseUrl || undefined,
      token: token || undefined,
      pin: pin || undefined,
    }
    profileCache = profile || undefined
  }
  hydrated = true
}

function readStored(key: string) {
  return withTimeout(
    One.SecureStore.getItem(keychainKey(key)).catch(() => null),
    SECURE_STORE_READ_TIMEOUT_MS
  )
}

function withTimeout<T>(promise: Promise<T>, timeoutMs: number): Promise<T | null> {
  let timer: ReturnType<typeof setTimeout> | undefined
  const timeout = new Promise<null>((resolve) => {
    timer = setTimeout(() => resolve(null), timeoutMs)
  })
  return Promise.race([promise, timeout]).finally(() => {
    if (timer) clearTimeout(timer)
  })
}

async function persist(key: string, value: string | undefined) {
  try {
    if (value) await One.SecureStore.setItem(keychainKey(key), value)
    else await One.SecureStore.deleteItem(keychainKey(key))
  } catch {
    // keychain write failures are non-fatal — the in-memory cache still drives this session.
  }
}

// start the Keychain read as soon as this module is imported (api.ts pulls it in at
// the top of the module graph), so a saved daemon URL is usually in the sync cache
// before the store builds its first TeamMachineClient. until it resolves, getBaseUrl()
// returns null and api.ts uses the platform default.
void connectionConfig.hydrate()
