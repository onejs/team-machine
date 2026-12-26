import { useCallback, useEffect, useRef } from 'react'
import type { ScrollEvent } from 'one'

const scrolling = new Set<object>()
const pending = new Set<() => void>()
const pendingWakes = new Set<() => void>()
const scrollSettleMs = 48
const wheelScrollSettleMs = 120
const backgroundRosterWakeIntervalMs = 200
const slideHoldMs = 1000
let publishFrame: number | undefined
let wakeTimer: ReturnType<typeof setTimeout> | undefined
let lastWakeAt = -Infinity
let backgroundRosterReaders = 0
let publishingOne: (() => void) | undefined

function flushScheduledWakes() {
  wakeTimer = undefined
  if (scrolling.size) {
    if (pendingWakes.size) deferWhileScrolling(flushPendingWakes)
    return
  }
  flushPendingWakes()
}

export function flushPendingWakes() {
  if (wakeTimer !== undefined) {
    clearTimeout(wakeTimer)
    wakeTimer = undefined
  }
  cancelScrollUpdate(flushPendingWakes)
  if (!pendingWakes.size) return
  lastWakeAt = performance.now()
  const wakes = Array.from(pendingWakes)
  pendingWakes.clear()
  for (const request of wakes) request()
}

export function coalesceBackgroundRosterWakes() {
  backgroundRosterReaders++
  return () => {
    if (--backgroundRosterReaders === 0) flushPendingWakes()
  }
}

export function _setScrollStateForTest(scroll: object, active: boolean) {
  if (active) scrolling.add(scroll)
  else settleScroll(scroll)
}

function settleScroll(scroll: object) {
  if (scrolling.delete(scroll)) scheduleVisibleUpdate()
}

export function deferWhileScrolling(publish: () => void) {
  if (!scrolling.size) {
    if (publishingOne === publish) return false
    if (!pending.size && publishFrame === undefined && !publishingOne) return false
  }
  pending.add(publish)
  return true
}

export function cancelScrollUpdate(publish: () => void) {
  pending.delete(publish)
}

// each pull reads through the latest cookie, so a single trailing pull covers a burst.
export function gateLiveWake(request: () => void) {
  return () => {
    if (scrolling.size) {
      pendingWakes.add(request)
      deferWhileScrolling(flushPendingWakes)
      return
    }
    if (!backgroundRosterReaders) {
      request()
      return
    }
    const now = performance.now()
    const remaining = lastWakeAt + backgroundRosterWakeIntervalMs - now
    if (remaining <= 0) {
      lastWakeAt = now
      forgetLiveWake(request)
      request()
      return
    }
    pendingWakes.add(request)
    wakeTimer ??= setTimeout(flushScheduledWakes, remaining)
  }
}

export function forgetLiveWake(request: () => void) {
  pendingWakes.delete(request)
  if (!pendingWakes.size) {
    if (wakeTimer !== undefined) {
      clearTimeout(wakeTimer)
      wakeTimer = undefined
    }
    cancelScrollUpdate(flushPendingWakes)
  }
}

function scheduleNextFrame(cb: () => void): number {
  return typeof requestAnimationFrame === 'function'
    ? requestAnimationFrame(cb)
    : (setTimeout(cb, 16) as unknown as number)
}

function scheduleVisibleUpdate() {
  if (publishFrame !== undefined || scrolling.size || !pending.size) return
  publishFrame = scheduleNextFrame(() => {
    publishFrame = undefined
    if (scrolling.size) return
    // always drain one view per frame so settling never piles multiple views
    // into one large uninterruptible commit.
    for (const publish of pending) {
      pending.delete(publish)
      publishingOne = publish
      try {
        publish()
      } finally {
        publishingOne = undefined
        scheduleVisibleUpdate()
      }
      return
    }
  })
}

export function useZeroScrollActivity(enabled: boolean) {
  const state = useRef<{ stopTimer?: ReturnType<typeof setTimeout>; gestureActive?: boolean }>({})

  const clearStop = useCallback(() => {
    const scroll = state.current
    if (scroll.stopTimer === undefined) return
    clearTimeout(scroll.stopTimer)
    scroll.stopTimer = undefined
  }, [])

  useEffect(() => {
    if (!enabled) return
    const scroll = state.current
    return () => {
      scroll.gestureActive = false
      clearStop()
      settleScroll(scroll)
    }
  }, [clearStop, enabled])

  return useCallback((phase: ScrollEvent['phase']) => {
    if (!enabled) return
    const scroll = state.current
    switch (phase) {
      case 'drag-start':
      case 'momentum-start':
        scroll.gestureActive = true
        clearStop()
        scrolling.add(scroll)
        break
      case 'drag-end':
      case 'momentum-end':
        scroll.gestureActive = false
        clearStop()
        if (!scrolling.has(scroll)) break
        // uikit can begin momentum after drag-end; let the final display frames settle.
        scroll.stopTimer = setTimeout(() => {
          scroll.stopTimer = undefined
          settleScroll(scroll)
        }, scrollSettleMs)
        break
      case 'scroll':
        if (scroll.gestureActive) break
        clearStop()
        scrolling.add(scroll)
        scroll.stopTimer = setTimeout(() => {
          scroll.stopTimer = undefined
          settleScroll(scroll)
        }, wheelScrollSettleMs)
        break
    }
  }, [clearStop, enabled])
}

export function useZeroListScroll(active: boolean) {
  const trackScroll = useZeroScrollActivity(active)
  const onScroll = useCallback((event: ScrollEvent) => trackScroll(event.phase), [trackScroll])
  return active ? onScroll : undefined
}

// a page sliding back into view catches up once it has landed, not during the slide.
// one disconnects a covered page's effects, so a reconnect is the start of its return.
// uikit can drop a slide's end, so each hold is bounded.
export function useZeroSlideReturn(
  navigation: { addListener: (event: 'transitionEnd', listener: () => void) => () => void },
  focused: boolean,
) {
  const slide = useRef<{ covered?: boolean; limit?: ReturnType<typeof setTimeout> }>({})
  const land = useCallback(() => {
    clearTimeout(slide.current.limit)
    settleScroll(slide.current)
  }, [])
  const hold = useCallback(() => {
    clearTimeout(slide.current.limit)
    scrolling.add(slide.current)
    slide.current.limit = setTimeout(land, slideHoldMs)
  }, [land])
  useEffect(() => {
    const state = slide.current
    if (state.covered) hold()
    return () => {
      state.covered = true
      land()
    }
  }, [hold, land])
  // a swipe gives the page focus when the finger lifts, with the rest of the slide to go.
  // losing focus is a push, and the page it opens must fill at once.
  useEffect(() => {
    if (!focused) return
    if (scrolling.has(slide.current)) hold()
    return land
  }, [focused, hold, land])
  useEffect(() => navigation.addListener('transitionEnd', land), [land, navigation])
}
