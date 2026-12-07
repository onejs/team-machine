import { useEffect } from 'react'
import { useZeroLiveRuntime } from '../tm/zeroClient'
import type { SessionRow } from '../tm/zeroSchema'
import { sessionById } from '../tm/data/session/queries'
import { sessionDetailWindow } from './sessionDetailWindow'

const DETAIL_SUBSCRIPTIONS_PER_FRAME = 6
const DETAIL_SLICE_BUDGET_MS = 2.5

export function SessionDetailSubscriptions() {
  const live = useZeroLiveRuntime()
  useEffect(() => {
    if (!live) return
    // subscribe directly to each visible row's Zero view without mounting a
    // React component per row, so background session column churn causes zero
    // React commits.
    const subscribed = new Map<string, () => void>()
    let frame: number | undefined

    function attach(id: string) {
      const entry = live!.getView(sessionById, { id })
      if (!entry) return
      const sync = () => {
        const [row] = entry.view.getSnapshot()
        sessionDetailWindow.setDetail(id, row as SessionRow | undefined)
      }
      const unsubscribe = entry.view.subscribe(sync, entry.ttl)
      subscribed.set(id, unsubscribe)
      sync()
    }

    function updateSubscriptions() {
      frame = undefined
      const retained = new Set(sessionDetailWindow.getSnapshot())
      for (const [id, unsubscribe] of subscribed) {
        if (retained.has(id)) continue
        subscribed.delete(id)
        unsubscribe()
      }

      let added = 0
      const sliceStart = performance.now()
      for (const id of retained) {
        if (subscribed.has(id)) continue
        if (
          added >= DETAIL_SUBSCRIPTIONS_PER_FRAME ||
          (added > 0 && performance.now() - sliceStart >= DETAIL_SLICE_BUDGET_MS)
        ) {
          scheduleUpdate()
          break
        }
        attach(id)
        added++
      }
    }

    // the roster can paint while the point queries attach over successive frames.
    function scheduleUpdate() {
      if (frame === undefined) frame = requestAnimationFrame(updateSubscriptions)
    }
    const unsubscribe = sessionDetailWindow.subscribe(scheduleUpdate)
    scheduleUpdate()
    return () => {
      unsubscribe()
      if (frame !== undefined) cancelAnimationFrame(frame)
      for (const stop of subscribed.values()) stop()
      subscribed.clear()
    }
  }, [live])

  return null
}
