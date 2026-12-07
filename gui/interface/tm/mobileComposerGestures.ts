import { Values, useValue } from 'one/values'
import { Gestures } from 'one/gestures'
import { ease } from './ease'
import {
  MOBILE_COMPOSER_BACK_ACTIVATE_OFFSET,
  MOBILE_COMPOSER_BACK_THRESHOLD,
  MOBILE_COMPOSER_BACK_VELOCITY_THRESHOLD,
  MOBILE_COMPOSER_HORIZONTAL_DIRECTION_RATIO,
  MOBILE_SEND_SWIPE_MAX_VERTICAL,
  MOBILE_SEND_SWIPE_THRESHOLD,
  mobileComposerSendSwipeShouldClaim,
  mobileComposerSendSwipeShouldNavigate,
} from './mobileComposerModel'

const SEND_SWIPE_ROUTE_DELAY_MS = 32
const KEYBOARD_VISIBLE_MIN_HEIGHT = 120
// the composer follows the finger until the pull crosses the dismiss threshold.
const KEYBOARD_DRAG_DISMISS_THRESHOLD = 100
export const KEYBOARD_DRAG_VISUAL_RESISTANCE = 0.5
// downward travel before the pull claims the gesture. a tap (0px) leaves the
// buttons/pills untouched, and a leftward send-swipe (kept under 30px vertical)
// never reaches this, so the two gestures stay on separate axes.
const KEYBOARD_DRAG_ACTIVATE_OFFSET = 14
export function keyboardIsVisiblyOpen(height: number) {
  return height >= KEYBOARD_VISIBLE_MIN_HEIGHT
}
type NumberValue = ReturnType<typeof useValue<number>>

export function createKeyboardDragGesture({
  keyboardHeight,
  dragDismissY,
  dragDismissTranslationY,
  dragGrab,
  dragSoftHaptic,
  dismissKeyboardFromDrag,
  readSessionId,
}: {
  keyboardHeight: NumberValue
  dragDismissY: NumberValue
  dragDismissTranslationY: NumberValue
  dragGrab: NumberValue
  dragSoftHaptic: () => void
  dismissKeyboardFromDrag: () => void
  readSessionId: () => string
}) {
  // keep the gesture instance stable. toggling enabled from keyboard-height
  // state can disable the recognizer during a partial pull and leave the next pull dead.
  let start = { x: 0, y: 0, sessionId: '' }
  let canDismiss = false
  let triggered = false
  const settlePull = (duration: number) => {
    void dragDismissY.setSource(ease(0, duration))
    void dragGrab.setSource(ease(0, duration))
  }
  const dismissIfCrossed = (dy: number) => {
    if (!canDismiss || triggered || dy < KEYBOARD_DRAG_DISMISS_THRESHOLD || start.sessionId !== readSessionId()) return
    triggered = true
    dismissKeyboardFromDrag()
    settlePull(240)
  }
  return Gestures.pan({
    manualActivation: true,
    outputs: { translationY: dragDismissTranslationY },
    changeThresholds: { translationY: [undefined, KEYBOARD_DRAG_DISMISS_THRESHOLD] },
    // The pan gives the composer its keyboard-dismiss pull, but send-button
    // tap and long-press are owned by the controls inside the card.
    cancelsTouchesInView: false,
    onPointersBeforeStart: (batch, gesture) => {
      const touch = batch.pointers[0]
      if (batch.phase === 'up' || batch.phase === 'cancel' || batch.pointers.length !== 1 || !touch) {
        gesture.fail()
        return
      }
      if (batch.phase === 'down') {
        if (!keyboardIsVisiblyOpen(keyboardHeight.get())) {
          gesture.fail()
          return
        }
        start = {
          x: touch.windowX,
          y: touch.windowY,
          sessionId: readSessionId(),
        }
        return
      }
      if (start.sessionId !== readSessionId()) {
        gesture.fail()
        return
      }
      const dx = touch.windowX - start.x
      const dy = touch.windowY - start.y
      if (
        Math.abs(dx) > KEYBOARD_DRAG_ACTIVATE_OFFSET &&
        Math.abs(dx) > Math.abs(dy) * MOBILE_COMPOSER_HORIZONTAL_DIRECTION_RATIO
      ) {
        gesture.fail()
        return
      }
      if (
        dy > KEYBOARD_DRAG_ACTIVATE_OFFSET &&
        dy * MOBILE_COMPOSER_HORIZONTAL_DIRECTION_RATIO >= Math.abs(dx)
      ) {
        gesture.activate()
      } else if (dy < -KEYBOARD_DRAG_ACTIVATE_OFFSET) {
        gesture.fail()
      }
    },
    onStart: ({ translation }) => {
      canDismiss = keyboardHeight.get() >= KEYBOARD_VISIBLE_MIN_HEIGHT
      triggered = false
      if (!canDismiss) {
        dragDismissY.set(0)
        return
      }
      void dragDismissY.setSource(dragDismissTranslationY)
      dragGrab.setSource(ease(1, 120))
      dragSoftHaptic()
      dismissIfCrossed(translation.y)
    },
    onChange: ({ translation }) => {
      dismissIfCrossed(translation.y)
    },
    onFinalize: () => {
      // onEnd is not guaranteed for failed/cancelled gestures. reset every
      // field here so a partial pull cannot poison the next drag attempt.
      if (canDismiss && !triggered) settlePull(200)
      canDismiss = false
      triggered = false
    },
  })
}

