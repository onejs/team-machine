import type { FeedEntry } from '~/features/tm/feed/model'
import { filterFeedEntries } from './feedPip'
import {
  buildFeedCardGridRows,
  feedSidebarGridColumns,
  resolveSelectedFeedEntry,
  shareCardFallbackBody,
  shareOriginLabel,
  shareRowExcerptOf,
  shareTextExcerpt,
} from './shareCardContent'

function assert(condition: unknown, message: string) {
  if (!condition) {
    console.error(`FAIL: ${message}`)
    process.exit(1)
  }
}

// Excerpting strips markdown noise and drops duplicate heading matching title
{
  const excerpt = shareTextExcerpt('# Weekly Update\n\n- [x] Shipped Mac polish\n- Fixed **toolbar** alignment\n')
  assert(excerpt?.heading === 'Weekly Update', 'extracts leading markdown heading')
  assert(
    excerpt?.body === '• Shipped Mac polish\n• Fixed toolbar alignment',
    `normalizes task-list and bold marks, got ${JSON.stringify(excerpt?.body)}`,
  )
  const row = shareRowExcerptOf('# Weekly Update\n\nShipped Mac polish.', undefined, 'Weekly Update')
  assert(row.subject === 'Shipped Mac polish.', 'drops heading that restates the share title')
}

// Responsive sidebar grid columns
{
  assert(feedSidebarGridColumns(300) === 2, '300pt sidebar uses 2-column card grid')
  assert(feedSidebarGridColumns(380) === 2, '380pt sidebar uses 2-column card grid')
  assert(feedSidebarGridColumns(450) === 3, 'wide 450pt sidebar expands to 3-column card grid')
}

// Day-grouped card grid rows keep unique keys across non-adjacent Needs you day runs
{
  const day1 = Date.UTC(2026, 10, 21, 18, 0, 0)
  const day2 = Date.UTC(2026, 10, 22, 18, 0, 0)
  const make = (key: string, timestamp: number, needsReply: boolean): FeedEntry => ({
    key,
    timestamp,
    unread: true,
    saved: false,
    needsReply,
    title: key,
  } as unknown as FeedEntry)
  const entries = filterFeedEntries(
    [
      make('w3', day2, true),
      make('w2', day2, true),
      make('w1', day1, true),
      make('u2', day2, false),
      make('u1', day1, false),
    ],
    {},
    'needs-you',
  )
  const rows = buildFeedCardGridRows(entries, day2, 2)
  const keys = rows.map((row) => row.key)
  assert(new Set(keys).size === keys.length, `grid row keys must be unique, got ${keys.join(', ')}`)
  assert(rows[0]?.items.length === 2, 'first row packs up to 2 items from the same day')
  assert(rows[1]?.heading !== undefined && rows[1]?.items.length === 1, 'new day starts a new row with heading')
  assert(resolveSelectedFeedEntry(entries, 'u2')?.key === 'u2', 'resolves exact selected feed entry')
  assert(resolveSelectedFeedEntry(entries, 'missing')?.key === 'w3', 'falls back to first entry when selection is absent')
  assert(resolveSelectedFeedEntry([], 'u2') === undefined, 'returns undefined for empty list')
}

// Origin label strips trailing session-id parentheticals and fallback body preserves long questions
{
  assert(shareOriginLabel('tm-mac-ui (r399883)', 'r399883') === 'tm-mac-ui', 'strips trailing session id suffix')
  assert(shareOriginLabel('peach-duo-demo', 'r398266') === 'peach-duo-demo', 'keeps clean slug unchanged')
  assert(shareOriginLabel('', 'r398266') === 'r398266', 'falls back to session id when title is empty')
  const longQuestion = 'The release rehearsal produced checksummed binaries for Apple silicon and Linux. May we publish?'
  assert(
    shareCardFallbackBody({ title: longQuestion, questionTitle: longQuestion }) === longQuestion,
    'preserves full long question text for mini card body',
  )
  assert(
    shareCardFallbackBody({ title: 'Short?', questionTitle: 'Short?' }) === undefined,
    'avoids repeating a short title in the card body',
  )
  assert(
    shareCardFallbackBody({ title: 'film-split', questionTitle: 'Should I park /film on a branch?', body: '1 item' })
      === 'Should I park /film on a branch?',
    'prefers distinct question text over generic folder item count',
  )
}

console.log('shareCardContent.test.ts PASS')
