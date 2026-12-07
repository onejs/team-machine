import { expect, test } from 'bun:test'
import { buildOverview } from './overviewModel'
import { fakeSession } from '~/features/tm/testRows'
import type { OverviewListItem } from './overviewGridNativeTypes'
import { overviewItemEnds, overviewItemWindow, overviewSessionWindow } from './overviewSessionWindow'

const [a, b, c] = buildOverview(['a', 'b', 'c'].map((id) => fakeSession(id)), [], [], [])
const items: OverviewListItem[] = [
  { type: 'spacer', id: 'top', height: 20 },
  { type: 'card', card: a },
  { type: 'child', card: b, depth: 1 },
  { type: 'card', card: c },
]
const ends = overviewItemEnds(items)

test('subscription window follows scroll position across different row heights', () => {
  const [top, first, second, third] = ends
  expect([...overviewSessionWindow(items, ends, top, first - top, 0, 0, 0)]).toEqual(['a'])
  expect([...overviewSessionWindow(items, ends, first, second - first, 0, 0, 0)]).toEqual(['b'])
  expect([...overviewSessionWindow(items, ends, second, third - second, 0, 0, 0)]).toEqual(['c'])
  expect([...overviewSessionWindow(items, ends, first, second - first, 0, 0, 50)]).toEqual(['b', 'a', 'c'])
})

test('clipped split view and content inset select the actual visible rows', () => {
  const [, first, second] = ends
  expect([...overviewSessionWindow(items, ends, -50, first + 50, 50, 0, 0)]).toEqual(['a'])
  expect([...overviewSessionWindow(items, ends, 0, second + 10, first + 10, 10, 0)]).toEqual(['b'])
  expect([...overviewSessionWindow(items, ends, 0, 80, 80, 0, 50)]).toEqual([])
})

test('subscription ranges match intersecting rows through clipping, insets and variable heights', () => {
  for (const y of [-200, -50, 0, 20, 70, 100, 200, 1_000]) {
    for (const clipped of [0, 50, 120]) {
      const height = 120, inset = 10, overfetch = 30
      const range = overviewItemWindow(ends, y, height, clipped, inset, overfetch)
      const indices = ends.flatMap((bottom, index) => {
        const top = ends[index - 1] ?? 0
        return height > clipped && bottom > y + clipped - inset - overfetch && top < y + height - inset + overfetch
          ? [index] : []
      })
      expect(Array.from({ length: range.end - range.start }, (_, i) => i + range.start)).toEqual(indices)
    }
  }
})

test('scrolling thousands of rows keeps detail subscriptions bounded', () => {
  const edges = Array.from({ length: 10_000 }, (_, index) => (index + 1) * 24)
  for (let y = 0; y < 240_000; y += 193) {
    const { start, end } = overviewItemWindow(edges, y, 400, 0, 0, 400)
    expect(end - start).toBeLessThanOrEqual(51)
    expect(start).toBe(Math.max(0, Math.floor((y - 400) / 24)))
    expect(end).toBe(Math.min(edges.length, Math.ceil((y + 800) / 24)))
  }
})
