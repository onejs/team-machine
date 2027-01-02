import type { MachineLaunchAdmission, MachineRow, ProjectRow, SessionRow, WorktreeRow } from '~/features/tm/zeroSchema'
import { isLive } from '~/features/tm/sessionView'
import { primaryProjectTree } from '~/interface/tm/mobile/groupSessions'
import {
  isInternalDashboardSession,
  isLaunchMachineListed,
  machineCpuIdle,
  machineDiskFreeBytes,
  machineMemoryAvailableBytes,
} from '~/interface/tm/overviewModel'

// one card in the create-sheet machine picker. `id` is the machine id; the remapped
// project/tree point at THAT machine's checkout of the chosen project, so selecting a
// card retargets the spawn there (POST /api/worktrees/{id}/spawn routes to the tree's
// owning machine). a machine with no checkout of the project is a disabled "no checkout"
// card.
export type MachineCardOption = {
  id: string
  label: string
  detail: string
  agentCount: number
  disabled: boolean
  warning?: string
  isSelf: boolean
  cpuIdlePercent: number | null
  cores?: number | null
  placement?: MachineLaunchAdmission['placement']
  batteryPercent?: number | null
  memoryAvailableBytes?: number | null
  diskFreeBytes?: number | null
  projectId?: string
  treeId?: string
}

export type MachineLaunchNotice = { status: 'warn' | 'deny'; reason: string }

export function machineLaunchNotice(machine?: MachineCardOption): MachineLaunchNotice | undefined {
  if (machine?.disabled) return { status: 'deny', reason: machine.detail }
  if (machine?.warning) return { status: 'warn', reason: machine.warning }
}

export function defaultLaunchMachineId(
  machines: readonly MachineCardOption[],
  preferredId?: string,
): string | undefined {
  return machines.find((machine) => machine.id === preferredId)?.disabled
    ? machines.find((machine) => !machine.disabled)?.id
    : preferredId
}

// one reading differs from the next by about 20 points, so a sheet keeps its machine until another is clearly freer.
const SWITCH_CORES = 4

// the machine Auto starts a new chat on: the most free cores among the machines that take automatic work, a
// last-resort machine only when no other can. agents mostly wait, so each costs a quarter core.
export function autoLaunchMachineId(
  machines: readonly MachineCardOption[],
  preferredId?: string,
  currentId?: string,
): string | undefined {
  const free = (machine: MachineCardOption) =>
    (machine.cores ?? 0) * (machine.cpuIdlePercent ?? 0) / 100 - machine.agentCount / 4
  const tier = (machine: MachineCardOption) =>
    Number(machine.placement === 'last_resort') * 2 + Number(!!machine.warning)
  const open = machines
    .filter((machine) => !machine.disabled && machine.cores && machine.cpuIdlePercent != null
      && machine.placement !== 'explicit' && machine.placement !== 'excluded')
    .sort((a, b) => tier(a) - tier(b) || free(b) - free(a))
  const best = open[0]
  if (!best) return defaultLaunchMachineId(machines, preferredId)
  const current = open.find((machine) => machine.id === currentId)
  return current && tier(current) === tier(best) && free(best) - free(current) < SWITCH_CORES ? current.id : best.id
}

// find the same project's checkout on a given machine: the row already on that machine
// wins; otherwise match by shared root_commit (the durable cross-machine identity — the
// same definition capacity placement uses, see ProjectIdentity in src/projects.rs and
// docs/placement.md), then fall back to same name. returns undefined when that machine
// has no checkout.
function projectOnMachine(
  base: ProjectRow,
  machineId: string,
  projects: readonly ProjectRow[]
): ProjectRow | undefined {
  if (base.machine_id === machineId) return base
  if (base.root_commit) {
    const byCommit = projects.find(
      (p) => p.machine_id === machineId && !!p.root_commit && p.root_commit === base.root_commit
    )
    if (byCommit) return byCommit
  }
  return projects.find((p) => p.machine_id === machineId && p.name === base.name)
}

