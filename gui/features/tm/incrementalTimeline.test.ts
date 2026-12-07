import { __teamMachineDataModel } from './dataModelExports'
import type { ApiTimelineEntry } from './api'
import { buildSessionChat } from '../../interface/tm/mobile/sessionFeedModel'

// plain-script test (run via `bun <file>`), matching the repo's other model tests.
//
// guards the bounded incremental timeline shared by the Zero snapshot + WebSocket
// live stream. appendTimelineEntries + the seq cursor reconstruct exactly the same
// timeline (and activity projection) as a full snapshot, even when a live delta
// overlaps rows the client already has.

const { appendTimelineEntries, timelineToActivity } = __teamMachineDataModel

function entry(seq: number, text: string): ApiTimelineEntry {
  return { seq, id: `e${seq}`, ts_ms: seq * 1000, role: 'assistant', kind: 'message', text }
}

function assert(condition: boolean, message: string) {
  if (!condition) throw new Error(message)
}

// the full server-side timeline as it grows over time.
const full: ApiTimelineEntry[] = [entry(1, 'a'), entry(2, 'b'), entry(3, 'c')]

// model the server's GET /timeline?since_seq=S — returns rows past the cursor. we test
// BOTH a clean exclusive delta and an overlapping (inclusive) delta to prove the
// client's seq-dedup makes the exact boundary irrelevant.
function serverSince(rows: ApiTimelineEntry[], since: number, inclusive: boolean) {
  const entries = rows.filter((r) => (inclusive ? r.seq >= since : r.seq > since))
  const next_seq = rows.length ? rows[rows.length - 1].seq : since
  return { entries, next_seq }
}

// ── incremental client loop ─────────────────────────────────────────────────
let stored: ApiTimelineEntry[] = []
let cursor = 0

function poll(rows: ApiTimelineEntry[], inclusive: boolean) {
  const resp = serverSince(rows, cursor, inclusive)
  const prev = stored
  stored = appendTimelineEntries(stored, resp.entries)
  cursor = Math.max(cursor, resp.next_seq)
  return { changed: stored !== prev }
}

// poll 1: cold load (cursor 0 → full snapshot)
poll(full, false)
assert(cursor === 3 && stored.length === 3, `cold load wrong: cursor=${cursor} len=${stored.length}`)

// poll 2: steady-state no-op poll (cursor 3 → empty delta, no churn, no change)
const noop = poll(full, false)
assert(
  !noop.changed && stored.length === 3,
  `no-op poll should not change the timeline (len=${stored.length}, changed=${noop.changed})`
)

// server grows: two new rows
full.push(entry(4, 'd'), entry(5, 'e'))

// poll 3: incremental delta appends only the new rows
const delta = poll(full, false)
assert(
  delta.changed && stored.length === 5,
  `incremental delta wrong: len=${stored.length} changed=${delta.changed}`
)

// poll 4: an OVERLAPPING (inclusive) delta re-sends row 5 — dedup must drop it
full.push(entry(6, 'f'))
poll(full, true)
assert(stored.length === 6, `overlapping delta must dedup by seq, got len=${stored.length}`)

// ── equivalence: incremental result === one full refetch from seq 0 ──────────
const fullRefetch = appendTimelineEntries([], full)
assert(
  stored.length === fullRefetch.length,
  `length mismatch: incremental=${stored.length} full=${fullRefetch.length}`
)
for (let i = 0; i < fullRefetch.length; i++) {
  assert(
    stored[i].seq === fullRefetch[i].seq && stored[i].text === fullRefetch[i].text,
    `row ${i} differs between incremental and full refetch`
  )
}

// the derived activity projection is identical too (what the Feed renders).
const actIncremental = timelineToActivity(stored)
const actFull = timelineToActivity(fullRefetch)
assert(
  JSON.stringify(actIncremental) === JSON.stringify(actFull),
  'activity projection differs between incremental and full refetch'
)

// monotonic cursor: never re-fetches below the high-water mark
assert(cursor === 6, `cursor should track the max seq (6), got ${cursor}`)

// ── retention cap: the store is a bounded live view, not an archive ──────────
// this is the platform-agnostic OOM guarantee (matters most on the small mobile
// embedded JS heap): appendTimelineEntries never retains more than MAX_TIMELINE_ENTRIES,
// always keeping the most recent rows, regardless of how much history is appended.
const { MAX_TIMELINE_ENTRIES } = __teamMachineDataModel
const huge = Array.from({ length: MAX_TIMELINE_ENTRIES + 500 }, (_, i) => entry(i + 1, `row-${i + 1}`))
const capped = appendTimelineEntries([], huge)
assert(
  capped.length === MAX_TIMELINE_ENTRIES,
  `timeline retention must cap at ${MAX_TIMELINE_ENTRIES}, got ${capped.length}`
)
assert(
  capped[capped.length - 1].seq === MAX_TIMELINE_ENTRIES + 500,
  'retention cap must keep the most recent row, not the oldest'
)
assert(
  capped[0].seq === 501,
  `retention cap must drop the oldest rows (expected first seq 501, got ${capped[0].seq})`
)
// still seq-sorted after trimming, so dedup's binary search stays valid
for (let i = 1; i < capped.length; i++) {
  assert(capped[i].seq > capped[i - 1].seq, 'capped timeline must remain seq-sorted')
}
// incremental append past the cap keeps it bounded and ordered
const afterMore = appendTimelineEntries(capped, [entry(MAX_TIMELINE_ENTRIES + 501, 'newest')])
assert(
  afterMore.length === MAX_TIMELINE_ENTRIES && afterMore[afterMore.length - 1].text === 'newest',
  'appending past a full window stays capped and keeps the newest row'
)

