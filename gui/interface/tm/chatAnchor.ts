import { useEffect, useState, useSyncExternalStore, type RefObject } from 'react'
import type { VirtualListHandle } from 'one'

// a message a chat should open at: a search hit or a find result. the chat
// pages back until the row is loaded, then scrolls to it once.
export type ChatAnchor = { sessionId: string; seq?: number; tsMs: number; token: number }

let current: ChatAnchor | undefined
let tokens = 0
const listeners = new Set<() => void>()

function publish(next: ChatAnchor | undefined) {
  current = next
  for (const listener of listeners) listener()
}

export function requestChatAnchor(anchor: Omit<ChatAnchor, 'token'>) {
  publish({ ...anchor, token: ++tokens })
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

function useChatAnchor(sessionId: string): ChatAnchor | undefined {
  const anchor = useSyncExternalStore(subscribe, () => current, () => current)
  return anchor?.sessionId === sessionId ? anchor : undefined
}

type AnchorRow = { id: string; seq?: number; tsMs: number }

// the row holding the anchor: the exact event, else the last row at or before
// it, since one row can fold several events. -1 while the anchor is older than
// every loaded row.
export function anchorRowIndex(rows: readonly AnchorRow[], anchor: Pick<ChatAnchor, 'seq' | 'tsMs'>): number {
  let best = -1
  for (let index = 0; index < rows.length; index++) {
    const row = rows[index]!
    const at = anchor.seq !== undefined && row.seq !== undefined
      ? row.seq - anchor.seq
      : row.tsMs - anchor.tsMs
    if (at === 0) return index
    if (at < 0) best = index
  }
  return best
}

export type ChatAnchorState = 'seeking' | 'unavailable'

export function useChatAnchorReveal({ sessionId, rows, loaded, hasMore, loadingOlder, onLoadOlder, listRef }: {
  sessionId: string
  rows: readonly AnchorRow[]
  loaded: boolean
  hasMore: boolean
  loadingOlder: boolean
  onLoadOlder?: () => void
  listRef: RefObject<VirtualListHandle | null>
}): { highlightId?: string; state?: ChatAnchorState; retry: () => void; dismiss: () => void } {
  const anchor = useChatAnchor(sessionId)
  const [highlight, setHighlight] = useState<{ token: number; id: string }>()
  const [unavailable, setUnavailable] = useState<number>()
  const index = anchor && loaded ? anchorRowIndex(rows, anchor) : -1
  // every loaded row is newer than the anchor, so it lies in older history
  const older = !!anchor && loaded && index < 0
  useEffect(() => {
    if (!anchor || !loaded) return
    if (older) {
      if (hasMore && onLoadOlder) {
        if (!loadingOlder) onLoadOlder()
        return
      }
      setUnavailable(anchor.token)
      return
    }
    const row = rows[index]
    if (!row) return
    listRef.current?.scrollToIndex({ index, viewPosition: 0.3, animated: false })
    setHighlight({ token: anchor.token, id: row.id })
    publish(undefined)
  }, [anchor, hasMore, index, listRef, loaded, loadingOlder, older, onLoadOlder, rows])
  useEffect(() => {
    if (!highlight) return
    const timer = setTimeout(() => setHighlight(undefined), HIGHLIGHT_MS)
    return () => clearTimeout(timer)
  }, [highlight])
  const failed = anchor !== undefined && unavailable === anchor.token
  return {
    highlightId: highlight?.id,
    state: failed ? 'unavailable' : anchor && loaded ? 'seeking' : undefined,
    retry: () => anchor && requestChatAnchor(anchor),
    dismiss: () => publish(undefined),
  }
}

const HIGHLIGHT_MS = 2_400
