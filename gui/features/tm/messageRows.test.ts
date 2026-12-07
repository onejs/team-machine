import { __teamMachineDataModel } from './dataModelExports'
import type { ApiTimelineEntry, ApiWsEvent } from './api'
import type { ActivityItem } from './types'
import type { MessageRow } from './zeroSchema'
import { dropPendingSessionDrafts, dropSessionDraft, EMPTY_MODEL } from './storeRuntime'
import { activityWithStreaming } from '../session/timelineModel'

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message)
}

const row: MessageRow = {
  id: 'local:ab-test:1800000000000:1',
  session_id: 'ab-test',
  seq: 7,
  kind: 'message',
  title: 'user',
  body: 'ship the zero send',
  sender: null,
  status: null,
  options: null,
  ts_ms: 1_800_000_000_000,
}

const pendingActivity = [
  {
    id: row.id,
    kind: 'user',
    title: 'user',
    body: row.body ?? '',
    status: 'queued',
    tsMs: row.ts_ms - 100,
  },
] satisfies ActivityItem[]
const entries = __teamMachineDataModel.messageRowsToTimelineEntries([row])
assert(entries.length === 1, 'one confirmed Zero message row becomes one timeline entry')
assert(entries[0]?.id === row.id, 'client-generated id is preserved on the confirmed row')
assert(entries[0]?.seq === row.seq, 'confirmed row uses the daemon sequence domain')
assert(entries[0]?.status === undefined, 'confirmed row has no pending status')

const activity = __teamMachineDataModel.timelineToActivity(entries)
assert(activity.length === 1, 'one Zero message row becomes one activity item')
assert(activity[0]?.id === row.id, 'activity item keeps the Zero row id')
assert(activity[0]?.kind === 'user', 'user message row renders as a user bubble')
assert(activity[0]?.body === row.body, 'user bubble text comes from the Zero row body')
assert(activity[0]?.status === undefined, 'confirmed user bubble is no longer queued')
const overlaysAfterConfirm = __teamMachineDataModel.liveOverlayActivityForTimeline(pendingActivity, entries)
assert(overlaysAfterConfirm.length === 0, 'queued local row drops when the matching confirmed timeline id arrives')

const shared: MessageRow = {
  ...row,
  id: 'ab-test:share:proof',
  kind: 'share',
  ts_ms: row.ts_ms + 1,
  body: JSON.stringify({
    share_id: 'proof',
    kind: 'File',
    title: 'proof.png',
    mime_type: 'image/png',
    image_dimensions: { width: 120, height: 80 },
    machine_id: 'owner',
    created_at_ms: row.ts_ms + 1,
    auto_open: true,
  }),
}
const unifiedEntries = __teamMachineDataModel.messageRowsToTimelineEntries([
  row,
  shared,
  { ...row, id: 'notice', kind: 'notice', body: 'Session ended', ts_ms: row.ts_ms + 2 },
])
const unifiedActivity = __teamMachineDataModel.timelineToActivity(unifiedEntries, row.session_id)
assert(unifiedActivity.map((item) => item.kind).join(',') === 'user,share,lifecycle', 'one window decodes every row at the shared event seq')
assert(unifiedActivity[1]?.share?.sessionId === row.session_id, 'share viewers can route by session')
assert(unifiedActivity[1]?.share?.imageDimensions?.width === 120, 'share image dimensions survive decoding')
assert(unifiedActivity[1]?.share?.machineId === 'owner', 'share bytes route to the owner')

