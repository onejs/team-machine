import { One, useSystemScheme } from 'one'
import { Scene } from 'one/game'
import { Gestures, useGesture } from 'one/gestures'
import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import type { Insets, Screen } from './floatingCardGeometry'
import {
  createPipTrashWorld,
  type PipTrashCardDragState,
  type PipTrashCardRect,
  type PipTrashWorldController,
  type PipTrashWorldEvent,
} from './pipTrashWorld'

export type PipTrashThrowOutcome = {
  outcome: 'caught' | 'missed'
  swish: boolean
  hadRimHit: boolean
}

export type PipTrashThrowRequest = {
  startX: number
  startY: number
  vx: number
  vy: number
  onPresented?: () => void
  onSettled?: (result: PipTrashThrowOutcome) => void
}

export type PipTrashController = {
  prepare: () => void
  setCardSnapshot: (
    image: ImageBitmap,
    rect: PipTrashCardRect,
    cornerRadiusPts: number,
    seed: number,
  ) => void
  hasCardSnapshot: () => boolean
  updateCardDrag: (state: PipTrashCardDragState, onCardPresented?: () => void) => void
  cancelCardDrag: (onUnfolded?: () => void) => void
  launchThrow: (request: PipTrashThrowRequest) => void
}

function clearTimer(ref: { current: ReturnType<typeof setTimeout> | undefined }) {
  if (ref.current !== undefined) {
    clearTimeout(ref.current)
    ref.current = undefined
  }
}

export function usePipTrashOverlay(screen: Screen, dockInsets: Insets, warm = false) {
  const dark = useSystemScheme() === 'dark'
  const [visible, setVisible] = useState(false)
  const [simulating, setSimulating] = useState(false)
  // the ball is in the air and a finger can catch it.
  const [catchable, setCatchable] = useState(false)
  const [sceneWorld, setSceneWorld] = useState<PipTrashWorldController | null>(null)

  const worldRef = useRef<PipTrashWorldController | null>(null)
  const screenRef = useRef(screen)
  const insetsRef = useRef(dockInsets)
  const darkRef = useRef(dark)
  const throwingRef = useRef(false)
  const activeDragRef = useRef(false)
  const onSettledRef = useRef<((result: PipTrashThrowOutcome) => void) | undefined>(undefined)
  const onCardPresentedRef = useRef<(() => void) | undefined>(undefined)
  const onUnfoldedRef = useRef<(() => void) | undefined>(undefined)
  const hideTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)

  screenRef.current = screen
  insetsRef.current = dockInsets
  darkRef.current = dark

  useEffect(() => {
    worldRef.current?.updateLayout(screen, dockInsets)
  }, [dockInsets, screen])

  useEffect(() => {
    worldRef.current?.setDark(dark)
  }, [dark])

  const handleWorldEvent = useCallback((event: PipTrashWorldEvent) => {
    switch (event.type) {
      case 'rimHit':
        void One.Haptics.impact('rigid')
        break
      case 'wallHit':
        void One.Haptics.impact(event.inside ? 'soft' : 'light')
        break
      case 'caught':
        void One.Haptics.impact('heavy')
        setCatchable(false)
        break
      case 'cardPresented': {
        const cb = onCardPresentedRef.current
        onCardPresentedRef.current = undefined
        cb?.()
        break
      }
      case 'unfolded': {
        activeDragRef.current = false
        const cb = onUnfoldedRef.current
        onUnfoldedRef.current = undefined
        cb?.()
        clearTimer(hideTimerRef)
        hideTimerRef.current = setTimeout(() => {
          hideTimerRef.current = undefined
          if (!throwingRef.current && !activeDragRef.current && !worldRef.current?.isSimulating()) {
            if (worldRef.current) worldRef.current.setPaused(true)
            setSimulating(false)
            setVisible(false)
          }
        }, 280)
        break
      }
      case 'settled': {
        throwingRef.current = false
        activeDragRef.current = false
        onUnfoldedRef.current = undefined
        if (worldRef.current) worldRef.current.setPaused(true)
        setSimulating(false)
        setVisible(false)
        setCatchable(false)
        const callback = onSettledRef.current
        onSettledRef.current = undefined
        callback?.({
          outcome: event.outcome,
          swish: event.swish,
          hadRimHit: event.hadRimHit,
        })
        break
      }
    }
  }, [])

  const ensureWorld = useCallback(() => {
    if (worldRef.current) return worldRef.current
    const created = createPipTrashWorld({
      screen: screenRef.current,
      dockInsets: insetsRef.current,
      dark: darkRef.current,
      onEvent: handleWorldEvent,
    })
    worldRef.current = created
    setSceneWorld(created)
    return created
  }, [handleWorldEvent])

  useEffect(() => {
    if (!warm || worldRef.current) return
    // pre-warm the transparent Scene.View once an expanded PiP card opens so
    // Metal pipelines (wastebasket + custom 3D crumple shader) compile off the gesture path.
    const timer = setTimeout(() => {
      const created = ensureWorld()
      if (!throwingRef.current && !activeDragRef.current) {
        created.setPaused(true)
      }
    }, 320)
    return () => clearTimeout(timer)
  }, [ensureWorld, warm])

  useEffect(
    () => () => {
      clearTimer(hideTimerRef)
      worldRef.current?.dispose()
      worldRef.current = null
    },
    [],
  )

  const prepare = useCallback(() => {
    clearTimer(hideTimerRef)
    ensureWorld()
    setVisible(true)
  }, [ensureWorld])

  const setCardSnapshot = useCallback(
    (image: ImageBitmap, rect: PipTrashCardRect, cornerRadiusPts: number, seed: number) => {
      clearTimer(hideTimerRef)
      const sim = ensureWorld()
      sim.setCardSnapshot(image, rect, cornerRadiusPts, seed)
    },
    [ensureWorld],
  )

  const hasCardSnapshot = useCallback(() => {
    return worldRef.current?.hasCardSnapshot() ?? false
  }, [])

  const updateCardDrag = useCallback(
    (state: PipTrashCardDragState, onCardPresented?: () => void) => {
      if (throwingRef.current) return
      clearTimer(hideTimerRef)
      if (onCardPresented) onCardPresentedRef.current = onCardPresented
      const sim = ensureWorld()
      sim.setPaused(false)
      if (!activeDragRef.current) {
        activeDragRef.current = true
        setVisible(true)
        setSimulating(true)
      }
      sim.updateCardDrag(state)
    },
    [ensureWorld],
  )

  const cancelCardDrag = useCallback((onUnfolded?: () => void) => {
    if (throwingRef.current) return
    clearTimer(hideTimerRef)
    onUnfoldedRef.current = onUnfolded
    if (!worldRef.current) {
      activeDragRef.current = false
      onUnfoldedRef.current = undefined
      onUnfolded?.()
      return
    }
    worldRef.current.setPaused(false)
    worldRef.current.cancelCardDrag()
  }, [])

  const launchThrow = useCallback(
    ({ startX, startY, vx, vy, onPresented, onSettled }: PipTrashThrowRequest) => {
      clearTimer(hideTimerRef)
      const sim = ensureWorld()
      sim.setPaused(false)
      throwingRef.current = true
      activeDragRef.current = false
      onUnfoldedRef.current = undefined
      if (onPresented) onCardPresentedRef.current = onPresented
      onSettledRef.current = onSettled
      setVisible(true)
      setSimulating(true)
      setCatchable(true)
      sim.launchThrow({ startX, startY, vx, vy, waitForPresent: Boolean(onPresented) })
    },
    [ensureWorld],
  )

  // a caught ball is thrown again from the finger; the first throw's onSettled still finishes it.
  const rethrow = useCallback((startX: number, startY: number, vx: number, vy: number) => {
    worldRef.current?.launchThrow({ startX, startY, vx, vy })
  }, [])

  const controller = useMemo<PipTrashController>(
    () => ({
      prepare,
      setCardSnapshot,
      hasCardSnapshot,
      updateCardDrag,
      cancelCardDrag,
      launchThrow,
    }),
    [cancelCardDrag, hasCardSnapshot, launchThrow, prepare, setCardSnapshot, updateCardDrag],
  )

  const mounted = (visible || warm) && sceneWorld !== null
  const overlay = mounted ? (
    <PipTrashOverlayView sceneWorld={sceneWorld} simulating={simulating} catchable={catchable} onRethrow={rethrow} />
  ) : null

  return { controller, overlay, active: mounted }
}

