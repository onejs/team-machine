import {
  AUTO_PIP_SEEN_STATE_VERSION,
  enqueueAutoPipShares,
  freshAutoPipAsks,
  nextAutoPipShares,
  parseAutoPipSeen,
  parsePresentedAskIds,
  rememberPresentedAsks,
  serializeAutoPipSeen,
} from './shareAutoPipModel'

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message)
}

const share = (id: string, sessionId: string, createdAtMs: number) => ({ id, sessionId, createdAtMs })

const partial = nextAutoPipShares(null, [], false, 500)
assert(partial.seen === null && partial.openIds.length === 0, 'partial empty result became an auto-open baseline')

const hydrated = nextAutoPipShares(
  partial.seen,
  [share('closed-share', 'session-a', 500)],
  true,
  550
)
assert(
  hydrated.openIds.length === 0 && hydrated.seen?.seenIds.has('closed-share'),
  'existing share resurrected after reload'
)

const next = nextAutoPipShares(
  hydrated.seen,
  [share('closed-share', 'session-a', 500), share('new-share', 'session-a', 600)],
  true,
  700
)
assert(next.openIds.join(',') === 'new-share', 'new live share did not auto-open exactly once')

const replay = nextAutoPipShares(next.seen, [share('new-share', 'session-a', 600)], true, 700)
assert(replay.openIds.length === 0, 'resynced share reopened after it had already been seen')

const delayedHistory = nextAutoPipShares(
  replay.seen,
  [
    share('old-window-row-1', 'session-old', 100),
    share('old-window-row-2', 'session-old', 200),
  ],
  true,
  700
)
assert(
  delayedHistory.openIds.length === 0,
  'older inbox rows replayed as new PiPs'
)

const repeatedTarget = nextAutoPipShares(
  delayedHistory.seen,
  [share('same-name-event-1', 'session-a', 601), share('same-name-event-2', 'session-a', 602)],
  true,
  700
)
assert(
  repeatedTarget.openIds.join(',') === 'same-name-event-1,same-name-event-2',
  'distinct events for one target did not each auto-open'
)

const newSession = nextAutoPipShares(
  repeatedTarget.seen,
  [share('new-session-share', 'session-new', 700)],
  true,
  700
)
assert(newSession.openIds.join(',') === 'new-session-share', 'first fresh share from a new session did not auto-open')

const laterGlobalTimestamp = nextAutoPipShares(
  newSession.seen,
  [share('later-other-machine', 'session-other-machine', 2_000)],
  true,
  2_000
)
const laggingNewSession = nextAutoPipShares(
  laterGlobalTimestamp.seen,
  [share('lagging-new-session', 'session-lagging', 800)],
  true,
  2_100
)
assert(
  laggingNewSession.openIds.join(',') === 'lagging-new-session',
  'a later timestamp from another session suppressed a fresh share'
)

const emptyBaseline = nextAutoPipShares(null, [], true, 1_000)
const historyAfterEmptyBaseline = nextAutoPipShares(
  emptyBaseline.seen,
  [share('late-old-share', 'session-late', 900)],
  true,
  1_100
)
assert(
  historyAfterEmptyBaseline.openIds.length === 0,
  'historical rows repopulating an initially empty inbox replayed as new PiPs'
)

const firstLaunch = nextAutoPipShares(
  null,
  [share('old-a', 'session-a', 100), share('old-b', 'session-b', 200)],
  true,
  300
)
assert(firstLaunch.openIds.length === 0 && firstLaunch.seen, 'first complete read is a baseline')

const persisted = JSON.parse(JSON.stringify(serializeAutoPipSeen(firstLaunch.seen, [])))
assert(persisted.version === AUTO_PIP_SEEN_STATE_VERSION, 'persisted watermark carries STATE_VERSION')
const restored = parseAutoPipSeen(persisted)
assert(restored && restored.seenIds.size === 0, 'relaunch hydrates watermarks without in-memory seen ids')
assert(restored.baselineAtMs === 300, 'relaunch must keep the original baseline, not Date.now()')

const after401 = nextAutoPipShares(
  restored,
  [
    share('old-a', 'session-a', 100),
    share('old-b', 'session-b', 200),
    share('while-down', 'session-a', 400),
  ],
  true,
  9_999
)
assert(
  after401.openIds.join(',') === 'while-down',
  'share created while the device was down still auto-opens after a 401 relaunch'
)

const historyOnlyRelaunch = nextAutoPipShares(
  restored,
  [
    share('old-a', 'session-a', 100),
    share('old-b', 'session-b', 200),
    share('older-window', 'session-old', 50),
  ],
  true,
  9_999
)
assert(historyOnlyRelaunch.openIds.length === 0, '401 relaunch must not reopen inbox history')

