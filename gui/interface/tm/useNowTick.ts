import { startTransition, useEffect, useRef, useState } from 'react'
import { nowMs } from '~/features/tm/now'
import { cancelScrollUpdate, deferWhileScrolling } from '~/features/tm/zero/scrollUpdates'

const clocks = new Map<number, ReturnType<typeof createClock>>()

function createClock(intervalMs: number) {
  let timer: ReturnType<typeof setInterval>
  const listeners = new Set<(now: number) => void>()
  const flush = () => {
    const now = nowMs()
    // a clock tick is never urgent: as a transition it yields to scrolling and input
    startTransition(() => {
      for (const notify of listeners) notify(now)
    })
  }
  return {
    subscribe(listener: (now: number) => void) {
      if (!listeners.size) {
        timer = setInterval(() => {
          if (!deferWhileScrolling(flush)) flush()
        }, intervalMs)
      }
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
        if (!listeners.size) {
          clearInterval(timer)
          cancelScrollUpdate(flush)
        }
      }
    },
  }
}

export function useNowTick(intervalMs = 30_000, enabled = true) {
  const [now, setNow] = useState(nowMs)
  const wasEnabled = useRef(enabled)
  useEffect(() => {
    const resuming = enabled && !wasEnabled.current
    wasEnabled.current = enabled
    if (!enabled) return
    if (resuming) {
      startTransition(() => setNow(nowMs()))
    }
    let clock = clocks.get(intervalMs)
    if (!clock) clocks.set(intervalMs, (clock = createClock(intervalMs)))
    return clock.subscribe(setNow)
  }, [enabled, intervalMs])
  return now
}
