import {
  adjacentChatSessionId,
  nextChatSessionId,
  rightEdgeSwipeCommitThreshold,
  rightEdgeSwipeShouldCommit,
  sessionIdsFromOverviewItems,
  setMainChatOrder,
  subscribeMainChatOrder,
} from './mainChatOrder'
import type { OverviewListItem } from '../overviewGridNativeTypes'

function assert(condition: unknown, message: string) {
  if (!condition) {
    console.error(`FAIL: ${message}`)
    process.exit(1)
  }
}

const items = [
  { type: 'group', id: 'g1', name: 'Workspace' },
  { type: 'card', id: 'c1', card: { sessionId: 's1' } },
  { type: 'child', id: 'c2', card: { sessionId: 's2' } },
  { type: 'card', id: 'c3', card: { sessionId: 's1' } },
  { type: 'card', id: 'c4', card: { sessionId: 's3' } },
] as unknown as OverviewListItem[]

assert(
  sessionIdsFromOverviewItems(items).join(',') === 's1,s2,s3',
  'extracts unique visible session ids in top-to-bottom main list order',
)

assert(
  nextChatSessionId('s1', ['s1', 's2', 's3'], []) === 's2',
  'advances to the next session in published main order',
)
assert(
  nextChatSessionId('s3', ['s1', 's2', 's3'], []) === undefined,
  'stops at the end of the main list instead of wrapping',
)
assert(
  nextChatSessionId('unlisted', ['s1', 's2'], []) === 's1',
  'moves from an unlisted chat to the first chat in the main list',
)

assert(
  rightEdgeSwipeCommitThreshold(402) === 105,
  'commit threshold scales with phone width within bounds',
)
assert(
  rightEdgeSwipeShouldCommit({ dx: -110, velocityX: -10, screenWidth: 402 }),
  'commits when pulled past distance threshold',
)
assert(
  rightEdgeSwipeShouldCommit({ dx: -44, velocityX: -500, screenWidth: 402 }),
  'commits on a fast leftward flick from the right edge',
)
assert(
  !rightEdgeSwipeShouldCommit({ dx: -44, velocityX: -100, screenWidth: 402 }),
  'cancels a short slow pull',
)

assert(
  adjacentChatSessionId('s2', -1, ['s1', 's2', 's3']) === 's1',
  'Cmd+[ steps up to the previous visible sidebar chat',
)
assert(
  adjacentChatSessionId('s1', -1, ['s1', 's2', 's3']) === undefined,
  'Cmd+[ stops cleanly at the top of the visible sidebar',
)
assert(
  adjacentChatSessionId('s2', 1, ['s1', 's2', 's3']) === 's3',
  'Cmd+] steps down to the next visible sidebar chat',
)
assert(
  adjacentChatSessionId('s3', 1, ['s1', 's2', 's3']) === undefined,
  'Cmd+] stops cleanly at the bottom of the visible sidebar',
)
assert(
  adjacentChatSessionId('', -1, ['s1', 's2', 's3'], 's2') === 's2',
  'Cmd+[ from New Chat returns to the last selected visible chat',
)
assert(
  adjacentChatSessionId('', 1, ['s1', 's2', 's3'], 's2') === 's3',
  'Cmd+] from New Chat steps forward from the last selected visible chat',
)
assert(
  adjacentChatSessionId('closed-id', 1, ['s1', 's2']) === 's1',
  'stepping from an unlisted chat jumps into the visible sidebar list',
)

let notified = 0
const unsubscribe = subscribeMainChatOrder(() => {
  notified += 1
})
setMainChatOrder(['s1', 's2'])
setMainChatOrder(['s1', 's2'])
setMainChatOrder(['s1', 's3', 's2'])
unsubscribe()
setMainChatOrder(['s3'])
assert(notified === 2, 'mainChatOrder notifies subscribers only when the visible sequence changes')

console.log('mainChatOrder.test.ts PASS')
