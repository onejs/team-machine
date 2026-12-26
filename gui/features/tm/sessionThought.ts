import { useCallback, useSyncExternalStore } from 'react'

// the line each working agent last said it was thinking about. it lives outside
// the shared model, so a new one wakes only the chat that shows it.
const thoughts = new Map<string, string>()
const listeners = new Map<string, Set<() => void>>()

export function publishSessionThought(sessionId: string, text: string) {
  if ((thoughts.get(sessionId) ?? '') === text) return
  if (text) thoughts.set(sessionId, text)
  else thoughts.delete(sessionId)
  for (const listener of listeners.get(sessionId) ?? []) listener()
}

export function useSessionThought(sessionId: string): string | undefined {
  const subscribe = useCallback((listener: () => void) => {
    const own = listeners.get(sessionId) ?? new Set()
    listeners.set(sessionId, own.add(listener))
    return () => {
      own.delete(listener)
      if (!own.size) listeners.delete(sessionId)
    }
  }, [sessionId])
  return useSyncExternalStore(subscribe, () => thoughts.get(sessionId))
}
