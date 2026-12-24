// pure geometry for the floating PiP cards. the card is portrait-locked
// (app.config ORIENT-1), so screen dims are stable.

export type Corner = 'tl' | 'ml' | 'bl' | 'tr' | 'mr' | 'br'
export type HiddenSide = -1 | 0 | 1
export type Screen = { w: number; h: number }
// docked cards clear declared controls; expanded cards cover that chrome and
// use the original top and bottom clearances instead. safeBottom rises to the
// top of a native sheet, which draws above every card. dockRight is how far a small
// card stays off the right edge where that is less than an expanded one.
export type Insets = { top: number; bottom: number; left: number; right: number; topLeft?: number; topRight?: number; safeTop?: number; safeBottom?: number; dockRight?: number; regions?: readonly Rect[] }
export type Point = { x: number; y: number }
export type Rect = { x: number; y: number; w: number; h: number }

export const HIDDEN_LEFT: HiddenSide = -1
export const HIDDEN_NONE: HiddenSide = 0
export const HIDDEN_RIGHT: HiddenSide = 1
export const SIDE_SLOT_GAP = 12

export function isLeftCorner(corner: Corner): boolean {
  return corner === 'tl' || corner === 'ml' || corner === 'bl'
}

export function bottomDockLift(corner: Corner, left: number, right: number): number {
  return corner === 'bl' ? left : corner === 'br' ? right : 0
}

// the six side dock zones (top, middle, bottom on each side) in a deterministic
// order — also the tie-break order for nearestCorner (first wins an exact tie).
export const CORNERS: Corner[] = ['tl', 'ml', 'bl', 'tr', 'mr', 'br']

// the expanded card frame: full screen minus the safe-area insets and an even margin.
export function expandedFrame(screen: Screen, insets: Insets, margin: number): Rect {
  return {
    x: insets.left + margin,
    y: insets.top + margin,
    w: screen.w - insets.left - insets.right - margin * 2,
    h: screen.h - insets.top - insets.bottom - margin * 2,
  }
}

// top-left of the minimized clip box when docked to a given side zone.
export function cornerOrigin(
  corner: Corner,
  screen: Screen,
  insets: Insets,
  miniW: number,
  miniH: number,
  margin: number,
  lift = 0
): Point {
  const isLeft = isLeftCorner(corner)
  const left = insets.left + margin
  const top = (isLeft ? insets.topLeft : insets.topRight) ?? insets.top
  const right = screen.w - (insets.dockRight ?? insets.right) - margin - miniW
  const bottom = screen.h - insets.bottom - margin - miniH
  const x = isLeft ? left : right
  const minY = top + margin
  const maxY = Math.max(minY, bottom - lift)
  const y =
    corner === 'tl' || corner === 'tr'
      ? minY
      : corner === 'ml' || corner === 'mr'
        ? Math.round((minY + maxY) / 2)
        : bottom - lift
  const regions = insets.regions ?? []
  let best = y
  let distance = Infinity
  // A dock can sit above or below any declared region. Check those boundaries
  // together so moving clear of one control cannot land on another.
  for (let i = -1; i < regions.length * 2; i++) {
    const region = regions[Math.floor(i / 2)]
    const candidate = i < 0 ? y : i % 2 === 0 ? region.y - miniH - margin : region.y + region.h + margin
    if (candidate < minY || candidate > maxY) continue
    let clear = true
    for (const other of regions) {
      if (x < other.x + other.w && x + miniW > other.x && candidate < other.y + other.h && candidate + miniH > other.y) {
        clear = false
        break
      }
    }
    const d = Math.abs(candidate - y)
    if (clear && d < distance) {
      best = candidate
      distance = d
    }
  }
  return { x, y: best + lift }
}

// center of the minimized card when docked to a given corner.
export function cornerCenter(
  corner: Corner,
  screen: Screen,
  insets: Insets,
  miniW: number,
  miniH: number,
  margin: number,
  lift = 0
): Point {
  const o = cornerOrigin(corner, screen, insets, miniW, miniH, margin, lift)
  return { x: o.x + miniW / 2, y: o.y + miniH / 2 }
}

// project a release point forward by its fling velocity (px/s) so a fast throw
// docks to the corner the user is heading toward, not the one under their finger.
// `lookahead` is seconds of look-ahead (a small decay constant, tuned in the card).
export function projectPoint(point: Point, velocity: Point, lookahead: number): Point {
  return { x: point.x + velocity.x * lookahead, y: point.y + velocity.y * lookahead }
}

