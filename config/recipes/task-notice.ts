import type { Session, Task, TeamMachine } from 'team-machine'
import type { StandingEvent, StandingScript } from 'team-machine'

// example standing script: one line at a live session's next turn when someone
// else edits a task it has claimed, or adds, removes or re-blocks a piece under
// it. a lane task (one with a slot rule) is skipped: its lead reads the board.
// the line rides the next wake, never interrupts a turn, and a later edit
// replaces a still-unread line instead of stacking another.
// enable through schedules/task-notice.ts.
// args: max_diff_lines=<n>, fields=<title,status,priority,parent,labels,blockers,pieces,notes,body>

const sender = 'team-machine'
const keyPrefix = 'task-notice:'
const allFields = ['title', 'status', 'priority', 'parent', 'labels', 'blockers', 'pieces', 'notes', 'body']

type Marks = Record<string, number>
export interface View {
  title: string
  body: string
  status: string
  priority: number | null
  parent: string | null
  labels: string[]
  blockers: string[]
  // open pieces: id -> [title, blockers]
  pieces: Record<string, [string, string[]]>
  notes: Record<string, string>
}
interface Seen { session: string; updated_at: number; view: View; pending?: View }
interface Policy { fields: Set<string>; max_diff_lines: number }

const terminal = new Set(['done', 'canceled'])
const sorted = (items: Iterable<string>) => [...items].sort()

export function blockers(marks: Marks = {}) {
  return sorted(Object.keys(marks).flatMap((key) => {
    if (!key.startsWith('blocker_added:')) return []
    const id = key.slice('blocker_added:'.length)
    return (marks[`blocker_removed:${id}`] ?? 0) > (marks[key] ?? 0) ? [] : [id]
  }))
}

export function editors(task: Task): [number, string][] {
  const marks = (task.field_marks ?? {}) as Marks
  const out = Object.entries(marks).flatMap(([key, at]): [number, string][] =>
    key.startsWith('edited_by:') ? [[at, key.slice('edited_by:'.length)]] : [])
  const creator = (task.extra as Record<string, unknown> | undefined)?.created_by
  if (typeof creator === 'string') out.push([task.created_at ?? 0, creator])
  return out
}

function setChange(name: string, before: string[], after: string[]) {
  const items = [
    ...after.filter((item) => !before.includes(item)).map((item) => `+${item}`),
    ...before.filter((item) => !after.includes(item)).map((item) => `-${item}`),
  ]
  return items.length ? [`${name} ${items.join(' ')}`] : []
}

// the changed middle of two texts as -/+ lines; null when it exceeds max lines.
export function changedLines(before: string, after: string, max: number): string[] | null {
  let old = before.split('\n')
  let next = after.split('\n')
  let prefix = 0
  while (prefix < old.length && prefix < next.length && old[prefix] === next[prefix]) prefix++
  let suffix = 0
  while (suffix < old.length - prefix && suffix < next.length - prefix
    && old[old.length - 1 - suffix] === next[next.length - 1 - suffix]) suffix++
  old = old.slice(prefix, old.length - suffix)
  next = next.slice(prefix, next.length - suffix)
  if (old.length + next.length > max * 2) return null
  const lcs = Array.from({ length: old.length + 1 }, () => new Array<number>(next.length + 1).fill(0))
  for (let i = old.length - 1; i >= 0; i--) {
    for (let j = next.length - 1; j >= 0; j--) {
      lcs[i]![j] = old[i] === next[j] ? lcs[i + 1]![j + 1]! + 1 : Math.max(lcs[i + 1]![j]!, lcs[i]![j + 1]!)
    }
  }
  const rows: string[] = []
  let i = 0
  let j = 0
  while (i < old.length || j < next.length) {
    if (i < old.length && j < next.length && old[i] === next[j]) {
      i++
      j++
    } else if (i < old.length && (j === next.length || lcs[i + 1]![j]! >= lcs[i]![j + 1]!)) {
      rows.push(`-${old[i++]}`)
    } else {
      rows.push(`+${next[j++]}`)
    }
  }
  return rows
}

export function describe(id: string, before: View, after: View, editor: string, policy: Policy): string | null {
  const reports = (field: string) => policy.fields.has(field)
  const changes: string[] = []
  if (reports('title') && before.title !== after.title) changes.push(`title was "${before.title}"`)
  if (reports('status') && before.status !== after.status) changes.push(`status ${before.status} -> ${after.status}`)
  if (reports('priority') && before.priority !== after.priority) {
    changes.push(`priority ${before.priority ?? 'none'} -> ${after.priority ?? 'none'}`)
  }
  if (reports('parent') && before.parent !== after.parent) changes.push(`moved under ${after.parent ?? 'no parent'}`)
  if (reports('labels')) changes.push(...setChange('labels', before.labels, after.labels))
  if (reports('blockers')) changes.push(...setChange('blocked by', before.blockers, after.blockers))
  if (reports('pieces')) {
    for (const [piece, [title, waits]] of Object.entries(after.pieces)) {
      const was = before.pieces[piece]
      if (!was) changes.push(`piece added ${piece} "${title}"`)
      else changes.push(...setChange(`piece ${piece} waits on`, was[1], waits))
    }
    for (const piece of Object.keys(before.pieces)) {
      if (!(piece in after.pieces)) changes.push(`piece ${piece} closed or moved out`)
    }
  }
  if (reports('notes')) {
    for (const [key, text] of Object.entries(after.notes)) {
      if (!(key in before.notes)) changes.push(`note: ${text.trim()}`)
    }
  }
  let lines: string[] = []
  if (reports('body') && before.body !== after.body) {
    const rows = changedLines(before.body, after.body, policy.max_diff_lines)
    if (!rows) changes.push(`body changed by more than ${policy.max_diff_lines} lines; read it with \`tm task show ${id}\``)
    else if (rows.length) {
      changes.push('body:')
      lines = rows
    }
  }
  if (!changes.length) return null
  return [`Task ${id} "${after.title}" edited by ${editor}: ${changes.join('; ')}`, ...lines].join('\n')
}

