import { buildTaskGroups, flattenTaskDescendants, flattenTaskTree } from './groupTasks'
import type { TaskRow } from '~/features/tm/zeroSchema'

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`GROUP_TASKS_FAIL ${message}`)
    process.exit(1)
  }
}

function task(partial: Partial<TaskRow> & { id: string }): TaskRow {
  return {
    id: partial.id,
    machine_id: partial.machine_id ?? null,
    project: partial.project ?? null,
    title: partial.title ?? partial.id,
    status: partial.status ?? 'open',
    body: partial.body ?? '',
    active_form: partial.active_form ?? null,
    assignees: partial.assignees ?? [],
    labels: partial.labels ?? [],
    priority: partial.priority ?? null,
    parent_id: partial.parent_id ?? null,
    backend: partial.backend ?? 'file',
    claimed_by: partial.claimed_by ?? null,
    claimed_at: partial.claimed_at ?? null,
    sessions: partial.sessions ?? [],
    commits: partial.commits ?? [],
    recovery_ref: partial.recovery_ref ?? null,
    evidence: partial.evidence ?? null,
    links: partial.links ?? [],
    extra: partial.extra ?? {},
    created_at: partial.created_at ?? 0,
    updated_at: partial.updated_at ?? 0,
  } as TaskRow
}

// status grouping: active work floats up, terminal work sinks; the fixed order
// is in_progress, blocked, open, done, canceled.
{
  const tasks = [
    task({ id: 'a', status: 'done' }),
    task({ id: 'b', status: 'open' }),
    task({ id: 'c', status: 'in_progress' }),
    task({ id: 'd', status: 'blocked' }),
    task({ id: 'e', status: 'canceled' }),
  ]
  const groups = buildTaskGroups('status', tasks)
  assert(
    groups.map((g) => g.key).join(',') === 'in_progress,blocked,open,done,canceled',
    `status order wrong: ${groups.map((g) => g.key).join(',')}`
  )
  assert(groups[0].label === 'In progress', 'in_progress label')
}

// within a group, freshest (highest updated_at) first.
{
  const tasks = [
    task({ id: 'old', status: 'open', updated_at: 100 }),
    task({ id: 'new', status: 'open', updated_at: 200 }),
  ]
  const groups = buildTaskGroups('status', tasks)
  assert(groups.length === 1, 'single open group')
  assert(groups[0].tasks[0].id === 'new', 'freshest first within group')
}

// project grouping: no-project bucket labeled, biggest bucket first, name resolved.
{
  const tasks = [
    task({ id: 'p1a', project: 'proj-1' }),
    task({ id: 'p1b', project: 'proj-1' }),
    task({ id: 'p2', project: 'proj-2' }),
    task({ id: 'none' }),
  ]
  const groups = buildTaskGroups('project', tasks, (id) => (id === 'proj-1' ? 'Alpha' : undefined))
  assert(groups[0].key === 'proj-1' && groups[0].label === 'Alpha', 'biggest project bucket first + name')
  assert(
    groups.some((g) => g.key === 'no-project' && g.label === 'No project'),
    'no-project bucket labeled'
  )
}

// assignee grouping: a task with two assignees appears in both buckets, and
// claimed_by is folded in.
{
  const tasks = [
    task({ id: 'multi', assignees: ['ab-1', 'ab-2'] }),
    task({ id: 'claimed', claimed_by: 'ab-3' }),
    task({ id: 'lonely' }),
  ]
  const groups = buildTaskGroups('assignee', tasks)
  const byKey = new Map(groups.map((g) => [g.key, g]))
  assert(byKey.get('ab-1')?.tasks.some((t) => t.id === 'multi') ?? false, 'multi in ab-1 bucket')
  assert(byKey.get('ab-2')?.tasks.some((t) => t.id === 'multi') ?? false, 'multi in ab-2 bucket')
  assert(byKey.get('ab-3')?.tasks.some((t) => t.id === 'claimed') ?? false, 'claimed_by folded into assignee groups')
  assert(byKey.get('unassigned')?.tasks.some((t) => t.id === 'lonely') ?? false, 'unassigned bucket')
}

// hierarchy: parent rows stay above their children, and child count includes
// nested descendants.
{
  const tasks = [
    task({ id: 'child', parent_id: 'parent', updated_at: 300 }),
    task({ id: 'grandchild', parent_id: 'child', updated_at: 400 }),
    task({ id: 'parent', updated_at: 100 }),
    task({ id: 'other', updated_at: 200 }),
  ]
  const flat = flattenTaskTree(tasks)
  assert(flat.map((n) => `${n.task.id}:${n.depth}:${n.childCount}`).join(',') === 'other:0:0,parent:0:2,child:1:1,grandchild:2:0', 'task hierarchy flattened')
  const descendants = flattenTaskDescendants(tasks, 'parent')
  assert(
    descendants.map((n) => `${n.task.id}:${n.depth}:${n.childCount}`).join(',') ===
      'child:1:1,grandchild:2:0',
    'selected task includes every nested descendant'
  )
}

// malformed cycles are promoted to roots instead of disappearing.
{
  const tasks = [
    task({ id: 'a', parent_id: 'b', updated_at: 100 }),
    task({ id: 'b', parent_id: 'a', updated_at: 200 }),
  ]
  const flat = flattenTaskTree(tasks)
  assert(flat.length === 2, 'cycle tasks still visible')
  assert(flat.every((n) => n.depth === 0), 'cycle tasks promoted to roots')
}

console.log(`GROUP_TASKS_OK ${cases} cases`)
