import { TASKS_BY_STATUS_LIMIT } from '~/features/tm/data/task/queries'
import type { SessionRow, TaskAssignmentRow, CompactTaskRow, TaskCounts, TaskRow } from '~/features/tm/zeroSchema'
import { compareTasks, flattenTaskTree, taskQueueOrder, type FlatTaskNode } from '~/interface/tm/mobile/groupTasks'
import { relativeTime } from '~/interface/tm/textUtils'
import { sessionDisplayTitle } from '~/interface/tm/workspaceModel'

export const STATUS_OPTIONS = ['open', 'in_progress', 'blocked', 'done', 'canceled'] as const

export function statusLabel(status: string): string {
  switch (status) {
    case 'in_progress':
      return 'In progress'
    case 'blocked':
      return 'Blocked'
    case 'open':
      return 'Open'
    case 'done':
      return 'Done'
    case 'canceled':
      return 'Canceled'
    default:
      return status || 'open'
  }
}

// theme-token colors for the status dot/badge.
export function statusColor(status: string): string {
  switch (status) {
    case 'in_progress':
      return 'blue9'
    case 'blocked':
      return 'orange9'
    case 'open':
      return 'color8'
    case 'done':
      return 'green9'
    case 'canceled':
      return 'color6'
    default:
      return 'color8'
  }
}

export function priorityLabel(priority?: number | null): string {
  switch (priority) {
    case 0:
      return 'none'
    case 1:
      return 'low'
    case 2:
      return 'med'
    case 3:
      return 'high'
    case 4:
      return 'urgent'
    default:
      return ''
  }
}

export function priorityColor(priority?: number | null): string {
  switch (priority) {
    case 4:
      return 'red9'
    case 3:
      return 'orange9'
    case 2:
      return 'yellow9'
    default:
      return 'color9'
  }
}

const TERMINAL_TASK_STATUSES = new Set(['done', 'canceled'])
export const isFinishedTask = (status: string) => TERMINAL_TASK_STATUSES.has(status)

export const TASK_STATUSES = STATUS_OPTIONS.map((value) => ({ value, label: statusLabel(value) }))
export const TASK_PRIORITIES = [
  { value: '0', label: 'None' },
  { value: '1', label: 'Low' },
  { value: '2', label: 'Medium' },
  { value: '3', label: 'High' },
  { value: '4', label: 'Urgent' },
]

export type TaskFilter = 'active' | 'blocked' | 'finished'
export const TASK_FILTERS: { value: TaskFilter; label: string }[] = [
  { value: 'active', label: 'Active' },
  { value: 'blocked', label: 'Blocked' },
  { value: 'finished', label: 'Finished' },
]

export const CHAT_TASK_FILTERS: { value: TaskFilter | 'chat'; label: string }[] = [
  { value: 'chat', label: 'This chat' },
  ...TASK_FILTERS,
]

// the part of a task's `extra` the projection fills: the filing session
// (written at create) and the daemon's derived claim history and owner report.
// what a task list reads from the compact row's extra.
export type CompactTaskExtra = {
  created_by?: string
  placement?: string
  activity?: { owner_status?: { state: string } | null }
}

// the full row's extra, which an opened task reads.
export type TaskExtra = CompactTaskExtra & {
  activity?: {
    claims: { at: number | null; holder: string | null }[]
    owner_status: { state: string; text: string; at: number } | null
  }
}

