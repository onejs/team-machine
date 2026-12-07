import {
  applySelectedTimelineDelta,
  applySelectedTimelineSnapshot,
  growSelectedMessageWindow,
  initialSelectedMessageWindow,
  retainedMessageWindow,
  messageWindowQueryLimit,
  rowsForSession,
  selectedMessageRowsForDisplay,
  selectedMessageWindowHasMore,
  selectedMessageWindowLoadingOlder,
  shouldPublishSelectedTimeline,
} from './selectedMessageWindowModel'
import type { ApiTimeline, ApiTimelineEntry } from '../tm/api'
import type { MessageRow } from '../tm/zeroSchema'

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message)
}

function row(seq: number): MessageRow {
  return {
    id: `m${seq}`,
    session_id: 'ab-window-test',
    seq,
    kind: 'message',
    title: seq % 2 ? 'user' : 'assistant',
    body: `message ${seq}`,
    sender: null,
    status: null,
    options: null,
    ts_ms: seq * 1000,
  }
}

function ids(rows: readonly MessageRow[]) {
  return rows.map((item) => item.id).join(',')
}

function entry(seq: number): ApiTimelineEntry {
  return {
    id: `e${seq}`,
    seq,
    ts_ms: seq * 1000,
    role: seq % 2 ? 'user' : 'assistant',
    kind: 'message',
    text: `entry ${seq}`,
  }
}

function timeline(entries: ApiTimelineEntry[], nextSeq = entries.at(-1)?.seq ?? 0): ApiTimeline {
  return { entries, next_seq: nextSeq }
}

{
  const sparse = [row(2), row(1)]
  const display = selectedMessageRowsForDisplay(sparse, 30)
  assert(ids(display) === 'm1,m2', 'sparse histories keep ascending order for bottom-anchored display')
  assert(display.at(-1)?.id === 'm2', 'sparse histories expose the newest row at the display tail')
}

{
  const snapshot = applySelectedTimelineSnapshot({
    current: undefined,
    sessionId: 'ab-a',
    limit: 3,
    timeline: timeline([entry(1), entry(2), entry(3), entry(4)], 7),
  })
  assert(snapshot.entries.map((item) => item.seq).join(',') === '2,3,4', 'edge snapshot keeps the newest bounded page')
  assert(snapshot.hasMore, 'edge snapshot uses the extra row to report older history')
  assert(snapshot.nextSeq === 7, 'edge snapshot cursor follows the owner event cursor, not the last visible entry')

  const delta = applySelectedTimelineDelta({
    current: snapshot,
    sessionId: 'ab-a',
    limit: 3,
    timeline: timeline([entry(4), entry(8), entry(9)], 10),
  })
  assert(delta.entries.map((item) => item.seq).join(',') === '4,8,9', 'edge delta dedupes overlap and retains the newest bounded page')
  assert(delta.nextSeq === 10, 'edge delta advances through non-visible owner events')
  assert(delta.hasMore, 'live deltas preserve the older-history signal')

  const backfill = applySelectedTimelineSnapshot({
    current: delta,
    sessionId: 'ab-a',
    limit: 6,
    timeline: timeline([entry(1), entry(2), entry(3), entry(4), entry(8), entry(9)], 10),
  })
  assert(backfill.entries.map((item) => item.seq).join(',') === '1,2,3,4,8,9', 'edge backfill prepends older rows without losing the live tail')
  assert(!backfill.hasMore, 'edge backfill clears hasMore when the owner returns no sentinel row')

  // the edge lane polls every 1.5s, so the overwhelmingly common delta is empty.
  // returning a fresh window for one makes the poll interval an app-wide re-render
  // heartbeat, because this window lands in the top-level store.
  const item = { ...entry(2), kind: 'notice' as const, id: 'ab-a:notice:ended', text: 'Ended' }
  const withNotice = applySelectedTimelineSnapshot({
    current: undefined, sessionId: 'ab-a', limit: 3,
    timeline: { ...timeline([item], 7), aux_cursor: 'revision1' },
  })
  const refresh = (stamp: string) => applySelectedTimelineDelta({
    current: withNotice, sessionId: 'ab-a', limit: 3,
    timeline: { ...timeline([], 7), aux_cursor: stamp },
  })
  assert(refresh('revision1') === withNotice, 'an unchanged auxiliary cursor retains the visible notice')
  assert(refresh('revision2').entries.length === 0, 'a newer empty auxiliary revision removes an old notice')

  const idle = applySelectedTimelineDelta({
    current: backfill,
    sessionId: 'ab-a',
    limit: 6,
    timeline: timeline([], 10),
  })
  assert(idle === backfill, 'an empty delta returns the same window so React bails out')

  // a delta that only advances the owner cursor still has to move the window: the
  // cursor is what the next poll asks from, and the bridge reads it.
  const cursorOnly = applySelectedTimelineDelta({
    current: backfill,
    sessionId: 'ab-a',
    limit: 6,
    timeline: timeline([], 14),
  })
  assert(cursorOnly !== backfill, 'a delta that advances the cursor still produces a new window')
  assert(cursorOnly.nextSeq === 14, 'a cursor-only delta carries the advanced cursor')
  assert(cursorOnly.entries === backfill.entries, 'a cursor-only delta reuses the entry array')
}

