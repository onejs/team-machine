import { readBattery, recordToDeviceLog } from './deviceLog'
import { installRollingProfiler } from './rollingProfiler'

// measures the phone's slow taps and slow growth: how long a chat takes from tap to
// rows, and how long the JS thread stalls. samples
// and chat opens go to the durable device log and the diagnostics dump.

const LAG_TICK_MS = 250
const SAMPLE_MS = 60_000
const MAX_SAMPLES = 360
const MAX_OPENS = 80
const DUMP_ITEMS = 40
const OPEN_TIMEOUT_MS = 8_000

type Milestone =
  | 'frame'
  | 'mounted'
  | 'selected'
  | 'complete'
  | 'rows'
  | 'firstFrame'
  | 'storeStart'
  | 'storeEnd'
  | 'storeCommit'
  | 'rowsDeferred'
  | 'rowsRendered'

type OpenMeasure = {
  sessionId: string
  index: number
  startedAt: number
  marks: Partial<Record<Milestone, number>>
  tapSumUs: number
  press: typeof pressKind
  mountedSumUs?: number
  lagMaxMs: number
  timer: ReturnType<typeof setTimeout>
}

const startedAt = performance.now()
let continuousLag = false
const samples: Record<string, number>[] = []
const opens: Record<string, unknown>[] = []
const terminals: Record<string, unknown>[] = []
let openCount = 0
let active: OpenMeasure | undefined
// a chat whose rows are not local yet waits on a sync pull. the pushes and pulls
// around an open tell a slow network from a query queued behind other sync work.
type SyncRequest = { kind: 'push' | 'pull'; start: number; headers?: number; read?: number; bytes?: number }
const syncRequests: SyncRequest[] = []
let installed = false
let lagTimer: ReturnType<typeof setInterval> | undefined
let lastLagTickAt = 0
let window = { lagMaxMs: 0, over100: 0, over500: 0 }
// an unfolded Duo shows the chat beside the list on the same route the folded one shows the list alone
let chatBesideList = false

export function setChatBesideList(next: boolean) {
  chatBesideList = next
}

// the same small sum every time, so a longer one means the phone is running its processor slower
function fixedSumUs() {
  const start = performance.now()
  let sum = 1
  for (let step = 0; step < 10_000; step++) sum = (sum * 31 + step) | 0
  const elapsed = Math.round((performance.now() - start) * 1000)
  return sum === 0 ? -elapsed : elapsed
}

// minutes after launch a phone runs its processor at half speed between touches. every other
// press works while the finger is still down, and each open logs which kind it was, to show
// whether that raises the speed before the tap lands.
let presses = 0
let pressKind: 'plain' | 'warmed' | undefined
let warmUntil = 0

export function markListPress() {
  if (!continuousLag) return
  pressKind = (presses += 1) % 2 ? 'plain' : 'warmed'
  if (pressKind === 'plain') return
  warmUntil = performance.now() + 140
  const work = () => {
    const sliceEnd = performance.now() + 4
    if (sliceEnd > warmUntil) return
    while (performance.now() < sliceEnd) fixedSumUs()
    setTimeout(work, 0)
  }
  work()
}

// a release or a scroll ends the press's work at its next slice
export function endListPress() {
  warmUntil = 0
}

function emit(name: string, details: Record<string, unknown>) {
  recordToDeviceLog({ tsMs: Date.now(), name, details })
}

function finishOpen(measure: OpenMeasure) {
  if (active !== measure) return
  active = undefined
  clearTimeout(measure.timer)
  if (!continuousLag) stopLagSampling()
  const offset = (at: number | undefined) => (at === undefined ? null : Math.round(at - measure.startedAt))
  const since = (milestone: Milestone) => offset(measure.marks[milestone])
  const rowsAt = measure.marks.rows ?? performance.now()
  const record = {
    sessionId: measure.sessionId,
    n: measure.index,
    upS: Math.round((measure.startedAt - startedAt) / 1000),
    frameMs: since('frame'),
    mountedMs: since('mounted'),
    firstFrameMs: since('firstFrame'),
    storeStartMs: since('storeStart'),
    storeEndMs: since('storeEnd'),
    storeCommitMs: since('storeCommit'),
    rowsRenderedMs: since('rowsRendered'),
    selectedMs: since('selected'),
    completeMs: since('complete'),
    rowsMs: since('rows'),
    // [kind, start, response headers, body read and decoded, body bytes on the wire] of each
    // sync request in flight between the tap and the rows
    sync: syncRequests
      .filter((request) => request.start <= rowsAt && (request.read ?? request.headers ?? rowsAt) >= measure.startedAt)
      .map((request) => [request.kind, offset(request.start), offset(request.headers), offset(request.read), request.bytes ?? null]),
    lagMaxMs: Math.round(measure.lagMaxMs),
    press: measure.press,
    tapSumUs: measure.tapSumUs,
    mountedSumUs: measure.mountedSumUs,
    fixedSumUs: fixedSumUs(),
  }
  opens.push(record)
  if (opens.length > MAX_OPENS) opens.splice(0, opens.length - MAX_OPENS)
  emit('perf.chat_open', record)
}

