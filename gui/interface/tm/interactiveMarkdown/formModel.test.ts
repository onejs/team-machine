import { expect, test } from 'bun:test'
import { resolveMetricGridColumns } from './formModel'

test('resolveMetricGridColumns avoids cramped 4-column truncation in split panes', () => {
  expect(resolveMetricGridColumns(4, 480)).toBe(2)
  expect(resolveMetricGridColumns(4, 420)).toBe(2)
  expect(resolveMetricGridColumns(4, 640)).toBe(4)
  expect(resolveMetricGridColumns(3, 480)).toBe(3)
  expect(resolveMetricGridColumns(3, 380)).toBe(2)
  expect(resolveMetricGridColumns(3, 240)).toBe(1)
})
