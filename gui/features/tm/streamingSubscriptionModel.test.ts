import { conversationSubscriptionSinceSeq } from './streamingSubscriptionModel'

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message)
}

const now = 1_800_000_000_000

assert(
  conversationSubscriptionSinceSeq({
    replayCursor: 42,
    timelineNextSeq: 44,
    hasTimeline: true,
    startedAtMs: now - 600_000,
    now,
  }) === 44,
  'a safe replay cursor resumes after the newest folded timeline row'
)

assert(
  conversationSubscriptionSinceSeq({
    replayCursor: undefined,
    timelineNextSeq: 0,
    hasTimeline: false,
    startedAtMs: now - 20_000,
    now,
  }) === 0,
  'a fresh empty session can subscribe from zero before Zero hydrates so first-turn streaming is visible'
)

assert(
  conversationSubscriptionSinceSeq({
    replayCursor: undefined,
    timelineNextSeq: 18,
    hasTimeline: true,
    startedAtMs: now - 20_000,
    now,
  }) === undefined,
  'a session with an existing timeline still waits for Zero to avoid a replay storm'
)

assert(
  conversationSubscriptionSinceSeq({
    replayCursor: undefined,
    timelineNextSeq: 0,
    hasTimeline: false,
    startedAtMs: now - 300_000,
    now,
  }) === undefined,
  'an older empty session does not bypass the Zero gate'
)

console.log('streamingSubscriptionModel.test passed')
