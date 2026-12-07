import { style, useReducedMotion, type ScrollEvent } from 'one'
import { Skinned } from 'one/skin'
import { useValue, Values, type Value } from 'one/values'
import { memo, useEffect, useImperativeHandle, useMemo, useRef, useState, type ReactNode, type Ref } from 'react'
import { column, fill, row } from '~/interface/layout'
import { showToast } from '~/interface/platform/toast'
import { useStableCallback } from './useStableCallback'

const PULL_THRESHOLD = 68
const ORB_WELL_HEIGHT = 52
const SPIN_MS = 650
const TAU = Math.PI * 2

const well = style(row, {
  left: 0,
  right: 0,
  height: 0,
  alignItems: 'center',
  justifyContent: 'center',
  overflow: 'hidden',
  pointerEvents: 'none',
})
const orb = style(row, { width: 32, height: 32, alignItems: 'center', justifyContent: 'center' })
const ring = style({ width: 20, height: 20 })
const pullSurface = style(column, fill, { minHeight: 0 })

export type RetroRefreshHandle = {
  scroll(event: ScrollEvent): void
  pull(distance: number): void
  release(): void
  start(): void
}

type RetroTimelineRefreshProps = {
  ref: Ref<RetroRefreshHandle>
  top: number
  restingY: number
  nativeOffset?: Value<number>
  onRefresh(): void | Promise<void>
}

export function RetroTimelinePullSurface({ children, ...props }: RetroTimelineRefreshProps & { children: ReactNode }) {
  const height = useValue(0)
  const motion = useMemo(() => ({ y: height }), [height])
  return (
    <>
      <div {...pullSurface} motion={motion}>{children}</div>
      <RetroTimelineRefresh {...props} height={height} />
    </>
  )
}

export const RetroTimelineRefresh = memo(function RetroTimelineRefresh({ ref, top, restingY, nativeOffset, onRefresh, height: surfaceHeight }: RetroTimelineRefreshProps & { height?: Value<number> }) {
  const ownHeight = useValue(0)
  const height = surfaceHeight ?? ownHeight
  const angle = useValue(0)
  const dragging = useRef(false)
  const pending = useRef(false)
  const sounded = useRef(false)
  const running = useRef(false)
  const alive = useRef(false)
  const finishTimer = useRef<ReturnType<typeof setTimeout>>(undefined)
  const [loading, setLoading] = useState(false)
  const [cue, setCue] = useState<'idle' | 'armed' | 'settled'>('idle')
  const reducedMotion = useReducedMotion()

  useEffect(() => {
    alive.current = true
    return () => {
      alive.current = false
      clearTimeout(finishTimer.current)
    }
  }, [])

  useEffect(() => {
    if (!loading || reducedMotion) return
    void angle.setSource(Values.timeline([{ at: 0, value: 0 }, { at: SPIN_MS, value: TAU }], { iterations: Infinity }))
    return () => angle.stopAnimation()
  }, [angle, loading, reducedMotion])

  const pull = useStableCallback((distance: number) => {
    if (running.current) return
    height.set(distance)
    if (!reducedMotion) angle.set(Math.min(1, distance / PULL_THRESHOLD) * Math.PI)
    if (distance < PULL_THRESHOLD || sounded.current) return
    sounded.current = true
    setCue('armed')
  })

  const start = useStableCallback(() => {
    if (running.current) return
    if (dragging.current) {
      pending.current = true
      sounded.current = true
      setCue('armed')
      return
    }
    running.current = true
    dragging.current = false
    sounded.current = true
    setCue('armed')
    setLoading(true)
    const beganAt = performance.now()
    if (reducedMotion) height.set(ORB_WELL_HEIGHT)
    else void height.setSource(Values.timing(ORB_WELL_HEIGHT, { duration: 130 }))

    void Promise.resolve().then(onRefresh).then(
      () => finish(true),
      () => {
        if (alive.current) showToast('Refresh failed')
        finish(false)
      },
    )

    function finish(success: boolean) {
      if (!alive.current) return
      finishTimer.current = setTimeout(() => {
        running.current = false
        sounded.current = false
        setLoading(false)
        setCue(success ? 'settled' : 'idle')
        if (reducedMotion) height.set(0)
        else void height.setSource(Values.timing(0, { duration: 170 }))
      }, Math.max(0, 250 - (performance.now() - beganAt)))
    }
  })

  const scroll = useStableCallback((event: ScrollEvent) => {
    if (running.current) return
    const distance = Math.max(0, restingY - event.offset.y)
    if (event.phase === 'drag-start') {
      dragging.current = true
      sounded.current = false
      setCue('idle')
    } else if (event.phase === 'drag-end') {
      dragging.current = false
      if (pending.current || distance >= PULL_THRESHOLD) {
        pending.current = false
        start()
      }
    } else if (event.phase === 'scroll') {
      if (dragging.current) pull(distance)
      else if (height.get() > 0) height.set(distance)
    }
  })

  const release = useStableCallback(() => {
    if (running.current) return
    if (height.get() >= PULL_THRESHOLD) start()
    else {
      sounded.current = false
      setCue('idle')
      if (reducedMotion) height.set(0)
      else void height.setSource(Values.timing(0, { duration: 150 }))
    }
  })

  useImperativeHandle(ref, () => ({ scroll, pull, release, start }), [scroll, pull, release, start])
  const wellMotion = useMemo(() => ({
    height: nativeOffset ? Values.max(0, Values.subtract(restingY, nativeOffset)) : height,
  }), [height, nativeOffset, restingY])
  const orbMotion = useMemo(() => ({ rotate: angle }), [angle])
  return (
    <Skinned skin="retro.refresh" {...well} style={{ position: 'absolute', top }} state={{ phase: cue }} motion={wellMotion} data-testid="retro-refresh-well" aria-hidden>
      <Skinned skin="retro.refresh.orb" {...orb}>
        <Skinned skin="retro.refresh.ring" {...ring} motion={orbMotion} />
      </Skinned>
    </Skinned>
  )
})
