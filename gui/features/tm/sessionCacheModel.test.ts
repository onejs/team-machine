// Behavior tests for the on-device session-cache snapshot logic.
// Run: bun features/tm/sessionCacheModel.test.ts

import {
  applySessionSnapshot,
  buildSessionSnapshot,
  isSessionCacheSnapshot,
  MAX_CACHED_ACTIVITY,
  MAX_CACHED_MESSAGES,
  MAX_CACHED_SESSIONS,
  SESSION_CACHE_VERSION,
  snapshotWriteDelay,
} from './sessionCacheModel'
import type { TeamMachineViewModel } from './types'
import type { SessionRow } from './zeroSchema'

function emptyModel(): TeamMachineViewModel {
  return {
    timelineBySession: {},
    timelineNextSeqBySession: {},
    conversationReplayCursorBySession: {},
    messagesBySession: {},
    sessionContextLoadedBySession: {},
    zeroConversationLoadedBySession: {},
    activityBySession: {},
    streamingBySession: {},
    turnEndBySession: {},
    changedFilesBySession: {},
    changedFilesByTree: {},
    changedFilesLoadedByTree: {},
    sessionGitActivityBySession: {},
  }
}

function sessionRow(id: string, lastStateChangeMs: number): SessionRow {
  return {
    id,
    machine_id: 'machine-self',
    project_id: 'proj',
    worktree_id: 'tree',
    pid: 100,
    command: ['claude'],
    launch_account: null,
    cwd: '/repo',
    scope: 'repo',
    harness: 'claude',
    kind: 'worker',
    headless: false,
    agent: 'global:operator',
    permissions: 'global:session',
    runner: 'claude',
    execution_target: null,
    runner_mode: 'control',
    runner_options: {},
    runner_schema: null,
    agent_commands: null,
    launch_receipt: null,
    config_revision: 'test-revision',
    parent_id: null,
    successor_id: null,
    workflow: null,
    state: 'running',
    live: true,
    awaiting_answer: false,
    awaiting_answer_has_options: false,
    pending_question: null,
    summarize_available: false,
    summarizer_status: null,
    paused: null,
    held_mail: null,
    chat_controls: null,
    title: null,
    slug: null,
    model: null,
    effort: null,
    activity_status: null,
    last_action: null,
    lifecycle_cause: null,
    lifecycle_events: null,
    last_action_ts_ms: null,
    last_agent_message_ts_ms: null,
    started_at_ms: lastStateChangeMs,
    exited_at_ms: null,
    last_state_change_ms: lastStateChangeMs,
    latest_summary_headline: null,
    latest_summary_slug: null,
    latest_summary_body: null,
    latest_summary_suggested_replies: null,
    latest_summary_seq: null,
    latest_summary_ts_ms: null,
    latest_summary_delta_title: null,
    latest_summary_status: null,
    latest_summary_status_confidence: null,
    latest_summary_waiting_on: null,
    skills: null,
    roster_hidden: null,
  }
}

function activity(n: number): TeamMachineViewModel['activityBySession'][string] {
  return Array.from({ length: n }, (_, i) => ({ id: `a${i}`, seq: i }) as never)
}

function assert(cond: boolean, msg: string) {
  if (!cond) throw new Error(msg)
}

// ── build: bounds the session count to the most-recently active ──────────────
{
  const model = emptyModel()
  const rows: SessionRow[] = []
  for (let i = 0; i < MAX_CACHED_SESSIONS + 10; i += 1) {
    const id = `s${i}`
    rows.push(sessionRow(id, i)) // higher i = more recent
    model.activityBySession[id] = activity(3)
  }
  const snap = buildSessionSnapshot(model, rows, 1000)
  assert(
    Object.keys(snap.activityBySession).length === MAX_CACHED_SESSIONS,
    `expected ${MAX_CACHED_SESSIONS} session detail maps, got ${Object.keys(snap.activityBySession).length}`
  )
  const visited = buildSessionSnapshot(model, rows, 1000, ['s0'])
  assert(!!visited.activityBySession.s0, 'an explicitly visited conversation stays in the snapshot')
  const only = buildSessionSnapshot({ ...model, activityBySession: { s0: activity(1) } }, rows, 1000)
  assert(Object.keys(only.activityBySession).join() === 's0', 'unopened sessions cannot evict a cached conversation')
  // the newest session must survive, the oldest must be evicted.
  const newest = `s${MAX_CACHED_SESSIONS + 9}`
  assert(!!snap.activityBySession[newest], 'newest session detail should be kept')
  assert(!snap.activityBySession.s0, 'oldest session detail should be evicted')
  assert(snap.savedAtMs === 1000, 'savedAtMs should be passed through')
}

