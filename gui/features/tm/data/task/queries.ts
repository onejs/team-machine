import { markSingularQuery, zql } from '../queryBuilder'

// Durable tasks (`plans/tasks-feature.md`), projected each reconcile tick by the
// daemon from the File backend. Zero is the read lane. Lists read the compact
// `task_assignment` row; only an opened task reads its full `task` row, so a
// launch never hydrates every active task's body, commits and claim history.

export const ACTIVE_TASK_STATUSES = ['open', 'in_progress', 'blocked'] as const
export const FINISHED_TASK_STATUSES = ['done', 'canceled'] as const
export const ACTIVE_TASK_WINDOW = 4_096
export const FINISHED_TASK_WINDOW = 200

// legacy unfiltered recent slice kept for compatibility with older query callers.
export const tasks = () => zql.task.orderBy('updated_at', 'desc').limit(500)

// full rows in status windows, for the card overview that prints each task's
// summary line from its body.
export const tasksByStatuses = (props: { statuses: string[]; limit: number }) =>
  zql.task.where('status', 'IN', props.statuses).orderBy('updated_at', 'desc').limit(props.limit)

// legacy assignment window kept alongside the status-scoped query below.
export const taskAssignments = (props: { limit: number }) =>
  zql.task_assignment.orderBy('updated_at', 'desc').limit(props.limit)

// active (open | in_progress | blocked) and finished (done | canceled) rows use
// independent windows. a single shared limit lets bursts of closed history
// evict older active umbrella roots during reparent batches, flattening their
// children to depth 0. statuses and limit stay in props so Zero hashes both.
export const taskAssignmentsByStatuses = (props: { statuses: string[]; limit: number }) =>
  zql.task_assignment
    .where('status', 'IN', props.statuses)
    .orderBy('updated_at', 'desc')
    .limit(props.limit)

// chat cards and lane slots need assigned work, each lane's series, and their
// ancestors. the daemon marks those hot; the board pages in the remaining rows.
export const hotTaskAssignments = () => zql.task_assignment.where('hot', true).orderBy('updated_at', 'desc')

// the parents a paged board still lacks, so each loaded task sits in its tree.
export const taskAssignmentsByIds = (props: { ids: string[] }) => zql.task_assignment.where('id', 'IN', props.ids)

// separate task queries update independently in React; during a status
// transition two of them can briefly hold versions of the same task id. pick the
// newer updated_at row so the tree neither duplicates nor flips backward.
export function mergeTaskQueryRows<Row extends { id: string; updated_at: number | null }>(
  ...groups: readonly (readonly Row[])[]
): Row[] {
  const byId = new Map<string, Row>()
  for (const rows of groups) {
    for (const row of rows) {
      const current = byId.get(row.id)
      if (!current || (row.updated_at ?? 0) >= (current.updated_at ?? 0)) byId.set(row.id, row)
    }
  }
  return Array.from(byId.values()).sort(
    (left, right) => (right.updated_at ?? 0) - (left.updated_at ?? 0) || left.id.localeCompare(right.id),
  )
}

// single task by id — the detail drill-in.
export const taskById = (props: { id: string }) => zql.task.where('id', props.id).one()
markSingularQuery(taskById)

export const TASKS_BY_STATUS_LIMIT = 200
// legacy full-row single-status window kept for compatibility with older query callers.
export const tasksByStatus = (props: { status: string }) =>
  zql.task.where('status', props.status).orderBy('updated_at', 'desc').limit(TASKS_BY_STATUS_LIMIT)

// tasks scoped to a project (task.project is the project_id FK).
export const tasksByProject = (props: { project: string }) =>
  zql.task.where('project', props.project).orderBy('updated_at', 'desc').limit(200)

// tasks a session is currently CLAIMING (the liveness-leased claimed_by scalar).
// The full provenance `sessions` array is read off the task row directly in the
// detail — jsonb-array containment isn't a Zero-native filter, and "what am I
// working right now" is the load-bearing query anyway.
export const tasksBySession = (props: { sessionId: string }) =>
  zql.task.where('claimed_by', props.sessionId).orderBy('updated_at', 'desc').limit(100)
