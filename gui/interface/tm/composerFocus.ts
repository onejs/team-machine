import { useEffect } from 'react'
import { useLatestRef } from './useStableCallback'

// a tiny renderer-agnostic focus signal between the feed and the single docked
// composer. tapping a feed card targets that session AND should pop the keyboard
// with the composer input focused — but the TextInput lives in MobileComposer, so
// the feed can't focus it directly. the feed calls requestComposerFocus(sessionId)
// and the composer subscribes via useComposerFocusRequest to focus its input. same
// external-store shape as composerDrafts.ts, no React context plumbing through the
// stack. (kept separate from composerDrafts so the composer's draft state and its
// imperative focus are independent concerns.)

type FocusRequest = { sessionId: string; token: number }

const listeners = new Set<(req: FocusRequest) => void>()
let tokenSeq = 0
// a chat pushed with a focus request mounts its page's composer after the
// request, so the request waits until a composer takes it.
let pending: FocusRequest | null = null

export function requestComposerFocus(sessionId: string) {
  tokenSeq += 1
  const req: FocusRequest = { sessionId, token: tokenSeq }
  pending = req
  for (const listener of listeners) listener(req)
}

export function settleComposerFocus(sessionId: string) {
  if (pending?.sessionId === sessionId) pending = null
}

// subscribe a composer to focus requests. `onFocus(sessionId)` fires once per
// request (deduped by token so a re-render can't double-fire). the composer
// focuses its input when the request names its session.
export function useComposerFocusRequest(onFocus: (sessionId: string) => void, sessionId?: string) {
  const handlerRef = useLatestRef(onFocus)
  useEffect(() => {
    let lastToken = 0
    const listener = (req: FocusRequest) => {
      if (req.token === lastToken) return
      lastToken = req.token
      handlerRef.current(req.sessionId)
    }
    listeners.add(listener)
    if (pending && (!sessionId || pending.sessionId === sessionId)) listener(pending)
    return () => {
      listeners.delete(listener)
    }
  }, [handlerRef, sessionId])
}