const groupedActivityRow: MessageRow = {
  id: 'ab-test:activity:turn-7',
  session_id: 'ab-test',
  seq: 27,
  kind: 'activity_group',
  title: '14 actions',
  sender: null,
  body: JSON.stringify({
    count: 14,
    summary: { run: 13, edit: 1, read: 0, search: 0, fetch: 0, todo: 0, other: 0, failed: 0 },
    items: [
      {
        id: 'tool-1',
        kind: 'tool',
        title: 'exec_command',
        body: JSON.stringify({ cmd: 'find the activity source' }),
        status: 'done',
        ts_ms: 1_000,
        seq: 1,
      },
      {
        id: 'tool-2',
        kind: 'tool',
        title: 'exec_command',
        body: JSON.stringify({ cmd: 'read the activity model' }),
        status: 'done',
        ts_ms: 2_000,
        seq: 2,
      },
      {
        id: 'tool-3',
        kind: 'tool',
        title: 'exec_command',
        body: JSON.stringify({ cmd: 'trace the mobile renderer' }),
        status: 'done',
        ts_ms: 3_000,
        seq: 3,
      },
      {
        id: 'tool-23',
        kind: 'tool',
        title: 'exec_command',
        body: JSON.stringify({ cmd: 'rg "messageRows" gui/features' }),
        status: 'done',
        ts_ms: 23_000,
        seq: 23,
      },
      {
        id: 'file-25',
        kind: 'file',
        title: 'modified',
        body: 'gui/features/tm/messageRows.test.ts',
        status: 'done',
        ts_ms: 25_000,
        seq: 25,
      },
      {
        id: 'tool-27',
        kind: 'tool',
        title: 'exec_command',
        body: JSON.stringify({ cmd: 'bun gui/features/tm/messageRows.test.ts' }),
        status: 'running',
        ts_ms: 27_000,
        seq: 27,
      },
    ],
  }),
  status: 'running',
  options: null,
  ts_ms: 27_000,
}
const groupedActivity = __teamMachineDataModel.timelineToActivity(
  __teamMachineDataModel.messageRowsToTimelineEntries([groupedActivityRow])
)
assert(groupedActivity.length === 1, 'one stored activity group stays one timeline item')
assert(groupedActivity[0]?.groupCount === 14, 'stored activity group keeps its total action count')
assert(groupedActivity[0]?.groupSummary?.run === 13, 'stored activity group keeps authoritative facet counts')
assert(groupedActivity[0]?.groupItems?.length === 6, 'stored activity group sends its bounded edge preview')
assert(
  groupedActivity[0]?.groupItems?.[0]?.body?.includes('find the activity source'),
  'activity preview keeps the first readable command detail'
)
assert(
  groupedActivity[0]?.groupItems?.[5]?.body?.includes('messageRows'),
  'activity preview keeps the latest readable command detail'
)

const oldDaemonActivity = __teamMachineDataModel.timelineToActivity([
  {
    id: 'old-daemon-group',
    seq: 139,
    ts_ms: 139_000,
    role: 'tool',
    kind: 'activity_group',
    tool: '139 actions',
    activity_count: 139,
    activity_items: Array.from({ length: 3 }, (_, index) => ({
      id: `old-daemon-tool-${index + 1}`,
      kind: 'tool' as const,
      title: 'exec_command',
      body: JSON.stringify({ cmd: `recent command ${index + 1}` }),
      seq: 137 + index,
      ts_ms: 137_000 + index * 1_000,
    })),
  },
])
assert(oldDaemonActivity[0]?.groupCount === 139, 'old daemon activity keeps its authoritative total')
assert(
  oldDaemonActivity[0]?.groupSummary?.other === 139,
  'old daemon activity uses its total as a generic summary when facet counts are absent'
)

function timelineEntry(seq: number, id: string, text: string): ApiTimelineEntry {
  return { id, seq, ts_ms: seq * 1000, role: 'assistant', kind: 'message', text }
}

function timelineIds(entries: readonly ApiTimelineEntry[]) {
  return entries.map((entry) => entry.id).join(',')
}

{
  const current = [
    timelineEntry(10, 'm10', 'loaded 10'),
    timelineEntry(11, 'm11', 'loaded 11'),
    timelineEntry(12, 'm12', 'loaded 12'),
  ]
  const partial = [timelineEntry(13, 'local:ab-test:send', 'optimistic send')]
  const merged = __teamMachineDataModel.mergeSelectedMessageTimelineWindow({
    current,
    zeroEntries: partial,
    zeroComplete: false,
  })
  assert(
    merged.map((entry) => entry.id).join(',') === 'm10,m11,m12,local:ab-test:send',
    'incomplete non-empty Zero window merges without dropping loaded history'
  )
}

{
  const current = [
    timelineEntry(10, 'm10', 'loaded 10'),
    timelineEntry(11, 'm11', 'loaded 11'),
  ]
  const optimisticOnly = [
    { ...timelineEntry(12, 'local:ab-test:send', 'queued local send'), status: 'sending' },
  ]
  const merged = __teamMachineDataModel.mergeSelectedMessageTimelineWindow({
    current,
    zeroEntries: optimisticOnly,
    zeroComplete: false,
  })
  assert(
    timelineIds(merged) === 'm10,m11,local:ab-test:send',
    'optimistic row during an incomplete Zero window appends without blanking loaded history'
  )
}

