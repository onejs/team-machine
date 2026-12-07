import { defineRule } from 'team-machine'
import type { HookScript } from 'team-machine'
import { treeShape } from '../lib/tree'

interface Session {
  id: string
  slug: string | null
  parent_id: string | null
  launch_lane: string | null
  exec_origin: string | null
}

interface Task {
  id: string
  title: string
  parent_id: string | null
  claimed_by: string | null
  assignees: string[]
  slot_lead?: string | null
}

interface TaskMutation {
  actor: { kind: string; grants: { action: string; scope: unknown }[] }
  sessions: Session[]
  lanes: Task[]
  targets: Task[][]
  new_parent: Task[] | null
  parent_open_children?: number | null
  change: { patch?: Record<string, unknown>; claim?: boolean; release?: boolean }
}

// a note only appends evidence, so any lane may leave one on any task.
function noteOnly({ patch, claim, release }: TaskMutation['change']) {
  return !!patch && typeof patch.note === 'string' && !claim && !release &&
    Object.entries(patch).every(([key, value]) =>
      key === 'note' || value === null || (Array.isArray(value) && !value.length))
}

function heldBy(task: Task | undefined, session: Session) {
  return !!task && (
    task.claimed_by === session.id ||
    task.assignees.includes(session.id) ||
    (session.slug !== null && task.assignees.includes(session.slug)) ||
    (task.slot_lead != null && (task.slot_lead === session.id || task.slot_lead === session.slug))
  )
}

const access: HookScript<TaskMutation> = ({ event: { payload } }) => {
  const { actor, sessions, lanes, targets, new_parent, change } = payload
  if (targets.some(path => new_parent?.some(parent => parent.id === path[0]?.id))) {
    return { decision: 'block', say: 'Choose a parent outside this task’s own subtree.' }
  }
  if (
    actor.kind === 'local_cli' ||
    actor.kind === 'human_device' ||
    actor.grants.some(grant => grant.action === 'policy.write' && grant.scope === 'network')
  ) return
  if (noteOnly(change)) return

  const [caller, ...parents] = sessions
  if (!caller) return
  const parent = parents[0]
  const isExecChild = !!parent && caller.exec_origin === parent.id
  const principal = isExecChild ? parent : caller
  const ancestors = isExecChild ? parents.slice(1) : parents

  // a session launched to lead its own lane acts within the subtree it holds, wherever its parent sits
  const holds = (task: Task) => heldBy(task, principal) || task.id === principal.launch_lane
  if (
    targets.every(path => path.some(holds)) &&
    (new_parent === null || new_parent.some(holds))
  ) return

  for (const parent of ancestors) {
    const laneIds = lanes.filter(lane => heldBy(lane, parent)).map(lane => lane.id)
    if (!laneIds.length && parent.launch_lane) laneIds.push(parent.launch_lane)
    if (!laneIds.length) continue
    if (targets.every(task => laneIds.some(id =>
      task.slice(1).some(ancestor => ancestor.id === id) &&
      (new_parent === null || new_parent.some(ancestor => ancestor.id === id)),
    ))) return
    return { decision: 'block', say: `Use a task or parent under your lead’s lane (${laneIds.join(', ')}).` }
  }
  const last = sessions.at(-1)
  if (last?.parent_id) {
    return { decision: 'block', say: `Could not verify the lane for parent session ${last.parent_id}. Retry from its machine.` }
  }
}

export const authorize: HookScript<TaskMutation> = async (input) => {
  const { targets, new_parent, parent_open_children } = input.event.payload
  const parent = new_parent?.[0]
  const shape = parent && parent_open_children != null
    ? treeShape(input.args, parent.id, parent_open_children, targets.filter(path => path[0]?.parent_id !== parent.id).length)
    : undefined
  if (shape?.decision === 'block') return shape
  return (await access(input)) ?? shape
}

export default defineRule<'task-update'>((ctx, event) =>
  authorize({ event: event as never, args: ['max_children=20', 'group_hint=10'], ctx }),
)
