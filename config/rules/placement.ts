import { defineRule } from 'team-machine'
import { diskWaitReason } from './window'
export type Load = {
  sampled_at_ms?: number
  cores: number
  cpu_idle_percent?: number
  memory_pressure?: string
  memory_available_bytes?: number
  live_sessions?: number
  active_sessions?: number
  active_remote_sessions?: number
  remote_sessions_by_host?: Record<string, number>
  io_stalled_processes?: number
  windows?: {
    heavy_held: number
    heavy_waiting: number
    heavy_reserved_cores?: number
    heavy_waiting_cores?: number
  }
}

export type Machine = {
  machine_id: string
  label: string
  online: boolean
  last_seen_ms: number
  load?: Load
}

export type Capacity = {
  cores: number
  load_per_core: number
  free_gib: number
  idle_cores?: number
}

export type Target = {
  label: string
  hosts: { host: string; capacity: Capacity | null }[] | null
}

export type PlacementState = {
  observed_at_ms: number
  machines: Machine[]
  policies: Record<string, { placement: 'pool' | 'last_resort' | 'explicit' | 'excluded' }>
  execution_targets: Record<string, Target>
}

export type PlacementRequest = {
  source_machine_id: string
  explicit_machine?: string
  execution_target?: string
  repository?: string
  project?: { from_worktree?: boolean }
  worktree?: string
  in_place: boolean
  unattached_worktree?: boolean
  staffing?: boolean
  replacement?: boolean
  requires_local_shell?: boolean
}

export type Verdict = {
  decision: 'allow' | 'prefer' | 'deny'
  reason: string
  score?: number
  remaining_seats?: number
}

const SAMPLE_AGE_MS = 90_000
const MIN_LOCAL_IDLE_PERCENT = 10
const MIN_REMOTE_IDLE_PERCENT = 5
const MAX_HEAVY_QUEUE = 6
const MIN_BUILDER_IDLE_CORES = 4
const MIN_BUILDER_FREE_GIB = 40
const MAX_BUILDER_LOAD_PER_CORE = 1.5

function evaluateLocal(machine: Machine, load: Load, replacingHere: boolean): Verdict {
  const idle = load.cpu_idle_percent ?? 0
  if (idle < MIN_LOCAL_IDLE_PERCENT && !replacingHere) {
    return { decision: 'deny', reason: `Machine needs ${MIN_LOCAL_IDLE_PERCENT}% idle CPU for a local shell` }
  }
  if ((load.windows?.heavy_waiting ?? 0) >= MAX_HEAVY_QUEUE && !replacingHere) {
    return {
      decision: 'deny',
      reason: `${load.windows?.heavy_waiting} heavy jobs are already waiting`,
      score: 0,
    }
  }
  const active = load.active_sessions ?? load.live_sessions ?? 0
  const sessions = Math.max(0, active - (load.active_remote_sessions ?? 0) - Number(replacingHere))
  const seatCap = Math.max(4, Math.floor(load.cores * 1.5))
  const remaining = Math.max(0, seatCap - sessions)
  if (remaining === 0) {
    return { decision: 'deny', reason: `${machine.label} reached its ${seatCap}-session limit`, score: 0, remaining_seats: 0 }
  }
  const held = (load.windows?.heavy_reserved_cores ?? 0) + (load.windows?.heavy_waiting_cores ?? 0)
  const free = Math.max(0, Math.min(load.cores * idle / 100, load.cores - held))
  const score = free + remaining * 2
  return {
    decision: 'allow',
    reason: `${machine.label} has ${idle.toFixed(0)}% idle CPU and ${remaining} open seats`,
    score,
    remaining_seats: remaining,
  }
}

function evaluateTarget(load: Load, targetName: string, target: Target, request: PlacementRequest, replacingHere: boolean): Verdict {
  if (request.requires_local_shell) {
    return { decision: 'deny', reason: 'requested runner requires a local shell', score: 0 }
  }
  if ((load.cpu_idle_percent ?? 0) < MIN_REMOTE_IDLE_PERCENT && !replacingHere) {
    return { decision: 'deny', reason: `Machine needs ${MIN_REMOTE_IDLE_PERCENT}% idle CPU to host an agent` }
  }
  const hosts = target.hosts ?? []
  const capacities = hosts.map((entry) => entry.capacity).filter((cap): cap is Capacity => cap !== null)
  if (hosts.length > 0 && capacities.length === 0) {
    return { decision: 'deny', reason: `${targetName} has no reachable builder capacity`, score: 0 }
  }
  const best = capacities
    .filter((cap) => cap.free_gib >= MIN_BUILDER_FREE_GIB && cap.load_per_core <= MAX_BUILDER_LOAD_PER_CORE)
    .sort((a, b) => (b.idle_cores ?? b.cores) - (a.idle_cores ?? a.cores))[0]
  if (hosts.length > 0 && !best) {
    return { decision: 'deny', reason: `${targetName} builders are saturated or low on disk`, score: 0 }
  }
  const idleCores = best ? (best.idle_cores ?? Math.max(0, best.cores - best.load_per_core * best.cores)) : MIN_BUILDER_IDLE_CORES
  if (hosts.length > 0 && idleCores < MIN_BUILDER_IDLE_CORES) {
    return { decision: 'deny', reason: `${targetName} has fewer than ${MIN_BUILDER_IDLE_CORES} idle cores`, score: 0 }
  }
  const score = Math.max(1, idleCores * 4 - (best?.load_per_core ?? 0) * 10)
  return {
    decision: request.in_place && request.unattached_worktree ? 'prefer' : 'allow',
    reason: `${targetName} is healthy (${idleCores.toFixed(0)} idle cores)`,
    score,
  }
}

export function decidePlacement(state: PlacementState, request: PlacementRequest) {
  const machines: Record<string, Record<string, Verdict>> = {}
  for (const machine of state.machines) {
    const policy = state.policies[machine.machine_id]?.placement
    const explicit = request.explicit_machine
      && (request.explicit_machine.toLowerCase() === machine.machine_id.toLowerCase()
        || request.explicit_machine.toLowerCase() === machine.label.toLowerCase())
    const load = machine.load
    const reason = machineRefusal(machine, state, explicit ? undefined : policy)
    const denied: Verdict = { decision: 'deny', reason: reason ?? 'Machine load sample is unavailable' }
    const replacingHere = request.replacement === true && request.source_machine_id === machine.machine_id
    const shells: Record<string, Verdict> = {
      local: load && !reason ? evaluateLocal(machine, load, replacingHere) : denied,
    }
    for (const [name, target] of Object.entries(state.execution_targets)) {
      shells[name] = load && !reason ? evaluateTarget(load, name, target, request, replacingHere) : denied
    }
    machines[machine.machine_id] = shells
  }
  return { machines }
}

function machineRefusal(machine: Machine, state: PlacementState, policy?: PlacementState['policies'][string]['placement']): string | undefined {
  if (policy === 'excluded') return `${machine.label} is excluded from automatic placement`
  if (policy === 'explicit') return `${machine.label} requires explicit --machine selection`
  if (!machine.online) return `${machine.label} is offline`
  const load = machine.load
  if (!load || load.cores <= 0 || state.observed_at_ms - (load.sampled_at_ms ?? machine.last_seen_ms) > SAMPLE_AGE_MS) {
    return 'Machine load sample is unavailable'
  }
  if (load.memory_pressure === 'critical') return 'Machine is under critical memory pressure'
  return diskWaitReason(load.cores, load.io_stalled_processes)
}

export default defineRule<'placement'>((ctx, request) =>
  decidePlacement(ctx.state as PlacementState, request as PlacementRequest),
)
