import { defineRule } from 'team-machine'
import type { HookReply, HookScript } from 'team-machine'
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

interface TaskCreate {
  title: string
  body: string | null
  priority: number | null
  parent_id: string | null
  launch_actor_kind: string | null
  actor?: { kind: string; grants: { action: string; scope: unknown }[] }
  sessions?: Session[]
  lanes?: Task[]
  parent?: Task[] | null
  parent_open_children?: number | null
}

function heldBy(task: Task | undefined, session: Session) {
  return !!task && (
    task.claimed_by === session.id ||
    task.assignees.includes(session.id) ||
    (session.slug !== null && task.assignees.includes(session.slug)) ||
    (task.slot_lead != null && (task.slot_lead === session.id || task.slot_lead === session.slug))
  )
}

function checkRationale({ body, priority }: TaskCreate): HookReply | undefined {
  const firstLine = body?.split('\n', 1)[0]?.trim()
  if (!firstLine || !/^(?:why|reason|rationale):\s*\S/i.test(firstLine) || !priority) {
    return {
      decision: 'block',
      say: 'Pass --body "Why: <reason for this task>" and --priority low|med|high|urgent.',
    }
  }
}

const intake: HookScript<TaskCreate> = ({ event: { session, payload } }) => {
  const parentId = payload.parent_id
  const actor = payload.actor
  if (
    !session?.parent ||
    actor?.kind === 'local_cli' ||
    actor?.kind === 'human_device' ||
    actor?.grants?.some(grant => grant.action === 'policy.write' && grant.scope === 'network') ||
    payload.launch_actor_kind === 'local_cli' ||
    payload.launch_actor_kind === 'human_device'
  ) {
    return
  }

  const sessions = payload.sessions ?? []
  const lanes = payload.lanes ?? []
  const [caller, ...parents] = sessions
  if (!caller) return
  const firstParent = parents[0]
  const isExecChild = !!firstParent && caller.exec_origin === firstParent.id
  const principal = isExecChild ? firstParent : caller
  const ancestors = isExecChild ? parents.slice(1) : parents

  let laneIds: string[] = []
  for (const ancestor of ancestors) {
    laneIds = lanes.filter(lane => heldBy(lane, ancestor)).map(lane => lane.id)
    if (!laneIds.length && ancestor.launch_lane) laneIds = [ancestor.launch_lane]
    if (laneIds.length) break
  }
  if (!laneIds.length && principal.launch_lane && sessions.at(-1)?.parent_id) {
    laneIds = [principal.launch_lane]
  }
  if (!laneIds.length) {
    const last = sessions.at(-1)
    if (last?.parent_id) {
      return {
        decision: 'block',
        say: `Could not verify the lane for parent session ${last.parent_id}. Retry from its machine.`,
      }
    }
    return
  }

  const parentPath = payload.parent ?? []
  if (
    (parentId && laneIds.includes(parentId)) ||
    parentPath.some(task => laneIds.includes(task.id) || heldBy(task, principal))
  ) {
    return checkRationale(payload)
  }

  const laneList = laneIds.join(', ')
  let say = `Use --parent ${laneList} (or a group under it) or the ID of a task you claim.`
  if (parentId && parentPath.length === 0) {
    say = `Could not verify ${parentId}. ${say}`
  }

  const title = payload.title.replace(/\s+/g, ' ').trim()
  return {
    decision: 'block',
    say,
    messages: title ? [{ to: session.parent, text: `Pending task proposal\n- ${title}`, next_wake: true }] : [],
  }
}

export const decide: HookScript<TaskCreate> = async (input) => {
  const { parent_id, parent_open_children } = input.event.payload
  const shape = parent_id && parent_open_children != null
    ? treeShape(input.args, parent_id, parent_open_children, 1)
    : undefined
  if (shape?.decision === 'block') return shape
  return (await intake(input)) ?? shape
}

// refuse growing a parent past 20 open children and warn past 10
export default defineRule<'task-create'>((ctx, event) =>
  decide({ event: event as never, args: ['max_children=20', 'group_hint=10'], ctx }),
)
