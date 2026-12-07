import { useEffect, useSyncExternalStore } from 'react'

// sessions a mounted feed surface holds open (an agent card, a chat's own
// feed). the feed's windows carry recent and waiting rows; these sessions get
// their whole inbox history while something shows them.
const holds = new Map<string, number>()
let sessions: readonly string[] = []
const listeners = new Set<() => void>()

function publish() {
  sessions = [...holds.keys()].sort()
  for (const listener of listeners) listener()
}

export function useHoldFeedSession(sessionId: string | undefined) {
  useEffect(() => {
    if (!sessionId) return
    const count = (holds.get(sessionId) ?? 0) + 1
    holds.set(sessionId, count)
    if (count === 1) publish()
    return () => {
      const left = (holds.get(sessionId) ?? 1) - 1
      if (left > 0) holds.set(sessionId, left)
      else {
        holds.delete(sessionId)
        publish()
      }
    }
  }, [sessionId])
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

export function useHeldFeedSessions(): readonly string[] {
  return useSyncExternalStore(subscribe, () => sessions, () => sessions)
}
