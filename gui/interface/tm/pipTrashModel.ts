import type { Insets, Rect, Screen } from './floatingCardGeometry'
import { PULL_DETACH_DISTANCE } from './floatingPipStack'

// pulling an expanded PiP card down-left bends, hinges, and crumples the live card directly in 3D;
// dragging deep or holding for a beat locks it into a throwable 3D UI paper wad under your thumb.
export const TRASH_PEEK_MIN_Y = PULL_DETACH_DISTANCE + 4
export const TRASH_PEEK_START_X = -16
export const TRASH_PEEK_FULL_X = -124
export const TRASH_HOLD_MIN_Y = PULL_DETACH_DISTANCE + 18
export const TRASH_HOLD_LEFT_X = -54
export const TRASH_CANCEL_MIN_Y = PULL_DETACH_DISTANCE + 6
export const TRASH_CANCEL_LEFT_X = -26
export const TRASH_HOLD_MS = 165

// continuous 3D crumple progress reached directly 1:1 by dragging down-left before lock-in
export const TRASH_DRAG_CRUMPLE_MAX = 0.76
// dragging past this progress immediately locks into full wad without waiting on the hold beat
export const TRASH_INSTANT_LOCK_PEEK = 0.96
// releasing while above this crumple progress launches straight into Jolt flight (finishing collapse mid-air)
export const TRASH_QUICK_THROW_MIN_CRUMPLE = 0.30

// smooth finish-collapse duration (ms) when locking into the tight held 3D paper wad
export const TRASH_COLLAPSE_MS = 230

export const TRASH_CAN_W = 124
export const TRASH_CAN_H = 138
export const TRASH_BALL_SIZE = 84

function clamp01(value: number): number {
  return value < 0 ? 0 : value > 1 ? 1 : value
}

/**
 * Continuous 0..1 ramp as the user pulls down and steers left toward the trash
 * corner, driving both the wastebasket peek and live 1:1 3D card deformation.
 */
export function trashPeekAmount(pullX: number, pullY: number): number {
  if (pullY <= TRASH_PEEK_MIN_Y || pullX >= TRASH_PEEK_START_X) return 0
  const yFactor = clamp01((pullY - TRASH_PEEK_MIN_Y) / 30)
  const xFactor = clamp01((TRASH_PEEK_START_X - pullX) / (TRASH_PEEK_START_X - TRASH_PEEK_FULL_X))
  return yFactor * xFactor
}

/**
 * Direct 1:1 drag-driven 3D crumple progress (0..TRASH_DRAG_CRUMPLE_MAX) before
 * full wad lock-in so the UI card physically bends, folds corners, and creases with your finger.
 */
export function trashDragCrumple(pullX: number, pullY: number): number {
  const peek = trashPeekAmount(pullX, pullY)
  if (peek <= 0) return 0
  // immediate, tactile onset so even the first half-inch of left drag visibly bends the 3D UI card
  const shaped = Math.pow(peek, 0.84)
  return shaped * TRASH_DRAG_CRUMPLE_MAX
}

/**
 * Hysteresis-guarded zone test for holding down-left to lock the 3D paper wad.
 */
export function isInTrashHoldZone(pullX: number, pullY: number, currentlyArmed: boolean): boolean {
  if (currentlyArmed) {
    return pullY >= TRASH_CANCEL_MIN_Y && pullX <= TRASH_CANCEL_LEFT_X
  }
  return pullY >= TRASH_HOLD_MIN_Y && pullX <= TRASH_HOLD_LEFT_X
}

/**
 * Bottom-left placement of the 3D wastebasket in screen points.
 */
export function trashCanRect(screen: Screen, dockInsets: Insets): Rect {
  const safeBottom = dockInsets.safeBottom ?? dockInsets.bottom
  return {
    x: dockInsets.left + 20,
    y: Math.max(0, screen.h - safeBottom - TRASH_CAN_H - 18),
    w: TRASH_CAN_W,
    h: TRASH_CAN_H,
  }
}

/**
 * Screen-space target center for the open mouth of the wastebasket.
 */
export function trashCanMouth(can: Rect): { x: number; y: number; rimY: number } {
  return {
    x: can.x + can.w * 0.5,
    y: can.y + can.h * 0.14,
    rimY: can.y + can.h * 0.1,
  }
}
