import { defineScript } from 'team-machine'

type Task = {
  id: string
  title: string
  status: string
  parent_id?: string
  labels?: string[]
  blocked_by?: string[]
  extra?: { queue_order?: { value: number } }
}
type Filters = { task?: string; parent?: string; label?: string }

const unfinished = (row: Task) => row.status !== 'done' && row.status !== 'canceled'

function dependencyChains(tasks: Task[], filters: Filters) {
  const { task, parent, label } = filters
  const all = new Map(tasks.map((row) => [row.id, row]))
  for (const id of [parent, task]) {
    if (id && !all.has(id)) throw new Error(`task ${id} does not exist in this view`)
  }

  const selected = new Set(tasks.filter((row) =>
    (!label || row.labels?.includes(label)) &&
    (!parent || row.id === parent || row.parent_id === parent) &&
    (!task || row.id === task),
  ).map((row) => row.id))
  let previousSize
  do {
    previousSize = selected.size
    for (const row of tasks) {
      const blockers = row.blocked_by ?? []
      if (selected.has(row.id) && unfinished(row)) {
        for (const blocker of blockers) selected.add(blocker)
      }
      if ((task && blockers.some((id) => selected.has(id))) ||
          (parent && row.parent_id && selected.has(row.parent_id))) {
        selected.add(row.id)
      }
    }
  } while (selected.size !== previousSize)

  const pending = new Map([...selected].sort().flatMap((id) => {
    const row = all.get(id)
    return row && unfinished(row) ? [[id, row]] : []
  }))
  const paths = new Map<string, string[]>()
  const order = []
  while (pending.size) {
    let next: Task | undefined
    for (const row of pending.values()) {
      if (row.blocked_by?.some((id) => pending.has(id))) continue
      const position = row.extra?.queue_order?.value ?? Infinity
      if (!next || position < (next.extra?.queue_order?.value ?? Infinity)) next = row
    }
    if (!next) throw new Error('dependency cycle in task data; remove a blocker edge before grooming this view')
    const blocked_by = next.blocked_by ?? []
    let previous: string[] = []
    for (const blocker of blocked_by) {
      const path = paths.get(blocker)
      if (path && path.length >= previous.length) previous = path
    }
    const path = [...previous, next.id]
    order.push({
      id: next.id,
      title: next.title,
      status: next.status,
      blocked_by,
      unresolved: blocked_by.filter((id) => !all.has(id)),
      stage: path.length,
    })
    paths.set(next.id, path)
    pending.delete(next.id)
  }

  let longest_chain: string[] = []
  for (const [id, path] of paths) {
    const last = longest_chain.at(-1) ?? ''
    if (path.length > longest_chain.length || (path.length === longest_chain.length && id > last)) {
      longest_chain = path
    }
  }
  return { order, longest_chain }
}

export default defineScript({
  description: 'Show prerequisite order and the longest unfinished task chain',
  arguments: {
    type: 'object',
    additionalProperties: false,
    properties: {
      label: { type: 'string' },
      parent: { type: 'string' },
      task: { type: 'string' },
    },
  },
  hostCalls: ['shell'],
  async run(_ctx, { args, sh }) {
    const filters = {
      label: typeof args.label === 'string' ? args.label : undefined,
      parent: typeof args.parent === 'string' ? args.parent : undefined,
      task: typeof args.task === 'string' ? args.task : undefined,
    }
    if (filters.label && !filters.parent && !filters.task) {
      const label = filters.label.replaceAll("'", "'\\''")
      const lane = dependencyChains(JSON.parse(await sh(`tm task list --label='${label}' --json`)), filters)
      // only a missing prerequisite needs the closed and cross-lane records.
      if (!lane.order.some(row => row.unresolved.length)) return lane
    }
    return dependencyChains(JSON.parse(await sh('tm task list --all --json')), filters)
  },
})