// what an opened task shows beyond its row: who is on it now, who worked it
// last, who filed it, its claim history and the owner's latest report.
export function taskDetailFacts(task: TaskRow) {
  const extra = (task.extra ?? {}) as TaskExtra
  const lastId = [...task.sessions].reverse().find((id) => id !== task.claimed_by)
  const people: { id: string; role: 'claimed' | 'previous' | 'filed'; caption: string; at?: number }[] = []
  if (task.claimed_by) people.push({ id: task.claimed_by, role: 'claimed', caption: 'On it now', at: task.claimed_at ?? undefined })
  if (lastId) people.push({ id: lastId, role: 'previous', caption: task.claimed_by ? 'Also worked on it' : 'Last on it' })
  if (extra.created_by) people.push({ id: extra.created_by, role: 'filed', caption: 'Filed it', at: task.created_at })
  const report = extra.activity?.owner_status
  return {
    people,
    // an assignee already listed by session id is the same person
    assignees: task.assignees.filter((name) => !people.some((person) => person.id === name)),
    unclaimed: !task.claimed_by && !lastId && task.assignees.length === 0,
    claims: extra.activity?.claims ?? [],
    report: report ? { label: `${capitalize(report.state)}: ${report.text}`, state: capitalize(report.state), text: report.text, at: report.at } : undefined,
    summary: task.active_form?.trim() || task.evidence?.summary?.trim(),
  }
}

// a task's notes and claim changes, newest first.
export function taskUpdates(
  claims: readonly { at: number | null; holder: string | null }[],
  notes: readonly { at: number; text: string }[],
): ({ at: number; holder: string | null } | { at: number; note: string })[] {
  return [
    ...claims.map((claim) => ({ at: claim.at ?? 0, holder: claim.holder })),
    ...notes.map((note) => ({ at: note.at, note: note.text })),
  ].sort((a, b) => b.at - a.at)
}

const capitalize = (text: string) => `${text.slice(0, 1).toUpperCase()}${text.slice(1)}`

const visibleTaskTreeCache = new WeakMap<readonly CompactTaskRow[], Map<TaskFilter, FlatTaskNode[]>>()

// matching tasks keep their parent context, including finished ancestors,
// so a filtered child never floats loose.
export function visibleTaskTree(
  tasks: readonly CompactTaskRow[],
  filter: TaskFilter,
  matchingIds?: ReadonlySet<string>,
): FlatTaskNode[] {
  if (!matchingIds) {
    const cached = visibleTaskTreeCache.get(tasks)?.get(filter)
    if (cached) return cached
  }
  const byId = new Map(tasks.map((task) => [task.id, task]))
  const keep = new Set<string>()
  for (const task of tasks) {
    if (matchingIds && !matchingIds.has(task.id)) continue
    const matches =
      filter === 'active'
        ? !isFinishedTask(task.status)
        : filter === 'blocked'
          ? task.status === 'blocked'
          : isFinishedTask(task.status)
    if (!matches) continue
    for (let at: CompactTaskRow | undefined = task; at && !keep.has(at.id); at = at.parent_id ? byId.get(at.parent_id) : undefined) {
      keep.add(at.id)
    }
  }
  const result = flattenTaskTree(tasks.filter((task) => keep.has(task.id)))
  if (!matchingIds) {
    let byFilter = visibleTaskTreeCache.get(tasks)
    if (!byFilter) {
      byFilter = new Map()
      visibleTaskTreeCache.set(tasks, byFilter)
    }
    byFilter.set(filter, result)
  }
  return result
}

const CHAT_FINISHED_MS = 24 * 60 * 60 * 1000

// a chat's tasks: what its agent claimed, is assigned or is linked to, each
// with its open subtasks, and none of the lane above it. open work leads;
// work it finished stays a day.
export function chatTaskTree(
  tasks: readonly CompactTaskRow[],
  session: { id: string; slug?: string | null },
  now: number,
): FlatTaskNode[] {
  const own = new Set<string>()
  for (const task of tasks) {
    if (isFinishedTask(task.status) && now - task.updated_at > CHAT_FINISHED_MS) continue
    if (
      task.claimed_by === session.id ||
      task.sessions.includes(session.id) ||
      task.assignees.includes(session.id) ||
      (!!session.slug && task.assignees.includes(session.slug))
    )
      own.add(task.id)
  }
  const nodes = flattenTaskTree(
    tasks.filter((task) => own.has(task.id) || (!!task.parent_id && own.has(task.parent_id) && !isFinishedTask(task.status))),
  )
  const open: FlatTaskNode[] = []
  const finished: FlatTaskNode[] = []
  let into = open
  for (const node of nodes) {
    if (node.depth === 0) into = isFinishedTask(node.task.status) ? finished : open
    into.push(node)
  }
  return [...open, ...finished]
}