// the "New chat in..." menu shows one row per project NAME: the same repo checked out
// on several machines dedupes to one entry (the in-sheet machine picker is where you
// choose which machine runs it). keyed by name — the same equivalence projectOnMachine
// uses for remapping (root_commit can differ across clones of one repo, e.g. shallow
// clones). the self machine's row wins so the default target stays local; a project
// that exists only on a peer keeps its peer row.
export function dedupeProjectsAcrossMachines(
  projects: readonly ProjectRow[],
  machines: readonly MachineRow[]
): ProjectRow[] {
  const selfId = machines.find((m) => m.role === 'self')?.machine_id
  const byName = new Map<string, ProjectRow>()
  for (const project of projects) {
    const existing = byName.get(project.name)
    if (!existing || (selfId && project.machine_id === selfId && existing.machine_id !== selfId)) {
      byName.set(project.name, project)
    }
  }
  return [...byName.values()]
}

// retain known checkouts and live-session hosts across a federation flap.
export function machinePickerOptions(
  baseProjectId: string | undefined,
  projects: readonly ProjectRow[],
  worktrees: readonly WorktreeRow[],
  machines: readonly MachineRow[],
  sessions: readonly SessionRow[] = [],
  currentMachineId?: string,
): MachineCardOption[] {
  const base = projects.find((p) => p.project_id === baseProjectId)
  const liveCounts = new Map<string, number>()
  for (const session of sessions) {
    const id = session.machine_id
    if (!id || !isLive(session)) continue
    liveCounts.set(id, (liveCounts.get(id) ?? 0) + Number(!isInternalDashboardSession(session)))
  }
  const cards: MachineCardOption[] = []
  for (const machine of machines) {
    const id = machine.machine_id
    const current = id === currentMachineId
    const agentCount = liveCounts.get(id) ?? 0
    const hasLiveSessions = liveCounts.delete(id)
    const project = base && projectOnMachine(base, id, projects)
    if (!current && (!base || (!project && !isLaunchMachineListed(machine.online, Number(hasLiveSessions))))) continue
    const admission = machine.launch_admission
    const status = {
      id,
      label: machine.label,
      isSelf: machine.role === 'self',
      cpuIdlePercent: machineCpuIdle(machine),
      cores: machine.cores,
      placement: admission?.placement,
      batteryPercent: machine.battery_percent,
      memoryAvailableBytes: machineMemoryAvailableBytes(machine),
      diskFreeBytes: machineDiskFreeBytes(machine),
    }
    const tree = primaryProjectTree(project, worktrees)
    const refusal = !machine.online ? 'offline'
      : admission?.status === 'deny' ? admission.reason
      : project && !project.git_root && !project.root_commit ? 'checkout unreadable'
      : base && !tree ? 'no checkout' : undefined
    cards.push({
      ...status,
      agentCount,
      detail: refusal ?? (agentCount === 1 ? '1 agent' : `${agentCount} agents`),
      disabled: !!refusal,
      warning: !refusal && admission?.status === 'warn' ? admission.reason : undefined,
      projectId: project?.project_id,
      treeId: tree?.worktree_id,
    })
  }
  for (const id of liveCounts.keys()) {
    if (!base && id !== currentMachineId) continue
    cards.push({ id, label: id, detail: 'offline', agentCount: liveCounts.get(id) ?? 0, disabled: true, isSelf: false,
      cpuIdlePercent: null, memoryAvailableBytes: null, diskFreeBytes: null })
  }
  return cards.sort((a, b) => Number(b.isSelf) - Number(a.isSelf) || a.label.localeCompare(b.label))
}

// create-sheet machine order: machines you actually spawn on, then pro/air
// boxes, then everything else. no-checkout cards stay at the end so they do
// not sit in the middle of the scroller. recents are device-local, same
// pattern as launch-target recents.
export function orderMachineCards<T extends { id: string; label: string; disabled?: boolean }>(
  cards: readonly T[],
  recentIds: readonly string[] = [],
): T[] {
  const byId = new Map(cards.map((card) => [card.id, card]))
  const seen = new Set<string>()
  const ordered: T[] = []
  for (const id of recentIds) {
    const card = byId.get(id)
    if (!card || card.disabled || seen.has(id)) continue
    seen.add(id)
    ordered.push(card)
  }
  const rest = cards.filter((card) => !seen.has(card.id))
  rest.sort((a, b) => {
    const disabled = Number(!!a.disabled) - Number(!!b.disabled)
    if (disabled) return disabled
    const preferred = preferredMachineRank(a.label) - preferredMachineRank(b.label)
    if (preferred) return preferred
    return a.label.localeCompare(b.label)
  })
  return [...ordered, ...rest]
}

function preferredMachineRank(label: string): number {
  const name = label.trim().toLowerCase()
  if (name.startsWith('pro')) return 0
  if (name.startsWith('air')) return 1
  return 2
}
