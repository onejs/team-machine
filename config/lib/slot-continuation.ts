type SlotTask = {
  id: string
  parent_id: string | null
  status: string
  claimed_by: string | null
  assignees: string[]
  blocked_by: string[]
  slug: string | null
  parked: boolean
  released: boolean
  queue_order: number | null
}

type SlotInput = {
  lane: string
  live_slugs: string[]
  tasks: SlotTask[]
  status: Record<string, string>
}

type SlotCandidate = {
  id: string
  slug: string
  children: string[]
  model?: string | null
  who?: string[]
}

export function continueSlotWorker(
  input: SlotInput & { finishing: { id: string; slug: string; nested_lanes: string[] } },
  staff: (slots: SlotInput) => { lane_hold?: string | null; ready?: SlotCandidate[] },
) {
  const { finishing: worker, ...slots } = input
  const lane = slots.tasks.find((task) => task.id === slots.lane)
  if (!lane) return null
  const live = new Set(slots.live_slugs)
  const nested = new Set(worker.nested_lanes)
  const children = new Map<string | null, SlotTask[]>()
  for (const task of slots.tasks) {
    const siblings = children.get(task.parent_id) ?? []
    siblings.push(task)
    children.set(task.parent_id, siblings)
  }
  const series = children.get(lane.id) ?? []
  const owned = series.filter((task) => task.claimed_by === worker.id)
  const done = (id: string) => slots.status[id] === 'done' || slots.status[id] === 'canceled'
  const manuallyBlocked = (task: SlotTask) => task.status === 'blocked' && !task.blocked_by.length
  const available = (task: SlotTask) => !task.assignees.length
    || (task.assignees.length === 1 && task.assignees[0] === worker.slug)
  const readyPieces = (task: SlotTask) => {
    let pieces = (children.get(task.id) ?? [])
      .filter((piece) => !piece.claimed_by && available(piece) && !manuallyBlocked(piece))
    for (let before = -1; before !== pieces.length;) {
      before = pieces.length
      const ids = new Set(pieces.map((piece) => piece.id))
      pieces = pieces.filter((piece) => piece.blocked_by.every((id) => ids.has(id) || done(id)))
    }
    return pieces
  }

  for (const task of owned) {
    if (task.parked) continue
    const pieces = readyPieces(task)
    if (pieces.length) return { kind: 'current', id: task.id, children: orderSlotPieces(pieces) }
  }

  const candidates = new Map<string, Set<string>>()
  const facts = [lane]
  for (const task of series) {
    if (!task.slug || (task.slug !== worker.slug && live.has(task.slug)) || !available(task)
      || nested.has(task.id) || task.parked || !task.released || manuallyBlocked(task)
      || task.claimed_by || !task.blocked_by.every(done)) continue
    const pieces = readyPieces(task)
    if (!pieces.length) continue
    candidates.set(task.id, new Set(pieces.map((piece) => piece.id)))
    facts.push({ ...task, slug: worker.slug }, ...pieces)
  }
  if (!candidates.size) return null
  const plan = staff({ ...slots, tasks: facts, live_slugs: [] })
  if (plan.lane_hold) return null
  const ready = (plan.ready ?? []).filter((task) => {
    const pieces = candidates.get(task.id)
    return pieces && task.slug === worker.slug && task.model == null && !task.who?.length
      && task.children.length && task.children.every((id) => pieces.has(id))
  }).map(({ id, children }) => ({ id, children }))
  return {
    kind: 'next', ready,
    close: owned.filter((task) => !children.has(task.id)).map((task) => task.id),
  }
}

function orderSlotPieces(pieces: SlotTask[]): string[] {
  const pending = new Set(pieces.map((piece) => piece.id))
  const queued = pieces.toSorted((a, b) =>
    (a.queue_order ?? Infinity) - (b.queue_order ?? Infinity) || (a.id < b.id ? -1 : 1))
  const ordered: string[] = []
  while (pending.size) {
    const next = queued.find((piece) => pending.has(piece.id)
      && piece.blocked_by.every((id) => !pending.has(id)))
    if (!next) throw new Error('dependency cycle in task data; remove a blocker edge before grooming this view')
    ordered.push(next.id)
    pending.delete(next.id)
  }
  return ordered
}
