import { defineRule } from 'team-machine'
import { IDLE_ALERT_SETTINGS } from './fleet-idle'
export type GovernorClocks = {
  sustained_start_ms: number | null
  recovery_start_ms: number | null
  last_cleared_ms: number | null
  last_action_ms: number | null
  was_under_floor: boolean
}

export type GovernorCandidate = {
  root_pid: number
  root_age_secs: number
  cpu_percent: number
  deadline_bound: boolean
  holds_shared_lock: boolean
}

export type PausedJob = {
  root_pid: number
  paused_at_ms: number
  cpu_percent: number | null
  deadline_bound: boolean
}

export type GovernorMachine = {
  machine_id: string
  label: string
  online: boolean
  last_seen_ms: number
  cpu_idle_percent: number | null
}

export type GovernorState = {
  observed_at_ms: number
  machine_id: string
  local_idle_percent: number
  cores: number
  quiet_held: boolean
  builder_only: boolean
  paused_count: number
  clocks: GovernorClocks
  machines: GovernorMachine[]
  jobs: { paused: PausedJob[]; candidates: GovernorCandidate[] } | null
}

const IDLE_FLOOR = 10
const RECOVERY_IDLE = IDLE_FLOOR + 10
const PEER_IDLE_FLOOR = 60
const PEER_FRESH_MS = 60_000
const SUSTAINED_MS = 180_000
const HOT_CPU_PERCENT = 1

export function decideGovernor(state: GovernorState) {
  const now = state.observed_at_ms
  const idle = state.local_idle_percent
  const underFloor = state.quiet_held || (!state.builder_only && idle < IDLE_FLOOR)
  const clocks = { ...state.clocks }
  const base = {
    thresholds: {
      idle_floor_percent: IDLE_FLOOR,
      peer_idle_floor_percent: PEER_IDLE_FLOOR,
      sustained_window_seconds: SUSTAINED_MS / 1000,
    },
    stop_on_resume_error: !underFloor,
    decision: 'hold' as 'hold' | 'observe_jobs' | 'apply',
    reason: 'No governor action is due',
    clocks,
    inspect_candidates: false,
    resume: [] as { root_pid: number; reason: string }[],
    pause: null as { root_pid: number; reason: string } | null,
    peer: null as GovernorMachine | null,
  }

  if (!underFloor && state.paused_count === 0) {
    clocks.sustained_start_ms = null
    clocks.was_under_floor = false
    return { ...base, reason: 'No held jobs or CPU pressure' }
  }

  const start = clocks.sustained_start_ms ?? now
  const pauseDue = underFloor && (state.quiet_held || (now - start >= SUSTAINED_MS
    && (clocks.last_action_ms === null || now - clocks.last_action_ms >= SUSTAINED_MS)))
  if (!state.jobs) {
    return { ...base, decision: 'observe_jobs' as const, reason: 'Observe governor-owned jobs', inspect_candidates: pauseDue }
  }

  if (!underFloor) {
    clocks.sustained_start_ms = null
    if (clocks.was_under_floor) clocks.last_cleared_ms = now
    clocks.was_under_floor = false
    const recoveredSince = clocks.recovery_start_ms ??= now
    if (idle < RECOVERY_IDLE) return { ...base, reason: 'CPU recovery margin is unavailable' }
    const sustained = now - recoveredSince >= SUSTAINED_MS
    let headroom = idle - RECOVERY_IDLE
    const paused = [...state.jobs.paused].sort((a, b) => a.paused_at_ms - b.paused_at_ms || a.root_pid - b.root_pid)
    for (const job of paused) {
      const share = job.cpu_percent !== null && state.cores > 0 ? job.cpu_percent / state.cores : Infinity
      if (share > headroom && (base.resume.length > 0 || !sustained)) continue
      base.resume.push({ root_pid: job.root_pid, reason: `recovery: ${idle.toFixed(1)}% idle` })
      headroom -= share
    }
    return base.resume.length ? { ...base, decision: 'apply' as const, reason: 'Resume jobs that fit recovery headroom' } : base
  }

  clocks.sustained_start_ms = start
  clocks.recovery_start_ms = null
  clocks.was_under_floor = true
  const protectDeadlines = !state.quiet_held && idle >= IDLE_FLOOR / 2
  if (protectDeadlines) {
    base.resume = state.jobs.paused.filter((job) => job.deadline_bound).map((job) => ({
      root_pid: job.root_pid,
      reason: `deadline-bound job released above the danger line: ${idle.toFixed(1)}% idle`,
    }))
  }
  if (pauseDue) {
    const eligible = state.jobs.candidates
      .filter((job) => !(job.deadline_bound && protectDeadlines)
        && job.cpu_percent >= HOT_CPU_PERCENT && (state.quiet_held || !job.holds_shared_lock))
      .sort((a, b) => Number(a.deadline_bound) - Number(b.deadline_bound)
        || a.root_age_secs - b.root_age_secs || b.root_pid - a.root_pid)
    const job = eligible[0]
    if (job) {
      base.pause = {
        root_pid: job.root_pid,
        reason: state.quiet_held
          ? 'outside the window for a held quiet measurement'
          : `after ${Math.floor((now - start) / 1000)}s below the idle floor`,
      }
      base.peer = state.machines
        .filter((peer) => peer.machine_id !== state.machine_id && peer.online
          && now - peer.last_seen_ms <= PEER_FRESH_MS && (peer.cpu_idle_percent ?? 0) >= PEER_IDLE_FLOOR)
        .sort((a, b) => (b.cpu_idle_percent ?? 0) - (a.cpu_idle_percent ?? 0))[0] ?? null
    }
  }
  if (base.resume.length || base.pause) {
    return {
      ...base,
      decision: 'apply' as const,
      reason: state.quiet_held ? 'Isolate the held timing window' : 'Relieve sustained CPU pressure',
    }
  }
  return { ...base, reason: pauseDue ? 'No eligible hot job' : 'CPU pressure has not been sustained' }
}

export default defineRule<'governor'>((ctx, request) => {
  const decision = decideGovernor(ctx.state as GovernorState)
  return request.include_idle_alert_settings ? { ...decision, idle_alert_settings: IDLE_ALERT_SETTINGS } : decision
})