// ── build: caps activity + messages to a tail, persists render maps only ─────
{
  const model = emptyModel()
  const rows = [sessionRow('s1', 5)]
  model.activityBySession.s1 = activity(MAX_CACHED_ACTIVITY + 50)
  model.messagesBySession.s1 = Array.from(
    { length: MAX_CACHED_MESSAGES + 20 },
    (_, i) => ({ id: `m${i}` }) as never
  )
  // timeline is intentionally NOT part of the snapshot — the live load rebuilds it.
  model.timelineBySession.s1 = activity(99) as never
  model.timelineNextSeqBySession.s1 = 99

  const snap = buildSessionSnapshot(model, rows, 1)
  assert(
    snap.activityBySession.s1.length === MAX_CACHED_ACTIVITY,
    `activity should cap at ${MAX_CACHED_ACTIVITY}, got ${snap.activityBySession.s1.length}`
  )
  // kept the TAIL (most recent), not the head.
  assert(
    (snap.activityBySession.s1[snap.activityBySession.s1.length - 1] as { seq: number }).seq ===
      MAX_CACHED_ACTIVITY + 49,
    'activity cap should keep the most-recent tail'
  )
  assert(
    snap.messagesBySession.s1.length === MAX_CACHED_MESSAGES,
    `messages should cap at ${MAX_CACHED_MESSAGES}`
  )
  assert(!('timelineBySession' in snap), 'snapshot must not carry the timeline')
  assert(!('sessionContextLoadedBySession' in snap), 'snapshot must not carry the loaded flags')
  assert(!('sessions' in snap), 'snapshot must not carry overview sessions')
}

// ── apply: seeds an empty model's render inputs ──────────────────────────────
{
  const model = emptyModel()
  const rows = [sessionRow('live', 9)]
  model.activityBySession.live = activity(2)
  const snap = buildSessionSnapshot(model, rows, 1)

  const seeded = applySessionSnapshot(emptyModel(), snap)
  assert(seeded.activityBySession.live.length === 2, 'seed should populate activity')
  // crucially, the seed does NOT mark context loaded, so the live load still fires.
  assert(
    seeded.sessionContextLoadedBySession.live === undefined,
    'seed must NOT mark sessionContextLoaded — the live refresh must still run'
  )
}

// ── apply: live data wins, missing cached detail still fills ─────────────────
{
  const snap = {
    version: SESSION_CACHE_VERSION,
    savedAtMs: 1,
    activityBySession: { s1: activity(5) },
    messagesBySession: { s2: [{ id: 'm0' }] as never },
  }
  const live = emptyModel()
  live.activityBySession.s1 = activity(1)
  const merged = applySessionSnapshot(live, snap)
  assert(merged.activityBySession.s1.length === 1, 'live activity must win over the cached activity')
  assert(merged.messagesBySession.s2.length === 1, 'missing cached detail should still seed')
}

// ── apply: accepted sends keep waiting; interrupted sends return failed ──────
{
  const snap = {
    version: SESSION_CACHE_VERSION,
    savedAtMs: 1,
    activityBySession: {
      s1: [
        { id: 'local:s1:1:1', kind: 'user', title: 'user', body: 'hi', status: 'queued', tsMs: 1 },
        { id: 'local:s1:2:2', kind: 'user', title: 'user', body: 'yo', status: 'sending', tsMs: 2 },
        { id: 'local:s1:3:3', kind: 'user', title: 'user', body: 'ok', status: 'answered', tsMs: 3 },
        { id: 'durable', kind: 'user', title: 'user', body: 'server row', status: 'queued', tsMs: 4, seq: 4 },
      ] as never,
    },
    messagesBySession: {},
  }
  const rows = applySessionSnapshot(emptyModel(), snap).activityBySession.s1
  assert(rows[0].status === 'queued', 'a server-accepted cached send must keep waiting for durable history')
  assert(rows[1].status === 'failed', 'a cached sending send must return as failed')
  assert(rows[2].status === 'answered', 'a settled user row must remain unchanged')
  assert(rows[3].status === 'queued', 'a durable row must keep its server status')
}

