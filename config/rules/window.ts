import { defineRule } from 'team-machine'
export type WindowObservation = {
  machine_id: string
  label: string
  load: {
    cores: number
    io_stalled_processes?: number
  }
}

export type WindowState = {
  observed_at_ms: number
  machines: WindowObservation[]
}

export type WindowRequest = {
  operation: 'window'
  profile: string | null
  include_quiet?: boolean
  include_governor_recovery?: boolean
  include_session_limit?: boolean
  include_window_limits?: boolean
}

export type WindowActivity = {
  grants: ({ kind?: string } | null)[]
  pending?: ({ kind?: string } | null)[]
  disk_pressure?: boolean
}

// the governor resumes paused work once a host is this idle
const RECOVERY_IDLE_PERCENT = 20

export function diskWaitLimit(cores: number): number {
  return Math.max(3, Math.floor(cores / 8))
}

export function diskWaitReason(cores: number, stalled = 0): string | undefined {
  if (stalled > diskWaitLimit(cores)) return `${stalled} processes are stalled in disk wait`
}

export function decideWindow(state: WindowState, request: WindowRequest) {
  const machines: Record<string, Record<string, unknown>> = {}
  for (const machine of state.machines) {
    const reason = diskWaitReason(machine.load.cores, machine.load.io_stalled_processes)
    const entry: Record<string, unknown> = {
      decision: reason ? 'wait' : 'allow',
      reason: reason ?? 'Disk wait is within heavy-work limits',
      heavy_idle_percent: 0,
    }
    if (request.include_quiet) {
      entry.quiet = { decision: 'allow', reason: 'machine policy admits quiet windows' }
    }
    if (request.include_governor_recovery) {
      entry.governor_recovery_idle_percent = RECOVERY_IDLE_PERCENT
    }
    if (request.include_session_limit) {
      entry.max_sessions = null
    }
    if (request.include_window_limits) {
      entry.maximum_io_stalled_processes = diskWaitLimit(machine.load.cores)
    }
    machines[machine.machine_id] = entry
  }
  return { machines }
}

export function decideWindowBackground(
  state: WindowActivity,
  request: { operation: 'quiet_defer' | 'maintenance' },
) {
  const maintenance = request.operation === 'maintenance'
  const quiet = state.grants.some((entry) => entry?.kind === 'quiet')
    || (maintenance && !!state.pending?.some((entry) => entry?.kind === 'quiet'))
  const pressure = maintenance && state.disk_pressure === true
  if (quiet && !pressure) {
    return { decision: 'wait', reason: 'quiet window active' }
  }
  return {
    decision: 'allow',
    reason: pressure ? 'disk pressure needs maintenance' : 'quiet window is clear',
    pressure,
    deadline_seconds: pressure ? 120 : 30,
    launcher: pressure ? ['nice', '-n', '19'] : ['taskpolicy', '-b'],
  }
}

export default defineRule<'window'>((ctx, request) =>
  request.operation === 'window'
    ? decideWindow(ctx.state as WindowState, request as WindowRequest)
    : decideWindowBackground(ctx.state as WindowActivity, request as { operation: 'quiet_defer' | 'maintenance' }),
)