export function taskSessionLabel(id: string, sessionById: Map<string, SessionRow>) {
  const row = sessionById.get(id)
  return row ? sessionDisplayTitle(row) : id
}

// the one line under a task title: its state, who is on it, and how fresh it is.
export function taskSubtitle(task: CompactTaskRow, sessionById: Map<string, SessionRow>) {
  const parts = [statusLabel(task.status)]
  if (task.claimed_by) parts.push(taskSessionLabel(task.claimed_by, sessionById))
  else if (task.assignees[0]) parts.push(`@${task.assignees[0]}`)
  parts.push(relativeTime(task.updated_at))
  return parts.join(', ')
}

// The live claim is authoritative. Explicit assignees are next, followed by
// provenance links for older task records that predate claimed_by. Keeping this
// selection in one pure helper makes overview rows, the chat task sheet and
// session PiP agree. Each session's open tasks come back best first.
export function assignedTaskForSession(
  tasks: readonly TaskAssignmentRow[],
  sessionId: string
): TaskAssignmentRow | undefined {
  return openTasksBySession(tasks).get(sessionId)?.[0]
}

// the overview's builds and the shares row all read this from the same Zero
// rows array, several times per fleet update; one result per array serves them.
const openTasksCache = new WeakMap<readonly CompactTaskRow[], ReadonlyMap<string, readonly CompactTaskRow[]>>()

const EMPTY_OPEN_TASKS: readonly CompactTaskRow[] = []

export function openTasksForSession<T extends CompactTaskRow>(
  tasks: readonly T[],
  sessionId: string,
): readonly T[] {
  return openTasksForSessionRows(tasks, sessionId) as readonly T[]
}

function openTasksForSessionRows(tasks: readonly CompactTaskRow[], sessionId: string): readonly CompactTaskRow[] {
  const cached = openTasksCache.get(tasks)
  if (cached) return cached.get(sessionId) ?? EMPTY_OPEN_TASKS
  const list: Array<{ task: CompactTaskRow; rank: number }> = []
  for (const task of tasks) {
    if (TERMINAL_TASK_STATUSES.has(task.status)) continue
    let rank = -1
    if (task.claimed_by === sessionId) rank = 0
    else if (task.assignees?.includes(sessionId)) rank = 1
    else if (task.sessions?.includes(sessionId)) rank = 2
    if (rank >= 0) list.push({ task, rank })
  }
  if (list.length === 0) return EMPTY_OPEN_TASKS
  if (list.length > 1) {
    list.sort((a, b) => (taskCandidateComesFirst(a.task, a.rank, b.task, b.rank) ? -1 : 1))
  }
  return list.map((candidate) => candidate.task)
}

export function openTasksBySession<T extends CompactTaskRow>(
  tasks: readonly T[]
): ReadonlyMap<string, readonly T[]> {
  let result = openTasksCache.get(tasks)
  if (!result) {
    result = rankOpenTasksBySession(tasks)
    openTasksCache.set(tasks, result)
  }
  return result as ReadonlyMap<string, readonly T[]>
}

function rankOpenTasksBySession(tasks: readonly CompactTaskRow[]): Map<string, CompactTaskRow[]> {
  const candidates = new Map<string, Array<{ task: CompactTaskRow; rank: number }>>()
  for (const task of tasks) {
    if (TERMINAL_TASK_STATUSES.has(task.status)) continue
    const ranks = new Map<string, number>()
    if (task.claimed_by) ranks.set(task.claimed_by, 0)
    for (const sessionId of task.assignees ?? []) {
      if (!ranks.has(sessionId)) ranks.set(sessionId, 1)
    }
    for (const sessionId of task.sessions ?? []) {
      if (!ranks.has(sessionId)) ranks.set(sessionId, 2)
    }
    for (const [sessionId, rank] of ranks) {
      const list = candidates.get(sessionId)
      if (list) list.push({ task, rank })
      else candidates.set(sessionId, [{ task, rank }])
    }
  }
  return new Map(
    [...candidates].map(([sessionId, list]) => [
      sessionId,
      list
        .sort((a, b) => (taskCandidateComesFirst(a.task, a.rank, b.task, b.rank) ? -1 : 1))
        .map((candidate) => candidate.task),
    ])
  )
}

