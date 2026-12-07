import {
  advanceSessionViewCursor,
  pruneSessionViewCursors,
  seedMissingSessionViewCursors,
  sameSessionViewCursors,
} from './sessionViewCursorModel'

const advanced = advanceSessionViewCursor({ session: 10 }, 'session', 20)
if (advanced.session !== 20) {
  throw new Error('view cursor should advance to the latest visible assistant message')
}
if (advanceSessionViewCursor(advanced, 'session', 15) !== advanced) {
  throw new Error('a stale session row must not move the view cursor backwards')
}
const messageSeeded = seedMissingSessionViewCursors(
  {},
  [{ sessionId: 'idle-session', lastAgentMessageTsMs: 900 }],
)
if (messageSeeded['idle-session'] !== 900) {
  throw new Error('first sight must seed the completed assistant-message timestamp')
}

const stored = Object.fromEntries(
  Array.from({ length: 600 }, (_, index) => [`recent-${index}`, 10_000 + index])
)
const visibleOldSession = 'visible-old-session'
const seeded = { ...stored, [visibleOldSession]: 1 }
const pruned = pruneSessionViewCursors(seeded, 600, [visibleOldSession])

if (Object.keys(pruned).length !== 600) {
  throw new Error(`expected 600 cursors after pruning, got ${Object.keys(pruned).length}`)
}
if (pruned[visibleOldSession] !== 1) {
  throw new Error('the visible cursor must survive pruning even when it is older than stored history')
}
if (pruned['recent-0'] !== undefined) {
  throw new Error('the oldest non-visible cursor should be pruned first')
}
if (!sameSessionViewCursors(pruned, { ...pruned })) {
  throw new Error('equal cursor maps should compare equal regardless of object identity')
}
if (sameSessionViewCursors(pruned, { ...pruned, changed: 2 })) {
  throw new Error('different cursor maps must not compare equal')
}

console.log('sessionViewCursorModel.test passed')
