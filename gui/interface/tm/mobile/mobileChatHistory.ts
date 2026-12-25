import { useSyncExternalStore } from 'react'
import { resolvedPendingSessionId } from '~/features/tm/pendingSessionLaunch'
import { NavigationHistory } from '../navigationHistory'

// last-visited chat history for the mobile composer. every selection change
// funnels through setMobileOverviewSelectedSessionId, which records here;
// pulling the empty composer right/left walks back/forward, browser-style.
const history = new NavigationHistory()
const MOBILE_CHAT_TAB = 'mobile-overview'
// the shell's recent chats follow the history as it moves.
const listeners = new Set<() => void>()
// the chats visited, most recent first, each once: the shell's bar over the
// tab bar offers them, independent of where back and forward stand.
const RECENT_LIMIT = 8
let recent: readonly string[] = []

function moved<T>(entry: T): T {
  listeners.forEach((listener) => listener())
  return entry
}

export function recordChatVisit(sessionId: string) {
  if (!sessionId) return
  // the recents follow every visit, including a return to the chat a back walk
  // left the history on, so the bar always leads with the chat seen last.
  const recentChanged = recent[0] !== sessionId
  if (recentChanged) recent = [sessionId, ...recent.filter((id) => id !== sessionId)].slice(0, RECENT_LIMIT)
  // re-selecting the current chat (including the selection change a history
  // walk itself applies) must not truncate the forward stack.
  if (history.peek()?.sessionId !== sessionId) history.push({ tabId: MOBILE_CHAT_TAB, sessionId })
  else if (!recentChanged) return
  moved(sessionId)
}

export function chatHistoryBack(): string | undefined {
  return moved(history.goBack()?.sessionId)
}

// closing the current chat yields to the previously visited chat — never the
// coordinator by default. returns undefined when there is no earlier visit, or
// when the stack top isn't the closing chat (the stack is left untouched, so a
// surprising state degrades to the old clear-selection behavior, not a jump).
export function chatHistoryBackPast(sessionId: string): string | undefined {
  if (!sessionId || history.peek()?.sessionId !== sessionId) return undefined
  return moved(history.goBack()?.sessionId)
}

export function chatHistoryForward(): string | undefined {
  return moved(history.goForward()?.sessionId)
}

// walks to the nearest visited chat that is still open and not the one showing. a launch
// recorded under its pending id resolves to the chat it became.
export function stepChatHistory(
  direction: 'back' | 'forward',
  current: string | undefined,
  isOpen: (sessionId: string) => boolean,
): string | undefined {
  const step = direction === 'back' ? chatHistoryBack : chatHistoryForward
  for (let visited = step(); visited; visited = step()) {
    const id = resolvedPendingSessionId(visited)
    if (id !== current && isOpen(id)) return id
  }
  return undefined
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

// the chats last visited, most recent first.
export function useRecentChats(): readonly string[] {
  return useSyncExternalStore(subscribe, () => recent)
}