// call at the tap, before navigating. a second tap while one is measured ends the
// first as it stands.
export function markChatTap(sessionId: string) {
  if (active?.sessionId === sessionId && active.marks.rows === undefined) return
  if (active) finishOpen(active)
  const measure: OpenMeasure = {
    sessionId,
    index: (openCount += 1),
    tapSumUs: fixedSumUs(),
    press: pressKind,
    startedAt: performance.now(),
    marks: {},
    lagMaxMs: 0,
    timer: setTimeout(() => finishOpen(measure), OPEN_TIMEOUT_MS),
  }
  active = measure
  pressKind = undefined
  if (installed) startLagSampling()
  // two frames of JS time: how long until the thread is free to render
  requestAnimationFrame(() => requestAnimationFrame(() => {
    if (active === measure) markChatMilestone(sessionId, 'frame')
  }))
}

export function markChatMilestone(sessionId: string, milestone: Milestone, at = performance.now()) {
  const measure = active
  if (!measure || measure.sessionId !== sessionId || measure.marks[milestone] !== undefined) return
  if (milestone === 'rows') measureOpenLag(at)
  measure.marks[milestone] = at
  if (milestone === 'mounted') measure.mountedSumUs = fixedSumUs()
  if (measure.marks.rows === undefined) return
  if (measure.marks.rowsDeferred !== undefined && measure.marks.rowsRendered === undefined) return
  if (measure.marks.firstFrame !== undefined && measure.marks.frame !== undefined) {
    finishOpen(measure)
  } else if (milestone === 'rows') {
    // cached rows can commit before the route's first frame callback.
    requestAnimationFrame(() => requestAnimationFrame(() => finishOpen(measure)))
  }
}

// call as a sync push or pull leaves; call the returned function when its response arrives
export function markSyncRequest(kind: SyncRequest['kind']) {
  const request: SyncRequest = { kind, start: performance.now() }
  syncRequests.push(request)
  if (syncRequests.length > 8) syncRequests.shift()
  return (response: Response) => {
    request.headers = performance.now()
    request.bytes = Number(response.headers.get('content-length')) || undefined
  }
}

// call once a pull's answer is read and decoded; pulls run one at a time
export function markPullRead() {
  const request = syncRequests.findLast((entry) => entry.kind === 'pull')
  if (request?.headers !== undefined) request.read ??= performance.now()
}

let terminalFlip: { sessionId: string; at: number } | undefined

// call when the user flips a chat to its terminal, so a connect can report tap to ready
export function markTerminalFlip(sessionId: string) {
  terminalFlip = { sessionId, at: performance.now() }
}

// one terminal connect: how long each stage took, so a slow one shows where
export function recordTerminalConnect(record: Record<string, unknown>) {
  const sinceFlipMs = terminalFlip && terminalFlip.sessionId === record.sessionId ? Math.round(performance.now() - terminalFlip.at) : null
  const entry = { ...record, sinceFlipMs, upS: Math.round((performance.now() - startedAt) / 1000) }
  terminals.push(entry)
  if (terminals.length > MAX_OPENS) terminals.splice(0, terminals.length - MAX_OPENS)
  emit('perf.terminal_connect', entry)
}

function takeSample() {
  const sample = {
    upS: Math.round((performance.now() - startedAt) / 1000),
    lagMaxMs: Math.round(window.lagMaxMs),
    lagOver100: window.over100,
    lagOver500: window.over500,
    opens: openCount,
    fixedSumUs: fixedSumUs(),
  }
  window = { lagMaxMs: 0, over100: 0, over500: 0 }
  samples.push(sample)
  if (samples.length > MAX_SAMPLES) samples.splice(0, samples.length - MAX_SAMPLES)
  void readBattery().then((battery) => emit('perf.sample', { ...sample, ...battery }))
}

function measureOpenLag(now: number) {
  if (lagTimer === undefined || !active || active.marks.rows !== undefined) return
  const lateDuringOpen = now - Math.max(active.startedAt, lastLagTickAt + LAG_TICK_MS)
  active.lagMaxMs = Math.max(active.lagMaxMs, lateDuringOpen)
}

function startLagSampling() {
  if (lagTimer !== undefined) return
  lastLagTickAt = performance.now()
  lagTimer = setInterval(() => {
    const now = performance.now()
    const lag = now - lastLagTickAt - LAG_TICK_MS
    measureOpenLag(now)
    lastLagTickAt = now
    if (lag > window.lagMaxMs) window.lagMaxMs = lag
    if (lag > 100) window.over100 += 1
    if (lag > 500) window.over500 += 1
  }, LAG_TICK_MS)
}

function stopLagSampling() {
  clearInterval(lagTimer)
  lagTimer = undefined
}

export function installPerfProbe() {
  if (installed) return
  installed = true
  if (active) startLagSampling()
  setInterval(takeSample, SAMPLE_MS)
  takeSample()
  installRollingProfiler((name, details) => emit(name, { ...details, chatBesideList }), (enabled, foreground) => {
    continuousLag = enabled && foreground
    if (!foreground && active) finishOpen(active)
    if (continuousLag) startLagSampling()
    else if (!active) stopLagSampling()
  })
}

// the dump keeps a spread of the whole run, newest last, so memory growth over hours shows
export function getPerfSnapshot() {
  const stride = Math.max(1, Math.ceil(samples.length / DUMP_ITEMS))
  const spread = samples.filter((_, index) => (samples.length - 1 - index) % stride === 0)
  return { samples: spread, opens: opens.slice(-DUMP_ITEMS), terminals: terminals.slice(-DUMP_ITEMS) }
}
