import { defineRule } from 'team-machine'
export type IdleMachine = {
  machine_id: string
  label: string
  online: boolean
  last_seen_ms: number
  sampled_at_ms: number | null
  cpu_idle_percent: number | null
  live_sessions: number | null
  memory_pressure_reported: boolean
  quiet_held: boolean
  excluded: boolean
}

export type IdleHistory = {
  samples: [number, number][]
  last_alert_ms: number | null
  mean_idle_percent: number
}

export type IdleState = {
  observed_at_ms: number
  quota_healthy: boolean
  machines: IdleMachine[]
  history: Record<string, IdleHistory>
}

export const IDLE_ALERT_SETTINGS = {
  idle_alert_threshold_percent: 80,
  idle_alert_window_seconds: 600,
  idle_alert_cooldown_seconds: 10_800,
}

const SAMPLE_FRESHNESS_MS = 60_000

export function decideFleetIdle(state: IdleState) {
  const now = state.observed_at_ms
  const windowMs = IDLE_ALERT_SETTINGS.idle_alert_window_seconds * 1000
  const cooldownMs = IDLE_ALERT_SETTINGS.idle_alert_cooldown_seconds * 1000
  const threshold = IDLE_ALERT_SETTINGS.idle_alert_threshold_percent

  const history: Record<string, IdleHistory> = Object.fromEntries(
    Object.entries(state.history).map(([id, entry]) => [
      id,
      { samples: [], last_alert_ms: entry.last_alert_ms, mean_idle_percent: 0 },
    ]),
  )
  const alerts: { machine_id: string; title: string; reason: string }[] = []

  for (const machine of state.machines) {
    const { sampled_at_ms: sampled, cpu_idle_percent: idle, live_sessions: live } = machine
    if (
      !machine.online || !machine.memory_pressure_reported || sampled === null || idle === null || live === null
      || sampled > now || now - machine.last_seen_ms > SAMPLE_FRESHNESS_MS || now - sampled > SAMPLE_FRESHNESS_MS
      || !Number.isFinite(idle) || idle < 0 || idle > 100
    ) {
      continue
    }

    const old = state.history[machine.machine_id]
    const recent = old?.samples.at(-1)?.[0]
    const samples: [number, number][] = old && recent !== undefined && now - recent <= SAMPLE_FRESHNESS_MS
      ? [...old.samples, [now, idle]]
      : [[now, idle]]
    while (samples.length > 1 && (samples[1]?.[0] ?? Infinity) <= now - windowMs) samples.shift()
    const mean = samples.reduce((sum, [, value]) => sum + value, 0) / samples.length
    const entry = { samples, last_alert_ms: old?.last_alert_ms ?? null, mean_idle_percent: mean }
    history[machine.machine_id] = entry

    const held = machine.quiet_held || machine.excluded
    const firstSample = samples[0]?.[0] ?? now
    const covered = now - firstSample >= windowMs
    if (
      !state.quota_healthy || held || !covered || mean <= threshold
      || (entry.last_alert_ms !== null && now - entry.last_alert_ms < cooldownMs)
    ) {
      continue
    }
    entry.last_alert_ms = now
    alerts.push({
      machine_id: machine.machine_id,
      title: `Idle fleet machine: ${machine.label}`,
      reason: `${machine.label} averaged ${mean.toFixed(1)}% CPU idle over the last ${windowMs / 60_000} minutes (threshold ${threshold}%): now ${idle.toFixed(1)}% idle, ${live} live sessions.`,
    })
  }

  return { history, alerts, thresholds: IDLE_ALERT_SETTINGS }
}

export default defineRule<'fleet-idle'>((ctx) => decideFleetIdle(ctx.state as IdleState))
