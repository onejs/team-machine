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
  command?: boolean
  classified?: boolean
  // a default-priority grant is distinct from running outside a window
  priority: number | null
}

export type PausedJob = {
  root_pid: number
  yield_to_queue?: boolean
  paused_at_ms: number
  cpu_percent: number | null
  deadline_bound: boolean
}

export type GovernorState = {
  observed_at_ms: number
  local_idle_percent: number
  cores: number
  quiet_held: boolean
  quiet_waiting: boolean
  waiting_cores?: number | null
  heavy_idle_percent?: number | null
  builder_only: boolean
  paused_count: number
  clocks: GovernorClocks
  jobs: { paused: PausedJob[]; candidates: GovernorCandidate[] } | null
}

type Action = { root_pid: number; reason: string; yield_to_queue?: boolean }

const IDLE_FLOOR = 10
const RECOVERY_IDLE = IDLE_FLOOR + 10
const WARN_MS = 60_000
const SUSTAINED_MS = 180_000
// a full machine dips above its floor for a few seconds at a time. only a longer dip ends the stretch.
const DIP_MS = 60_000
const HOT_CPU_PERCENT = 1
const COMMAND_GRACE_SECS = 30
const COMMAND_CPU_PERCENT = 50

export function decideGovernor(state: GovernorState) {
  const now = state.observed_at_ms
  const idle = state.local_idle_percent
  const underFloor = state.quiet_held || (!state.builder_only && idle < IDLE_FLOOR)
  const quietSoon = state.quiet_waiting && !state.quiet_held
  // leave enough idle cpu for the smallest queued request above the host's floor.
  const admissionFloor = !state.builder_only && !state.quiet_held && state.waiting_cores != null && state.cores > 0
    ? Math.max(IDLE_FLOOR, (state.heavy_idle_percent ?? 0) + 100 * state.waiting_cores / state.cores)
    : 0
  const queuePressure = idle < admissionFloor
  const clocks = { ...state.clocks }
  const base = {
    thresholds: {
      idle_floor_percent: IDLE_FLOOR,
      sustained_window_seconds: SUSTAINED_MS / 1000,
    },
    stop_on_resume_error: !underFloor,
    decision: 'hold' as 'hold' | 'observe_jobs' | 'apply',
    reason: 'No governor action is due',
    clocks,
    inspect_candidates: false,
    resume: [] as Action[],
    pause: null as Action | null,
    warn: [] as Action[],
  }

  if (!underFloor) {
    if (clocks.was_under_floor) clocks.last_cleared_ms = now
    clocks.was_under_floor = false
    if (clocks.last_cleared_ms === null || now - clocks.last_cleared_ms >= DIP_MS) clocks.sustained_start_ms = null
  }
  if (!underFloor && !quietSoon && !queuePressure && state.paused_count === 0) {
    return { ...base, reason: 'No held jobs or CPU pressure' }
  }

  const start = clocks.sustained_start_ms ?? now
  const pauseDue = underFloor && (state.quiet_held || (now - start >= SUSTAINED_MS
    && (clocks.last_action_ms === null || now - clocks.last_action_ms >= SUSTAINED_MS)))
  const warnDue = !state.quiet_held && (quietSoon || (underFloor && now - start >= WARN_MS))
  if (!state.jobs) {
    return { ...base, decision: 'observe_jobs' as const, reason: 'Observe governor-owned jobs', inspect_candidates: queuePressure || pauseDue || warnDue }
  }
  const { paused } = state.jobs
  const running = state.jobs.candidates.filter(job =>
    !job.command || state.quiet_held || job.root_age_secs >= COMMAND_GRACE_SECS)
  // a queued window is competition even when only one job is running.
  if (queuePressure) {
    const command = running.filter(job => job.command && job.priority === null
      && !job.holds_shared_lock && !job.deadline_bound && job.cpu_percent >= COMMAND_CPU_PERCENT)
      .sort((a, b) => b.cpu_percent - a.cpu_percent)[0]
    if (command) {
      const reason = `heavy work queued with ${idle.toFixed(1)}% idle below ${admissionFloor}%`
      clocks.recovery_start_ms = null
      return { ...base, decision: 'apply' as const, reason, pause: { root_pid: command.root_pid, reason, yield_to_queue: true } }
    }
  }
  const candidates = running.filter(job => job.classified !== false)
  // a lone hot job is the load itself: with no quiet window to protect and no
  // second job competing, pausing it frees nothing for anyone.
  const loneJob = !state.quiet_held && !quietSoon
    && candidates.filter((job) => job.cpu_percent >= HOT_CPU_PERCENT && !job.holds_shared_lock).length <= 1
  // pause order: lower priority first, deadline-bound work last within a priority, then the youngest job.
  const eligible = (quiet: boolean, protectDeadlines: boolean) => candidates
    .filter((job) => !(job.deadline_bound && protectDeadlines)
      && job.cpu_percent >= HOT_CPU_PERCENT && (quiet || !job.holds_shared_lock))
    .sort((a, b) => (a.priority ?? 0) - (b.priority ?? 0) || Number(a.deadline_bound) - Number(b.deadline_bound)
      || a.root_age_secs - b.root_age_secs || b.root_pid - a.root_pid)
  // warn only the one job that pauses next, so a stretch of pressure moves one job at a time
  // instead of sending every agent to the same suggested Mac at once.
  const warnNext = (protectDeadlines: boolean, pausing: number | undefined) => {
    if (!warnDue || loneJob) return []
    const next = eligible(quietSoon, protectDeadlines && !quietSoon).filter((job) => job.root_pid !== pausing)
    const reason = quietSoon
      ? 'a quiet measurement window is queued on this machine, and heavy work outside it pauses while it runs'
      : `this machine has been under its ${IDLE_FLOOR}% CPU idle floor for ${Math.floor((now - start) / 1000)}s; `
        + `the governor pauses one heavy job after ${SUSTAINED_MS / 1000}s and another every ${SUSTAINED_MS / 1000}s after`
    return next.slice(0, 1).map((job) => ({ root_pid: job.root_pid, reason }))
  }

  if (!underFloor) {
    base.warn = warnNext(true, undefined)
    if (idle >= RECOVERY_IDLE) {
      const recoveredSince = clocks.recovery_start_ms ??= now
      const sustained = now - recoveredSince >= SUSTAINED_MS
      let headroom = idle - RECOVERY_IDLE
      for (const job of [...paused].sort((a, b) => a.paused_at_ms - b.paused_at_ms || a.root_pid - b.root_pid)) {
        const share = job.cpu_percent !== null && state.cores > 0 ? job.cpu_percent / state.cores : Infinity
        if (job.yield_to_queue && admissionFloor && headroom + RECOVERY_IDLE - share < admissionFloor) continue
        if (share > headroom && (base.resume.length > 0 || !sustained)) continue
        base.resume.push({ root_pid: job.root_pid, reason: `recovery: ${idle.toFixed(1)}% idle` })
        headroom -= share
      }
    } else clocks.recovery_start_ms = null
    if (base.resume.length) return { ...base, decision: 'apply' as const, reason: 'Resume jobs that fit recovery headroom' }
    if (base.warn.length) return { ...base, decision: 'apply' as const, reason: 'Warn the jobs a queued quiet window will pause' }
    return { ...base, reason: idle < RECOVERY_IDLE ? 'CPU recovery margin is unavailable' : base.reason }
  }

  clocks.sustained_start_ms = start
  clocks.recovery_start_ms = null
  clocks.was_under_floor = true
  const protectDeadlines = !state.quiet_held && idle >= IDLE_FLOOR / 2
  if (protectDeadlines) {
    base.resume = paused.filter((job) => job.deadline_bound).map((job) => ({
      root_pid: job.root_pid,
      reason: `deadline-bound job released above the danger line: ${idle.toFixed(1)}% idle`,
    }))
  }
  const job = pauseDue && !loneJob ? eligible(state.quiet_held, protectDeadlines)[0] : undefined
  if (job) {
    base.pause = {
      root_pid: job.root_pid,
      reason: state.quiet_held
        ? 'outside the window for a held quiet measurement'
        : `after ${Math.floor((now - start) / 1000)}s below the idle floor`,
    }
  }
  base.warn = warnNext(protectDeadlines, job?.root_pid)
  if (base.resume.length || base.pause || base.warn.length) {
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
  return request.include_idle_alert_settings ? { ...decision, idle_thresholds: IDLE_ALERT_SETTINGS } : decision
})
