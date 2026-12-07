import type { MachineRow, SessionRow } from '~/features/tm/zeroSchema'
import { isLive } from '~/features/tm/sessionView'
import { machineCpuIdle } from '../overviewModel'
import { sessionDisplaySlug } from '../workspaceModel'

export type SessionPlacementTarget = {
  id: string
  title: string
}

// every session id in the subtree rooted at rootId, so Reparent never offers a
// target the daemon would reject as a cycle (the daemon re-validates; this
// just keeps the picker honest).
export function descendantSessionIds(rootId: string, sessions: readonly SessionRow[]): Set<string> {
  const childrenByParentId = new Map<string, string[]>()
  for (const session of sessions) {
    const parent = session.parent_id?.trim()
    if (!parent) continue
    const children = childrenByParentId.get(parent)
    if (children) children.push(session.id)
    else childrenByParentId.set(parent, [session.id])
  }
  const descendants = new Set<string>()
  const pending = [rootId]
  while (pending.length) {
    const children = childrenByParentId.get(pending.pop()!)
    if (!children) continue
    for (const child of children) {
      if (child === rootId || descendants.has(child)) continue
      descendants.add(child)
      pending.push(child)
    }
  }
  return descendants
}

export function closeSessionChildren(rootId: string, sessions: readonly SessionRow[]) {
  const live = sessions.filter(isLive)
  const all = descendantSessionIds(rootId, live).size
  const machineId = sessions.find((session) => session.id === rootId)?.machine_id
  const stopped = descendantSessionIds(rootId, live.filter((session) => session.machine_id === machineId)).size
  return {
    count: all,
    message: all === stopped
      ? `This will also stop ${stopped} child ${stopped === 1 ? 'session' : 'sessions'}.`
      : `This session has ${all} child ${all === 1 ? 'session' : 'sessions'}. Closing it will stop ${stopped} on its machine.`,
  }
}

// parent candidates for a session: every live non-summarizer row except itself
// and its own subtree, most recently active first.
export function organizeCandidateTargets(
  session: SessionRow,
  sessions: readonly SessionRow[]
): SessionPlacementTarget[] {
  const descendants = descendantSessionIds(session.id, sessions)
  return sessions
    .filter(
      (candidate) =>
        candidate.id !== session.id &&
        !descendants.has(candidate.id) &&
        candidate.kind !== 'summarizer' &&
        candidate.exited_at_ms == null &&
        candidate.state !== 'exited'
    )
    .sort((a, b) => (b.last_state_change_ms ?? 0) - (a.last_state_change_ms ?? 0))
    .map((candidate) => ({ id: candidate.id, title: sessionDisplaySlug(candidate) }))
}


function roundedCpuPercent(machine: MachineRow): number | null {
  const idle = machineCpuIdle(machine)
  return idle === null ? null : Math.round(100 - idle)
}

export function sameMachineMoveTargets(
  prev: readonly MachineRow[],
  next: readonly MachineRow[],
  excludeMachineId?: string | null,
): boolean {
  if (prev === next) return true
  let i = 0
  let j = 0
  while (true) {
    while (i < prev.length && (!prev[i]!.online || prev[i]!.machine_id === excludeMachineId)) i++
    while (j < next.length && (!next[j]!.online || next[j]!.machine_id === excludeMachineId)) j++
    if (i >= prev.length || j >= next.length) return i >= prev.length && j >= next.length
    const a = prev[i++]!
    const b = next[j++]!
    if (a.machine_id !== b.machine_id) return false
    if ((a.label || a.machine_id) !== (b.label || b.machine_id)) return false
    if (roundedCpuPercent(a) !== roundedCpuPercent(b)) return false
  }
}

export function machineMoveTargets(
  machines: readonly MachineRow[],
  sessions: readonly SessionRow[],
): SessionPlacementTarget[] {
  return machines
    .filter((machine) => machine.online && sessions.some((session) => session.machine_id !== machine.machine_id))
    .map((machine) => {
      const label = machine.label || machine.machine_id
      const cpu = roundedCpuPercent(machine)
      return {
        id: machine.machine_id,
        title: cpu === null ? label : `${label}, ${cpu}% CPU`,
      }
    })
}
