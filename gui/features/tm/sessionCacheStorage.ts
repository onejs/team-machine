import type { SessionCacheStorage } from './sessionCacheStorageTypes'

const STORAGE_KEY = 'agentbus:session-cache'

function storage(): Storage | null {
  try {
    return typeof window === 'undefined' ? null : window.localStorage
  } catch {
    return null
  }
}

export const sessionCacheStorage: SessionCacheStorage = {
  readSync() {
    return storage()?.getItem(STORAGE_KEY) ?? null
  },
  write(raw: string) {
    storage()?.setItem(STORAGE_KEY, raw)
  },
  async remove() {
    storage()?.removeItem(STORAGE_KEY)
  },
}
