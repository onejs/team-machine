import { One } from 'one'
import { useEffect } from 'react'

// the chats on screen in this app, so an alert from one of them raises nothing:
// the person is already looking at it.
const shown = new Map<string, number>()

export function useChatOnScreen(sessionId: string) {
  useEffect(() => {
    if (!sessionId) return
    shown.set(sessionId, (shown.get(sessionId) ?? 0) + 1)
    return () => {
      const count = (shown.get(sessionId) ?? 1) - 1
      if (count > 0) shown.set(sessionId, count)
      else shown.delete(sessionId)
    }
  }, [sessionId])
}

export function chatOnScreen(sessionId: string | null | undefined): boolean {
  if (!sessionId || !shown.has(sessionId)) return false
  return One.AppState.current() === 'active'
}
