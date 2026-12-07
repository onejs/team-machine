import { laneSlots, slotRule } from '~/features/tasks/taskSlots'
import type { SessionRow, TaskRow } from '~/features/tm/zeroSchema'

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`TASK_SLOTS_FAIL ${message}`)
    process.exit(1)
  }
}

function task(partial: Partial<TaskRow> & { id: string }): TaskRow {
  return {
    id: partial.id,
    machine_id: null,
    project: null,
    title: partial.title ?? partial.id,
    status: partial.status ?? 'open',
    body: '',
    active_form: null,
    assignees: partial.assignees ?? [],
    labels: partial.labels ?? [],
    priority: partial.priority ?? null,
    parent_id: partial.parent_id ?? null,
    blocked_by: partial.blocked_by ?? [],
    placement: partial.placement ?? null,
    backend: 'file',
    claimed_by: partial.claimed_by ?? null,
    claimed_at: null,
    sessions: partial.sessions ?? [],
    commits: [],
    recovery_ref: null,
    evidence: null,
    links: [],
    extra: partial.extra ?? {},
    created_at: partial.created_at ?? 0,
    updated_at: 0,
  } as TaskRow
}

function session(partial: Partial<SessionRow> & { id: string }): SessionRow {
  return { state: 'running', live: true, slug: null, ...partial } as SessionRow
}

const rule = { lead: 'lead-a', limit: 2, group: 'lg', effort: 'standard', placement: 'fleet' }
const lane = task({ id: 'lane', extra: { slots: rule } })
assert(slotRule(lane)?.limit === 2, 'rule parses from extra')
assert(slotRule(task({ id: 'plain' })) === undefined, 'no rule without extra')

const seriesA = task({ id: 'series-a', parent_id: 'lane', assignees: ['worker-a'], created_at: 1 })
const pieceA = task({ id: 'piece-a', parent_id: 'series-a' })
const seriesB = task({
  id: 'series-b',
  parent_id: 'lane',
  assignees: ['worker-b'],
  blocked_by: ['gate'],
  created_at: 2,
})
const pieceB = task({ id: 'piece-b', parent_id: 'series-b' })
const gate = task({ id: 'gate', title: 'Gate task' })
const lead = session({ id: 's-lead', slug: 'lead-a' })

const open = laneSlots(lane, [lane, seriesA, pieceA, seriesB, pieceB, gate], [lead])
assert(open?.occupied === 0, 'nothing occupied yet')
assert(open?.seats.length === 2, 'two empty seats show')
assert(open?.seats[0].series?.task.id === 'series-a', 'ready series takes the first seat')
assert(open?.seats[0].subtitle.includes('@worker-a'), 'seat names its worker')
assert(open?.seats[1].state === 'blocked', 'blocked series fills the second seat as blocked')
assert(open?.seats[1].subtitle.includes('Gate task'), 'seat names what it waits on')

const running = laneSlots(
  lane,
  [lane, { ...seriesA, claimed_by: 's-worker' }, pieceA, seriesB, pieceB, gate],
  [lead, session({ id: 's-worker', slug: 'worker-a' })]
)
assert(running?.occupied === 1, 'a claim occupies one seat')
assert(running?.seats.length === 1 && running.seats[0].number === 2, 'seat numbering counts filled seats')

const pausedLane = task({ id: 'lane', extra: { slots: { ...rule, limit: 0 } } })
const paused = laneSlots(pausedLane, [pausedLane, seriesA, pieceA], [lead])
assert(paused?.paused && paused.seats.length === 0, 'paused lane shows no seats')

const offline = laneSlots(lane, [lane, seriesA, pieceA], [])
assert(offline?.seats[0].subtitle.includes('Lead offline'), 'offline lead shows on the seat')

const unassignedSeries = task({
  id: 't-mwgrir7o-1sn30',
  title: 'Runtime crash fix',
  parent_id: 'lane',
  assignees: [],
  created_at: 3,
})
const unassignedPiece = task({ id: 'piece-u', parent_id: 't-mwgrir7o-1sn30' })
const unassigned = laneSlots(lane, [lane, unassignedSeries, unassignedPiece], [lead])
assert(unassigned?.seats[0].series?.task.id === 't-mwgrir7o-1sn30', 'unassigned series with pieces fills seat')
assert(unassigned?.seats[0].state === 'ready', 'unassigned series with pieces is ready')
assert(
  unassigned?.seats[0].subtitle === 'Next: Runtime crash fix, @runtime-crash-fix-1sn30',
  'unassigned series shows derived slug'
)
assert(unassigned?.seats[0].series?.slug === undefined, 'explicit assignee slug stays undefined')

console.log(`TASK_SLOTS_OK ${cases} cases`)
