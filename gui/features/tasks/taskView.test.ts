import type { TaskAssignmentRow } from '~/features/tm/zeroSchema'
import { assignedTaskForSession, defaultShownTaskId, openTasksBySession } from './taskView'

function task(id: string, partial: Partial<TaskAssignmentRow> = {}): TaskAssignmentRow {
  return {
    id,
    title: id,
    status: 'open',
    assignees: [],
    sessions: [],
    updated_at: 1,
    ...partial,
  } as TaskAssignmentRow
}

const chosen = assignedTaskForSession(
  [
    task('provenance', { sessions: ['ab-1'], updated_at: 30 }),
    task('assigned', { assignees: ['ab-1'], updated_at: 20 }),
    task('claimed', { claimed_by: 'ab-1', updated_at: 10 }),
  ],
  'ab-1'
)
if (chosen?.id !== 'claimed') throw new Error(`expected live claim, got ${chosen?.id}`)

const active = assignedTaskForSession(
  [task('done', { claimed_by: 'ab-1', status: 'done' }), task('open', { assignees: ['ab-1'] })],
  'ab-1'
)
if (active?.id !== 'open') throw new Error(`expected active assignment, got ${active?.id}`)

const ordered = openTasksBySession([
  task('provenance', { sessions: ['ab-1'], updated_at: 30 }),
  task('old-assigned', { assignees: ['ab-1'], updated_at: 5 }),
  task('closed', { assignees: ['ab-1'], status: 'canceled' }),
  task('new-assigned', { assignees: ['ab-1', 'ab-2'], updated_at: 20 }),
  task('claimed', { claimed_by: 'ab-1', updated_at: 10 }),
])
const ids = ordered.get('ab-1')?.map((row) => row.id).join(',')
if (ids !== 'claimed,new-assigned,old-assigned,provenance') throw new Error(`expected every open task best first, got ${ids}`)
if (ordered.get('ab-2')?.map((row) => row.id).join(',') !== 'new-assigned') throw new Error('a shared task lists under each assignee')

// Zero hands out a new rows array per change; each array is ranked once.
const rows = [task('first', { claimed_by: 'ab-1' })]
if (openTasksBySession(rows) !== openTasksBySession(rows)) throw new Error('the same rows array ranks once')
const reclaimed = openTasksBySession([task('first', { claimed_by: 'ab-2' })])
if (reclaimed.get('ab-1') || reclaimed.get('ab-2')?.[0]?.id !== 'first') throw new Error('a new rows array reflects the changed claim')

const canceledParentSections = [[
  { task: task('canceled-parent', { status: 'canceled' }), depth: 0, childCount: 1 },
  { task: task('active-child', { status: 'in_progress' }), depth: 1, childCount: 0 },
]]
if (defaultShownTaskId(canceledParentSections, 'active') !== 'active-child') {
  throw new Error('defaultShownTaskId should skip canceled ancestor containers in active view')
}
if (defaultShownTaskId(canceledParentSections, 'active', new Set(['active-child'])) !== 'active-child') {
  throw new Error('defaultShownTaskId should honor matchingIds over ancestor context rows')
}
if (defaultShownTaskId(canceledParentSections, 'finished') !== 'canceled-parent') {
  throw new Error('defaultShownTaskId should allow finished tasks in finished view')
}

console.log('taskView.test passed')
