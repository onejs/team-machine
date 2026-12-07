import { memo, useLayoutEffect, useRef } from 'react'
import { nowMs } from '~/features/tm/now'
import { IS_WEB } from '~/features/tm/platform'
import './running-elapsed.web.css'

// how long a running call has taken. one shared ticker sets each mounted
// clock's data-elapsed, which css draws, so a running call never re-renders react
// (paseo docs/running-indicators.md). seconds, then minutes alone after one.
export function formatElapsed(ms: number): string {
  const seconds = Math.floor(ms / 1000)
  if (seconds < 60) return `${seconds}s`
  const minutes = Math.floor(seconds / 60)
  return minutes < 60 ? `${minutes}m` : `${Math.floor(minutes / 60)}h ${minutes % 60}m`
}

// most calls finish within a beat; a clock that flashes 0s and vanishes is noise
const SHOW_AFTER_MS = 2000

const clocks = new Map<HTMLSpanElement, number>()
let ticker: ReturnType<typeof setInterval> | undefined

function paint(el: HTMLSpanElement, since: number, now: number) {
  const ms = now - since
  if (ms < SHOW_AFTER_MS) return el.removeAttribute('data-elapsed')
  const text = formatElapsed(ms)
  if (el.getAttribute('data-elapsed') !== text) el.setAttribute('data-elapsed', text)
}

function tick() {
  const now = nowMs()
  for (const [el, since] of clocks) paint(el, since, now)
}

export const RunningElapsed = memo(function RunningElapsed({ since }: { since: number }) {
  const ref = useRef<HTMLSpanElement>(null)
  useLayoutEffect(() => {
    const el = ref.current
    if (!el) return
    clocks.set(el, since)
    paint(el, since, nowMs())
    ticker ??= setInterval(tick, 1000)
    return () => {
      clocks.delete(el)
      if (clocks.size) return
      clearInterval(ticker)
      ticker = undefined
    }
  }, [since])
  if (!IS_WEB) return null
  return <span ref={ref} className="tm-elapsed" aria-hidden="true" />
})
