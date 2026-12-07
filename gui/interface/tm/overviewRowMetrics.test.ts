import {
  CHILD_TITLE_GAP,
  DESKTOP_OUTLINE_INDENT,
  DESKTOP_ROW_TITLE_INSET,
  DISCLOSURE_COLUMN,
  DISCLOSURE_LEAD,
  POINTER_ROW_INSET,
  pointerDisclosureLeft,
  pointerOutlineGutter,
} from './overviewRowMetrics'

function assert(condition: unknown, message: string) {
  if (!condition) {
    console.error(`FAIL: ${message}`)
    process.exit(1)
  }
}

assert(POINTER_ROW_INSET >= 10, 'row inset matches macOS 10pt source-list selection pill')
assert(DISCLOSURE_LEAD >= 0, 'top-level disclosure stays inside the rounded row frame')
assert(
  POINTER_ROW_INSET + DISCLOSURE_LEAD >= 12,
  'top-level disclosure sits comfortably inside the 10pt source-list selection pill',
)
assert(
  POINTER_ROW_INSET + DISCLOSURE_LEAD + DISCLOSURE_COLUMN === DESKTOP_ROW_TITLE_INSET,
  'group headers align to the exact left edge of top-level row titles',
)

for (let depth = 0; depth <= 4; depth += 1) {
  const left = pointerDisclosureLeft(depth)
  const titleOffsetInRow = depth === 0
    ? DISCLOSURE_LEAD + DISCLOSURE_COLUMN
    : pointerOutlineGutter(depth) + CHILD_TITLE_GAP
  assert(left >= 0, `depth ${depth} disclosure left (${left}) must stay inside row frame`)
  assert(
    left + DISCLOSURE_COLUMN <= titleOffsetInRow,
    `depth ${depth} disclosure (${left}..${left + DISCLOSURE_COLUMN}) must not overlap title at ${titleOffsetInRow}`,
  )
  if (depth > 0) {
    const prevTitleOffset = depth === 1
      ? DISCLOSURE_LEAD + DISCLOSURE_COLUMN
      : pointerOutlineGutter(depth - 1) + CHILD_TITLE_GAP
    assert(
      titleOffsetInRow - prevTitleOffset === DESKTOP_OUTLINE_INDENT,
      `depth ${depth} indents by one outline step (${DESKTOP_OUTLINE_INDENT}px)`,
    )
  }
}

console.log('overviewRowMetrics.test.ts PASS')
