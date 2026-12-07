import { expect, test } from 'bun:test'
import type { ShareItem } from '../types'
import type { InboxItemRow } from '../zeroSchema'
import { buildFeedEntries } from './model'

function row(id: string, kind: string, at: number, extra: Partial<InboxItemRow> = {}): InboxItemRow {
  return {
    item_id: id,
    kind,
    thread_key: 's1',
    thread_title: 'lane-a',
    session_id: 's1',
    title: `title ${id}`,
    body: '',
    created_at_ms: at,
    last_repeat_ms: at,
    muted: false,
    repeat_count: 1,
    ...extra,
  } as InboxItemRow
}

function update(id: string, at: number, extra: Partial<InboxItemRow> = {}): InboxItemRow {
  return row(id, 'update', at, { body: `update ${id}`, payload: { auto_open: true }, ...extra })
}

const shareFromInbox = (r: InboxItemRow): ShareItem | null =>
  (r.kind === 'share' || r.payload?.share_id)
    ? { id: r.payload?.share_id ?? r.item_id, kind: 'file', title: r.title, createdAtMs: r.created_at_ms }
    : null

test('each text, attachment and question is a share, including multiple items from one session', () => {
  const entries = buildFeedEntries({
    inbox: [
      update('u1', 10),
      update('u2', 30),
      row('q1', 'question', 20),
      row('a1', 'alert', 5),
      row('plain', 'update', 60),
      row('sh1', 'share', 50),
      row('qa', 'question', 40, { payload: { share_id: 'sh1' } }),
    ],
    shareFromInbox,
    pins: new Set(['text:u2']),
  })
  expect(entries.map((entry) => entry.key)).toEqual(['share:sh1', 'question:qa', 'text:u2', 'question:q1', 'text:u1'])
  expect(entries[1]).toMatchObject({ share: { id: 'sh1' }, question: { item_id: 'qa' }, needsReply: true })
  expect(entries[2]).toMatchObject({ saved: true, body: 'update u2', unread: true })
  expect(entries[3]).toMatchObject({ question: { item_id: 'q1' }, needsReply: true })
})

test('a share re-posted to the inbox is one card that clears every row', () => {
  const entries = buildFeedEntries({
    inbox: [
      row('r1', 'share', 10, { payload: { share_id: 'x' }, read_at_ms: 11 }),
      row('r2', 'share', 20, { payload: { share_id: 'x' } }),
    ],
    shareFromInbox,
    pins: new Set(),
  })
  expect(entries).toHaveLength(1)
  expect(entries[0].timestamp).toBe(20)
  expect(entries[0].unread).toBe(true)
  expect(entries[0].unreadInboxIds).toEqual(['r2'])
})

test('a long update appears once after all parts arrive', () => {
  const first = row('fy-part-1', 'update', 40, { body: 'first ', payload: { auto_open: true, replace_key: 'evt-000009:part:1/2' } })
  const second = row('fy-part-2', 'update', 40, { body: 'second', payload: { auto_open: true, replace_key: 'evt-000009:part:2/2' } })
  const input = { shareFromInbox, pins: new Set<string>() }
  expect(buildFeedEntries({ ...input, inbox: [first] })).toHaveLength(0)
  const [card] = buildFeedEntries({ ...input, inbox: [second, first] })
  expect(card.body).toBe('first second')
  expect(card.unreadInboxIds).toEqual(['fy-part-1', 'fy-part-2'])
})

test('the feed deals the question just asked first and leaves dismissed ones out', async () => {
  const { feedNeedsYou } = await import('~/interface/tm/feedPip')
  const entries = buildFeedEntries({
    inbox: [
      row('q-old', 'question', 10, { session_id: 's2', thread_key: 's2', read_at_ms: 80 }),
      row('q-older', 'question', 5, { session_id: 's3', thread_key: 's3' }),
      row('q-new', 'question', 60),
      row('q-done', 'question', 30, { answered_at_ms: 31, read_at_ms: 31 }),
      update('u-new', 90),
      update('u-saved', 85),
    ],
    shareFromInbox,
    pins: new Set(['text:u-saved']),
  })
  expect(feedNeedsYou(entries, {}).map((entry) => entry.key)).toEqual(['question:q-new', 'question:q-older', 'text:u-new'])
  expect(feedNeedsYou(entries, { 'agent:s3': 50 }).map((entry) => entry.key)).toEqual(['question:q-new', 'text:u-new'])
})
