import {
  STORAGE_PIN_KEY,
  STORAGE_PROFILE_KEY,
  STORAGE_TOKEN_KEY,
  STORAGE_URL_KEY,
  type ConnectionConfigDriver,
} from './connectionConfigShared'

function storage() {
  try {
    return typeof window === 'undefined' ? null : window.localStorage
  } catch {
    return null
  }
}

type ConnectionStorage = Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>

export function localConnectionConfig(storage: () => ConnectionStorage | null): ConnectionConfigDriver {
  return {
    getBaseUrl() {
      return storage()?.getItem(STORAGE_URL_KEY) || null
    },
    getToken() {
      return storage()?.getItem(STORAGE_TOKEN_KEY) || null
    },
    getPin() {
      return storage()?.getItem(STORAGE_PIN_KEY) || null
    },
    save(config) {
      const s = storage()
      if (!s) return
      const baseUrl = config.baseUrl?.trim()
      const token = config.token?.trim()
      const pin = config.pin?.trim()
      if (baseUrl) s.setItem(STORAGE_URL_KEY, baseUrl)
      else s.removeItem(STORAGE_URL_KEY)
      if (token) s.setItem(STORAGE_TOKEN_KEY, token)
      else s.removeItem(STORAGE_TOKEN_KEY)
      if (pin) s.setItem(STORAGE_PIN_KEY, pin)
      else s.removeItem(STORAGE_PIN_KEY)
    },
    getProfile() {
      return storage()?.getItem(STORAGE_PROFILE_KEY) || null
    },
    setProfile(json) {
      const s = storage()
      if (!s) return
      if (json) s.setItem(STORAGE_PROFILE_KEY, json)
      else s.removeItem(STORAGE_PROFILE_KEY)
    },
    async hydrate() {
      // localStorage is already synchronous.
    },
    isHydrated() {
      return true
    },
  }
}

export const connectionConfig = localConnectionConfig(storage)
