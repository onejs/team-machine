// The launch axes the create sheet and the composer actually present — provider,
// model, effort, account — derived from the configured runner catalog
// instead of hardcoded tables.
//
// These axes are the design. They were previously backed by constant lists in
// spawnModel.ts (AGENT_SPAWN_OPTIONS, per-agent model catalogs, effort ladders),
// which is exactly what moving to a configurable engine was meant to remove. The
// configurable-engine merge deleted the axes along with the constants and left an
// agent picker in their place, which is a different product: agents are the three
// definitions on disk, so `agent -> runner` reaches 6 of 28 configured runners and
// orphans the other 22 at any depth.
//
// So the catalog is the source of values, and the axes stay.

import type { ApiAccountRoutingStrategy, ApiAgentCatalog, ApiRunner, ApiRunnerOptionValue } from './api'
import {
  resolvedRunnerOptionValues,
  runnerOptionChoices,
  runnerOptionOverridesWithChange,
} from './runnerOptions'
import { constrainLaunchSelection, resolveLaunchSelection } from './launchSelection'
import { effortDisplayLabel } from './effort'
import { providerLabel } from './providerLabel'

export type LaunchProvider = {
  id: string
  label: string
}

export type LaunchOption = {
  id: string
  label: string
}

export type LaunchRecipe = {
  id: string
  provider: string
  label: string
  model?: string
  effort?: string
  accounts: readonly string[]
  available: boolean
  unavailableReason?: string
}


function optionValue(runner: ApiRunner, option: string): string | undefined {
  const value = runner.defaults[option]
  return typeof value === 'string' && value.trim() ? value : undefined
}

// Every configured runner, in catalog order (which the engine's `presentation`
// block controls). Selecting one directly is the "choose an individual one" path;
// nothing here is gated behind an agent definition.
export function launchRecipes(catalog: ApiAgentCatalog): LaunchRecipe[] {
  return catalog.runners.runners
    .filter((runner) => runner.presentation.create_session)
    .map((runner) => ({
      id: runner.id,
      provider: runner.presentation.provider,
      label: runner.presentation.label || runner.id,
      model: optionValue(runner, 'model'),
      effort: optionValue(runner, 'effort'),
      accounts: runner.account_ids,
      available: runner.available,
      unavailableReason: runner.unavailable_reason ?? undefined,
    }))
}

// The providers to pick between — "Claude or Codex". First appearance in catalog
// order wins, so `presentation.runners` also orders this row.
export function launchProviders(catalog: ApiAgentCatalog): LaunchProvider[] {
  const seen = new Set<string>()
  const providers: LaunchProvider[] = []
  for (const recipe of launchRecipes(catalog)) {
    if (seen.has(recipe.provider)) continue
    seen.add(recipe.provider)
    providers.push({
      id: recipe.provider,
      label: providerLabel(recipe.provider),
    })
  }
  return providers
}

// The models a provider can actually launch, in catalog order. Derived from what
// the configured runners declare, so adding a runner adds its model with no code
// change — the point of the whole exercise.
export function launchModels(catalog: ApiAgentCatalog, provider: string): LaunchOption[] {
  const seen = new Set<string>()
  const models: LaunchOption[] = []
  for (const runner of catalog.runners.runners) {
    if (!runner.presentation.create_session || runner.presentation.provider !== provider) continue
    const choices = runner.options?.model?.type === 'enum'
      ? runner.options.model.values
      : []
    const values = choices.length
      ? choices
          .filter((choice) => typeof choice.value === 'string')
          .map((choice) => ({
            id: String(choice.value),
            label: choice.label && choice.label !== choice.value
              ? choice.label
              : modelLabel(String(choice.value)),
          }))
      : optionValue(runner, 'model')
        ? [{ id: optionValue(runner, 'model')!, label: modelLabel(optionValue(runner, 'model')!) }]
        : []
    for (const value of values) {
      if (seen.has(value.id)) continue
      seen.add(value.id)
      models.push(value)
    }
  }
  const labelCounts = new Map<string, number>()
  for (const model of models) labelCounts.set(model.label, (labelCounts.get(model.label) ?? 0) + 1)
  return models.map((model) => labelCounts.get(model.label) === 1
    ? model
    : { ...model, label: `${model.label} (${model.id})` })
}

