import { useCallback, useSyncExternalStore } from 'react'
import {
  readRecentsStorage,
  recentsStorageIsAsync,
  writeRecentsStorage,
  type RecentsStorageKeys,
} from './recentsStorage'

const MAX_STORED_LAUNCH_TARGET_RECENTS = 16

export function normalizeLaunchTargetRecents(value: unknown): string[] {
  if (!Array.isArray(value)) return []
  const seen = new Set<string>()
  const recents: string[] = []
  for (const item of value) {
    if (typeof item !== 'string') continue
    const id = item.trim()
    if (!id || seen.has(id)) continue
    seen.add(id)
    recents.push(id)
    if (recents.length >= MAX_STORED_LAUNCH_TARGET_RECENTS) break
  }
  return recents
}

export function parseLaunchTargetRecents(raw: string | null | undefined): string[] {
  if (!raw) return []
  try {
    return normalizeLaunchTargetRecents(JSON.parse(raw))
  } catch {
    return []
  }
}

export function recordLaunchTargetRecent(
  recents: readonly string[],
  targetId: string,
): string[] {
  const id = targetId.trim()
  if (!id) return normalizeLaunchTargetRecents(recents)
  return normalizeLaunchTargetRecents([id, ...recents.filter((item) => item !== id)])
}

export function sameLaunchTargetRecents(left: readonly string[], right: readonly string[]) {
  return left.length === right.length && left.every((item, index) => item === right[index])
}

export function createRecentsStore(keys: RecentsStorageKeys) {
  let recents: string[] = []
  let loaded = false
  let hydrating = false
  let revision = 0
  const listeners = new Set<() => void>()

  function notify() {
    listeners.forEach((listener) => listener())
  }

  function ensureLoaded() {
    if (loaded || hydrating) return
    const startRevision = revision
    try {
      const raw = readRecentsStorage(keys)
      if (raw instanceof Promise) {
        hydrating = true
        void raw
          .then((value) => {
            const stored = parseLaunchTargetRecents(value)
            if (startRevision === revision && !sameLaunchTargetRecents(recents, stored)) {
              recents = stored
              notify()
            }
          })
          .catch(() => {})
          .finally(() => {
            loaded = true
            hydrating = false
          })
        return
      }
      recents = parseLaunchTargetRecents(raw)
    } catch {
      // storage read failure is non-fatal; defaults drive this run.
    }
    loaded = true
  }

  function snapshot(): readonly string[] {
    ensureLoaded()
    return recents
  }

  function record(id: string): void {
    if (!recentsStorageIsAsync) ensureLoaded()
    const next = recordLaunchTargetRecent(recents, id)
    if (sameLaunchTargetRecents(recents, next)) return
    revision += 1
    recents = next
    loaded = true
    try {
      const result = writeRecentsStorage(keys, JSON.stringify(recents))
      if (result instanceof Promise) result.catch(() => {})
    } catch {
      // storage failures are non-fatal; the in-memory MRU still drives this run.
    }
    notify()
  }

  function useRecents(): readonly string[] {
    if (!recentsStorageIsAsync) ensureLoaded()
    const subscribe = useCallback((listener: () => void) => {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
      }
    }, [])
    return useSyncExternalStore(subscribe, snapshot, snapshot)
  }

  if (recentsStorageIsAsync) ensureLoaded()

  return { read: snapshot, record, useRecents }
}
