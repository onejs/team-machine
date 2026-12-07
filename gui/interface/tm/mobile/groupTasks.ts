import type { CompactTaskRow } from '~/features/tm/zeroSchema'

// Pure grouping model for the mobile Tasks overview — mirrors groupSessions.ts.
// Default grouping is by status (a lightweight kanban-as-lists), with project /
// assignee toggles, matching the Sessions overview's group toggle.

export type TaskGroupBy = 'status' | 'project' | 'assignee'

export type TaskGroupData = {
  key: string
  label: string
  tasks: CompactTaskRow[]
}

export type TaskTreeNode = {
  task: CompactTaskRow
  children: TaskTreeNode[]
}

export type FlatTaskNode = {
  task: CompactTaskRow
  depth: number
  childCount: number
}

// canonical status display order: active work floats to the top, terminal work
// sinks. Matches the design's "In Progress / Blocked / Open / recently Done".
export const STATUS_ORDER = ['in_progress', 'blocked', 'open', 'done', 'canceled'] as const

const STATUS_LABEL: Record<string, string> = {
  in_progress: 'In progress',
  blocked: 'Blocked',
  open: 'Open',
  done: 'Done',
  canceled: 'Canceled',
}

// freshest first within a group.
export function taskQueueOrder(task: CompactTaskRow): number | undefined {
  const order = (task.extra as { queue_order?: unknown } | null | undefined)?.queue_order
  return typeof order === 'number' ? order : undefined
}

// a queue position runs first, ahead of every unordered task; then the freshest.
export function compareTasks(a: CompactTaskRow, b: CompactTaskRow): number {
  const orderA = taskQueueOrder(a)
  const orderB = taskQueueOrder(b)
  if (orderA !== orderB) {
    if (orderA === undefined) return 1
    if (orderB === undefined) return -1
    return orderA - orderB
  }
  return (b.updated_at ?? 0) - (a.updated_at ?? 0) || a.id.localeCompare(b.id)
}

function sortTreeNodes(nodes: TaskTreeNode[]) {
  nodes.sort((a, b) => compareTasks(a.task, b.task))
  for (const node of nodes) sortTreeNodes(node.children)
}

function countChildren(node: TaskTreeNode): number {
  let count = node.children.length
  for (const child of node.children) count += countChildren(child)
  return count
}

function pushFlatNode(out: FlatTaskNode[], node: TaskTreeNode, depth: number) {
  out.push({ task: node.task, depth, childCount: countChildren(node) })
  for (const child of node.children) pushFlatNode(out, child, depth + 1)
}

export function buildTaskTree(tasks: readonly CompactTaskRow[]): TaskTreeNode[] {
  const nodes = new Map<string, TaskTreeNode>()
  const parentById = new Map<string, string>()
  for (const task of tasks) nodes.set(task.id, { task, children: [] })
  for (const task of tasks) {
    if (task.parent_id) parentById.set(task.id, task.parent_id)
  }

  const roots: TaskTreeNode[] = []
  for (const task of tasks) {
    const node = nodes.get(task.id)
    if (!node) continue
    const parentId = task.parent_id || ''
    const parent =
      parentId && parentId !== task.id && !parentChainContains(parentById, parentId, task.id)
        ? nodes.get(parentId)
        : undefined
    if (parent) parent.children.push(node)
    else roots.push(node)
  }
  sortTreeNodes(roots)
  return roots
}

function parentChainContains(parentById: Map<string, string>, startId: string, targetId: string) {
  const seen = new Set<string>()
  let current = startId
  while (current && !seen.has(current)) {
    if (current === targetId) return true
    seen.add(current)
    current = parentById.get(current) || ''
  }
  return false
}

export function flattenTaskTree(tasks: readonly CompactTaskRow[]): FlatTaskNode[] {
  const roots = buildTaskTree(tasks)
  const out: FlatTaskNode[] = []
  for (const root of roots) pushFlatNode(out, root, 0)
  return out
}

// Descendants of one task, in the same parent-before-child order as the outline.
// Depth is relative to the selected task (direct children are depth 1). Building
// from the complete tree keeps cycle/orphan handling identical everywhere the
// hierarchy is shown: overview, full detail, and task PiP.
export function flattenTaskDescendants(
  tasks: readonly CompactTaskRow[],
  taskId: string
): FlatTaskNode[] {
  const root = findNode(buildTaskTree(tasks), taskId)
  if (!root) return []
  const out: FlatTaskNode[] = []
  for (const child of root.children) pushFlatNode(out, child, 1)
  return out
}

function findNode(nodes: readonly TaskTreeNode[], taskId: string): TaskTreeNode | undefined {
  for (const node of nodes) {
    if (node.task.id === taskId) return node
    const child = findNode(node.children, taskId)
    if (child) return child
  }
  return undefined
}

function keysFor(groupBy: TaskGroupBy, task: CompactTaskRow): string[] {
  if (groupBy === 'project') return [task.project || 'no-project']
  if (groupBy === 'assignee') {
    const who = new Set<string>(task.assignees ?? [])
    if (task.claimed_by) who.add(task.claimed_by)
    return who.size ? [...who] : ['unassigned']
  }
  return [task.status || 'open']
}

function labelFor(
  groupBy: TaskGroupBy,
  key: string,
  projectName?: (projectId: string) => string | undefined
): string {
  if (groupBy === 'status') return STATUS_LABEL[key] ?? key
  if (groupBy === 'project') {
    if (key === 'no-project') return 'No project'
    return projectName?.(key) || key
  }
  if (key === 'unassigned') return 'Unassigned'
  return key
}

function orderRank(groupBy: TaskGroupBy, key: string): number {
  if (groupBy !== 'status') return 0
  const idx = STATUS_ORDER.indexOf(key as (typeof STATUS_ORDER)[number])
  return idx === -1 ? STATUS_ORDER.length : idx
}

export function buildTaskGroups(
  groupBy: TaskGroupBy,
  tasks: readonly CompactTaskRow[],
  projectName?: (projectId: string) => string | undefined
): TaskGroupData[] {
  const buckets = new Map<string, CompactTaskRow[]>()
  for (const task of tasks) {
    for (const key of keysFor(groupBy, task)) {
      const existing = buckets.get(key)
      if (existing) existing.push(task)
      else buckets.set(key, [task])
    }
  }
  const groups: TaskGroupData[] = []
  for (const [key, bucket] of buckets) {
    bucket.sort(compareTasks)
    groups.push({ key, label: labelFor(groupBy, key, projectName), tasks: bucket })
  }
  groups.sort((a, b) => {
    // status: fixed active-first order. project/assignee: biggest bucket first.
    const rank = orderRank(groupBy, a.key) - orderRank(groupBy, b.key)
    if (rank) return rank
    if (groupBy !== 'status' && a.tasks.length !== b.tasks.length) {
      return b.tasks.length - a.tasks.length
    }
    return a.label.localeCompare(b.label)
  })
  return groups
}
