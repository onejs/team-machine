import { FOLLOW_DWELL_MS, overviewFollowDelay, overviewFollowInterrupted, overviewFollowTarget } from './overviewFollow'
import assert from 'node:assert/strict'

const card = (sessionId: string, status: 'working' | 'idle' | 'waiting', lastAgentMessageTsMs: number) => ({ sessionId, status, lastAgentMessageTsMs })
const cards = [card('a', 'working', 100), card('b', 'waiting', 300), card('c', 'idle', 200)]
assert.equal(overviewFollowTarget(cards, 'a'), 'b', 'working chats yield to the next chat')
assert.equal(overviewFollowTarget(cards, 'b'), 'c', 'each chat gets a turn')
assert.equal(overviewFollowTarget(cards, 'c'), 'a', 'the tour wraps')
assert.equal(overviewFollowTarget(cards, undefined), 'a', 'a tour starts with the first candidate')
assert.equal(overviewFollowTarget([card('a', 'working', 0)], 'a'), 'a', 'a single chat stays selected')
assert.equal(overviewFollowTarget([card('a', 'idle', 0), card('b', 'working', 0)], 'a'), 'b', 'new working chats qualify before a reply')
assert.equal(overviewFollowTarget([], undefined), undefined, 'an empty board has no target')
assert.equal(overviewFollowDelay(10_000, 10_000), FOLLOW_DWELL_MS, 'a manual switch starts a full dwell')
assert.equal(overviewFollowDelay(12_000, 10_000), FOLLOW_DWELL_MS - 2_000, 'elapsed dwell is accounted for')
assert.equal(overviewFollowDelay(10_000 + FOLLOW_DWELL_MS, 10_000), 0, 'the tour advances when dwell expires')
assert.equal(overviewFollowInterrupted('b', 'b'), false, 'the tour keeps a chat it picked')
assert.equal(overviewFollowInterrupted('c', 'b'), true, 'picking another chat ends the tour')
console.log('OVERVIEW_FOLLOW_PASS')
