import { useCallback, useEffect, useRef, useState } from 'react'
import { sessionDetailWindow } from '~/features/session/sessionDetailWindow'
import { cancelScrollUpdate, deferWhileScrolling } from '~/features/tm/zero/scrollUpdates'
import type { OverviewListItem } from './overviewGridNativeTypes'
import { overviewSessionWindow } from './overviewSessionWindow'
import { useLatestRef } from './useStableCallback'

const SCROLL_DETAIL_SETTLE_MS = 120

function sameWindowLayout(
  previousItems: readonly OverviewListItem[],
  previousEnds: readonly number[],
  items: readonly OverviewListItem[],
  ends: readonly number[],
) {
  if (previousItems.length !== items.length) return false
  for (let index = 0; index < items.length; index++) {
    if (previousEnds[index] !== ends[index]) return false
    const previous = previousItems[index]
    const item = items[index]
    if (item === previous) continue
    if (item.type === 'card' || item.type === 'child') {
      if (previous.type !== 'card' && previous.type !== 'child') return false
      if (previous.card.sessionId !== item.card.sessionId) return false
    } else if (previous.type !== item.type) return false
  }
  return true
}

type SelectionSignal = {
  get(): string
  subscribe(listener: () => void): () => void
}

export function useBoardSessionWindow(
  items: readonly OverviewListItem[],
  ends: readonly number[],
  height: number,
  clippedTop: number,
  topInset: number,
  overfetch: number,
  selectedId?: string | SelectionSignal,
  chatTargetId?: string,
) {
  const [owner] = useState(() => Symbol('board'))
  const yRef = useRef(-clippedTop)
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const settleAt = useRef(0)
  const itemsRef = useLatestRef(items)
  const endsRef = useLatestRef(ends)
  const selectedSignal = typeof selectedId === 'object' ? selectedId : undefined
  const selectedStatic = typeof selectedId === 'string' ? selectedId : undefined
  const commit = useCallback((y: number) => {
    const ids = overviewSessionWindow(
      itemsRef.current,
      endsRef.current,
      y,
      height,
      clippedTop,
      topInset,
      overfetch,
    )
    const activeId = selectedSignal ? selectedSignal.get() : selectedStatic
    if (activeId) ids.add(activeId)
    if (chatTargetId) ids.add(chatTargetId)
    sessionDetailWindow.setOwner(owner, Array.from(ids))
  }, [chatTargetId, clippedTop, endsRef, height, itemsRef, overfetch, owner, selectedSignal, selectedStatic, topInset])
  const commitRef = useLatestRef(commit)
  const settle = useCallback(function settleWindow() {
    if (timerRef.current !== null) {
      clearTimeout(timerRef.current)
      timerRef.current = null
    }
    const remaining = settleAt.current - performance.now()
    if (remaining > 0) {
      timerRef.current = setTimeout(settleWindow, remaining)
    } else {
      if (deferWhileScrolling(settleWindow)) return
      commitRef.current(yRef.current)
    }
  }, [commitRef])
  const update = useCallback((y: number, scrollEnded = false) => {
    yRef.current = y
    // momentum can end before the scroll gate releases the final display frames.
    settleAt.current = scrollEnded ? 0 : performance.now() + SCROLL_DETAIL_SETTLE_MS
    if (scrollEnded || timerRef.current === null) settle()
  }, [settle])
  const previousLayout = useRef<{ commit: typeof commit; items: typeof items; ends: typeof ends } | null>(null)
  useEffect(() => {
    const previous = previousLayout.current
    previousLayout.current = { commit, items, ends }
    if (timerRef.current !== null) return
    if (previous?.commit === commit && sameWindowLayout(previous.items, previous.ends, items, ends)) return
    settle()
  }, [commit, ends, items, settle])
  useEffect(() => {
    if (!selectedSignal) return
    return selectedSignal.subscribe(() => settle())
  }, [selectedSignal, settle])
  useEffect(() => () => {
    previousLayout.current = null
    if (timerRef.current !== null) {
      clearTimeout(timerRef.current)
      timerRef.current = null
    }
    cancelScrollUpdate(settle)
    sessionDetailWindow.setOwner(owner, [])
  }, [owner, settle])
  return update
}