// ── apply: rejects a stale/foreign snapshot version ──────────────────────────
{
  const stale = { version: SESSION_CACHE_VERSION + 1 } as never
  const model = emptyModel()
  assert(applySessionSnapshot(model, stale) === model, 'version mismatch must return the model untouched')
  assert(applySessionSnapshot(model, null) === model, 'null snapshot must return the model untouched')
}

// ── guard: validates parsed-from-disk shape ──────────────────────────────────
{
  assert(isSessionCacheSnapshot(null) === false, 'null is not a snapshot')
  assert(isSessionCacheSnapshot({ version: 999 }) === false, 'wrong version is not a snapshot')
  assert(
    isSessionCacheSnapshot({
      version: SESSION_CACHE_VERSION,
      activityBySession: {},
      messagesBySession: {},
    }) === true,
    'a well-formed snapshot should validate'
  )
}

// ── throttle decision: leading edge vs trailing remainder ────────────────────
{
  const T = 4000
  assert(snapshotWriteDelay(0, 10_000, T) === 0, 'a full window elapsed → write now (leading)')
  assert(snapshotWriteDelay(10_000, 14_000, T) === 0, 'exactly one window elapsed → write now')
  assert(snapshotWriteDelay(10_000, 11_000, T) === 3000, 'mid-window → wait the remainder (trailing)')
  assert(snapshotWriteDelay(10_000, 10_000, T) === T, 'no time passed → wait a full window')
}

// ── StrictMode lifecycle: the persist effect must still write after a dev ─────
// double-invoke (mount → cleanup → mount). This reproduces the original wedge
// bug: with a stored timer HANDLE whose cleanup forgot to null it, the remount's
// reschedule was skipped and the write never fired. The timestamp-keyed throttle
// below survives the cycle. (Fails on the old handle-ref code, passes on this.)
{
  const THROTTLE = 4000
  let now = 10_000
  let lastWriteMs = 0
  let writes = 0
  let pending: { id: number; fireAt: number; fn: () => void } | null = null
  let nextId = 1
  const fakeSetTimeout = (fn: () => void, delay: number) => {
    const id = nextId++
    pending = { id, fireAt: now + delay, fn }
    return id
  }
  const fakeClear = (id: number) => {
    if (pending && pending.id === id) pending = null
  }
  const advance = (ms: number) => {
    now += ms
    if (pending && now >= pending.fireAt) {
      const p = pending
      pending = null
      p.fn()
    }
  }

  // mirrors the store.tsx persist effect body, parameterized on fake timers.
  const runEffect = () => {
    if (Object.keys({ s1: 1 }).length === 0) return () => {}
    const delay = snapshotWriteDelay(lastWriteMs, now, THROTTLE)
    if (delay === 0) {
      lastWriteMs = now
      writes += 1
      return () => {}
    }
    const timer = fakeSetTimeout(() => {
      lastWriteMs = now
      writes += 1
    }, delay)
    return () => fakeClear(timer)
  }

  // first mount with data → leading-edge write fires immediately.
  let cleanup = runEffect()
  assert(writes === 1, 'first mount should write immediately (leading edge)')

  // a change inside the window schedules a trailing write, then StrictMode does
  // mount → cleanup → mount on it. The reschedule MUST survive the cleanup.
  advance(1000)
  cleanup()
  cleanup = runEffect() // schedules trailing timer
  cleanup() // StrictMode cleanup clears it
  cleanup = runEffect() // StrictMode remount — must reschedule, not wedge
  advance(THROTTLE)
  assert(writes === 2, `trailing write must fire after StrictMode remount, got writes=${writes}`)
}

console.log('sessionCacheModel.test passed')