{
  const group: ApiTimelineEntry = {
    ...entry(2), id: 'ab-a:activity-burst:1', role: 'tool', kind: 'activity_group', status: 'running',
  }
  const snapshot = applySelectedTimelineSnapshot({
    current: undefined, sessionId: 'ab-a', limit: 3, timeline: timeline([group, entry(3)], 5),
  })
  const done = { ...group, status: 'done' }
  const result = applySelectedTimelineDelta({
    current: snapshot,
    sessionId: 'ab-a',
    limit: 3,
    timeline: timeline([{ ...done, id: 'outside-window', seq: 1 }, done, entry(7)], 8),
  })
  assert(result.entries[0] === done, 'a late result updates its displayed group in place')
  assert(result.entries.map((item) => item.seq).join(',') === '2,3,7', 'the updated group stays above newer messages')
  assert(result.nextSeq === 8, 'updating an old group advances the raw replay cursor')
}

{
  const latestFirst = Array.from({ length: 60 }, (_, index) => row(60 - index))
  const display = selectedMessageRowsForDisplay(latestFirst, 30)
  assert(display.length === 30, 'initial large-history window uses one page only')
  assert(display[0]?.id === 'm31', 'large-history initial window starts at the oldest row of the latest page')
  assert(display.at(-1)?.id === 'm60', 'large-history initial window keeps the newest row at the tail')
}

{
  const window = initialSelectedMessageWindow('ab-a', 30)
  assert(initialSelectedMessageWindow('ab-b', 30, 75).limit === 75, 'reopening keeps history already loaded')
  assert(
    selectedMessageWindowHasMore({
      selectedSessionId: 'ab-a',
      zeroRowCount: 31,
      conversationLimit: 30,
      maxRows: 500,
    }),
    'limit+1 query row reports older history'
  )
}

{
  // a window showing seq 31..60 receives three new rows
  const latestFirst = Array.from({ length: 45 }, (_, index) => row(63 - index))
  const window = { sessionId: 'ab-a', limit: 30, anchor: { newestSeq: 60, oldestSeq: 31, count: 30 } }
  const { limit } = retainedMessageWindow(window, latestFirst, true, 500)
  assert(limit === 33, 'arrivals grow the window to keep its oldest shown row')
  assert(selectedMessageRowsForDisplay(latestFirst, limit)[0]?.id === 'm31', 'the oldest shown row stays at the top')
  assert(
    retainedMessageWindow(window, latestFirst, true, 32).limit === 32,
    'the kept window stops at maxRows',
  )
}