export function createComposerBackGesture({
  composerBackTranslationX,
  composerBackX,
  canSwipeComposerBack,
  canSwipeComposerForward,
  dragSoftHaptic,
  commitComposerBack,
  commitComposerForward,
  enabled,
}: {
  composerBackTranslationX: NumberValue
  composerBackX: NumberValue
  canSwipeComposerBack: boolean
  canSwipeComposerForward: boolean
  dragSoftHaptic: () => void
  commitComposerBack: () => void
  commitComposerForward: () => void
  enabled: boolean
}) {
  let start = { x: 0, y: 0 }
  return Gestures.pan({
    enabled,
    manualActivation: true,
    cancelsTouchesInView: true,
    outputs: { translationX: composerBackTranslationX },
    onPointersBeforeStart: (batch, gesture) => {
      const touch = batch.pointers[0]
      if (batch.phase === 'up' || batch.phase === 'cancel' || batch.pointers.length !== 1 || !touch) {
        gesture.fail()
        return
      }
      if (batch.phase === 'down') {
        start = { x: touch.windowX, y: touch.windowY }
        return
      }
      const dx = touch.windowX - start.x
      const dy = touch.windowY - start.y
      if (Math.abs(dy) > 8 && Math.abs(dy) >= Math.abs(dx)) {
        gesture.fail()
        return
      }
      if (
        Math.abs(dx) >= MOBILE_COMPOSER_BACK_ACTIVATE_OFFSET &&
        Math.abs(dx) > Math.abs(dy) * MOBILE_COMPOSER_HORIZONTAL_DIRECTION_RATIO
      ) {
        if (dx > 0 ? canSwipeComposerBack : canSwipeComposerForward) gesture.activate()
        else gesture.fail()
      }
    },
    onStart: () => {
      void composerBackX.setSource(composerBackTranslationX)
      if (canSwipeComposerBack || canSwipeComposerForward) {
        dragSoftHaptic()
      }
    },
    onEnd: (event) => {
      const { translation, velocity } = event
      const passedBack =
        translation.x >= MOBILE_COMPOSER_BACK_THRESHOLD ||
        (translation.x >= 28 && velocity.x >= MOBILE_COMPOSER_BACK_VELOCITY_THRESHOLD)
      const passedForward =
        translation.x <= -MOBILE_COMPOSER_BACK_THRESHOLD ||
        (translation.x <= -28 && velocity.x <= -MOBILE_COMPOSER_BACK_VELOCITY_THRESHOLD)
      if (canSwipeComposerBack && passedBack) {
        commitComposerBack()
      } else if (canSwipeComposerForward && passedForward) {
        commitComposerForward()
      }
    },
    onFinalize: () => {
      composerBackX.setSource(ease(0, 200))
    },
  })
}

export function createSendSwipeGesture({
  sendSwipeTranslationX,
  sendSwipeX,
  sendSwipeOffset,
  sendSwipeGrabHaptic,
  handleSendSwipeEnd,
  readOnSwipeSend,
  readCanSend,
}: {
  sendSwipeTranslationX: NumberValue
  sendSwipeX: NumberValue
  sendSwipeOffset: ReturnType<typeof Values.multiply>
  sendSwipeGrabHaptic: () => void
  handleSendSwipeEnd: (dx: number, dy: number) => void
  readOnSwipeSend: () => (() => void) | undefined
  readCanSend: () => boolean
}) {
  let claimed = false
  let triggered = false
  let start: { x: number; y: number } | null = null
  let last = { dx: 0, dy: 0 }
  const delta = (x: number, y: number) => (start ? { dx: x - start.x, dy: y - start.y } : { dx: 0, dy: 0 })
  const navigateIfCrossed = (dx: number, dy: number) => {
    const swipe = readOnSwipeSend()
    if (!swipe || triggered || !mobileComposerSendSwipeShouldNavigate({ dx, dy })) return
    triggered = true
    void sendSwipeX.setSource(ease(0, 150))
    setTimeout(swipe, SEND_SWIPE_ROUTE_DELAY_MS)
  }
  return Gestures.pan({
    manualActivation: true,
    outputs: { translationX: sendSwipeTranslationX },
    changeThresholds: {
      translationX: [-MOBILE_SEND_SWIPE_THRESHOLD, undefined],
      translationY: [-MOBILE_SEND_SWIPE_MAX_VERTICAL, MOBILE_SEND_SWIPE_MAX_VERTICAL],
    },
    onPointersBeforeStart: (batch, gesture) => {
      const touch = batch.changed[0]
      if (!touch) return
      if (batch.phase === 'down') {
        if (batch.pointers.length > 1) return
        start = { x: touch.windowX, y: touch.windowY }
        last = { dx: 0, dy: 0 }
        claimed = false
        triggered = false
        sendSwipeX.set(0)
        return
      }
      if (batch.phase !== 'move' || claimed) return
      if (!readOnSwipeSend() && !readCanSend()) return
      const moved = delta(touch.windowX, touch.windowY)
      if (!mobileComposerSendSwipeShouldClaim(moved)) return
      last = moved
      gesture.activate()
    },
    onStart: () => {
      claimed = true
      triggered = false
      if (readOnSwipeSend()) sendSwipeGrabHaptic()
      const { dx, dy } = last
      sendSwipeTranslationX.set(dx)
      void sendSwipeX.setSource(sendSwipeOffset)
      navigateIfCrossed(dx, dy)
    },
    onChange: (event) => {
      const moved = delta(event.windowX, event.windowY)
      navigateIfCrossed(moved.dx, moved.dy)
    },
    onEnd: (event, success) => {
      if (success && !triggered) {
        const moved = delta(event.windowX, event.windowY)
        handleSendSwipeEnd(moved.dx, moved.dy)
      }
    },
    onFinalize: () => {
      if (claimed) void sendSwipeX.setSource(ease(0, 150))
      claimed = false
      start = null
      last = { dx: 0, dy: 0 }
    },
  })
}