// the efforts configured for this provider+model pair. enum runners expose every
// compatible value while fixed runners contribute their configured default, so
// the row never presents a choice the configuration cannot honor.
export function launchEfforts(
  catalog: ApiAgentCatalog,
  provider: string,
  model?: string,
): LaunchOption[] {
  const seen = new Set<string>()
  const efforts: LaunchOption[] = []
  for (const runner of catalog.runners.runners) {
    if (!runner.presentation.create_session || runner.presentation.provider !== provider) continue
    const modelOverrides = model
      ? runnerOptionOverridesWithChange(runner, {}, 'model', model)
      : {}
    const selected = resolvedRunnerOptionValues(runner, modelOverrides)
    if (model && selected.model !== model) continue
    const choices = runnerOptionChoices(runner, 'effort', selected)
    const values = choices.length
      ? choices
          .filter((choice) => typeof choice.value === 'string' && !!choice.value.trim())
          .map((choice) => ({
            id: String(choice.value),
            label: effortDisplayLabel(String(choice.value), choice.label)!,
          }))
      : optionValue(runner, 'effort') && (!model || optionValue(runner, 'model') === model)
        ? [{ id: optionValue(runner, 'effort')!, label: effortDisplayLabel(optionValue(runner, 'effort')!)! }]
        : []
    for (const value of values) {
      if (seen.has(value.id)) continue
      seen.add(value.id)
      efforts.push(value)
    }
  }
  return efforts
}

// The accounts available for a provider, in configured order.
export function launchAccounts(catalog: ApiAgentCatalog, provider: string): string[] {
  const seen = new Set<string>()
  for (const runner of catalog.runners.runners) {
    if (runner.presentation.provider !== provider) continue
    for (const account of runner.account_ids) seen.add(account)
  }
  return [...seen]
}

// Smart mode: pick by capability instead of by name. The launch machine takes the
// first runner in the group it has an eligible account for.
export function launchGroups(catalog: ApiAgentCatalog): LaunchOption[] {
  return (catalog.groups ?? []).map((group) => ({
    id: group.id,
    label: group.id,
  }))
}

// The runner that satisfies a provider+model+effort+harness selection: one
// configured route from shared launchSelection, never an assembled matrix row.
export function recipeFor(
  catalog: ApiAgentCatalog,
  selection: { provider: string; model?: string; effort?: string; harness?: string },
): LaunchRecipe | undefined {
  const resolved = resolveLaunchSelection(catalog, constrainLaunchSelection(catalog, {
    machineId: 'local',
    providerId: selection.provider,
    modelId: selection.model,
    reasoning: selection.effort,
    harnessId: selection.harness,
    accountStrategy: 'smart',
  }))
  if (resolved.status === 'unsupported' && resolved.route?.available !== false) return undefined
  if (!resolved.route) return undefined
  return launchRecipes(catalog).find((recipe) => recipe.id === resolved.route!.id)
}

// The spawn payload for a selection. The profile (`agent`) rides alongside the
// runner or group; with no profile the daemon applies its default permissions.
export function spawnPayloadFor(selection: {
  runner?: string
  group?: string
  agent?: string
  account?: string
  accountStrategy?: ApiAccountRoutingStrategy
  options?: Record<string, ApiRunnerOptionValue>
}) {
  const { runner, group, agent, account, accountStrategy, options } = selection
  if (!runner && !group) return undefined
  return {
    ...(runner ? { runner } : null),
    ...(group ? { group } : null),
    ...(agent ? { agent } : null),
    ...(account ? { account } : null),
    ...(accountStrategy ? { accountStrategy } : null),
    ...(options && Object.keys(options).length ? { options } : null),
  }
}

function modelLabel(model: string): string {
  const lower = model.toLowerCase()
  if (lower.includes('fable')) return 'Fable'
  if (lower.includes('opus')) return 'Opus'
  if (lower.includes('sonnet')) return 'Sonnet'
  if (lower.includes('haiku')) return 'Haiku'
  const codename = lower.match(/\b(sol|astra|luna)\b/)?.[1]
  if (codename) return codename[0].toUpperCase() + codename.slice(1)
  if (lower.startsWith('gpt')) return model.replace(/^gpt[-\s]*/i, 'GPT ')
  return model
}
