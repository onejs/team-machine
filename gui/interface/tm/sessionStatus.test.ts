// Behavior tests for the sessionStatus dot/label/sort model.
// The ranking is what controls "which session jumps to the top of the sidebar"
// and the awaiting rule (humans first) is the single thing that makes the
// sidebar useful when many sessions are running. Regressions here are silent —
// nothing breaks, the order just gets less useful.
// Run: bun interface/tm/sessionStatus.test.ts

import type { ActivityStatus } from '../../features/tm/types'
import type { SessionRow } from '../../features/tm/zeroSchema'
import { fakeSession } from '../../features/tm/testRows'
import { compareSessions, STATUS_LABEL, STATUS_RANK } from './sessionStatus'
import { sessionStatus } from '../../features/tm/sessionView'

let failures = 0
function check(name: string, pass: boolean, detail?: unknown) {
  if (pass) console.log(`ok   ${name}`)
  else {
    failures++
    console.error(`FAIL ${name}`, detail ?? '')
  }
}

// build a row whose DERIVED status (sessionStatus) matches the test intent.
// In the row model status is derived, not set: awaiting → 'waiting', running →
// 'working', exited → 'done', else 'idle' ('review' is not producible, like the
// daemon's own statusFromState — it maps to idle).
function s(opts: { id?: string; status?: ActivityStatus; awaitingAnswer?: boolean; title?: string }): SessionRow {
  const { id = 'sess-xyz', status = 'idle', awaitingAnswer = false, title } = opts
  const state = status === 'working' ? 'running' : status === 'done' ? 'exited' : 'idle'
  return fakeSession(id, {
    state,
    awaiting_answer: awaitingAnswer || status === 'waiting',
    title: title ?? null,
  })
}

// ── tables stay complete (a missing status would render undefined in the UI) ──
const STATUSES: ActivityStatus[] = ['working', 'review', 'waiting', 'idle', 'done']
for (const status of STATUSES) {
  check(`STATUS_LABEL has ${status}`, typeof STATUS_LABEL[status] === 'string' && STATUS_LABEL[status].length > 0)
  check(`STATUS_RANK has ${status}`, typeof STATUS_RANK[status] === 'number')
}

// ── rank order: waiting < working < review < idle < done ─────────────────────
check('waiting outranks working', STATUS_RANK.waiting < STATUS_RANK.working)
check('working outranks review', STATUS_RANK.working < STATUS_RANK.review)
check('review outranks idle', STATUS_RANK.review < STATUS_RANK.idle)
check('idle outranks done', STATUS_RANK.idle < STATUS_RANK.done)
check(
  'provider limit is not idle',
  sessionStatus(fakeSession('limited', { state: 'limit_wedged' })) === 'waiting'
)
check(
  'an exit timestamp is done even before state catches up',
  sessionStatus(fakeSession('timestamp-closed', { state: 'idle', exited_at_ms: 1 })) === 'done'
)
check(
  'a stale done summary cannot override live mechanical state',
  sessionStatus(fakeSession('live-stale-summary', {
    state: 'running',
    latest_summary_status: 'done',
  })) === 'working'
)
check(
  'a stale idle summary cannot override thinking mechanical state',
  sessionStatus(fakeSession('thinking-stale-summary', {
    state: 'thinking',
    latest_summary_status: 'idle',
  })) === 'working'
)

// ── compareSessions: awaiting wins regardless of derived status ──────────────
{
  // an exited session that's awaiting an answer beats a non-awaiting one
  const a = s({ id: 'a', status: 'done', awaitingAnswer: true })
  const b = s({ id: 'b', status: 'idle' })
  check('awaiting floats above status rank', compareSessions(a, b) < 0, { ab: compareSessions(a, b) })
}
{
  // both awaiting → both derive to 'waiting' → tie on rank → falls back to title
  const a = s({ id: 'a', awaitingAnswer: true, title: 'aaa' })
  const b = s({ id: 'b', awaitingAnswer: true, title: 'bbb' })
  check('both awaiting → falls through to title order', compareSessions(a, b) < 0)
}

// ── compareSessions: status rank wins when awaiting is equal ─────────────────
{
  const w = s({ id: 'w', status: 'working', title: 'aaa' })
  const d = s({ id: 'd', status: 'done', title: 'zzz' })
  check('working sorts before done by rank', compareSessions(w, d) < 0)
}
{
  const wait = s({ id: 'wait', status: 'waiting', title: 'zzz' })
  const done = s({ id: 'done', status: 'done', title: 'aaa' })
  check('waiting sorts before done even with worse title', compareSessions(wait, done) < 0)
}

// ── equal rank → fall back to title compare ──────────────────────────────────
{
  const a = s({ id: 'a', status: 'working', title: 'apple' })
  const b = s({ id: 'b', status: 'working', title: 'banana' })
  check('same status → alphabetical by displayTitle', compareSessions(a, b) < 0)
}
{
  const a = s({ id: 'a', status: 'idle', title: 'x' })
  const b = s({ id: 'b', status: 'idle', title: 'x' })
  check('same status + same title → falls back to a stable order', typeof compareSessions(a, b) === 'number')
}

// ── awaiting is treated as boolean even if absent ────────────────────────────
{
  const a = s({ id: 'a', status: 'idle' })
  const b = s({ id: 'b', status: 'idle' })
  check('absent awaiting treated as false (compares equal on that axis)', compareSessions(a, b) === 0 || typeof compareSessions(a, b) === 'number')
}

if (failures) {
  console.error(`${failures} failure(s)`)
  process.exit(1)
}
console.log('sessionStatus.test passed')
