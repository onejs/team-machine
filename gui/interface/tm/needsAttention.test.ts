import { expect, test } from 'bun:test'
import type { InboxItemRow } from '~/features/tm/zeroSchema'
import { attentionInboxBySession, needsAttention, resolveHeldAttention } from './needsAttention'
import type { OverviewCard } from './overviewModel'

function card(sessionId: string, fields: Partial<OverviewCard> = {}, session: Record<string, unknown> = {}): OverviewCard {
  return {
    sessionId,
    awaiting: false,
    attentionStatus: '',
    hasUnseenMessage: false,
    lastAgentMessageTsMs: 0,
    statusSinceMs: 0,
    ...fields,
    session: { id: sessionId, state: 'idle', last_state_change_ms: 100, latest_summary_ts_ms: 100, ...session },
  } as unknown as OverviewCard
}

const triaged = (settled: number, snoozeUntil = 0) => ({ chat_controls: { attention_settled_ms: settled, attention_snooze_until_ms: snoozeUntil } })

function question(sessionId: string, createdAt: number): InboxItemRow {
  return { item_id: `q-${sessionId}-${createdAt}`, kind: 'question', session_id: sessionId, created_at_ms: createdAt, last_repeat_ms: createdAt } as unknown as InboxItemRow
}

const ids = (entries: ReturnType<typeof needsAttention>) => entries.map((entry) => `${entry.card.sessionId}:${entry.kind}`)

test('needs attention keeps board order and honors settle and snooze', () => {
  const finished = { attentionStatus: 'done', hasUnseenMessage: true, lastAgentMessageTsMs: 200 } as Partial<OverviewCard>
  const board = (a = {}, b = {}) => [card('a', finished, a), card('b', {}, b), card('c', { awaiting: true }), card('d', { attentionStatus: 'done' } as Partial<OverviewCard>)]
  const inbox = attentionInboxBySession([question('b', 300)])
  expect(ids(needsAttention(board(), inbox, 1000))).toEqual(['a:finished', 'b:question', 'c:approval'])

  // a settle hides older signals; a newer question brings the session back
  expect(ids(needsAttention(board(triaged(250), triaged(250)), inbox, 1000))).toEqual(['b:question', 'c:approval'])

  // a snooze hides a finished session until it ends, but a question wakes it early
  const snoozed = board(triaged(150, 2000), triaged(150, 2000))
  expect(ids(needsAttention(snoozed, inbox, 1000))).toEqual(['b:question', 'c:approval'])
  expect(ids(needsAttention(snoozed, inbox, 2500))).toEqual(['a:finished', 'b:question', 'c:approval'])

  // a held row survives its signal clearing (the chat was opened and read)
  const read = [card('a', { attentionStatus: 'done' } as Partial<OverviewCard>), ...board().slice(1)]
  expect(ids(needsAttention(read, inbox, 1000, new Map([['a', 'finished']])))).toEqual(['a:finished', 'b:question', 'c:approval'])
})

test('a summary that says the agent needs input counts only once it stops, from when it stopped', () => {
  const asking = (session: Record<string, unknown>, status = 'idle') =>
    card(status === 'working' ? 'w' : 's', { status, attentionStatus: 'needs_input' } as Partial<OverviewCard>, { last_state_change_ms: 100, latest_summary_ts_ms: 900, ...session })
  const none = attentionInboxBySession([])
  expect(ids(needsAttention([asking({}, 'working'), asking({})], none, 1000))).toEqual(['s:question'])
  // opening it settles it; later summaries of the same stop do not bring it back
  expect(ids(needsAttention([asking(triaged(500))], none, 1000))).toEqual([])
})

test('a reply answers the ask even when the agent stops again before its summary catches up', () => {
  // replied at 500, the agent worked and stopped at 800
  const stopped = (summaryAt: number) =>
    card('s', { status: 'idle', attentionStatus: 'needs_input' } as Partial<OverviewCard>, { last_state_change_ms: 800, latest_summary_ts_ms: summaryAt, ...triaged(500) })
  const none = attentionInboxBySession([])
  expect(ids(needsAttention([stopped(300)], none, 1000))).toEqual([])
  expect(ids(needsAttention([stopped(850)], none, 1000))).toEqual(['s:question'])
})

test('limit_wedged sessions report limit attention distinctly from questions and errors', () => {
  const none = attentionInboxBySession([])
  const limited = card('lim', {}, { state: 'limit_wedged', last_state_change_ms: 400 })
  expect(ids(needsAttention([limited], none, 1000))).toEqual(['lim:limit'])
  expect(ids(needsAttention([card('lim', {}, { state: 'limit_wedged', last_state_change_ms: 400, ...triaged(500) })], none, 1000))).toEqual([])
})

test('resolveHeldAttention reports deferred only when an arrival was actually held back', () => {
  const finished = { attentionStatus: 'done', hasUnseenMessage: true, lastAgentMessageTsMs: 200 } as Partial<OverviewCard>
  const none = attentionInboxBySession([])
  const initial = [card('a', finished), card('b')]
  const shown = needsAttention(initial, none, 1000)

  // hovering with no new arrivals must not flag deferred (avoids state churn on pointer leave)
  const quiet = resolveHeldAttention(shown, initial, none, 1000, 'a', true)
  expect(ids(quiet.entries)).toEqual(['a:finished'])
  expect(quiet.deferred).toBe(false)

  // a new arrival while pointer is over the list stays deferred until pointer leaves
  const withArrival = [card('a', finished), card('b', finished)]
  const held = resolveHeldAttention(shown, withArrival, none, 1000, 'a', true)
  expect(ids(held.entries)).toEqual(['a:finished'])
  expect(held.deferred).toBe(true)

  // once pointer leaves, the deferred row appears and deferred clears
  const flushed = resolveHeldAttention(held.entries, withArrival, none, 1000, 'a', false)
  expect(ids(flushed.entries)).toEqual(['a:finished', 'b:finished'])
  expect(flushed.deferred).toBe(false)
})
