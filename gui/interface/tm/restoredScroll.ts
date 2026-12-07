import { useCallback, useEffect, useRef } from 'react'
import { uiStateMap } from './uiState'
import { useLatestRef } from './useStableCallback'

// where a scrolling surface was left, kept across launches
// (specs/mobile-ui-state.md). spread the result onto the scrolling element:
//
//   const scroll = useRestoredScroll(`share:${item.id}`)
//   <div {...scrollY} {...scroll}>…</div>
//
// a saved offset is reapplied as the content grows (a share's text arrives after
// the card mounts), until it is reached or the reader scrolls.
const offsets = uiStateMap<number>(
  'scrollOffsets',
  (stored): stored is number => typeof stored === 'number' && Number.isFinite(stored),
  200,
)
const WRITE_THROTTLE_MS = 200

type ScrollEvent = { currentTarget: HTMLElement }

export type RestoredScroll = {
  ref: (element: HTMLDivElement | null) => void
  onScroll: (event: ScrollEvent) => void
}

export function useRestoredScroll(
  id: string | undefined,
  onOffsetChange?: (offset: number) => void,
): RestoredScroll {
  const onOffsetChangeRef = useLatestRef(onOffsetChange)
  // the id the mounted element saves under, the offset still to reach, and the
  // scrollTops our attempts produced (their scroll events can arrive after a
  // later attempt): a scroll event anywhere else is the reader taking over.
  const key = useRef<string | undefined>(undefined)
  const pending = useRef<number | undefined>(undefined)
  const applied = useRef<number[]>([])
  const latest = useRef<number | undefined>(undefined)
  const writeTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const stopRestoring = useRef<(() => void) | undefined>(undefined)

  const write = useCallback(() => {
    clearTimeout(writeTimer.current)
    writeTimer.current = undefined
    if (key.current === undefined || latest.current === undefined) return
    offsets.set(key.current, latest.current > 0 ? latest.current : undefined)
    latest.current = undefined
  }, [])

  const ref = useCallback(
    (element: HTMLDivElement | null) => {
      stopRestoring.current?.()
      write()
      key.current = element ? id : undefined
      const target = id !== undefined && element ? offsets.get(id) : undefined
      if (!element || target === undefined) return
      pending.current = target
      applied.current = []
      const observer = new ResizeObserver(() => attempt())
      const finish = () => {
        pending.current = undefined
        stopRestoring.current = undefined
        observer.disconnect()
      }
      const attempt = () => {
        if (pending.current === undefined) return
        element.scrollTop = pending.current
        const reached = element.scrollTop
        applied.current.push(reached)
        if (Math.abs(reached - pending.current) <= 1) finish()
      }
      stopRestoring.current = finish
      observer.observe(element)
      const content = element.children[0]
      if (content) observer.observe(content)
      attempt()
    },
    [id, write],
  )

  const onScroll = useCallback(
    (event: ScrollEvent) => {
      const offset = event.currentTarget.scrollTop
      if (pending.current !== undefined) {
        if (applied.current.some((value) => Math.abs(offset - value) <= 1)) return
        stopRestoring.current?.()
      }
      onOffsetChangeRef.current?.(offset)
      latest.current = offset
      if (writeTimer.current === undefined) writeTimer.current = setTimeout(write, WRITE_THROTTLE_MS)
    },
    [onOffsetChangeRef, write],
  )

  useEffect(() => () => {
    stopRestoring.current?.()
    write()
  }, [write])

  return { ref, onScroll }
}
