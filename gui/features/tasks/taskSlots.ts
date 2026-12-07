import type { SessionRow, CompactTaskRow, TaskSlotPreview } from '~/features/tm/zeroSchema'
import { isFinishedTask } from './taskView'
import type { FlatTaskNode } from '~/interface/tm/mobile/groupTasks'

// the staffing rule a lead publishes on a lane task (`extra.slots`, written by
// `tm task slots` and the GUI sheet). placement rides as its string form.
export type SlotRule = {
  lead: string
  limit: number
  group: string
  effort: string
  permissions?: string
  execution_target?: string
  placement: string
  workflow?: string
  max?: number
  updated_at?: number
}

export const EFFORT_LEVELS = [
  { value: 'light', label: 'Light' },
  { value: 'standard', label: 'Standard' },
  { value: 'hard', label: 'Hard' },
  { value: 'max', label: 'Max' },
]

export const SLOT_PLACEMENTS = [
  { value: 'fleet', label: 'Fleet' },
  { value: 'machine', label: 'Lead machine' },
  { value: 'workspace', label: 'Shared checkout' },
]

export function placementLabel(value: string | undefined): string {
  if (!value || value === 'fleet') return 'Fleet'
  if (value === 'machine' || value === 'lead') return 'Lead machine'
  if (value === 'workspace') return 'Shared checkout'
  return value
}

type RawRule = Partial<Record<string, unknown>>

export function slotRule(task: CompactTaskRow): SlotRule | undefined {
  const raw = (task.extra as { slots?: RawRule } | null | undefined)?.slots
  if (!raw || typeof raw !== 'object' || raw.removed === true) return undefined
  const limit = typeof raw.limit === 'number' ? raw.limit : undefined
  const lead = typeof raw.lead === 'string' ? raw.lead : undefined
  if (limit === undefined || !lead) return undefined
  const text = (key: string) => (typeof raw[key] === 'string' && raw[key] ? (raw[key] as string) : undefined)
  return {
    lead,
    limit,
    group: text('group') ?? '',
    effort: text('effort') ?? '',
    permissions: text('permissions'),
    execution_target: text('execution_target'),
    placement: text('placement') ?? (raw.in_place === true ? 'workspace' : 'fleet'),
    workflow: text('workflow'),
    max: typeof raw.max === 'number' ? raw.max : undefined,
    updated_at: typeof raw.updated_at === 'number' ? raw.updated_at : undefined,
  }
}

export function seriesLabelValue(task: CompactTaskRow, prefix: string): string | undefined {
  for (const label of task.labels ?? []) {
    if (label.startsWith(prefix)) {
      const value = label.slice(prefix.length).trim()
      if (value) return value
    }
  }
  return undefined
}

export type SeriesState = 'running' | 'starting' | 'ready' | 'blocked' | 'waiting'

export type SeriesInfo = {
  task: CompactTaskRow
  slug?: string
  workerSlug?: string
  pieces: readonly CompactTaskRow[]
  unfinished: readonly CompactTaskRow[]
  // unfinished tasks outside this series that it (or its pieces) wait on.
  blockers: readonly { id: string; title?: string; status?: string }[]
  state: SeriesState
  worker?: SessionRow
  model?: string
  effort?: string
  timeSensitive: boolean
  needsMac: boolean
}

export type Seat = {
  // 1-based, counting filled seats first so numbers stay put as workers start.
  number: number
  series?: SeriesInfo
  state: SeriesState | 'empty'
  subtitle: string
  detail?: string
}

export type LaneSlots = {
  lane: CompactTaskRow
  rule: SlotRule
  leadSession?: SessionRow
  series: readonly SeriesInfo[]
  occupied: number
  limit: number
  allSeats: readonly Seat[]
  seats: readonly Seat[]
  paused: boolean
}

const SLUG = /^[a-z0-9][a-z0-9-]*$/
const liveSession = (session: SessionRow) => session.live !== false && session.state !== 'exited'

