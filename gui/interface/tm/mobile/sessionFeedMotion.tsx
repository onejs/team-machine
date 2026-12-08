import { style, type Value } from 'one'
import { Values, useCurrent, useKeyboardValues, useValue } from 'one/values'
import { useLayoutEffect, useMemo, useState, type ReactNode } from 'react'
import { IS_ANDROID, IS_MACOS } from '~/features/tm/platform'
import { column } from '~/interface/layout'
import { ease } from '../ease'
import { sessionFeedKeyboardOffset } from './sessionFeedAnchorModel'

const COMPOSER_RESERVE_MS = 200
const JUMP_ENTER_MS = 160
const JUMP_EXIT_MS = 140
const JUMP_TRAVEL = 25

const jumpFrame = style(column, {
  pointerEvents: 'none',
  position: 'absolute',
  left: 0,
  right: 0,
  zIndex: 100,
  alignItems: 'center',
})
const jumpTarget = style(column, { pointerEvents: 'auto' })

export type FeedLiftOptions = {
  followComposerGrowth: boolean
  composerHeight: number
  keyboardDockedComposerHeight?: number
  keyboardGap: number
  keyboardRestingLift?: number
}

export function useFeedLift({
  composerHeight,
  keyboardDockedComposerHeight,
  keyboardGap,
  keyboardRestingLift,
}: FeedLiftOptions): Value<number> {
  const keyboard = useKeyboardValues().height
  // android resizes the layout viewport for the ime, so the feed already sits above it
  const resized = useValue(0)
  const height = IS_ANDROID ? resized : keyboard
  // the sizes ride values, so the lift keeps one identity for what follows it
  const gap = useSizeValue(keyboardGap)
  const restingLift = useSizeValue(keyboardRestingLift ?? 0)
  const resting = useSizeValue(composerHeight)
  const docked = useSizeValue(keyboardDockedComposerHeight ?? composerHeight)
  return useMemo(
    () =>
      Values.derive(() =>
        sessionFeedKeyboardOffset({
          keyboardHeight: Math.max(0, height.get()),
          keyboardGap: gap.get(),
          keyboardRestingLift: restingLift.get(),
          restingComposerHeight: resting.get(),
          dockedComposerHeight: docked.get(),
        })
      ),
    [docked, gap, height, resting, restingLift]
  )
}

function useSizeValue(size: number) {
  const value = useValue(size)
  useLayoutEffect(() => {
    value.set(size)
  }, [size, value])
  return value
}

export function useFeedReserve(reserve: number, _clearance: number): Value<number> {
  const animatedReserve = useValue(reserve)
  useLayoutEffect(() => {
    void animatedReserve.setSource(ease(reserve, COMPOSER_RESERVE_MS))
  }, [animatedReserve, reserve])
  return useMemo(() => Values.max(0, animatedReserve), [animatedReserve])
}

function useStaticFeedTail(_reserve: Value<number>, restingReserve: number) {
  return { bottom: restingReserve, spacer: null }
}

function useAnimatedFeedTail(reserve: Value<number>, _restingReserve: number) {
  const bottom = useCurrent(reserve)
  return { bottom, spacer: null }
}

export const useFeedTail = IS_MACOS ? useStaticFeedTail : useAnimatedFeedTail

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
  useLayoutEffect(() => {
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
      <div {...jumpTarget}>{children}</div>
    </div>
  )
}
