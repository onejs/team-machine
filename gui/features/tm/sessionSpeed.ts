import type { ApiRunner, ApiRunnerOptionValue } from './api'
import { runnerOptionChoices } from './runnerOptions'

function namedChoices(
  runner: ApiRunner | undefined,
  optionId: string,
  selected: Readonly<Record<string, ApiRunnerOptionValue>>,
) {
  if (!runner) return []
  return runnerOptionChoices(runner, optionId, selected).flatMap((choice) =>
    typeof choice.value === 'string' ? [{ id: choice.value, label: choice.label }] : [],
  )
}

export function runnerSpeedOptions(
  runner: ApiRunner | undefined,
  selected: Readonly<Record<string, ApiRunnerOptionValue>>,
) {
  return namedChoices(runner, 'service-tier', selected)
}

// what the agent may do without asking, from full access to planning first
export function runnerApprovalOptions(
  runner: ApiRunner | undefined,
  selected: Readonly<Record<string, ApiRunnerOptionValue>>,
) {
  return namedChoices(runner, 'approval', selected)
}

export type SessionSpeedSource = {
  runner_options?: Readonly<Record<string, ApiRunnerOptionValue>> | null
  launch_account?: { service_tier?: string | null } | null
}

const FASTER = { fast: 'Fast', ultrafast: 'Ultrafast' } as const

// the speed worth marking, one above the usual
export function sessionFasterSpeed(session: SessionSpeedSource) {
  const id = sessionServiceTier(session)
  return id === 'fast' || id === 'ultrafast' ? { id, label: FASTER[id] } : undefined
}

export function sessionServiceTier(session: SessionSpeedSource) {
  const tier = session.runner_options?.['service-tier'] ?? session.launch_account?.service_tier
  if (typeof tier !== 'string' || tier === 'default') return undefined
  return tier === 'priority' ? 'fast' : tier
}