function derivedSeriesSlug(title: string, taskId: string): string {
  const stripped = taskId.startsWith('t-') ? taskId.slice(2) : taskId
  const parts = stripped.split('-').filter(Boolean)
  const tail = parts[parts.length - 1] ?? stripped
  const rawSuffix = (stripped.length <= 12 || tail.length < 3 ? stripped : tail)
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '') || 'task'
  const suffix = rawSuffix.length <= 12 ? rawSuffix : rawSuffix.slice(-12).replace(/^-+/, '') || 'task'
  const words = title.toLowerCase().replace(/[^a-z0-9]+/g, ' ').trim().split(/\s+/).filter(Boolean)
  const baseWords = words.length ? words : ['series']
  const budget = Math.max(0, 34 - suffix.length - 1)
  const fit = (list: string[]) => {
    let end = list.length
    while (end > 1) {
      const joined = list.slice(0, end).join('-')
      if (joined.length <= budget) return joined
      end--
    }
    return list[0].slice(0, budget).replace(/-+$/, '')
  }
  let head = fit(baseWords)
  let candidate = head ? `${head}-${suffix}` : suffix.slice(0, 34)
  if (candidate.startsWith('ab-')) {
    head = fit(['s', ...baseWords])
    candidate = head ? `${head}-${suffix}` : `s-${suffix}`.slice(0, 34)
  }
  return candidate
}

// fresh series first, then priority, then age — the scheduler's ready order.
function seriesOrder(a: SeriesInfo, b: SeriesInfo) {
  const fresh = Number(a.task.sessions.length > 0) - Number(b.task.sessions.length > 0)
  if (fresh) return fresh
  const priority = (b.task.priority ?? 0) - (a.task.priority ?? 0)
  if (priority) return priority
  const created = (a.task.created_at ?? 0) - (b.task.created_at ?? 0)
  if (created) return created
  return a.task.id < b.task.id ? -1 : 1
}

// whether a task can host staffing at all: it has a rule, or series-shaped
// children (a child with work under it) a rule would staff.
export function isLaneCandidate(task: CompactTaskRow, tasks: readonly CompactTaskRow[]): boolean {
  if (slotRule(task)) return true
  const childIds = new Set<string>()
  for (const row of tasks) if (row.parent_id === task.id) childIds.add(row.id)
  return tasks.some((row) => !!row.parent_id && childIds.has(row.parent_id))
}

type TaskIndex = {
  byId: ReadonlyMap<string, CompactTaskRow>
  children: ReadonlyMap<string, readonly CompactTaskRow[]>
}

const taskIndexes = new WeakMap<readonly CompactTaskRow[], TaskIndex>()
const staffedTasks = new WeakMap<
  readonly CompactTaskRow[],
  readonly { lane: CompactTaskRow; rule: SlotRule }[]
>()

function indexTasks(tasks: readonly CompactTaskRow[]): TaskIndex {
  const cached = taskIndexes.get(tasks)
  if (cached) return cached
  const byId = new Map<string, CompactTaskRow>()
  const children = new Map<string, CompactTaskRow[]>()
  for (const task of tasks) {
    byId.set(task.id, task)
    if (!task.parent_id) continue
    const siblings = children.get(task.parent_id)
    if (siblings) siblings.push(task)
    else children.set(task.parent_id, [task])
  }
  const index = { byId, children }
  taskIndexes.set(tasks, index)
  return index
}

function indexLiveSessions(sessions: readonly SessionRow[]) {
  const live: SessionRow[] = []
  const byId = new Map<string, number>()
  const bySlug = new Map<string, SessionRow>()
  const childrenBySlug = new Map<string, Map<string, SessionRow>>()
  for (const session of sessions) {
    if (!liveSession(session)) continue
    if (!byId.has(session.id)) byId.set(session.id, live.length)
    live.push(session)
    const slug = session.slug
    if (slug == null) continue
    if (!bySlug.has(slug)) bySlug.set(slug, session)
    const parent = session.parent_id
    if (parent == null) continue
    let children = childrenBySlug.get(parent)
    if (!children) {
      children = new Map()
      childrenBySlug.set(parent, children)
    }
    if (!children.has(slug)) children.set(slug, session)
  }
  return { live, byId, bySlug, childrenBySlug }
}

export function laneSlots(
  lane: CompactTaskRow,
  tasks: readonly CompactTaskRow[],
  sessions: readonly SessionRow[],
  preview?: TaskSlotPreview,
): LaneSlots | undefined {
  const rule = slotRule(lane)
  return rule && slotsOf(lane, rule, indexTasks(tasks), indexLiveSessions(sessions), preview)
}

