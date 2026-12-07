// A Zero read that never completes must not look like one that is still loading.
//
// Zero is the only read path for structured state, by design: there is no REST
// fallback and adding one would give the same data two ways, which is the thing
// this repo bans. The cost of one path is that when it stops delivering, the app
// has nothing else to show, so it MUST say so instead of spinning. On 2026-07-27
// Zero was 100% dead (1934 sync failures, zero successes) and the phone sat on
// "Loading sessions" for four and a half hours: it had connected to the daemon
// perfectly and simply had no way to express "connected, but no data is coming".
//
// So every Zero-gated wait resolves, in bounded time, to something a person can
// read and act on. This is the shared primitive for that; do not re-derive a
// loading boolean from a query result at a call site.

import { useEffect, useEffectEvent, useState } from 'react'

// Long enough that a slow first sync is not accused of being broken, short
// enough that nobody sits in front of an unexplained spinner. A false "stalled"
// is self-correcting: the moment rows arrive the state returns to ready.
export const ZERO_READ_GRACE_MS = 10_000

export type ZeroReadState =
  // usable: the query completed, or rows are already on screen
  | 'ready'
  // still within the grace window, a spinner is honest here
  | 'loading'
  // grace elapsed with nothing delivered; the caller owes the user an explanation
  | 'stalled'

export function zeroReadState({
  complete,
  hasRows,
  awaiting,
  graceElapsed,
}: {
  complete: boolean
  hasRows: boolean
  // whether a Zero read is actually expected right now. false when running on
  // fixtures or while disconnected, where the caller owns that story instead.
  awaiting: boolean
  graceElapsed: boolean
}): ZeroReadState {
  if (!awaiting) return 'ready'
  if (complete || hasRows) return 'ready'
  return graceElapsed ? 'stalled' : 'loading'
}

export function useZeroReadState({
  complete,
  hasRows,
  awaiting,
  readKey,
}: {
  complete: boolean
  hasRows: boolean
  awaiting: boolean
  // A caller that changes which logical query it is awaiting must supply its
  // identity. Otherwise a new query can inherit the previous query's grace.
  readKey?: string
}): ZeroReadState {
  const waiting = awaiting && !complete && !hasRows
  const [stalled, setStalled] = useState<{ readKey: string | undefined }>()
  const graceElapsed = stalled !== undefined && stalled.readKey === readKey
  const isStalled = useEffectEvent(() => stalled !== undefined)

  useEffect(() => {
    if (isStalled()) setStalled(undefined)
    if (!waiting) return
    const id = setTimeout(() => setStalled({ readKey }), ZERO_READ_GRACE_MS)
    return () => clearTimeout(id)
  }, [readKey, waiting])

  return zeroReadState({ complete, hasRows, awaiting, graceElapsed })
}