// a stale full snapshot can contain rows older than the retained window. those
// rows must be ignored: appending one after the tail would break the append-only
// ordering invariant and make the chat jump backwards.
const afterStale = appendTimelineEntries(capped, [entry(1, 'stale-old-row')])
assert(afterStale === capped, 'stale rows older than the retained tail must be ignored')
for (let i = 1; i < afterStale.length; i++) {
  assert(afterStale[i].seq > afterStale[i - 1].seq, 'stale append must not break seq ordering')
}

// a durable ws user_message can arrive at a higher seq with the same client
// local:... id as an earlier optimistic row; both appendTimelineEntries and
// timelineToActivity + mergeActivity must keep unique ids so VirtualList never
// throws duplicate list key.
const dupId = 'local:s309010:1795399156910:1'
const optimisticRow: ApiTimelineEntry = {
  seq: 10,
  id: dupId,
  ts_ms: 1000,
  role: 'user',
  kind: 'message',
  text: 'hello',
  status: 'sent',
}
const durableEcho: ApiTimelineEntry = {
  seq: 12,
  id: dupId,
  ts_ms: 1005,
  role: 'user',
  kind: 'message',
  text: 'hello',
}
const appendedDup = appendTimelineEntries([optimisticRow, entry(11, 'mid')], [durableEcho])
assert(
  appendedDup.filter((row) => row.id === dupId).length === 1 && appendedDup.at(-1)?.seq === 12,
  `appendTimelineEntries must retire earlier row with same id, got ${JSON.stringify(appendedDup.map((r) => [r.id, r.seq]))}`
)
const directDupActivity = timelineToActivity([optimisticRow, entry(11, 'mid'), durableEcho])
assert(
  directDupActivity.filter((item) => item.id === dupId).length === 1 && directDupActivity.at(-1)?.seq === 12,
  'timelineToActivity must deduplicate identical ids across different seqs'
)
const mergedDupActivity = __teamMachineDataModel.mergeActivity(directDupActivity, [])
assert(
  mergedDupActivity.filter((item) => item.id === dupId).length === 1,
  'mergeActivity fast path must never emit duplicate ids'
)

// WS raw tool_call rows already absorbed into a Zero activity_group must not duplicate.
const wsRunningFleet: ApiTimelineEntry = {
  seq: 500,
  id: 'evt-000500',
  ts_ms: 5000,
  role: 'tool',
  kind: 'tool_call',
  tool: 'exec',
  args_preview: 'tm task update t-mx6jh6b7-12g10 --note "954 ms"',
  status: 'running',
}
const wsDoneFleet: ApiTimelineEntry = {
  seq: 501,
  id: 'evt-000501',
  ts_ms: 5050,
  role: 'tool',
  kind: 'tool_call',
  tool: 'exec',
  args_preview: 'tm task update t-mx6jh6b7-12g10 --note "954 ms"',
  status: 'done',
}
const zeroFleetGroup: ApiTimelineEntry = {
  seq: 501,
  id: 'f44119:fleet:500',
  ts_ms: 5050,
  role: 'tool',
  kind: 'activity_group',
  tool: 'exec',
  status: 'done',
  activity_count: 1,
  activity_items: [
    {
      id: 'evt-000501',
      kind: 'tool',
      title: 'exec',
      body: 'tm task update t-mx6jh6b7-12g10 --note "954 ms"',
      status: 'done',
      seq: 501,
    },
  ],
}
const mergedFleetWindow = __teamMachineDataModel.mergeSelectedMessageTimelineWindow({
  current: [wsRunningFleet, wsDoneFleet],
  zeroEntries: [zeroFleetGroup],
  zeroComplete: false,
})
assert(
  mergedFleetWindow.length === 1 && mergedFleetWindow[0]?.id === 'f44119:fleet:500',
  `incomplete Zero merge must drop raw WS tool_calls covered by activity_group, got ${JSON.stringify(mergedFleetWindow.map((r) => [r.id, r.seq]))}`
)
const directOverlapActivity = timelineToActivity([wsRunningFleet, wsDoneFleet, zeroFleetGroup])
assert(
  directOverlapActivity.length === 1 && directOverlapActivity[0]?.id === 'f44119:fleet:500',
  `timelineToActivity must collapse raw WS tool_calls covered by activity_group, got ${JSON.stringify(directOverlapActivity.map((i) => i.id))}`
)
const fleetKeys = [[wsRunningFleet], [wsRunningFleet, wsDoneFleet], [zeroFleetGroup]].map((entries) => {
  const [row] = buildSessionChat(timelineToActivity(entries), false)
  if (row?.type !== 'fleet') throw new Error('expected a fleet row')
  return [row.id, row.chips[0]!.id].join('/')
})
assert(new Set(fleetKeys).size === 1, 'the same fleet call keeps its row and disclosure through completion and sync')

console.log('incrementalTimeline.test passed')
