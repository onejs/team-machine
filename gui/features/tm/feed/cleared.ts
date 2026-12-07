import { readFeedStorage, writeFeedStorage } from './feedStorage'
import { flushOnExit } from '~/interface/tm/persistLifecycle'
import { startTransition, useMemo, useSyncExternalStore } from 'react'

// device-local timestamps let a re-shared item become new again.
const KEY = 'team-machine.feedCleared'
const MAX_CLEARED = 2000
const WRITE_DEBOUNCE_MS = 250

let clearedMap: Record<string, number> = {}
let snapshot: Readonly<Record<string, number>> = clearedMap
const listeners = new Set<() => void>()
let pendingWriteTimer: ReturnType<typeof setTimeout> | undefined
let writeDirty = false

function flushWrite() {
  if (pendingWriteTimer !== undefined) {
    clearTimeout(pendingWriteTimer)
    pendingWriteTimer = undefined
  }
  if (!writeDirty) return
  writeDirty = false
  return writeFeedStorage(KEY, JSON.stringify(clearedMap)).catch(() => {})
}

function scheduleWrite() {
  writeDirty = true
  if (pendingWriteTimer !== undefined) clearTimeout(pendingWriteTimer)
  pendingWriteTimer = setTimeout(() => {
    pendingWriteTimer = undefined
    void flushWrite()
  }, WRITE_DEBOUNCE_MS)
}

flushOnExit(flushWrite)

function notify(write: boolean) {
  snapshot = { ...clearedMap }
  // keep cleared state immediately readable via getFeedCleared(), while running
  // shell/feed badge re-renders as a non-blocking transition and coalescing
  // storage serialization across rapid PiP closes.
  startTransition(() => {
    for (const listener of listeners) listener()
  })
  if (write) scheduleWrite()
}

readFeedStorage(KEY)
  .then((stored) => {
    if (!stored) return
    const parsed = JSON.parse(stored) as Record<string, unknown>
    for (const [key, ts] of Object.entries(parsed)) {
      if (typeof ts === 'number' && !(key in clearedMap)) clearedMap[key] = ts
    }
    notify(false)
  })
  .catch(() => {})

export function setFeedCleared(keys: string | readonly string[], at = Date.now()) {
  for (const key of typeof keys === 'string' ? [keys] : keys) clearedMap[key] = at
  const entries = Object.entries(clearedMap)
  if (entries.length > MAX_CLEARED) {
    entries.sort((a, b) => a[1] - b[1])
    clearedMap = Object.fromEntries(entries.slice(entries.length - MAX_CLEARED))
  }
  notify(true)
}

export function unmarkFeedCleared(keys: string | readonly string[]) {
  let changed = false
  for (const key of typeof keys === 'string' ? [keys] : keys) {
    if (key in clearedMap) {
      delete clearedMap[key]
      changed = true
    }
  }
  if (changed) notify(true)
}

export function getFeedCleared(): Readonly<Record<string, number>> {
  return snapshot
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

const unsubscribeNothing = () => () => {}

export function useFeedCleared(enabled = true): Readonly<Record<string, number>> {
  const [subscribeCleared, readCleared] = useMemo(() => {
    let cached = snapshot
    return [
      enabled ? subscribe : unsubscribeNothing,
      () => {
        if (enabled) cached = snapshot
        return cached
      },
    ] as const
  }, [enabled])
  return useSyncExternalStore(subscribeCleared, readCleared, readCleared)
}
