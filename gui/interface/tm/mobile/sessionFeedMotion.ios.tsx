import { style, type Value, useKeyboardValues } from 'one'
import { Values, useValue } from 'one/values'
import { useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { column } from '~/interface/layout'
import { ease, settle } from '../ease'
import { useSharedMobileComposerAnimationMetrics } from '../SharedMobileComposer.native'

const JUMP_ENTER_MS = 160
const JUMP_EXIT_MS = 140
const JUMP_TRAVEL = 25

const jumpFrame = style(column, {
  position: 'absolute',
  zIndex: 100,
  alignSelf: 'center',
})

export type FeedLiftOptions = {
  followComposerGrowth: boolean
  composerHeight: number
  keyboardDockedComposerHeight?: number
  keyboardGap: number
  keyboardRestingLift?: number
}

// how far the feed rises with the keyboard. the composer rides the same
// keyboard value, so the two move on one frame.
export function useFeedLift({
  followComposerGrowth,
  composerHeight,
  keyboardDockedComposerHeight,
  keyboardGap,
  keyboardRestingLift,
}: FeedLiftOptions): Value<number> {
  const keyboardHeight = useKeyboardValues().height
  const { composerGrowth } = useSharedMobileComposerAnimationMetrics()
  // the sizes ride values, so the lift keeps one identity for what follows it
  const gap = useSizeValue(keyboardGap - (keyboardRestingLift ?? 0))
  const releasedReserve = useSizeValue(Math.max(0, composerHeight - (keyboardDockedComposerHeight ?? composerHeight)))
  return useMemo(() => {
    const { add, max, subtract } = Values
    const lift = max(0, add(keyboardHeight, gap))
    return subtract(subtract(releasedReserve, lift), followComposerGrowth ? composerGrowth : 0)
  }, [composerGrowth, followComposerGrowth, gap, keyboardHeight, releasedReserve])
}

function useSizeValue(size: number) {
  const value = useValue(size)
  useLayoutEffect(() => {
    value.set(size)
  }, [size, value])
  return value
}

export function useFeedReserve(reserve: number, clearance: number): Value<number> {
  const { composerCollapseProgress } = useSharedMobileComposerAnimationMetrics()
  const animatedReserve = useValue(reserve)
  const previousReserve = useRef(reserve)
  useLayoutEffect(() => {
    if (previousReserve.current === reserve) return
    previousReserve.current = reserve
    void animatedReserve.setSource(settle(reserve, animatedReserve.velocity()))
  }, [animatedReserve, reserve])
  return useMemo(() => {
    const { max, multiply, subtract } = Values
    return max(0, subtract(animatedReserve, multiply(composerCollapseProgress, clearance)))
  }, [animatedReserve, composerCollapseProgress, clearance])
}

export function useFeedTail(reserve: Value<number>, _restingReserve: number) {
  // the footer and the rows follow the composer's spring in the same native layout.
  return useMemo(() => ({
    bottom: 0,
    spacer: <div style={{ flexShrink: 0 }} motion={{ height: reserve }} />,
  }), [reserve])
}

export function JumpToLatestFrame({
  visible,
  bottom,
  children,
}: {
  visible: boolean
  bottom: number
  children: ReactNode
}) {
  const [mounted, setMounted] = useState(visible)
  if (visible && !mounted) setMounted(true)
  const shown = useValue(0)
  const motion = useMemo(
    () => ({ opacity: shown, y: Values.interpolate(shown, [0, 1], [JUMP_TRAVEL, 0]) }),
    [shown]
  )
  useEffect(() => {
    if (!mounted) return
    let current = true
    void shown.setSource(ease(visible ? 1 : 0, visible ? JUMP_ENTER_MS : JUMP_EXIT_MS)).then((rested) => {
      if (current && rested && !visible) setMounted(false)
    })
    return () => {
      current = false
    }
  }, [mounted, shown, visible])
  if (!mounted) return null
  return (
    <div {...jumpFrame} style={{ bottom }} motion={motion}>
      {children}
    </div>
  )
}
