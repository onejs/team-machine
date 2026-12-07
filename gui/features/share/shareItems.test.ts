import { expect, test } from 'bun:test'
import type { ShareItemRow } from '../tm/zeroSchema'
import { shareItemsFromRows } from './shareItems'

function row(id: string, createdAtMs: number, title = id): ShareItemRow {
  return {
    share_id: id,
    machine_id: null,
    kind: 'file',
    title,
    subtitle: null,
    path: null,
    url: null,
    mime_type: null,
    image_dimensions: null,
    project_id: null,
    session_id: null,
    auto_open: false,
    created_at_ms: createdAtMs,
  }
}

test('shareItemsFromRows reuses the mapped array for the same rows', () => {
  const imageDimensions = { width: 640, height: 320 }
  const rows = [{ ...row('new', 20), image_dimensions: imageDimensions }, row('old', 10)]
  const first = shareItemsFromRows(rows)
  expect(shareItemsFromRows(rows)).toBe(first)
  expect(first.map((item) => item.imageDimensions)).toEqual([imageDimensions, undefined])
  expect(first.map((item) => item.id)).toEqual(['new', 'old'])
})

test('shareItemsFromRows sorts only when the query order is wrong', () => {
  const ordered = shareItemsFromRows([row('new', 20, 'b'), row('old', 10, 'a')])
  expect(ordered.map((item) => item.id)).toEqual(['new', 'old'])
  const tied = shareItemsFromRows([row('b', 10, 'b'), row('a', 10, 'a')])
  expect(tied.map((item) => item.id)).toEqual(['a', 'b'])
  const reversed = shareItemsFromRows([row('old', 10), row('new', 20)])
  expect(reversed.map((item) => item.id)).toEqual(['new', 'old'])
})
