// lane staffing: which series of a lane count as occupied, which are ready to staff
// and in what order, what holds the rest, and the shell each ready series launches
// with. the daemon verifies each returned series against its claim fence first.
import { defineRule } from 'team-machine'
import { continueSlotWorker } from '../lib/slot-continuation'

interface Task {
  id: string
  parent_id?: string | null
  status: string
  blocked_by: string[]
  labels: string[]
  assignees: string[]
  claimed_by?: string | null
  slug?: string | null
  parked?: boolean
  released?: boolean
  resumed?: boolean
  placement?: string
  priority?: number | null
  queue_order?: number | null
  created_at: number
}

interface Worker { id: string; launch_task?: string | null; parent_id?: string | null; slug?: string | null }

/** what the engine sends for one lane */
export interface Slots {
  lane: string
  limit: number
  tasks: Task[]
  status: Record<string, string>
  starting: string[]
  workers: Worker[]
  lead: { id: string; slug?: string | null }
  live_slugs: string[]
  launches: Record<string, number>
  now_ms: number
  last_error?: { series: string; message: string } | null
  execution_target?: string | null
  shared_execution_target?: string | null
}

interface Ready { series: Task; slug: string; children: string[]; model?: string; who?: string[]; effort?: string; compact_at?: number }
type Held = { task: string; reason: string }
type Shell = { reason?: string; execution_target?: string; automatic_shell?: boolean; preferred_options?: Record<string, string> }

