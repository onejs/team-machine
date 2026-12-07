import type { Insets, Rect, Screen } from './floatingCardGeometry'
import { PULL_DETACH_DISTANCE } from './floatingPipStack'

// pulling an expanded PiP card down-left and holding for a beat crumples the card
// into a throwable 3D paper wad under your thumb, ready to flick into the 3D wastebasket.
export const TRASH_PEEK_MIN_Y = PULL_DETACH_DISTANCE + 16
export const TRASH_PEEK_START_X = -28
export const TRASH_PEEK_FULL_X = -86
export const TRASH_HOLD_MIN_Y = PULL_DETACH_DISTANCE + 24
export const TRASH_HOLD_LEFT_X = -56
export const TRASH_CANCEL_MIN_Y = PULL_DETACH_DISTANCE + 10
export const TRASH_CANCEL_LEFT_X = -34
export const TRASH_HOLD_MS = 180

// subtle paper-crease intensity while peeking toward the trash before arming
export const TRASH_DRAG_FOLD = 0.38

// smooth card-to-wad collapse duration (ms) right under the user's thumb
export const TRASH_COLLAPSE_MS = 240
// fraction of collapse progress where the 3D paper wad takes over (overlaps smoothly with card fade)
export const TRASH_WAD_HANDOFF_PROGRESS = 0.48

export const TRASH_CAN_W = 122
export const TRASH_CAN_H = 136
export const TRASH_BALL_SIZE = 74

function clamp01(value: number): number {
  return value < 0 ? 0 : value > 1 ? 1 : value
}

/**
 * Continuous 0..1 ramp as the user pulls down and steers left toward the trash
 * corner, used to peek the 3D wastebasket up before the dwell beat completes.
 */
export function trashPeekAmount(pullX: number, pullY: number): number {
  if (pullY <= TRASH_PEEK_MIN_Y || pullX >= TRASH_PEEK_START_X) return 0
  const yFactor = clamp01((pullY - TRASH_PEEK_MIN_Y) / 36)
  const xFactor = clamp01((TRASH_PEEK_START_X - pullX) / (TRASH_PEEK_START_X - TRASH_PEEK_FULL_X))
  return yFactor * xFactor
}

/**
 * Hysteresis-guarded zone test for holding down-left to arm the crumple & throw.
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
