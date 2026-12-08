import { One } from 'one'
import { Values, useValue } from 'one/values'
import { Gestures } from 'one/gestures'
import { useCallback, useEffect, useMemo, useRef } from 'react'
import {
  ARCHIVE_MS,
  ARCHIVE_SLIDE_X,
  NO_ARCHIVE_KEY,
  PAGE_EDGE_WIDTH,
  PAGE_SPRING,
  ROW_ACTIVATE_OFFSET,
  CORNER_ACTIVATE_DISTANCE,
  THROW_COMMIT_DISTANCE,
  THROW_COMMIT_VELOCITY,
  THROW_CORNER,
  THROW_EDGE,
  THROW_EDGE_HEIGHT,
  THROW_EXIT_MS,
  THROW_REVEAL_DISTANCE,
  type FloatingPipStackPosition,
} from './floatingPipStack'
import type { Screen } from './floatingCardGeometry'
import { ease } from './ease'
import { useStableCallback } from './useStableCallback'

export const CLOSE_MS = 260

type NumberValue = ReturnType<typeof useValue<number>>

function createRowPanGesture({
  enabled,
  canPage,
  fullCard,
  stackKey,
  cardWidth,
  bodyTop,
  bodyHeight,
  translationX,
  translationY,
  pageX,
  pageY,
  archiveKey,
  archiveProgress,
  throwPage,
  isCommitted,
  getArmed,
  setArmed,
}: {
  enabled: boolean
  canPage: boolean
  // the whole card body throws, not just its edge and corner handles
  fullCard: boolean
  stackKey: number
  cardWidth: number
  // where the card body starts in the view the gesture is attached to
  bodyTop: number
  bodyHeight?: number
  translationX: NumberValue
  translationY: NumberValue
  pageX: NumberValue
  pageY: NumberValue
  archiveKey: NumberValue
  archiveProgress: NumberValue
  throwPage: (dx: number, dy: number, vx: number) => boolean
  isCommitted: () => boolean
  getArmed: () => boolean
  setArmed: (value: boolean) => void
}) {
  let paging = false
  let start = { x: 0, y: 0 }
  const { abs, clamp, multiply } = Values
  const pageProgress = clamp(multiply(abs(pageX), 1 / THROW_REVEAL_DISTANCE), 0, 1)
  // settle back to rest, undoing a throw the finger did not commit.
  const springHome = () => {
    void pageX.setSource(Values.spring(0, PAGE_SPRING))
    // the key is released when the CARD lands, not when the fade ends: the
    // fade is the shorter of the two, and releasing it early let the card snap
    // the rest of the way home instead of springing.
    void pageY.setSource(Values.spring(0, PAGE_SPRING)).then((finished) => {
      if (finished) archiveKey.set(NO_ARCHIVE_KEY)
    })
    void archiveProgress.setSource(ease(0, ARCHIVE_MS))
  }
  return Gestures.pan({
    enabled: enabled && canPage,
    manualActivation: true,
    outputs: { translationX, translationY },
    changeThresholds: {
      translationX: [-THROW_COMMIT_DISTANCE, THROW_COMMIT_DISTANCE],
    },
    onPointersBeforeStart: (batch, control) => {
      // the page gesture is single finger: the pointer that changed is the finger.
      const finger = batch.changed[0] ?? batch.pointers[0]
      if (batch.phase === 'down') {
        paging = false
        setArmed(false)
        if (isCommitted() || !finger) {
          control.fail()
          return
        }
        const edge = Math.min(finger.x, cardWidth - finger.x)
        const bottom = bodyHeight === undefined ? 0 : bodyTop + bodyHeight - finger.y
        const inGrabZone = bodyHeight === undefined
          ? edge <= PAGE_EDGE_WIDTH
          : (fullCard && bottom >= 0) ||
            (edge <= THROW_EDGE && bottom <= THROW_EDGE_HEIGHT) ||
            (edge <= THROW_CORNER && bottom <= THROW_CORNER)
        // a horizontal scroller under the finger keeps its own swipes.
        if (!inGrabZone || (fullCard && control.scroll('x'))) {
          control.fail()
          return
        }
        start = { x: finger.x, y: finger.y }
        return
      }
      if (batch.phase !== 'move' || isCommitted() || !finger) {
        control.fail()
        return
      }
      const dx = finger.x - start.x
      const dy = finger.y - start.y
      const inCorner =
        bodyHeight !== undefined &&
        Math.min(start.x, cardWidth - start.x) <= THROW_CORNER &&
        bodyTop + bodyHeight - start.y <= THROW_CORNER
      const minDistance = inCorner
        ? CORNER_ACTIVATE_DISTANCE
        : bodyHeight !== undefined
          ? 12
          : ROW_ACTIVATE_OFFSET
      if (Math.hypot(dx, dy) < minDistance) return
      // require a clear horizontal cone across the card body so vertical
      // scrolling and downward pull-to-minimize never trigger a card swipe.
      const horizontalBias = bodyHeight !== undefined && !inCorner ? 1.65 : 1
      if (Math.abs(dx) <= Math.abs(dy) * horizontalBias) {
        control.fail()
        return
      }
      paging = true
      control.activate()
    },
    onStart: () => {
      if (isCommitted()) return
      Values.batch(() => {
        void pageX.setSource(translationX)
        void pageY.setSource(translationY)
        archiveKey.set(stackKey)
        void archiveProgress.setSource(pageProgress)
      })
    },
    onChange: ({ translation }) => {
      if (isCommitted()) return
      const past = Math.abs(translation.x) >= THROW_COMMIT_DISTANCE
      if (past !== getArmed()) {
        setArmed(past)
        if (past) void One.Haptics.selection()
      }
    },
    onEnd: ({ translation, velocity }, success) => {
      if (success && paging) throwPage(translation.x, translation.y, velocity.x)
    },
    onFinalize: () => {
      if (isCommitted()) return
      // a cancelled gesture (a system edge swipe, an incoming call) must leave
      // the deck exactly as it found it rather than stranded mid-throw.
      if (paging) springHome()
      paging = false
    },
  })
}

