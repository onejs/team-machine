import { One, style, useSafeAreaInsets } from 'one'
import { Gestures, useGesture } from 'one/gestures'
import { Values, useKeyboardValues, useValue } from 'one/values'
import { pill, pillAction, pillText, pillWithActions } from '~/interface/platform/compactToastStyles'
import { memo, useEffect, useId, useLayoutEffect, useMemo, useRef, useSyncExternalStore } from 'react'
import { TopLayer } from '~/interface/platform/topLayer'
import { column } from '~/interface/layout'
import type { MiniToastAction, MiniToastOptions } from './miniToastTypes'

export type { MiniToastAction, MiniToastOptions } from './miniToastTypes'

// the small dark pill over the bottom edge: a one-line notice with up to two
// actions (the undo after ending a session, the close offer after a handoff,
// or choosing resume/parent for a stopped reply) with swipe-down dismissal.
const DEFAULT_DURATION_MS = 2500
const ENTER_MS = 220
const EXIT_MS = 200
const SWIPE_EXIT_MS = 180
const SWIPE_DISMISS_DISTANCE = 22
const SWIPE_DISMISS_VELOCITY = 80
const SWIPE_FADE_DISTANCE = 76
const MAX_TOUCH_HOLD_MS = 10_000
const MAX_TIMER_MS = 2_147_483_647
const SPRING_BACK = { stiffness: 420, damping: 32, mass: 1 } as const

type MiniToastEntry = {
  id: string
  message: string
  actions: MiniToastAction[]
  durationMs: number
  closing: boolean
  swipedOut: boolean
  onDismiss?: () => void
}

let nextPillId = 0
let currentPill: MiniToastEntry | null = null
let autoTimer: ReturnType<typeof setTimeout> | null = null
let finishTimer: ReturnType<typeof setTimeout> | null = null
let holdCapTimer: ReturnType<typeof setTimeout> | null = null
let remainingMs = 0
let timerStartedAt = 0
let heldByTouch = false
const listeners = new Set<() => void>()

const bottomOffsets = new Map<string, number>()
const bottomOffsetListeners = new Set<() => void>()
let currentBottomOffset = 0

function recomputeBottomOffset() {
  let next = 0
  for (const value of bottomOffsets.values()) {
    if (value > next) next = value
  }
  if (next === currentBottomOffset) return
  currentBottomOffset = next
  for (const listener of bottomOffsetListeners) listener()
}

function subscribeBottomOffset(listener: () => void) {
  bottomOffsetListeners.add(listener)
  return () => {
    bottomOffsetListeners.delete(listener)
  }
}

function getBottomOffsetSnapshot() {
  return currentBottomOffset
}

export function useMiniToastBottomOffset(offset: number, active = true): void {
  const id = useId()
  useLayoutEffect(() => {
    if (!active || offset <= 0) {
      if (bottomOffsets.delete(id)) recomputeBottomOffset()
      return
    }
    if (bottomOffsets.get(id) !== offset) {
      bottomOffsets.set(id, offset)
      recomputeBottomOffset()
    }
    return () => {
      if (bottomOffsets.delete(id)) recomputeBottomOffset()
    }
  }, [active, id, offset])
}

function clearAutoTimer() {
  if (autoTimer !== null) {
    clearTimeout(autoTimer)
    autoTimer = null
  }
}

function clearFinishTimer() {
  if (finishTimer !== null) {
    clearTimeout(finishTimer)
    finishTimer = null
  }
}

function clearHoldCapTimer() {
  if (holdCapTimer !== null) {
    clearTimeout(holdCapTimer)
    holdCapTimer = null
  }
}

function clearAllTimers() {
  clearAutoTimer()
  clearFinishTimer()
  clearHoldCapTimer()
}