function slotsOf(
  lane: CompactTaskRow,
  rule: SlotRule,
  { byId, children }: TaskIndex,
  { live, byId: sessionOrder, bySlug, childrenBySlug }: ReturnType<typeof indexLiveSessions>,
  preview?: TaskSlotPreview,
): LaneSlots {
  if ((preview?.rule_updated_at ?? undefined) !== rule.updated_at) preview = undefined
  const sessionById = (id: string | null | undefined) =>
    id == null ? undefined : live[sessionOrder.get(id) ?? -1]
  const leadSession =
    sessionById(preview?.lead_session_id) ??
    bySlug.get(rule.lead) ??
    (lane.claimed_by ? sessionById(lane.claimed_by) : undefined)
  const leadChildren = leadSession && childrenBySlug.get(leadSession.id)
  const childrenOf = (id: string) => children.get(id) ?? []
  const series: SeriesInfo[] = []
  for (const group of childrenOf(lane.id)) {
    const pieces = childrenOf(group.id)
    if (pieces.length === 0 || isFinishedTask(group.status) || slotRule(group)) continue
    const unfinished = pieces.filter((piece) => !isFinishedTask(piece.status))
    if (unfinished.length === 0) continue
    const slug =
      group.assignees.length === 1 && SLUG.test(group.assignees[0]) ? group.assignees[0] : undefined
    const workerSlug = slug ?? (group.assignees.length === 0 ? derivedSeriesSlug(group.title, group.id) : undefined)
    let worker: SessionRow | undefined
    let claimed = false
    for (const task of [group, ...pieces]) {
      if (task.claimed_by && task.claimed_by !== leadSession?.id) {
        claimed = true
        worker ??= sessionById(task.claimed_by)
      }
      if (!worker) {
        let first = live.length
        for (const id of task.sessions) {
          if (id === leadSession?.id) continue
          const index = sessionOrder.get(id)
          if (index !== undefined && index < first) first = index
        }
        worker = live[first]
      }
    }
    if (workerSlug) worker = leadChildren?.get(workerSlug) ?? worker
    const own = new Set([group.id, ...pieces.map((piece) => piece.id)])
    const blockers: SeriesInfo['blockers'][number][] = []
    const seenBlocker = new Set<string>()
    for (const task of [group, ...unfinished]) {
      for (const id of task.blocked_by ?? []) {
        if (own.has(id) || seenBlocker.has(id)) continue
        seenBlocker.add(id)
        const blocker = byId.get(id)
        if (blocker && isFinishedTask(blocker.status)) continue
        blockers.push({ id, title: blocker?.title, status: blocker?.status })
      }
    }
    const state: SeriesState = worker
      ? 'running'
      : claimed || blockers.length > 0 || group.status === 'blocked'
        ? 'blocked'
        : workerSlug
          ? 'ready'
          : 'waiting'
    series.push({
      task: group,
      slug,
      workerSlug,
      pieces,
      unfinished,
      blockers,
      state: preview?.in_flight.includes(group.id) ? 'starting' : state,
      worker,
      model: seriesLabelValue(group, 'model:'),
      effort: seriesLabelValue(group, 'effort:'),
      timeSensitive: !!group.labels?.includes('time-sensitive'),
      needsMac: !!group.labels?.includes('needs-mac'),
    })
  }
  const estimatedQueue = [
    ...series.filter((entry) => entry.state === 'ready').sort(seriesOrder),
    ...series.filter((entry) => entry.state === 'blocked').sort(seriesOrder),
    ...series.filter((entry) => entry.state === 'waiting').sort(seriesOrder),
  ]
  const scheduled = new Map(preview?.ready.map((entry) => [entry.task, entry]))
  const seriesById = new Map(series.map((entry) => [entry.task.id, entry]))
  const queue = preview
    ? [
        ...preview.ready.flatMap((entry) => {
          const next = seriesById.get(entry.task)
          return next ? [next] : []
        }),
        ...estimatedQueue.filter((entry) => !scheduled.has(entry.task.id) && entry.state !== 'ready'),
      ]
    : estimatedQueue
  const paused = rule.limit === 0
  const limit = preview?.limit ?? rule.limit
  const occupying = series
    .filter((entry) => (entry.worker || entry.state === 'starting') && !scheduled.has(entry.task.id))
    .sort((a, b) => a.task.id.localeCompare(b.task.id))
  const filled = Math.max(preview?.occupied ?? 0, occupying.length)
  const capacity = paused ? 0 : Math.max(rule.limit, limit)
  const laneBlocker = lane.blocked_by?.find((id) => {
    const blocker = byId.get(id)
    return !blocker || !isFinishedTask(blocker.status)
  })
  const laneHold = laneBlocker
    ? `Blocked on ${byId.get(laneBlocker)?.title ?? laneBlocker}`
    : lane.status === 'blocked'
      ? 'Lane blocked'
      : leadSession?.paused
        ? 'Lead paused'
        : !leadSession
          ? 'Lead offline'
          : undefined
  const occupiedSeats: Seat[] = Array.from({ length: Math.min(filled, capacity) }, (_, index) => {
    const entry = occupying[index]
    const detail = entry?.worker ? `@${entry.worker.slug || entry.worker.id}` : entry ? 'Starting' : 'Assigned'
    return { number: index + 1, series: entry, state: entry?.state ?? 'running', subtitle: detail, detail }
  })
  const free = paused ? 0 : Math.max(0, limit - filled)
  const availableSeats: Seat[] = []
  for (let index = 0; index < capacity - filled; index++) {
    const next = queue[index]
    const decision = next && scheduled.get(next.task.id)
    const error = preview?.last_launch_error
    const hold = (decision?.decision === 'hold' ? decision.reason || 'On hold' : undefined) ||
      (error && (!error.series || error.series === next?.task.id) ? error.message : undefined) ||
      (index >= free ? 'Scheduler limit reached' : undefined) ||
      (next && next.state !== 'blocked' ? laneHold : undefined)
    const detail = hold || (next ? seatDetail(next) : undefined)
    availableSeats.push({
      number: filled + index + 1,
      series: next,
      state: hold ? 'waiting' : next?.state ?? 'empty',
      subtitle: [next && (next.state === 'ready' && !hold ? `Next: ${next.task.title}` : next.task.title), detail]
        .filter(Boolean).join(', ') || 'Waiting for ready work',
      detail,
    })
  }
  return {
    lane, rule, leadSession, series, occupied: filled, limit, paused,
    seats: availableSeats.slice(0, free),
    allSeats: [...occupiedSeats, ...availableSeats],
  }
}