export function useFloatingPipRow({
  enabled,
  fullCard = false,
  stackKey,
  pos,
  screen,
  cardWidth,
  bodyTop = 0,
  bodyHeight,
  stackCount = 1,
  onPage,
  onArchive,
}: {
  enabled: boolean
  fullCard?: boolean
  stackKey: number
  pos: FloatingPipStackPosition
  screen: Screen
  // width of the view the gesture is attached to (the expanded card, or the
  // band below it). The right edge strip is measured from here; the pointer
  // coordinates arrive in that same view space.
  cardWidth: number
  bodyTop?: number
  bodyHeight?: number
  stackCount?: number
  onPage?: (direction: 1 | -1) => void
  onArchive?: () => void
}) {
  const { pageX, pageY, archiveProgress, closeProgress, archiveKey, droppedKey } = pos
  const canPage = stackCount > 1 && !!onPage
  const translationX = useValue(0)
  const translationY = useValue(0)
  // set the moment a drag crosses into "letting go commits"; the badge on the
  // card fills at the same point and a tick plays.
  const armed = useRef(false)
  // keep the gesture inert while archive is animating.
  const committed = useRef(false)
  // the deck's one row reuses this hook across cards: a throw committed on the
  // card that just left must not leave the row inert for the card that arrives.
  useEffect(() => {
    committed.current = false
  }, [stackKey])

  const isCommitted = useStableCallback(() => committed.current || droppedKey.get() === stackKey)
  const throwPage = useCallback(
    (dx: number, dy: number, vx: number) => {
      if (!onPage || isCommitted()) return false
      if (Math.abs(dx) < THROW_COMMIT_DISTANCE && Math.abs(vx) < THROW_COMMIT_VELOCITY) return false
      committed.current = true
      const direction = dx < 0 ? 1 : -1
      // account for the sideways offset and tilt without a long offscreen tail.
      const exitDistance = screen.w + direction * ARCHIVE_SLIDE_X + Math.max(screen.w, screen.h) / 8
      void archiveProgress.setSource(ease(1, THROW_EXIT_MS))
      void pageY.setSource(ease(dy, THROW_EXIT_MS))
      // hold the settled throw until the incoming card's expanded layout and z-order commit.
      void pageX.setSource(ease(-direction * exitDistance, THROW_EXIT_MS)).then((finished) => {
        committed.current = false
        if (!finished) return
        droppedKey.set(stackKey)
        onPage(direction)
      })
      return true
    },
    [archiveProgress, droppedKey, isCommitted, onPage, pageX, pageY, screen.h, screen.w, stackKey]
  )

  // the drop, start to finish, for the band's close control. `run` is what
  // happens once the card has dropped (default: the close finisher). Reports
  // whether a drop started: the band queues rapid taps (see FloatingDeckBand),
  // so a swallowed second tap must read as `false` rather than silently dying.
  // a press event passed straight through from a button means the default.
  const archive = useCallback(
    (run?: unknown) => {
      const finisher = typeof run === 'function' ? () => run() : onArchive
      if (!finisher || isCommitted()) return false
      committed.current = true
      Values.batch(() => {
        archiveKey.set(stackKey)
        closeProgress.set(0.001)
        void archiveProgress.setSource(closeProgress)
      })
      void closeProgress.setSource(Values.timing(1, { duration: CLOSE_MS })).then((finished) => {
        if (!finished) return
        droppedKey.set(stackKey)
        finisher()
      })
      return true
    },
    [archiveKey, archiveProgress, closeProgress, droppedKey, isCommitted, onArchive, stackKey]
  )

  const getArmed = useStableCallback(() => armed.current)
  const setArmed = useStableCallback((value: boolean) => {
    armed.current = value
  })

  const rowPan = useMemo(
    () =>
      createRowPanGesture({
        enabled,
        canPage,
        fullCard,
        stackKey,
        cardWidth,
        bodyTop,
        bodyHeight,
        translationX,
        translationY,
        pageX,
        pageY,
        archiveKey,
        archiveProgress,
        throwPage,
        isCommitted,
        getArmed,
        setArmed,
      }),
    [
      archiveKey,
      archiveProgress,
      bodyHeight,
      bodyTop,
      canPage,
      cardWidth,
      enabled,
      fullCard,
      getArmed,
      isCommitted,
      pageX,
      pageY,
      setArmed,
      stackKey,
      throwPage,
      translationX,
      translationY,
    ]
  )

  return { rowPan, archive }
}
