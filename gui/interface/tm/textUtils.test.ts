// Unit tests for the shared text helpers. Run: bun interface/tm/textUtils.test.ts
import { clockTime, dayHeading, dayKey, feedPreviewText, filePaths, hourLabel, middleEllipsis, relativeTime, summarizeMarkupBlocks, timeAgo } from './textUtils'

let failures = 0
function eq(actual: unknown, expected: unknown, label: string) {
  const a = JSON.stringify(actual)
  const e = JSON.stringify(expected)
  if (a !== e) {
    console.error(`FAIL ${label}: got ${a}, want ${e}`)
    failures += 1
  }
}

// middleEllipsis: short strings pass through; long strings keep head + tail with …
eq(middleEllipsis('short', 20), 'short', 'middleEllipsis under max')
eq(middleEllipsis('exactly-ten', 11), 'exactly-ten', 'middleEllipsis at max')
const clipped = middleEllipsis('a-very-long-branch-name-that-overflows', 16)
eq(clipped.length <= 16, true, 'middleEllipsis result fits max')
eq(clipped.includes('…'), true, 'middleEllipsis inserts ellipsis')
eq(clipped.startsWith('a-very'), true, 'middleEllipsis keeps head')
eq(clipped.endsWith('flows'), true, 'middleEllipsis keeps tail')

// summarizeMarkupBlocks: a feed preview names each interactive block in one plain line, never its tags
const report = [
  '**One decision for you:** the lead is stuck.',
  '',
  '<SingleChoice id="lead" prompt="Lead is stuck on the Muse limit" required>',
  '  <Option value="opus" label="Restart it on Opus" detail="I write a handoff > first" />',
  '  <Option value="wait" label="Wait for the reset" />',
  '</SingleChoice>',
  '',
  '<YesNo id="ship" prompt="Ship it?" />',
  '',
  '<MetricGrid columns={3}>',
  '<Metric label="Cold open" value="2.9 s" />',
  '<Metric label="Chat switch" value="300 ms" tone="good" />',
  '</MetricGrid>',
  '',
  '```mdx',
  '<SingleChoice id="example" prompt="kept in code" />',
  '```',
  'Done.',
].join('\n')
eq(summarizeMarkupBlocks(report), [
  '**One decision for you:** the lead is stuck.',
  '',
  'Lead is stuck on the Muse limit. 2 choices',
  '',
  'Ship it? Yes or No',
  '',
  'Cold open 2.9 s. Chat switch 300 ms',
  '',
  '```mdx',
  '<SingleChoice id="example" prompt="kept in code" />',
  '```',
  'Done.',
].join('\n'), 'summarizeMarkupBlocks replaces blocks outside fences')
eq(summarizeMarkupBlocks('Pick one:\n<SingleChoice id="x" prompt="Which?">\n<Option value="a" label="A" />'), 'Pick one:\nWhich? 1 choice', 'summarizeMarkupBlocks closes a truncated block')
eq(summarizeMarkupBlocks('a < b and <br> stay'), 'a < b and <br> stay', 'summarizeMarkupBlocks leaves prose comparisons alone')
eq(feedPreviewText('Status\n\n<Chart type="bar" title="Build minutes">\n<Bar label="a" value={3} />\n</Chart>'), 'Status Build minutes', 'feedPreviewText summarizes a chart by its title')
eq(feedPreviewText('Fixed [native-live.html](tm-share://share-1) and ![shot.png](tm-share://share-2)'), 'Fixed native-live.html and shot.png', 'feedPreviewText strips both file and image tm-share links')

// clockTime & hourLabel: falsy → '', a real timestamp → 12h clock string
eq(clockTime(undefined), '', 'clockTime undefined')
eq(clockTime(0), '', 'clockTime zero')
eq(/^\d{1,2}:\d{2} (AM|PM)$/.test(clockTime(1717689600000)), true, 'clockTime formats a timestamp')
eq(hourLabel(undefined), '', 'hourLabel undefined')
eq(/^\d{1,2} (AM|PM)$/.test(hourLabel(1717689600000)), true, 'hourLabel formats an hour')

// filePaths: split + trim + drop empties
eq(filePaths(undefined), [], 'filePaths undefined')
eq(filePaths(''), [], 'filePaths empty')
eq(filePaths('a.ts, b.ts ,, c.ts'), ['a.ts', 'b.ts', 'c.ts'], 'filePaths split/trim/filter')
eq(filePaths('solo.ts'), ['solo.ts'], 'filePaths single')

// relativeTime: compact single-unit labels, no "ago"
const NOW = 1_700_000_000_000
const SEC = 1000
const MIN = 60 * SEC
const HOUR = 60 * MIN
const DAY = 24 * HOUR
eq(relativeTime(undefined, NOW), '', 'relativeTime undefined')
eq(relativeTime(0, NOW), '', 'relativeTime zero')
eq(relativeTime(NOW - 10 * SEC, NOW), 'now', 'relativeTime <45s is now')
eq(relativeTime(NOW - 5 * MIN, NOW), '5m', 'relativeTime minutes')
eq(relativeTime(NOW - 3 * HOUR, NOW), '3h', 'relativeTime hours')
eq(relativeTime(NOW - 2 * DAY, NOW), '2d', 'relativeTime days')
eq(relativeTime(NOW - 10 * DAY, NOW), '1w', 'relativeTime weeks')
eq(relativeTime(NOW - 90 * DAY, NOW), '3mo', 'relativeTime months')

// timeAgo: readable, with "ago"/"yesterday", then absolute date past a week
eq(timeAgo(undefined, NOW), '', 'timeAgo undefined')
eq(timeAgo(NOW - 10 * SEC, NOW), 'just now', 'timeAgo <1m is just now')
eq(timeAgo(NOW - 5 * MIN, NOW), '5m ago', 'timeAgo minutes')
eq(timeAgo(NOW - 2 * HOUR, NOW), '2h ago', 'timeAgo hours')
eq(timeAgo(NOW - 1 * DAY, NOW), 'yesterday', 'timeAgo 1 day is yesterday')
eq(timeAgo(NOW - 3 * DAY, NOW), '3d ago', 'timeAgo days')
// older than a week → absolute date (same calendar year as NOW=2023-11-14)
eq(/^[A-Z][a-z]{2} \d{1,2}$/.test(timeAgo(NOW - 30 * DAY, NOW)), true, 'timeAgo old → "Mon D"')
// across years → includes the year
eq(/\d{4}$/.test(timeAgo(NOW - 400 * DAY, NOW)), true, 'timeAgo cross-year includes year')

eq(/^\d{4}-\d{1,2}-\d{1,2}$/.test(dayKey(NOW)), true, 'dayKey is local Y-M-D')
eq(dayHeading(NOW, NOW), 'Today', 'dayHeading today')
eq(dayHeading(NOW - DAY, NOW), 'Yesterday', 'dayHeading yesterday')
eq(
  ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'].includes(
    dayHeading(NOW - 3 * DAY, NOW)
  ),
  true,
  'dayHeading <1w is a weekday'
)
eq(/^[A-Z][a-z]{2} \d{1,2}$/.test(dayHeading(NOW - 30 * DAY, NOW)), true, 'dayHeading old → "Mon D"')

if (failures) {
  console.error(`TEXT_UTILS_TEST_FAIL ${failures} failing`)
  process.exit(1)
}
console.log('TEXT_UTILS_TEST_PASS')