function taskCandidateComesFirst(task: CompactTaskRow, rank: number, other: CompactTaskRow, otherRank: number) {
  return rank < otherRank || (rank === otherRank && compareTasks(task, other) < 0)
}

// the writes that put a session's open queue in `ids` order. every task takes its
// index, so a moved or new task never sorts behind the unordered ones.
export function queueOrderWrites(queue: readonly CompactTaskRow[], ids: readonly string[]) {
  const byId = new Map(queue.map((task) => [task.id, task]))
  const writes: { id: string; queue_order: number }[] = []
  ids.forEach((id, index) => {
    const task = byId.get(id)
    if (task && taskQueueOrder(task) !== index) writes.push({ id, queue_order: index })
  })
  return writes
}

export function queueWithTaskAt(queue: readonly CompactTaskRow[], id: string, edge: 'first' | 'last') {
  const rest = queue.map((task) => task.id).filter((other) => other !== id)
  return edge === 'first' ? [id, ...rest] : [...rest, id]
}

const HOUR = 3_600_000

// the Tasks overview: done tasks finished over the last 24 hours in hourly bins
// whose last one holds now (a done task's last update is when it finished), and
// the live tasks counted by status. done rows come from their own capped query;
// a full page reaches back only so far, so the window then starts at the first
// whole hour it covers and says how many hours that is.
export function countActiveTasks(tasks: readonly CompactTaskRow[]): Omit<TaskCounts, 'waiting_on_owner'> {
  const counts = { open: 0, in_progress: 0, blocked: 0 }
  for (const task of tasks) {
    if (task.status === 'in_progress') counts.in_progress++
    else if (task.status === 'blocked') counts.blocked++
    else if (task.status === 'open') counts.open++
  }
  return counts
}

// finished work by hour over the last day, or over the hours the done window covers.
export function finishedOverview(done: readonly CompactTaskRow[], now: number) {
  const end = Math.floor(now / HOUR) * HOUR + HOUR
  let start = end - 24 * HOUR
  let finishedCapped = false
  if (done.length >= TASKS_BY_STATUS_LIMIT) {
    const oldest = done.reduce((min, task) => Math.min(min, task.updated_at), now)
    start = Math.min(Math.max(start, Math.floor(oldest / HOUR) * HOUR + HOUR), end - HOUR)
    finishedCapped = oldest >= start
  }
  const hours = (end - start) / HOUR
  const counts = Array.from({ length: hours }, () => 0)
  const overview = { finished: 0 }
  for (const task of done) {
    if (task.updated_at < start || task.updated_at > now) continue
    counts[Math.min(counts.length - 1, Math.floor((task.updated_at - start) / HOUR))]++
    overview.finished++
  }
  const finishedLabel = `${overview.finished}${finishedCapped ? '+' : ''}`
  const caption = `Finished in ${hours === 24 ? '24 hours' : hours === 1 ? 'the last hour' : `the last ${hours} hours`}`
  const unit = overview.finished === 1 ? 'task' : 'tasks'
  return { ...overview, finishedLabel, caption, unit, bins: counts.map((y, x) => ({ x, y })), start, bin: HOUR, hours }
}

// skip ancestor-only context rows (e.g. a canceled parent shown for its open subtask)
// so opening Active or Blocked tasks selects a real matching task instead of a closed container.
export function defaultShownTaskId(
  sections: readonly (readonly FlatTaskNode[])[],
  filter: TaskFilter,
  matchingIds?: ReadonlySet<string>,
): string | undefined {
  for (const section of sections) {
    for (const node of section) {
      if (matchingIds ? matchingIds.has(node.task.id) : filter === 'finished' || !isFinishedTask(node.task.status)) {
        return node.task.id
      }
    }
  }
  return sections[0]?.[0]?.task.id
}