// only a touch on the flying ball takes it; anywhere else the touch fails and the throw goes on.
function createBallCatchGesture(
  enabled: boolean,
  world: PipTrashWorldController,
  onRethrow: (x: number, y: number, vx: number, vy: number) => void,
) {
  let held = { x: 0, y: 0 }
  return Gestures.pan({
    enabled,
    manualActivation: true,
    maxPointers: 1,
    onPointersBeforeStart: (batch, control) => {
      const finger = batch.changed[0] ?? batch.pointers[0]
      if (!finger || batch.phase !== 'down') return
      if (!world.catchBall(finger.windowX, finger.windowY)) return control.fail()
      held = { x: finger.windowX, y: finger.windowY }
      void One.Haptics.impact('medium')
      control.activate()
    },
    onChange: ({ windowX, windowY }) => {
      held = { x: windowX, y: windowY }
      world.moveCaughtBall(windowX, windowY)
    },
    onEnd: ({ velocity }) => onRethrow(held.x, held.y, velocity.x, velocity.y),
  })
}

const PipTrashOverlayView = memo(function PipTrashOverlayView({
  sceneWorld,
  simulating,
  catchable,
  onRethrow,
}: {
  sceneWorld: PipTrashWorldController
  simulating: boolean
  catchable: boolean
  onRethrow: (x: number, y: number, vx: number, vy: number) => void
}) {
  useEffect(() => {
    sceneWorld.setPaused(!simulating)
  }, [sceneWorld, simulating])

  const handleFrame = useCallback(() => {
    sceneWorld.notifyPresented()
  }, [sceneWorld])

  const catchRef = useGesture(
    useMemo(() => createBallCatchGesture(catchable, sceneWorld, onRethrow), [catchable, onRethrow, sceneWorld]),
  )

  return (
    <div
      style={{
        position: 'absolute',
        top: 0,
        left: 0,
        right: 0,
        bottom: 0,
        zIndex: 100005,
        pointerEvents: 'none',
      }}
      aria-hidden
    >
      <Scene.View
        world={sceneWorld.world}
        cameras={sceneWorld.camera}
        quality={Scene.quality.high}
        present={simulating ? 'continuous' : 'on-demand'}
        onFrame={handleFrame}
        style={{
          position: 'absolute',
          top: 0,
          left: 0,
          right: 0,
          bottom: 0,
          pointerEvents: 'none',
        }}
      />
      <div
        ref={catchRef}
        style={{ position: 'absolute', top: 0, left: 0, right: 0, bottom: 0, pointerEvents: catchable ? 'auto' : 'none' }}
      />
    </div>
  )
})