export function staff(slots: Slots) {
  const retryMs = 5 * 60 * 1000
  const terminal = (status: string | undefined) => status === 'done' || status === 'canceled'
  const byId = new Map(slots.tasks.map((task) => [task.id, task] as const))
  const statusOf = (id: string) => byId.get(id)?.status ?? slots.status[id]
  const kids = new Map<string, Task[]>()
  for (const task of slots.tasks) {
    if (task.parent_id) kids.set(task.parent_id, [...(kids.get(task.parent_id) ?? []), task])
  }
  const lane = byId.get(slots.lane)!
  const done = (task: Task, internal = new Set<string>()) =>
    task.blocked_by.every((id) => internal.has(id) || terminal(statusOf(id)))
  const waitingOn = (task: Task) => task.blocked_by
    .filter((id) => !terminal(statusOf(id)))
    .map((id) => (statusOf(id) ? `${id} (${statusOf(id)})` : id))
    .join(', ')
  const manuallyBlocked = (task: Task) => task.status === 'blocked' && task.blocked_by.length === 0

  function label(task: Task, prefix: string) {
    const values = task.labels.filter((l) => l.startsWith(prefix)).map((l) => l.slice(prefix.length).trim())
    if (values.some((value) => !value)) throw new Error(`series \`${task.id}\` has empty \`${prefix}\` label`)
    if (values.length > 1) throw new Error(`series \`${task.id}\` has conflicting \`${prefix}\` labels`)
    return values[0]
  }

  // pieces in dependency order: ready ones first by queue order, then task id.
  function ordered(pieces: Task[]) {
    const pending = new Map(pieces.map((piece) => [piece.id, piece]))
    const out: string[] = []
    while (pending.size) {
      const next = [...pending.values()]
        .filter((piece) => piece.blocked_by.every((id) => !pending.has(id)))
        .sort((a, b) => queue(a, b) || (a.id < b.id ? -1 : 1))[0]
      if (!next) throw new Error('dependency cycle in task data; remove a blocker edge before grooming this view')
      out.push(next.id)
      pending.delete(next.id)
    }
    return out
  }

  function queue(a: Task, b: Task) {
    if (a.queue_order != null && b.queue_order != null) return a.queue_order - b.queue_order
    return a.queue_order != null ? -1 : b.queue_order != null ? 1 : 0
  }

  const launchOrder = (a: Task, b: Task) =>
    Number(a.resumed) - Number(b.resumed) || (b.priority ?? -1) - (a.priority ?? -1) || queue(a, b)
    || a.created_at - b.created_at || (a.id < b.id ? -1 : 1)

  function select(): { lane_hold: string } | { lane_hold?: undefined; occupied: Record<string, string[]>; ready: Ready[]; held: Held[] } {
    if (lane.status === 'blocked') return { lane_hold: 'lane is blocked' }
    if (!done(lane)) return { lane_hold: `lane has unfinished prerequisites: ${waitingOn(lane)}` }
    const occupied: Record<string, string[]> = Object.fromEntries(slots.starting
      .filter((id) => !terminal(statusOf(id)))
      .map((id) => [id, ['in-flight']]))
    const ready: Ready[] = []
    const held: Held[] = []
    const hold = (task: Task, reason: string) => held.push({ task: task.id, reason })
    for (const series of kids.get(lane.id) ?? []) {
      if (terminal(series.status)) continue
      const pieces = kids.get(series.id) ?? []
      const { slug } = series
      const holder = series.claimed_by
      let holders = slug || holder || pieces.length
        ? slots.workers.filter((worker) => worker.id === holder || worker.launch_task === series.id
          || pieces.some((piece) => !terminal(piece.status) && piece.claimed_by === worker.id)
          || (worker.parent_id === slots.lead.id && slug && worker.slug === slug)).map((worker) => worker.id)
        : []
      const starting = slots.starting.includes(series.id)
      if (holders.length) {
        if (holder && holders.includes(holder)) holders = [holder]
        occupied[series.id] = holders
      } else if (starting) {
        occupied[series.id] = ['in-flight']
      }
      if (starting || holders.length || series.parked) continue
      const unfinished = pieces.filter((piece) => !terminal(piece.status))
      if (!slug) {
        hold(series, series.assignees.length
          ? 'series needs exactly one valid worker slug as assignee'
          : 'loose task with no pieces; slots staff series, so group it under one')
        continue
      }
      const reason = holder ? `series is claimed by ${holder}`
        : manuallyBlocked(series) ? 'series is manually blocked'
        : !done(series) ? `series has unfinished prerequisites: ${waitingOn(series)}`
        : slots.lead.slug === slug ? 'series assignee is the lane lead'
        : slots.live_slugs.includes(slug) ? 'series assignee already has a live session'
        : unfinished.map((piece) => piece.claimed_by ? `piece ${piece.id} is claimed by ${piece.claimed_by}`
          : piece.assignees.length && !(piece.assignees.length === 1 && piece.assignees[0] === slug)
            ? `piece ${piece.id} is assigned to another worker` : undefined).find(Boolean)
      if (reason) { hold(series, reason); continue }
      if (!unfinished.length) { hold(series, 'series has no unfinished pieces'); continue }
      let open = unfinished.filter((piece) => !manuallyBlocked(piece))
      for (let before = -1; before !== open.length;) {
        before = open.length
        const ids = new Set(open.map((piece) => piece.id))
        open = open.filter((piece) => done(piece, ids))
      }
      if (!open.length) {
        hold(series, unfinished.map((piece) => manuallyBlocked(piece)
          ? `${piece.id} is manually blocked` : `${piece.id} waits on ${waitingOn(piece)}`).join('; '))
        continue
      }
      if (!series.released) { hold(series, 'awaiting first staffing release'); continue }
      let model: string | undefined, who: string[] | undefined, effort: string | undefined, compact: string | undefined
      try {
        model = label(series, 'model:')
        who = label(series, 'who:')?.split(',')
        if (who && model) throw new Error(`series \`${series.id}\` cannot combine who: and model: labels`)
        effort = label(series, 'effort:')
        compact = label(series, 'compact:')
        if (compact !== undefined && !/^[1-9]\d*$/.test(compact)) {
          throw new Error('the `compact:` label requires a positive token count')
        }
      } catch (error) {
        hold(series, (error as Error).message)
        continue
      }
      ready.push({
        series, slug, children: ordered(open), model, who,
        effort, compact_at: compact === undefined ? undefined : Number(compact),
      })
    }
    ready.sort((a, b) => launchOrder(a.series, b.series))
    return { occupied, ready, held }
  }

  function shell(entry: Ready): Shell {
    const { series } = entry
    const tasks = [series, ...entry.children.map((id) => byId.get(id)!)]
    const needsLocal = tasks.some((task) => task.labels.includes('needs-mac') || task.labels.includes('needs-local'))
    const workspace = series.placement === 'workspace'
    const shared = workspace ? slots.shared_execution_target : null
    let decision: Shell
    if (needsLocal) {
      decision = shared
        ? { reason: 'Needs a local shell and the shared checkout uses remote execution' }
        : { execution_target: 'local', reason: 'Requires local machine' }
    } else if (workspace) {
      decision = { execution_target: shared ?? 'local' }
    } else if (slots.execution_target) {
      decision = { execution_target: slots.execution_target }
    } else {
      decision = { automatic_shell: true }
    }
    if (tasks.some((task) => task.labels.includes('time-sensitive'))) {
      decision.preferred_options = { 'service-tier': 'fast' }
    }
    const retried = slots.launches[series.id]
    if (retried !== undefined && slots.now_ms - retried < retryMs) {
      decision = {
        reason: slots.last_error?.series === series.id ? slots.last_error.message : 'waiting to retry a recent launch',
      }
    }
    return decision
  }

  const plan = select()
  if (plan.lane_hold !== undefined) return { limit: slots.limit, occupied: {}, ready: [], held: [], lane_hold: plan.lane_hold }
  return {
    limit: slots.limit,
    occupied: plan.occupied,
    held: plan.held,
    ready: plan.ready.map((entry) => ({
      id: entry.series.id,
      slug: entry.slug,
      children: entry.children,
      model: entry.model,
      who: entry.who,
      effort: entry.effort,
      compact_at: entry.compact_at,
      ...(slots.limit > 0 ? shell(entry) : {}),
    })),
  }
}

// a finishing worker asks what it continues on; everything else asks for the lane's plan
export default defineRule<'staffing'>((_ctx, request) =>
  request.finishing ? continueSlotWorker(request as never, staff as never) : staff(request as unknown as Slots),
)
