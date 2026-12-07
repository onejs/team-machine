import { countRunningSessions, formatTabBadge } from './tabBadgeModel'
import type { OverviewCard } from '../../overviewModel'

function assert(condition: unknown, message: string) {
  if (!condition) {
    console.error(`FAIL: ${message}`)
    process.exit(1)
  }
}

assert(formatTabBadge(0) === undefined, 'zero hides the badge')
assert(formatTabBadge(7) === '7', 'positive counts render as strings')
assert(formatTabBadge(142) === undefined, 'counts past 99 hide the badge')

const cards = [
  { sessionId: 'a', status: 'working', attentionStatus: 'working' },
  { sessionId: 'b', status: 'idle', attentionStatus: 'idle' },
  { sessionId: 'c', status: 'idle', attentionStatus: 'working' },
] as unknown as OverviewCard[]
assert(countRunningSessions(cards) === 2, 'counts running sessions across status and attentionStatus')

console.log('tabBadgeModel.test.ts PASS')
