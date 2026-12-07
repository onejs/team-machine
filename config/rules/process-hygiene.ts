// which ended sessions to sweep, which idle workers to reap and which burn cores;
// `cpu_alerts` asks only for the idle reaping settings, off by default.
import { defineRule } from 'team-machine'

type SessionObservation = {
  id: string
  parent_id: string | null
  kind: string
  state: string
  last_state_change_ms: number
  harness_cores: number
  other_cores: number
}

type Observation = {
  sessions: SessionObservation[]
  exited_at: Record<string, number>
  burn_since: Record<string, number>
}

type Timing = {
  now_ms: number
  tick_ms: number
  ended_grace_ms: number
  work_cores: number
  burn_ms: number | null
  idle_reaping: { idle_ms: number | null; child_idle_ms: number; burn_cores: number } | null
}

export function planProcessCleanup(state: Observation, request: Timing) {
  const now = request.now_ms
  const ended = Object.entries(state.exited_at)
    .filter(([, at]) => Math.max(0, now - at) >= request.ended_grace_ms)
    .map(([id]) => id)
  const parents = new Set(state.sessions.filter((session) => session.kind === 'worker')
    .map((session) => session.parent_id))
  const idle: Record<string, number> = {}
  const burn_since: Record<string, number> = {}
  const burners: string[] = []
  const policy = request.idle_reaping
  if (policy) {
    for (const session of state.sessions) {
      if (session.kind !== 'worker' || (session.state !== 'idle' && session.state !== 'errored')) continue
      const window = session.parent_id === null ? policy.idle_ms : policy.child_idle_ms
      if (window && now - session.last_state_change_ms >= window && !parents.has(session.id)) {
        idle[session.id] = window
      }
      if (session.parent_id === null || session.harness_cores < policy.burn_cores
        || session.other_cores >= request.work_cores) continue
      const since = state.burn_since[session.id] ?? Math.max(0, now - request.tick_ms)
      burn_since[session.id] = since
      if (request.burn_ms !== null && Math.max(0, now - since) >= request.burn_ms) burners.push(session.id)
    }
  }
  return { ended, idle, burn_since, burners }
}

export default defineRule<'process-hygiene'>((ctx, request) =>
  'subject' in request ? {} : planProcessCleanup(ctx.state as Observation, request as Timing),
)
