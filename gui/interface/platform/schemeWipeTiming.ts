export type Scheme = 'light' | 'dark'

export const WIPE_MS = 1300

// the circle that swaps the scheme starts once the ripple is well out and runs faster
const REVEAL_START = 0.3
const REVEAL_END = 0.82

const easeInOut = (t: number) => (t < 0.5 ? 4 * t ** 3 : 1 - (-2 * t + 2) ** 3 / 2)

// both start at the top trailing corner, where the system appearance controls live
export function wipeFront(width: number, height: number, progress: number) {
  const reach = Math.hypot(width, height)
  const reveal = Math.min(1, Math.max(0, (progress - REVEAL_START) / (REVEAL_END - REVEAL_START)))
  return {
    x: width,
    y: 0,
    // the trailing rings sit behind the front, so it overshoots the far corner
    ripple: (1 - (1 - progress) ** 3) * (reach + 160),
    circle: reveal > 0 ? easeInOut(reveal) * (reach + 8) : -16,
  }
}
