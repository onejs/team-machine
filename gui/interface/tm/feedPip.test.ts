import { buildFeedListRows, feedEntryDisplayTitle, filterFeedEntries } from './feedPip'
import type { FeedEntry } from '~/features/tm/feed/model'

function assert(condition: unknown, message: string) {
  if (!condition) {
    console.error(`FAIL: ${message}`)
    process.exit(1)
  }
}

const day1 = Date.UTC(2026, 10, 21, 18, 0, 0)
const day2 = Date.UTC(2026, 10, 22, 18, 0, 0)
const entry = (key: string, timestamp: number, needsReply: boolean): FeedEntry => ({
  key,
  timestamp,
  unread: true,
  saved: false,
  needsReply,
  title: key,
} as unknown as FeedEntry)

// Needs you groups waiting-for-reply entries before unread entries, so the same
// calendar day can appear in both groups without colliding on VirtualList keys.
const entries: FeedEntry[] = [
  entry('w2', day2, true),
  entry('w1', day1, true),
  entry('u2', day2, false),
  entry('u1', day1, false),
]

const needsYou = filterFeedEntries(entries, {}, 'needs-you')
const rows = buildFeedListRows(needsYou, day2)
const keys = rows.map((row) => row.key)
const uniqueKeys = new Set(keys)

assert(
  uniqueKeys.size === keys.length,
  `all feed row keys must be unique across Needs you groups, got ${keys.join(', ')}`,
)
assert(
  rows.filter((row) => row.kind === 'day').length === 4,
  'each non-adjacent day run gets a day heading row',
)
const lastRow = rows[rows.length - 1]
assert(
  lastRow?.kind === 'entry' && lastRow.lastInDay === true,
  'trailing entry is marked lastInDay',
)
assert(
  feedEntryDisplayTitle({ title: 'tm-mac-ui (r399883)', share: { title: 'Mac v3 layout fixes' } as FeedEntry['share'] }) === 'Mac v3 layout fixes',
  'prefers share title over session name for saved items',
)
assert(
  feedEntryDisplayTitle({ title: 'tmr-release', question: { title: 'Approve CLI release?' } as FeedEntry['question'] }) === 'Approve CLI release?',
  'falls back to question title before session title',
)
assert(
  feedEntryDisplayTitle({ title: '' }) === 'Saved item',
  'uses default fallback when all titles are empty',
)

console.log('feedPip.test.ts PASS')