function seatDetail(series: SeriesInfo): string {
  if (series.state === 'blocked') {
    if (series.blockers.length === 0) return 'Blocked'
    const first = series.blockers[0]
    const extra = series.blockers.length > 1 ? ` +${series.blockers.length - 1}` : ''
    return `Blocked on ${first?.title ?? first?.id ?? 'another task'}${extra}`
  }
  const slug = series.workerSlug ?? series.slug
  return slug ? `@${slug}` : 'Needs a worker name'
}

// every lane with a rule, for the list to interleave seat rows under.
export function allLaneSlots(
  tasks: readonly CompactTaskRow[],
  sessions: readonly SessionRow[],
  previews?: ReadonlyMap<string, TaskSlotPreview>,
): ReadonlyMap<string, LaneSlots> {
  const lanes = new Map<string, LaneSlots>()
  let staffed = staffedTasks.get(tasks)
  if (!staffed) {
    const matching = []
    for (const lane of tasks) {
      const rule = slotRule(lane)
      if (rule) matching.push({ lane, rule })
    }
    staffed = matching
    staffedTasks.set(tasks, staffed)
  }
  if (!staffed.length) return lanes

  const index = indexTasks(tasks)
  const live = indexLiveSessions(sessions)
  for (const { lane, rule } of staffed)
    lanes.set(lane.id, slotsOf(lane, rule, index, live, previews?.get(lane.id)))
  return lanes
}

export function laneRowsAfterSections(
  sections: readonly (readonly FlatTaskNode[])[],
  tasks: readonly CompactTaskRow[],
  lanes: ReadonlyMap<string, LaneSlots>,
) {
  const byId = new Map(tasks.map((task) => [task.id, task]))
  const candidates = new Set(lanes.keys())
  for (const task of tasks) {
    const ancestor = task.parent_id && byId.get(task.parent_id)?.parent_id
    if (ancestor) candidates.add(ancestor)
  }
  return sections.map((rows) => {
    const lastRow = new Map<string, number>()
    for (const [index, node] of rows.entries()) {
      const seen = new Set<string>()
      for (let task: CompactTaskRow | undefined = node.task; task && !seen.has(task.id); task = task.parent_id ? byId.get(task.parent_id) : undefined) {
        seen.add(task.id)
        if (candidates.has(task.id)) lastRow.set(task.id, index)
      }
    }
    const byIndex = new Map<number, { lane: CompactTaskRow; depth: number }[]>()
    for (const node of rows) {
      const index = lastRow.get(node.task.id)
      if (index === undefined) continue
      const entries = byIndex.get(index) ?? []
      entries.push({ lane: node.task, depth: node.depth })
      byIndex.set(index, entries)
    }
    return byIndex
  })
}

export function slotSummary(slots: LaneSlots | undefined) {
  if (!slots) return 'Staffing off'
  return slots.paused ? 'Paused' : `${slots.occupied} of ${slots.limit} filled`
}