function parsePolicy(args: string[]): Policy {
  const policy: Policy = { fields: new Set(allFields), max_diff_lines: 12 }
  for (const arg of args) {
    const [key, value = ''] = arg.split('=', 2)
    if (key === 'max_diff_lines') policy.max_diff_lines = Number(value)
    else if (key === 'fields') policy.fields = new Set(value.split(',').filter(Boolean))
    else throw new Error(`tasks/notice.ts: unknown argument ${arg}`)
  }
  return policy
}

export default (async ({ tm, state, events, args }) => {
  const policy = parsePolicy(args)
  const pending = new Map<string, ReturnType<typeof setTimeout>>()

  const editorName = (editor: string | undefined, sessions: Session[]) => {
    if (!editor || editor === 'person') return 'a person'
    if (editor === 'team-machine') return 'Team Machine'
    const slug = sessions.find((session) => session.id === editor)?.slug
    return slug ? `${slug} (${editor})` : editor
  }

  async function view(task: Task, cwd: string): Promise<{ view: View; pieces: Task[] }> {
    const [details, children] = await Promise.all([
      tm.tasks.show(task.id, { cwd, notes: true }),
      tm.tasks.list({ parent_id: task.id, open: true, field_marks: true }),
    ])
    const pieces = children.filter((piece) => !terminal.has(piece.status ?? 'open'))
    const notes: Record<string, string> = {}
    for (const note of details.notes ?? []) notes[`${note.at}`] = note.text
    return {
      pieces,
      view: {
        title: task.title,
        body: (task as Task & { body?: string }).body ?? '',
        status: task.status ?? 'open',
        priority: task.priority ?? null,
        parent: task.parent_id ?? null,
        labels: sorted(task.labels ?? []),
        blockers: blockers(task.field_marks as Marks),
        pieces: Object.fromEntries(pieces.map((piece) => [piece.id, [piece.title, blockers(piece.field_marks as Marks)]])),
        notes,
      },
    }
  }

  // re-read one claimed task and queue a line when someone else changed it.
  async function check(id: string, cwd: string) {
    const sessions = await tm.sessions.list()
    const task = (await tm.tasks.show(id, { cwd })).task
    const holder = sessions.find((session) => session.id === task.claimed_by && session.local && session.live)
    const extra = task.extra as Record<string, { removed?: boolean } | undefined> | undefined
    const lane = extra?.slots && extra.slots.removed !== true
    const key = `seen:${id}`
    if (!holder || terminal.has(task.status ?? 'open') || lane) return state.delete(key)
    const { view: current, pieces } = await view(task, holder.cwd)
    const seen = state.get<Seen>(key)
    const previous = seen?.session === holder.id ? seen : undefined
    state.put(key, { session: holder.id, updated_at: task.updated_at, view: current, pending: previous?.pending })
    if (!previous || JSON.stringify(previous.view) === JSON.stringify(current)) return

    // the newest write by someone else since the last look; the holder's own edits alone send nothing.
    const changedPieces = pieces.filter((piece) =>
      JSON.stringify(previous.view.pieces[piece.id]) !== JSON.stringify(current.pieces[piece.id]))
    const recent = [task, ...changedPieces].flatMap(editors).filter(([at]) => at > previous.updated_at)
    const others = recent.filter(([, editor]) => editor !== holder.id).sort((a, b) => a[0] - b[0])
    if (recent.length && !others.length) return
    const prefix = `${keyPrefix}${id}:`
    const { withdrawn } = await tm.mail.withdraw(holder.id, prefix)
    const base = withdrawn > 0 && previous.pending ? previous.pending : previous.view
    const text = describe(id, base, current, editorName(others.at(-1)?.[1], sessions), policy)
    if (!text) return state.put(key, { session: holder.id, updated_at: task.updated_at, view: current })
    await tm.mail.send(holder.id, { from: sender, body: text, client_message_id: `${prefix}${task.updated_at}`, notice: 'next_wake' })
    state.put(key, { session: holder.id, updated_at: task.updated_at, view: current, pending: base })
  }

  // a piece edit is news to whoever holds its parent.
  async function onTask(id: string, project: string) {
    const sessions = await tm.sessions.list()
    // a task without a project lives in the global store, readable from any checkout.
    const cwd = sessions.find((session) => session.local && session.live
      && (project === 'global' || session.project_id === project))?.cwd
    if (!cwd) return
    const task = (await tm.tasks.show(id, { cwd })).task
    for (const target of new Set([id, task.parent_id].filter((value): value is string => Boolean(value)))) {
      await check(target, cwd)
    }
  }

  const handle = (event: StandingEvent) => {
    if (event.event !== 'task.updated') return
    const { id, project } = event.payload
    clearTimeout(pending.get(id))
    // a burst of writes to one task settles into one look.
    pending.set(id, setTimeout(() => {
      pending.delete(id)
      onTask(id, project).catch((error) => console.error(`task notice ${id}:`, error))
    }, 2_000))
  }

  try {
    for await (const event of events) handle(event)
  } finally {
    for (const timer of pending.values()) clearTimeout(timer)
  }
}) satisfies StandingScript
