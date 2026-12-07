import { One, useSystemScheme } from 'one'
import { Scene } from 'one/game'
import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import type { Insets, Screen } from './floatingCardGeometry'
import {
  createPipTrashWorld,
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
  seed: number
  onSettled?: (result: PipTrashThrowOutcome) => void
}

export type PipTrashController = {
  prepare: () => void
  updatePull: (peek: number, armed: boolean) => void
  updateHeldBall: (screenX: number, screenY: number, scale: number, seed: number) => void
  launchThrow: (request: PipTrashThrowRequest) => void
  cancelHold: () => void
}

type PullPhase = 'hidden' | 'peek' | 'armed'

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
  const [sceneWorld, setSceneWorld] = useState<PipTrashWorldController | null>(null)

  const worldRef = useRef<PipTrashWorldController | null>(null)
  const screenRef = useRef(screen)
  const insetsRef = useRef(dockInsets)
  const darkRef = useRef(dark)
  const throwingRef = useRef(false)
  const phaseRef = useRef<PullPhase>('hidden')
  const lastPeekRef = useRef(0)
  const onSettledRef = useRef<((result: PipTrashThrowOutcome) => void) | undefined>(undefined)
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
        break
      case 'settled': {
        throwingRef.current = false
        phaseRef.current = 'hidden'
        lastPeekRef.current = 0
        if (worldRef.current) worldRef.current.setPaused(true)
        setSimulating(false)
        setVisible(false)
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
    // Metal pipelines compile quietly off the gesture path (zero frames drawn while idle).
    const timer = setTimeout(() => {
      const created = ensureWorld()
      if (!throwingRef.current && phaseRef.current === 'hidden') {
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

  const updatePull = useCallback(
    (peek: number, isArmed: boolean) => {
      if (throwingRef.current) return
      const nextPhase: PullPhase = isArmed ? 'armed' : peek > 0.005 ? 'peek' : 'hidden'
      const prevPhase = phaseRef.current

      if (nextPhase === 'hidden' && prevPhase === 'hidden') return
      if (nextPhase === 'armed' && prevPhase === 'armed') return

      phaseRef.current = nextPhase
      clearTimer(hideTimerRef)

      if (nextPhase === 'hidden') {
        lastPeekRef.current = 0
        if (worldRef.current) {
          worldRef.current.setPaused(false)
          worldRef.current.setPull(0, false)
        }
        setSimulating(true)
        hideTimerRef.current = setTimeout(() => {
          hideTimerRef.current = undefined
          if (!throwingRef.current && phaseRef.current === 'hidden') {
            if (worldRef.current) worldRef.current.setPaused(true)
            setSimulating(false)
            setVisible(false)
          }
        }, 280)
        return
      }

      const sim = ensureWorld()
      sim.setPaused(false)
      if (prevPhase === 'hidden') {
        setVisible(true)
        setSimulating(true)
      }

      if (nextPhase === 'armed') {
        lastPeekRef.current = 1
        sim.setPull(1, true)
        return
      }

      if (Math.abs(peek - lastPeekRef.current) < 0.014 && prevPhase === 'peek') return
      lastPeekRef.current = peek
      sim.setPull(peek, false)
    },
    [ensureWorld],
  )

  const updateHeldBall = useCallback(
    (screenX: number, screenY: number, scale: number, seed: number) => {
      if (throwingRef.current) return
      clearTimer(hideTimerRef)
      const sim = ensureWorld()
      sim.setPaused(false)
      phaseRef.current = 'armed'
      setVisible(true)
      setSimulating(true)
      sim.setHeldBall(screenX, screenY, scale, seed)
    },
    [ensureWorld],
  )

  const cancelHold = useCallback(() => {
    if (throwingRef.current) return
    clearTimer(hideTimerRef)
    phaseRef.current = 'hidden'
    lastPeekRef.current = 0
    worldRef.current?.hideHeldBall()
    worldRef.current?.setPull(0, false)
    hideTimerRef.current = setTimeout(() => {
      hideTimerRef.current = undefined
      if (!throwingRef.current && phaseRef.current === 'hidden') {
        if (worldRef.current) worldRef.current.setPaused(true)
        setSimulating(false)
        setVisible(false)
      }
    }, 280)
  }, [])

  const launchThrow = useCallback(
    ({ startX, startY, vx, vy, seed, onSettled }: PipTrashThrowRequest) => {
      clearTimer(hideTimerRef)
      const sim = ensureWorld()
      sim.setPaused(false)
      throwingRef.current = true
      phaseRef.current = 'hidden'
      lastPeekRef.current = 0
      onSettledRef.current = onSettled
      setVisible(true)
      setSimulating(true)
      sim.launchThrow({ startX, startY, vx, vy, seed })
    },
    [ensureWorld],
  )

  const controller = useMemo<PipTrashController>(
    () => ({ prepare, updatePull, updateHeldBall, launchThrow, cancelHold }),
    [cancelHold, launchThrow, prepare, updateHeldBall, updatePull],
  )

  const mounted = (visible || warm) && sceneWorld !== null
  const overlay = mounted ? (
    <PipTrashOverlayView sceneWorld={sceneWorld} simulating={simulating} />
  ) : null

  return { controller, overlay, active: mounted }
}

const PipTrashOverlayView = memo(function PipTrashOverlayView({
  sceneWorld,
  simulating,
}: {
  sceneWorld: PipTrashWorldController
  simulating: boolean
}) {
  useEffect(() => {
    sceneWorld.setPaused(!simulating)
  }, [sceneWorld, simulating])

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
        style={{
          position: 'absolute',
          top: 0,
          left: 0,
          right: 0,
          bottom: 0,
          pointerEvents: 'none',
        }}
      />
    </div>
  )
})