{
  const current = [
    timelineEntry(10, 'm10', 'loaded 10'),
    timelineEntry(11, 'm11', 'loaded 11'),
  ]
  const merged = __teamMachineDataModel.mergeSelectedMessageTimelineWindow({
    current,
    zeroEntries: [],
    zeroComplete: true,
  })
  assert(
    merged.map((entry) => entry.id).join(',') === 'm10,m11',
    'complete empty Zero window does not blank an already retained timeline'
  )
}

{
  const current = [
    timelineEntry(10, 'm10', 'zero-backed 10'),
    timelineEntry(11, 'm11', 'zero-backed 11'),
    timelineEntry(12, 'm12-ws', 'ws final not in Zero yet'),
  ]
  const staleZero = [timelineEntry(10, 'm10', 'zero-backed 10')]
  const merged = __teamMachineDataModel.mergeSelectedMessageTimelineWindow({
    current,
    zeroEntries: staleZero,
    zeroComplete: true,
  })
  assert(
    merged.map((entry) => entry.id).join(',') === 'm10,m11,m12-ws',
    'stale complete Zero window retains live tail rows beyond the Zero max seq'
  )
}

{
  const current = [
    timelineEntry(10, 'm10', 'loaded 10'),
    { ...timelineEntry(11, 'local:ab-test:send', 'sending'), status: 'sending' },
  ]
  const confirmed = [timelineEntry(12, 'local:ab-test:send', 'confirmed')]
  const merged = __teamMachineDataModel.mergeSelectedMessageTimelineWindow({
    current,
    zeroEntries: confirmed,
    zeroComplete: true,
  })
  assert(merged.length === 1, 'authoritative Zero row dedupes matching optimistic id')
  assert(merged[0]?.seq === 12 && merged[0]?.status === undefined, 'confirmed Zero row replaces local pending row by id')
}

{
  const current = [
    timelineEntry(10, 'm10', 'loaded 10'),
    timelineEntry(11, 'ab-test:evt-000011', 'ws fallback id'),
  ]
  const confirmed = [timelineEntry(11, 'message-11', 'zero id')]
  const merged = __teamMachineDataModel.mergeSelectedMessageTimelineWindow({
    current,
    zeroEntries: confirmed,
    zeroComplete: true,
  })
  assert(merged.length === 1, 'authoritative Zero row dedupes matching WS fallback seq')
  assert(merged[0]?.id === 'message-11', 'Zero id replaces older WS fallback id at the same seq')
}

{
  const current = Array.from({ length: 30 }, (_, index) => timelineEntry(index + 31, `m${index + 31}`, `loaded ${index + 31}`))
  const backfilled = Array.from({ length: 60 }, (_, index) => timelineEntry(index + 1, `m${index + 1}`, `loaded ${index + 1}`))
  const merged = __teamMachineDataModel.mergeSelectedMessageTimelineWindow({
    current,
    zeroEntries: backfilled,
    zeroComplete: true,
  })
  assert(merged[0]?.id === 'm1', 'older-row backfill prepends older history')
  assert(merged.at(-1)?.id === 'm60', 'older-row backfill keeps the newest row at the tail')
  assert(
    timelineIds(merged.slice(-current.length)) === timelineIds(current),
    'older-row backfill preserves the previously visible window as the tail segment'
  )
}

{
  const model = { ...EMPTY_MODEL }
  const unchanged = __teamMachineDataModel.applyFrames(model, [
    { type: 'session.state', session_id: 'ab-test', state: 'running' } as never,
    { type: 'ping' } as never,
  ])
  assert(unchanged === model, 'non-model websocket frames preserve the model identity')
}

