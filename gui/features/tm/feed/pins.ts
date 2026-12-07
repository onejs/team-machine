import { readFeedStorage, writeFeedStorage } from './feedStorage'
import { useSyncExternalStore } from 'react'
import type { FeedEntry } from './model'

// "save for later": feed entries the user pinned, keyed by feed entry key.
// device-local (this app has no AsyncStorage). pins are a personal triage choice, not shared state.
const KEY = 'team-machine.feedPins'
const MAX_PINS = 500

type Pin = { at: number; inboxIds?: string[] }
let pinMap: Record<string, Pin> = {}
let pins: ReadonlyMap<string, Pin> = new Map()
const listeners = new Set<() => void>()

function notify(write: boolean) {
  pins = new Map(Object.entries(pinMap))
  listeners.forEach((listener) => listener())
  if (write) writeFeedStorage(KEY, JSON.stringify(pinMap)).catch(() => {})
}

readFeedStorage(KEY)
  .then((stored) => {
    if (!stored) return
    const parsed = JSON.parse(stored) as Record<string, unknown>
    for (const [key, ts] of Object.entries(parsed)) {
      if (key in pinMap) continue
      if (typeof ts === 'number') pinMap[key] = { at: ts }
      else if (ts && typeof ts === 'object' && 'at' in ts && typeof ts.at === 'number') {
        const inboxIds = 'inboxIds' in ts && Array.isArray(ts.inboxIds)
          ? ts.inboxIds.filter((id): id is string => typeof id === 'string')
          : undefined
        pinMap[key] = { at: ts.at, inboxIds }
      }
    }
    notify(false)
  })
  .catch(() => {})

export function setFeedPinned(key: string, pinned: boolean, inboxIds?: string[]) {
  if (pinned === key in pinMap) return
  if (pinned) {
    pinMap[key] = { at: Date.now(), inboxIds }
    capPins()
  } else {
    delete pinMap[key]
  }
  notify(true)
}

// a saved agent card included the shares it already contained.
export function migrateFeedPins(snapshot: ReadonlyMap<string, Pin>, entries: readonly FeedEntry[]) {
  if (snapshot !== pins) return
  const legacy = [...snapshot.keys()].filter((key) => key.startsWith('agent:'))
  if (legacy.length === 0) return
  for (const entry of entries) {
    const pin = entry.legacyAgentKey ? pinMap[entry.legacyAgentKey] : undefined
    if (pin && entry.createdAt <= pin.at) {
      pinMap[entry.key] ??= { at: pin.at, inboxIds: entry.inboxIds }
    }
  }
  for (const key of legacy) delete pinMap[key]
  capPins()
  notify(true)
}

function capPins() {
  const entries = Object.entries(pinMap)
  if (entries.length > MAX_PINS) {
    entries.sort(([, a], [, b]) => b.at - a.at)
    pinMap = Object.fromEntries(entries.slice(0, MAX_PINS))
  }
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

export function useFeedPins(): ReadonlyMap<string, Pin> {
  return useSyncExternalStore(subscribe, () => pins, () => pins)
}