// the corner whose docked center is nearest the given point (the velocity-projected
// center of the minimized card). Deterministic on ties via CORNERS order.
export function nearestCorner(
  point: Point,
  screen: Screen,
  insets: Insets,
  miniW: number,
  miniH: number,
  margin: number,
  leftLift = 0,
  rightLift = 0
): Corner {
  let best: Corner = CORNERS[0]
  let bestDist = Infinity
  for (let i = 0; i < CORNERS.length; i++) {
    const c = CORNERS[i]
    const lift = bottomDockLift(c, leftLift, rightLift)
    const center = cornerCenter(c, screen, insets, miniW, miniH, margin, lift)
    center.y -= lift
    const dx = center.x - point.x
    const dy = center.y - point.y
    const dist = dx * dx + dy * dy
    if (dist < bestDist) {
      bestDist = dist
      best = c
    }
  }
  return best
}

// top-left of the minimized card while tucked past a horizontal screen edge.
// `peek` is the visible sliver the user can grab to pull the card back.
export function hiddenOrigin(
  side: HiddenSide,
  screen: Screen,
  insets: Insets,
  miniW: number,
  miniH: number,
  margin: number,
  peek: number,
  y: number
): Point {
  const top = (side < 0 ? insets.topLeft : insets.topRight) ?? insets.top
  const bottom = screen.h - insets.bottom - margin - miniH
  const clampedY = Math.min(Math.max(y, top + margin), bottom)
  return {
    x: side < 0 ? insets.left - miniW + peek : screen.w - (insets.dockRight ?? insets.right) - peek,
    y: clampedY,
  }
}

function sideVerticalBounds(
  side: HiddenSide,
  screen: Screen,
  insets: Insets,
  miniH: number,
  margin: number
): { minY: number; maxY: number } {
  const top = (side < 0 ? insets.topLeft : insets.topRight) ?? insets.top
  const minY = top + margin
  const maxY = Math.max(minY, screen.h - insets.bottom - margin - miniH)
  return { minY, maxY }
}

// vertical slot origins along one edge so multiple tucked decks never overlap when room exists.
export function sideSlotYPositions(
  side: HiddenSide,
  screen: Screen,
  insets: Insets,
  miniH: number,
  margin: number,
  gap = 12
): number[] {
  const { minY, maxY } = sideVerticalBounds(side, screen, insets, miniH, margin)
  const usableSpan = maxY - minY + miniH
  const maxSlots = Math.max(1, Math.floor((usableSpan + gap) / (miniH + gap)))
  if (maxSlots <= 1) return [minY]
  const slots: number[] = []
  for (let i = 0; i < maxSlots; i++) {
    slots.push(minY + (i / (maxSlots - 1)) * (maxY - minY))
  }
  return slots
}

// resolve the tucked origin on `side` nearest `preferredY` that avoids `occupiedYs`.
export function hiddenSlotOrigin(
  side: HiddenSide,
  screen: Screen,
  insets: Insets,
  miniW: number,
  miniH: number,
  margin: number,
  peek: number,
  preferredY: number,
  occupiedYs: readonly number[] = [],
  gap = 12
): Point {
  const x = side < 0 ? insets.left - miniW + peek : screen.w - (insets.dockRight ?? insets.right) - peek
  const { minY, maxY } = sideVerticalBounds(side, screen, insets, miniH, margin)
  const clampedPref = Math.min(Math.max(preferredY, minY), maxY)

  if (occupiedYs.length === 0 || maxY <= minY + 1) {
    return { x, y: clampedPref }
  }

  const step = miniH + gap
  const overlapLimit = step - 1
  const candidates: number[] = [clampedPref, minY, maxY]
  for (let j = 0; j < occupiedYs.length; j++) {
    const occ = occupiedYs[j]
    candidates.push(occ - step, occ + step)
  }
  const slots = sideSlotYPositions(side, screen, insets, miniH, margin, gap)
  for (let i = 0; i < slots.length; i++) {
    candidates.push(slots[i])
  }

  let bestUnoccupiedY = clampedPref
  let bestUnoccupiedDist = Infinity
  let foundUnoccupied = false

  for (let i = 0; i < candidates.length; i++) {
    const cy = candidates[i]
    if (cy < minY - 0.5 || cy > maxY + 0.5) continue
    const boundedY = Math.min(Math.max(cy, minY), maxY)
    let occupied = false
    for (let j = 0; j < occupiedYs.length; j++) {
      if (Math.abs(occupiedYs[j] - boundedY) < overlapLimit) {
        occupied = true
        break
      }
    }
    if (!occupied) {
      const d = Math.abs(boundedY - clampedPref)
      if (!foundUnoccupied || d < bestUnoccupiedDist - 0.5) {
        foundUnoccupied = true
        bestUnoccupiedDist = d
        bestUnoccupiedY = boundedY
      }
    }
  }
  if (foundUnoccupied) return { x, y: bestUnoccupiedY }

  let bestFallbackY = minY
  let bestMinPeerDist = -1
  let bestPrefDist = Infinity
  const fallbackPool = [minY, maxY]
  for (let i = 0; i < slots.length; i++) {
    fallbackPool.push(slots[i])
  }
  for (let i = 0; i < fallbackPool.length; i++) {
    const cy = fallbackPool[i]
    let minPeerDist = Infinity
    for (let j = 0; j < occupiedYs.length; j++) {
      const d = Math.abs(cy - occupiedYs[j])
      if (d < minPeerDist) minPeerDist = d
    }
    const prefDist = Math.abs(cy - clampedPref)
    if (
      minPeerDist > bestMinPeerDist + 0.5 ||
      (Math.abs(minPeerDist - bestMinPeerDist) <= 0.5 && prefDist < bestPrefDist)
    ) {
      bestMinPeerDist = minPeerDist
      bestPrefDist = prefDist
      bestFallbackY = cy
    }
  }
  return { x, y: bestFallbackY }
}