function emit() {
  for (const listener of listeners) listener()
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

function getSnapshot() {
  return currentPill
}

function scheduleAutoTimer() {
  clearAutoTimer()
  if (!currentPill || currentPill.closing || heldByTouch) return
  if (!Number.isFinite(remainingMs) || remainingMs <= 0) return
  const id = currentPill.id
  timerStartedAt = Date.now()
  autoTimer = setTimeout(() => {
    autoTimer = null
    remainingMs = 0
    beginDismiss(id, false)
  }, Math.min(remainingMs, MAX_TIMER_MS))
}

function setMiniToastHeld(id: string, held: boolean) {
  if (!currentPill || currentPill.id !== id || currentPill.closing) return
  if (held) {
    if (heldByTouch) return
    heldByTouch = true
    if (autoTimer !== null) {
      remainingMs = Math.max(remainingMs - (Date.now() - timerStartedAt), 0)
      clearAutoTimer()
    }
    clearHoldCapTimer()
    // cap touch-hold so an interrupted gesture whose finalize is dropped can never freeze dismissal.
    holdCapTimer = setTimeout(() => {
      holdCapTimer = null
      setMiniToastHeld(id, false)
    }, MAX_TOUCH_HOLD_MS)
    return
  }
  clearHoldCapTimer()
  if (!heldByTouch) return
  heldByTouch = false
  if (remainingMs <= 0) {
    beginDismiss(id, false)
    return
  }
  scheduleAutoTimer()
}

function finishDismiss(id: string) {
  if (!currentPill || currentPill.id !== id) return
  clearAllTimers()
  heldByTouch = false
  const dismissed = currentPill
  currentPill = null
  emit()
  dismissed.onDismiss?.()
}

function beginDismiss(id: string, swipedOut = false) {
  if (!currentPill || currentPill.id !== id || currentPill.closing) return
  clearAutoTimer()
  clearHoldCapTimer()
  heldByTouch = false
  currentPill = { ...currentPill, closing: true, swipedOut }
  const duration = swipedOut ? SWIPE_EXIT_MS : EXIT_MS
  clearFinishTimer()
  // own the exit fallback in the store so an unmounted or paused subtree can never wedge closing: true.
  finishTimer = setTimeout(() => {
    finishTimer = null
    finishDismiss(id)
  }, duration + 80)
  emit()
}

export function showMiniToast(message: string, options?: MiniToastOptions): void {
  clearAllTimers()
  heldByTouch = false
  if (currentPill) {
    const previous = currentPill
    currentPill = null
    previous.onDismiss?.()
  }
  const actions = [options?.action, options?.secondaryAction].filter((action): action is MiniToastAction => action !== undefined)
  const durationMs = options?.durationMs ?? DEFAULT_DURATION_MS
  currentPill = {
    id: `mini-${++nextPillId}`,
    message,
    actions,
    durationMs,
    closing: false,
    swipedOut: false,
    onDismiss: options?.onDismiss,
  }
  remainingMs = durationMs
  scheduleAutoTimer()
  emit()
}

export function hideMiniToast(): void {
  if (!currentPill) return
  beginDismiss(currentPill.id, false)
}

const pillViewportMobile = style(column, {
  position: 'absolute',
  left: 16,
  right: 16,
  alignItems: 'center',
  pointerEvents: 'none',
  zIndex: 300000,
})

const pillViewportDesktop = style(column, {
  position: 'fixed',
  top: 'auto',
  left: 16,
  right: 16,
  margin: 0,
  padding: 0,
  border: 'none',
  backgroundColor: 'transparent',
  width: 'auto',
  alignItems: 'center',
  pointerEvents: 'none',
  zIndex: 100000,
})

// beside a chat the pill stands centered over it, just above its composer
const COMPOSER_GAP = 10
const composers: Element[] = []

export function anchorMiniToast(element: Element | null) {
  if (!element) return
  composers.push(element)
  return () => {
    composers.splice(composers.indexOf(element), 1)
  }
}

function composerPlacement() {
  const composer = composers.at(-1)
  if (!composer) return undefined
  const { left, width, top } = composer.getBoundingClientRect()
  return { top: 0, left, width, height: Math.max(0, top - COMPOSER_GAP), justifyContent: 'flex-end' } as const
}

function MiniToastPill({ entry }: { entry: MiniToastEntry }) {
  const enter = useValue(0)
  const dragY = useValue(0)
  const closingRef = useRef(entry.closing)
  closingRef.current = entry.closing
  const startYRef = useRef(0)
  const currentDyRef = useRef(0)
  const exitStartedRef = useRef(false)

  useEffect(() => {
    exitStartedRef.current = false
    currentDyRef.current = 0
    enter.set(0)
    dragY.set(0)
    void enter.setSource(Values.timing(1, { duration: ENTER_MS, easing: [0.2, 0.85, 0.35, 1] }))
    return () => {
      setMiniToastHeld(entry.id, false)
    }
  }, [dragY, enter, entry.id])

  useEffect(() => {
    if (!entry.closing || exitStartedRef.current) return
    exitStartedRef.current = true
    let active = true
    const duration = entry.swipedOut ? SWIPE_EXIT_MS : EXIT_MS
    const easing = [0.4, 0, 1, 1] as const
    if (entry.swipedOut) {
      const targetY = Math.max(currentDyRef.current + 48, 72)
      void dragY.setSource(Values.timing(targetY, { duration, easing }))
    }
    void enter.setSource(Values.timing(0, { duration, easing })).then(() => {
      if (active) finishDismiss(entry.id)
    })
    return () => {
      active = false
    }
  }, [dragY, enter, entry.closing, entry.id, entry.swipedOut])

  const panPlan = useMemo(
    () =>
      Gestures.pan({
        minDist: 6,
        onBegin: ({ windowY }) => {
          if (closingRef.current) return
          startYRef.current = windowY
          currentDyRef.current = 0
          setMiniToastHeld(entry.id, true)
        },
        onChange: ({ windowY }) => {
          if (closingRef.current) return
          const rawDy = windowY - startYRef.current
          const mapped = rawDy >= 0 ? rawDy : -Math.sqrt(-rawDy) * 2.5
          currentDyRef.current = mapped
          dragY.set(mapped)
        },
        onEnd: ({ windowY, velocity }, success) => {
          if (closingRef.current) return
          const rawDy = success ? windowY - startYRef.current : currentDyRef.current
          currentDyRef.current = rawDy
          if (success && (rawDy >= SWIPE_DISMISS_DISTANCE || velocity.y >= SWIPE_DISMISS_VELOCITY)) {
            beginDismiss(entry.id, true)
            return
          }
          currentDyRef.current = 0
          void dragY.setSource(Values.spring(0, SPRING_BACK))
          setMiniToastHeld(entry.id, false)
        },
        onFinalize: () => {
          setMiniToastHeld(entry.id, false)
        },
      }),
    [dragY, entry.id],
  )
  const gestureRef = useGesture(panPlan)

  const motion = useMemo(() => {
    const { add, clamp, divide, max, multiply, subtract } = Values
    const enterY = multiply(subtract(1, enter), 16)
    const dragOpacity = clamp(subtract(1, divide(max(dragY, 0), SWIPE_FADE_DISTANCE)), 0, 1)
    return {
      opacity: multiply(enter, dragOpacity),
      y: add(enterY, dragY),
      scale: add(0.95, multiply(enter, 0.05)),
    }
  }, [dragY, enter])

  const hasActions = entry.actions.length > 0
  return (
    <div
      ref={gestureRef}
      {...(hasActions ? pillWithActions : pill)}
      motion={motion}
      data-testid="mini-toast"
      style={{ maxWidth: '100%', pointerEvents: entry.closing ? 'none' : 'auto' }}
    >
      <span {...pillText} role="alert">
        {entry.message}
      </span>
      {entry.actions.map((action) => (
        <div
          key={action.label}
          {...pillAction}
          role="button"
          aria-label={action.label}
          onClick={() => {
            if (entry.closing) return
            if (action.dismissOnPress !== false) beginDismiss(entry.id, false)
            action.onPress()
          }}
        >
          {action.label}
        </div>
      ))}
    </div>
  )
}

// a raised native sheet covers the root viewport, so the latest raised sheet shows the pill instead
const sheetHosts: string[] = []
const sheetHostListeners = new Set<() => void>()

function subscribeSheetHosts(listener: () => void) {
  sheetHostListeners.add(listener)
  return () => {
    sheetHostListeners.delete(listener)
  }
}

function getTopSheetHost() {
  return sheetHosts.at(-1) ?? null
}

function MiniToastStack({ bottomOffset, host }: { bottomOffset: number; host: string | null }) {
  const shown = useSyncExternalStore(subscribeSheetHosts, getTopSheetHost, getTopSheetHost) === host
  const entry = useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
  const reportedBottomOffset = useSyncExternalStore(subscribeBottomOffset, getBottomOffsetSnapshot, getBottomOffsetSnapshot)
  // offsets come from root chrome, which a sheet covers
  const effectiveBottomOffset = host ? bottomOffset : Math.max(bottomOffset, reportedBottomOffset)
  const safeBottom = useSafeAreaInsets().bottom
  const { height: keyboardHeight } = useKeyboardValues()
  const isIOS = One.platform === 'ios'
  const motion = useMemo(
    () =>
      isIOS
        ? {
            bottom: Values.add(Values.max(safeBottom + effectiveBottomOffset, keyboardHeight), 14),
          }
        : undefined,
    [effectiveBottomOffset, isIOS, keyboardHeight, safeBottom],
  )
  return (
    <div
      {...(isIOS ? pillViewportMobile : pillViewportDesktop)}
      motion={motion}
      style={isIOS ? undefined : entry && composerPlacement() || { bottom: effectiveBottomOffset + 20 }}
      role="region"
      aria-live="polite"
      aria-label="Notifications"
    >
      {entry && shown ? <MiniToastPill key={entry.id} entry={entry} /> : null}
    </div>
  )
}

export const MiniToastViewport = memo(function MiniToastViewport({ bottomOffset = 0 }: { bottomOffset?: number }) {
  return (
    <TopLayer>
      <MiniToastStack bottomOffset={bottomOffset} host={null} />
    </TopLayer>
  )
})

export function MiniToastSheetViewport({ raised }: { raised: boolean }) {
  const id = useId()
  useLayoutEffect(() => {
    if (!raised) return
    sheetHosts.push(id)
    for (const listener of sheetHostListeners) listener()
    return () => {
      sheetHosts.splice(sheetHosts.indexOf(id), 1)
      for (const listener of sheetHostListeners) listener()
    }
  }, [id, raised])
  return <MiniToastStack bottomOffset={0} host={id} />
}
