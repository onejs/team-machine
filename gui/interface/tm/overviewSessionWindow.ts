import type { OverviewListItem } from './overviewGridNativeTypes'
import { overviewListItemSize } from './overviewGridNativeModel'

export function overviewItemEnds(items: readonly OverviewListItem[], retro = false): number[] {
  let height = 0
  return items.map((item) => (height += overviewListItemSize(item, retro)))
}

export function overviewSessionWindow(
  items: readonly OverviewListItem[],
  ends: readonly number[],
  y: number,
  height: number,
  clippedTop: number,
  topInset: number,
  overfetch: number,
): Set<string> {
  const visible = overviewItemWindow(ends, y, height, clippedTop, topInset, 0)
  const ids = new Set<string>()
  const addRange = (start: number, end: number) => {
    for (let index = start; index < end; index++) {
      const item = items[index]
      if (item.type === 'card' || item.type === 'child') ids.add(item.card.sessionId)
    }
  }
  addRange(visible.start, visible.end)
  if (overfetch > 0) {
    const warm = overviewItemWindow(ends, y, height, clippedTop, topInset, overfetch)
    addRange(warm.start, visible.start)
    addRange(visible.end, warm.end)
  }
  return ids
}

// the detail subscription window uses the board model's row edges.
export function overviewItemWindow(
  ends: readonly number[],
  y: number,
  height: number,
  clippedTop: number,
  topInset: number,
  overfetch: number,
): { start: number; end: number } {
  if (height <= clippedTop || ends.length === 0) return { start: 0, end: 0 }
  const start = y + clippedTop - topInset - overfetch
  const end = y + height - topInset + overfetch
  // find the first item whose lower edge reaches the window.
  let low = 0
  let high = ends.length
  while (low < high) {
    const mid = (low + high) >>> 1
    if (ends[mid] <= start) low = mid + 1
    else high = mid
  }
  const first = low
  high = ends.length
  while (low < high) {
    const mid = (low + high) >>> 1
    const top = mid === 0 ? 0 : ends[mid - 1]
    if (top < end) low = mid + 1
    else high = mid
  }
  return { start: first, end: low }
}
