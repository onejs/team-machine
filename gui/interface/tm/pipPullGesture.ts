import { Gestures, type GestureScroll } from 'one/gestures'

type Point = { x: number; y: number }

// the card's pull-down. it runs alongside the content's own scroll: the finger
// scrolls the content until the content reaches its top, and the rest of that
// same move pulls the card. back past the boundary, the content scrolls again.
export function createPipPullGesture({
  enabled,
  bodyBottom,
  isLocked,
  onPull,
  onRelease,
}: {
  enabled: boolean
  // pointer y below which the footer actions take the touch
  bodyBottom: number
  // the trash hold keeps the drag on the card even when it reverses
  isLocked: () => boolean
  onPull: (x: number, y: number, pivotX: number, pivotY: number) => void
  onRelease: (velocityX: number, velocityY: number, cancelled: boolean) => void
}) {
  let scroll: GestureScroll | null = null
  let start: Point = { x: 0, y: 0 }
  let previous: Point = { x: 0, y: 0 }
  let previousDistance = 0
  let boundary: Point = { x: 0, y: 0 }
  let pivot: Point = { x: 0, y: 0 }
  let origin: Point = { x: 0, y: 0 }
  let pulling = false
  let endedWhilePulling = false
  // a touch that catches the content mid-bounce leaves that bounce to the
  // scroll until the content is back at rest.
  let caughtBounce = false

  const distance = () => scroll?.offset.y ?? 0
  const remember = (point: Point) => {
    previous = point
    previousDistance = Math.max(0, distance())
  }

  // the finger carries the content to its top: the rest of the move pulls the card.
  const track = (point: Point) => {
    if (pulling) return
    const dy = point.y - previous.y
    if (caughtBounce) {
      caughtBounce = distance() < -0.5
    } else if (dy > 0 && (distance() <= 0.5 || dy > previousDistance)) {
      const into = Math.max(0, dy - previousDistance)
      boundary = { x: point.x - ((point.x - previous.x) * into) / dy, y: point.y - into }
      pivot = { x: boundary.x - origin.x, y: boundary.y - origin.y }
      pulling = true
      scroll?.hold({ y: 0 })
    }
    remember(point)
  }

  const step = ({ windowX, windowY }: { windowX: number; windowY: number }) => {
    const point = { x: windowX, y: windowY }
    const wasPulling = pulling
    track(point)
    if (!pulling) return
    const x = point.x - boundary.x
    const y = point.y - boundary.y
    if (isLocked()) return onPull(x, y, pivot.x, pivot.y)
    if (wasPulling && y <= 0) {
      // back past the boundary in the same gesture: the content scrolls again.
      pulling = false
      scroll?.release()
      remember(point)
      return onPull(0, 0, pivot.x, pivot.y)
    }
    onPull(x, Math.max(0, y), pivot.x, pivot.y)
  }

  return Gestures.pan({
    enabled,
    manualActivation: true,
    cancelsTouchesInView: false,
    maxPointers: 1,
    simultaneousWith: [Gestures.scroll],
    onPointersBeforeStart: (batch, control) => {
      const finger = batch.changed[0] ?? batch.pointers[0]
      if (!finger || batch.phase === 'up' || batch.phase === 'cancel') return
      const point = { x: finger.windowX, y: finger.windowY }
      if (batch.phase === 'down') {
        if (finger.y > bodyBottom) return control.fail()
        scroll = control.scroll('y')
        start = point
        origin = { x: finger.windowX - finger.x, y: finger.windowY - finger.y }
        pulling = false
        endedWhilePulling = false
        caughtBounce = distance() < -4
        remember(point)
        return
      }
      const dx = Math.abs(point.x - start.x)
      const dy = point.y - start.y
      const dist = Math.hypot(dx, dy)
      // match rowPan's horizontal cone (1 / 1.65) in both directions with no dead zone:
      // activate at 6pt before UIScrollView rubber-bands, and only fail once horizontal intent is clear.
      if (dist >= 6 && Math.abs(dy) > dx * 0.6) {
        control.activate()
      } else if (dist >= 10 && Math.abs(dy) <= dx * 0.6) {
        control.fail()
      }
    },
    onStart: step,
    onChange: step,
    onEnd: ({ velocity }, success) => {
      if (!pulling) return
      endedWhilePulling = true
      onRelease(velocity.x, velocity.y, !success)
    },
    onFinalize: () => {
      if (pulling && !endedWhilePulling) scroll?.release()
      pulling = false
      endedWhilePulling = false
      caughtBounce = false
      scroll = null
    },
  })
}