// only a bottom-third tucked slot rides composer/keyboard lift; middle slots
// restore to the middle side section and top slots restore to the top corner.
export function tuckedCornerForY(
  side: HiddenSide,
  y: number,
  screen: Screen,
  insets: Insets,
  miniH: number,
  margin: number
): Corner {
  const { minY, maxY } = sideVerticalBounds(side, screen, insets, miniH, margin)
  const span = Math.max(0, maxY - minY)
  const isLeft = side < 0
  if (y > maxY - span / 3 + 1) return isLeft ? 'bl' : 'br'
  if (span > 2 && y >= minY + span / 3 - 1) return isLeft ? 'ml' : 'mr'
  return isLeft ? 'tl' : 'tr'
}

// Decide whether a release should hide the mini card off the left/right edge.
// Only the side where the card was docked at gesture start can hide; dragging
// across to the opposite side docks there first, and a second outward push hides.
export function hiddenSideForDockedSideRelease(
  dockedCorner: Corner,
  origin: Point,
  projectedCenter: Point,
  screen: Screen,
  insets: Insets,
  miniW: number,
  overshoot: number
): HiddenSide {
  const dockedSide = isLeftCorner(dockedCorner) ? HIDDEN_LEFT : HIDDEN_RIGHT
  if (
    dockedSide < 0 &&
    (origin.x <= insets.left - overshoot || projectedCenter.x <= insets.left - overshoot)
  ) {
    return HIDDEN_LEFT
  }
  const rightEdge = screen.w - (insets.dockRight ?? insets.right)
  if (
    dockedSide > 0 &&
    (origin.x + miniW >= rightEdge + overshoot || projectedCenter.x >= rightEdge + overshoot)
  ) {
    return HIDDEN_RIGHT
  }
  return HIDDEN_NONE
}

export function shouldRevealHiddenSide(
  side: HiddenSide,
  translationX: number,
  velocityX: number,
  distanceThreshold: number,
  velocityThreshold: number
): boolean {
  if (side < 0) {
    return translationX >= distanceThreshold || velocityX >= velocityThreshold
  }
  if (side > 0) {
    return translationX <= -distanceThreshold || velocityX <= -velocityThreshold
  }
  return false
}

// bottomClearance is the margin subtracted from both the frame and the content bounds.
export const PIP_BAND_ROW_HEIGHT = 52

export const FLOATING_FOCUS_TERMINAL_BOTTOM_CLEARANCE = PIP_BAND_ROW_HEIGHT

export type TerminalFrameInput = {
  screenHeight: number
  insetTop: number
  insetBottom: number
  // reserved floor for Ghostty's accessory bar (the "keyboard" when the full software
  // keyboard is hidden); focus always reserves it for the single-expanded-size contract.
  accessoryInset: number
  // gap kept above a real software keyboard.
  keyboardGap: number
  // current software-keyboard height (0 => accessory-only, falls back to accessoryInset).
  keyboardInset: number
  bottomClearance: number
  // floor so a giant keyboard can't collapse the frame to nothing.
  minHeight: number
}

function focusedBottomInsetFor(input: TerminalFrameInput): number {
  const restingBottomInset = input.insetBottom + input.accessoryInset
  return Math.max(
    restingBottomInset,
    input.keyboardInset > 0 ? input.keyboardInset + input.keyboardGap : 0
  )
}

export function terminalFocusedFrame(input: TerminalFrameInput): {
  restingHeight: number
  focusedHeight: number
} {
  const restingBottomInset = input.insetBottom + input.accessoryInset
  const restingHeight = Math.max(
    1,
    input.screenHeight - input.insetTop - restingBottomInset - input.bottomClearance
  )
  const focusedHeight = Math.max(
    input.minHeight,
    input.screenHeight - input.insetTop - focusedBottomInsetFor(input) - input.bottomClearance
  )
  return { restingHeight, focusedHeight }
}

// the focused terminal PANE's inner content height — the box the explicit frame lives in.
// Same inset basis as terminalFocusedFrame WITHOUT the clearance, so a positive clearance
// keeps the frame strictly shorter than the pane (fits inside its overflow:hidden clip).
export function focusedPaneContentHeight(input: TerminalFrameInput): number {
  return input.screenHeight - input.insetTop - focusedBottomInsetFor(input)
}