{
  const window = { sessionId: 'ab-a', limit: 30 }
  const cached = [row(200), row(2), row(1)]
  assert(!retainedMessageWindow(window, cached, false, 500).anchor, 'partial cache rows display without anchoring history')
  const short = retainedMessageWindow(window, cached, true, 500)
  const full = Array.from({ length: 40 }, (_, index) => row(200 - index))
  const hydrated = retainedMessageWindow({ ...window, ...short }, full, true, 500)
  assert(hydrated.limit === 30 && hydrated.anchor?.oldestSeq === 171, 'filling a sparse complete page keeps the requested window')
  const burst = Array.from({ length: 38 }, (_, index) => row(238 - index)).concat(cached)
  assert(retainedMessageWindow({ ...window, ...short }, burst, true, 500).limit === 41, 'a genuine burst preserves rows from a short page')
}

{
  const grown = growSelectedMessageWindow({
    current: { sessionId: 'ab-a', limit: 30 },
    selectedSessionId: 'ab-a',
    pageSize: 30,
    maxRows: 500,
  })
  assert(grown.limit === 60, 'loadOlder grows the selected message window by one page')
  const capped = growSelectedMessageWindow({
    current: { sessionId: 'ab-a', limit: 490 },
    selectedSessionId: 'ab-a',
    pageSize: 30,
    maxRows: 500,
  })
  assert(capped.limit === 500, 'loadOlder caps the selected message window at maxRows')
}

{
  const own = [row(1), row(2)]
  assert(rowsForSession(own, 'ab-window-test') === own, 'rows already for this session keep their array')
  const foreign = [{ ...row(3), session_id: 'ab-other' }]
  assert(rowsForSession(foreign, 'ab-window-test').length === 0, 'another session\'s rows do not enter this chat')
  const mixed = [...own, { ...row(4), session_id: 'ab-other' }]
  assert(ids(rowsForSession(mixed, 'ab-window-test')) === 'm1,m2', 'a stale trailing row is dropped')
  assert(rowsForSession(own, undefined).length === 0, 'no selected session publishes no rows')
}

{
  assert(
    shouldPublishSelectedTimeline({ queryComplete: false, localRowCount: 2, stalled: false }),
    'local rows publish before the query is marked complete'
  )
  assert(
    shouldPublishSelectedTimeline({ queryComplete: true, localRowCount: 0, stalled: false }),
    'a complete empty window publishes so the chat can show that it is empty'
  )
  assert(
    !shouldPublishSelectedTimeline({ queryComplete: false, localRowCount: 0, stalled: false }),
    'an empty in-flight window stays on the loading state'
  )
  assert(
    shouldPublishSelectedTimeline({ queryComplete: false, localRowCount: 0, stalled: true }),
    'a stalled empty read publishes so the spinner can leave'
  )
}

{
  assert(
    !selectedMessageWindowLoadingOlder({
      loadingOlderLimit: undefined,
      conversationLimit: 30,
      resultType: 'unknown',
    }),
    'idle window with hasMore never shows an older-history spinner before loadOlder is requested'
  )
  assert(
    selectedMessageWindowLoadingOlder({
      loadingOlderLimit: 60,
      conversationLimit: 60,
      resultType: 'unknown',
    }),
    'active loadOlder fetch shows spinner while query is in flight'
  )
  assert(
    !selectedMessageWindowLoadingOlder({
      loadingOlderLimit: 60,
      conversationLimit: 60,
      resultType: 'complete',
    }),
    'spinner clears once older-history fetch completes'
  )
  assert(
    !selectedMessageWindowLoadingOlder({
      loadingOlderLimit: 60,
      conversationLimit: 60,
      resultType: 'error',
    }),
    'spinner clears if older-history fetch errors'
  )
}

{
  const initialQueryLimit = messageWindowQueryLimit(50)
  assert(initialQueryLimit >= 50 + 12, 'query limit keeps headroom past the displayed window')
  assert(
    messageWindowQueryLimit(51) === initialQueryLimit && messageWindowQueryLimit(60) === initialQueryLimit,
    'incremental arrivals keep the same Zero query limit instead of recreating the subscription per row',
  )
  assert(messageWindowQueryLimit(100) > initialQueryLimit, 'paging older history advances the query limit')
}

console.log('selectedMessageWindowModel.test passed')
