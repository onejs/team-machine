import { expect, test } from 'bun:test'
import { FEED_HISTORY_OPTIONS, feedHistoryConfig } from './feedHistoryPref'

test('larger history options load strictly more messages', () => {
  const pages = FEED_HISTORY_OPTIONS.map((option) => option.page)
  expect(pages).toEqual([30, 75, 150])
  expect(feedHistoryConfig('more').page).toBe(75)
})
