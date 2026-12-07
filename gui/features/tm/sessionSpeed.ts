import type { ApiRunner, ApiRunnerOptionValue } from './api'
import { runnerOptionChoices } from './runnerOptions'

export function runnerSpeedOptions(
  runner: ApiRunner | undefined,
  selected: Readonly<Record<string, ApiRunnerOptionValue>>,
) {
  if (!runner) return []
  return runnerOptionChoices(runner, 'service-tier', selected).flatMap((choice) =>
    typeof choice.value === 'string' ? [{ id: choice.value, label: choice.label }] : [],
  )
}

export function sessionServiceTier(session: {
  runner_options?: Readonly<Record<string, ApiRunnerOptionValue>> | null
  launch_account?: { service_tier?: string | null } | null
}) {
  const tier = session.runner_options?.['service-tier'] ?? session.launch_account?.service_tier
  if (typeof tier !== 'string' || tier === 'default') return undefined
  return tier === 'priority' ? 'fast' : tier
}