{
  const sessionId = 'ab-test'
  const timeline = [
    { id: 'm10', seq: 10, ts_ms: 10_000, role: 'user', kind: 'message', text: 'loaded prompt' },
    { id: 'm11', seq: 11, ts_ms: 11_000, role: 'assistant', kind: 'message', text: 'loaded answer' },
  ] satisfies ApiTimelineEntry[]
  const model = {
    ...EMPTY_MODEL,
    timelineBySession: { [sessionId]: timeline },
    timelineNextSeqBySession: { [sessionId]: 11 },
    activityBySession: { [sessionId]: __teamMachineDataModel.timelineToActivity(timeline) },
  }
  const receivedAt = Date.now()
  const streaming = __teamMachineDataModel.applyFrames(model, [
    {
      type: 'activity.assistant_message',
      session_id: sessionId,
      seq: 12,
      text: 'streaming partial',
      is_streaming: true,
    } as never,
  ])
  const streamingState = streaming.streamingBySession[sessionId]
  assert(streamingState?.seq === 12, 'streaming assistant row keeps the WS seq cursor')
  assert(streamingState.tsMs >= receivedAt && streamingState.tsMs <= Date.now(), 'a new timestamp-less reply starts when it arrives, after the loaded history')
  assert(streamingState.text === 'streaming partial', 'the live chat tail receives the partial reply')
  assert(streaming.activityBySession === model.activityBySession, 'partial replies preserve completed chat history')
  const preview = activityWithStreaming(sessionId, streaming.activityBySession[sessionId], streamingState)
  assert(preview.at(-1)?.body === 'streaming partial' && preview.at(-1)?.streaming, 'the overview and cache include the live preview')
  assert(preview[0] === model.activityBySession[sessionId][0], 'the overview preserves the original history items')

  const finalized = __teamMachineDataModel.applyFrames(streaming, [
    {
      type: 'activity.assistant_message',
      session_id: sessionId,
      seq: 13,
      text: 'streaming final',
    } as never,
  ])
  const finalActivity = finalized.activityBySession[sessionId] ?? []
  assert(!finalized.streamingBySession[sessionId], 'final assistant frame clears transient streaming row')
  assert(finalActivity.at(-1)?.body === 'streaming final', 'final assistant row replaces streaming at the tail')
}

{
  const session_id = 'codex-ordered-draft'
  const reply = {
    type: 'activity.assistant_message', session_id, seq: 1, text: 'After the tool',
    is_streaming: true, turn_id: 'turn-2',
  } as const
  const preceding = [
    { type: 'turn.end', session_id, seq: 5, turn_id: 'turn-1' },
    { type: 'activity.assistant_message', session_id, seq: 7, text: 'Earlier prose', turn_id: 'turn-2' },
    { type: 'activity.tool_call', session_id, seq: 8, tool: 'exec_command', status: 'done' },
  ]
  for (const frames of [[...preceding, reply], [reply, ...preceding]]) {
    const model = __teamMachineDataModel.applyFrames(EMPTY_MODEL, frames as never)
    assert(model.streamingBySession[session_id]?.text === reply.text, 'late rollout events preserve the current Codex draft')
    const closed = __teamMachineDataModel.applyFrames(model, [{ ...reply, seq: 2, text: '' }] as never)
    assert(!closed.streamingBySession[session_id], 'the draft owner retires its own snapshot')
    const detached = dropSessionDraft(model, session_id)
    const replayed = __teamMachineDataModel.applyFrames(detached, preceding as never)
    assert(!replayed.streamingBySession[session_id], 'resubscription does not keep a draft whose close was missed')
    const reseeded = __teamMachineDataModel.applyFrames(replayed, [reply] as never)
    assert(reseeded.streamingBySession[session_id]?.text === reply.text, 'a still-active snapshot is restored on subscribe')
  }
  const end = { type: 'turn.end', session_id, seq: 9, turn_id: reply.turn_id }
  for (const frames of [[reply, end], [end, reply]]) {
    const model = __teamMachineDataModel.applyFrames(EMPTY_MODEL, frames as never)
    assert(!model.streamingBySession[session_id], 'the matching turn end settles a racing snapshot')
  }
  const queuedTool = {
    type: 'activity.tool_call', session_id, seq: 9, tool: 'exec_command', status: 'done',
    args_preview: 'pwd', source: 'codex', confidence: 'best_effort',
  } satisfies ApiWsEvent
  const queuedDraft = {
    ...reply, seq: 2, text: 'Queued update', source: 'streaming', confidence: 'best_effort',
  } satisfies ApiWsEvent
  const model = __teamMachineDataModel.applyFrames(EMPTY_MODEL, [reply] as never)
  const flushed = __teamMachineDataModel.applyFrames(
    dropSessionDraft(model, session_id), dropPendingSessionDrafts([queuedDraft, queuedTool], session_id),
  )
  assert(!flushed.streamingBySession[session_id], 'flushing queued frames after detach cannot restore a draft')
  assert(flushed.timelineBySession[session_id].at(-1)?.seq === queuedTool.seq, 'detach preserves queued durable events')
}

console.log('MESSAGE_ROWS_PASS queued send waits for confirmed daemon row')