assert(
  parseAutoPipSeen({ ...persisted, version: AUTO_PIP_SEEN_STATE_VERSION + 1 }) === null,
  'STATE_VERSION mismatch is not a first-run empty watermark'
)
assert(
  parseAutoPipSeen({ version: AUTO_PIP_SEEN_STATE_VERSION, baselineAtMs: 1, newestCreatedAtMsBySession: 'nope' }) ===
    null,
  'invalid payload is not a first-run empty watermark'
)

const nullSeenRelaunch = nextAutoPipShares(
  null,
  [
    share('old-a', 'session-a', 100),
    share('old-b', 'session-b', 200),
    share('while-down', 'session-a', 400),
  ],
  true,
  9_999
)
assert(
  nullSeenRelaunch.openIds.length === 0,
  'the unrehydrated 401 path still marks the whole inbox seen (the drop we persist to prevent)'
)


const burstShares = [
  share('burst-1', 'session-a', 1000),
  share('burst-2', 'session-a', 1001),
  share('burst-3', 'session-b', 1002),
]
let queue: ReturnType<typeof share>[] = []
// composer engaged: shares accumulate
queue = enqueueAutoPipShares(queue, burstShares)
assert(queue.length === 3, `a burst of three queued ${queue.length}, not three`)
// the effect re-runs on every composer tick while the draft is open
for (let tick = 0; tick < 5; tick += 1) {
  queue = enqueueAutoPipShares(queue, burstShares)
}
assert(queue.length === 3, `re-running the effect duplicated the queue (${queue.length})`)

// a share that lands while the queue is held goes behind it, never displacing it
queue = enqueueAutoPipShares(queue, [share('burst-4', 'session-b', 1003)])
assert(
  queue.map((item) => item.id).join(',') === 'burst-1,burst-2,burst-3,burst-4',
  `the queue lost arrival order: ${queue.map((item) => item.id).join(',')}`
)

// a reconnect delivers the whole recent burst to one deck update, once.
const FLOOD_NOW = 1_790_286_000_000
const FLOOD_HOUR = 3_600_000
const staleSeen = nextAutoPipShares(null, [], true, FLOOD_NOW - 10 * 24 * FLOOD_HOUR).seen
const ancientResult = nextAutoPipShares(staleSeen, [
  share('ancient', 'session-ancient', FLOOD_NOW - 25 * FLOOD_HOUR),
], true, FLOOD_NOW)
assert(ancientResult.openIds.length === 0, 'day-old rows auto-opened from a stale watermark')
const recent = Array.from({ length: 60 }, (_, i) =>
  share(`fresh-${i}`, `session-${i % 3}`, FLOOD_NOW - (60 - i) * 60_000)
)
const delivered = nextAutoPipShares(ancientResult.seen, recent, true, FLOOD_NOW)
assert(delivered.openIds.length === 60, `60 recent shares delivered ${delivered.openIds.length}`)
assert(delivered.openIds.join(',') === recent.map(item => item.id).join(','), 'delivery lost arrival order')
const pending = enqueueAutoPipShares([], recent.filter(item => delivered.openIds.includes(item.id)))
assert(pending.length === 60, 'the presentation queue lost a recent share')
assert(nextAutoPipShares(delivered.seen, recent, true, FLOOD_NOW).openIds.length === 0, 'resync repeats presented shares')
const restoredBurst = parseAutoPipSeen(serializeAutoPipSeen(delivered.seen!, []))
assert(nextAutoPipShares(restoredBurst, recent, true, FLOOD_NOW).openIds.length === 0, 'relaunch repeats presented shares')
console.log('SHARE_AUTO_PIP_MODEL_PASS')

// a question that syncs after a newer flag from its agent still opens, once.
{
  const now = 10_000_000
  const asks = [{ id: 'q-late', createdAtMs: now - 60_000 }, { id: 'q-day-old', createdAtMs: now - 25 * 3600_000 }]
  assert(freshAutoPipAsks(asks, new Set(), now).join() === 'q-late', 'a late-synced ask did not open')
  const presented = rememberPresentedAsks([], ['q-late'])
  assert(freshAutoPipAsks(asks, new Set(presented), now).length === 0, 'a presented ask opened again')
  const seen = parseAutoPipSeen({ version: AUTO_PIP_SEEN_STATE_VERSION, baselineAtMs: 1, newestCreatedAtMsBySession: [] })!
  const onDisk = JSON.parse(JSON.stringify(serializeAutoPipSeen(seen, presented)))
  assert(parseAutoPipSeen(onDisk) !== null, 'presented asks broke the seen file')
  assert(parsePresentedAskIds(onDisk).join() === 'q-late', 'presented asks did not survive a relaunch')
}
