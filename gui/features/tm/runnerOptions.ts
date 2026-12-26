import type {
  ApiRunner,
  ApiRunnerOptionChoice,
  ApiRunnerOptionValue,
} from './api'

export function resolvedRunnerOptionValues(
  runner: ApiRunner | undefined,
  overrides: Readonly<Record<string, ApiRunnerOptionValue>> = {},
  agentDefaults: Readonly<Record<string, ApiRunnerOptionValue>> = {},
): Record<string, ApiRunnerOptionValue> {
  if (!runner) return {}
  const selected = { ...runner.defaults, ...agentDefaults, ...overrides }
  const model = runner.options?.model?.values.find(choice => choice.value === selected.model)
  if (model?.starts_at && overrides.effort === undefined && agentDefaults.effort === undefined) {
    selected.effort = model.starts_at
  }
  for (const [optionId, schema] of Object.entries(runner.options ?? {})) {
    const choice = schema.values.find((candidate) => candidate.value === selected[optionId])
    // a choice that allows none of another option's values has no such setting.
    for (const [otherId, allowed] of Object.entries(choice?.compatible_with ?? {})) {
      if (!allowed.length) delete selected[otherId]
    }
  }
  return selected
}

export function runnerOptionChoices(
  runner: ApiRunner,
  optionId: string,
  selected: Readonly<Record<string, ApiRunnerOptionValue>>,
): ApiRunnerOptionChoice[] {
  const schema = runner.options?.[optionId]
  if (!schema || schema.type !== 'enum') return []
  return schema.values.filter((choice) => {
    for (const [otherId, allowed] of Object.entries(choice.compatible_with)) {
      const other = selected[otherId]
      if (other !== undefined && !allowed.includes(other)) return false
    }
    for (const [otherId, otherSchema] of Object.entries(runner.options)) {
      if (otherId === optionId || otherSchema.type !== 'enum') continue
      const otherValue = selected[otherId]
      const otherChoice = otherSchema.values.find((candidate) => candidate.value === otherValue)
      const allowed = otherChoice?.compatible_with[optionId]
      if (allowed && !allowed.includes(choice.value)) return false
    }
    return true
  })
}

export function runnerOptionValuesCompatible(
  runner: ApiRunner,
  selected: Readonly<Record<string, ApiRunnerOptionValue>>,
): boolean {
  for (const [optionId, value] of Object.entries(selected)) {
    const schema = runner.options?.[optionId]
    if (!schema || !runnerOptionAccepts(schema.type, schema.values, value)) return false
    const choice = schema.values.find((candidate) => candidate.value === value)
    if (!choice) continue
    for (const [otherId, allowed] of Object.entries(choice.compatible_with)) {
      const other = selected[otherId]
      if (other !== undefined && !allowed.includes(other)) return false
    }
  }
  return true
}

export function runnerOptionOverridesWithChange(
  runner: ApiRunner,
  overrides: Readonly<Record<string, ApiRunnerOptionValue>>,
  optionId: string,
  value: ApiRunnerOptionValue,
  agentDefaults: Readonly<Record<string, ApiRunnerOptionValue>> = {},
): Record<string, ApiRunnerOptionValue> {
  const schema = runner.options?.[optionId]
  if (!schema || !runnerOptionAccepts(schema.type, schema.values, value)) return { ...overrides }

  const next = { ...overrides, [optionId]: value }
  const changedChoice = schema.values.find((choice) => choice.value === value)
  if (optionId === 'model' && changedChoice?.starts_at) next.effort = changedChoice.starts_at
  if (changedChoice) {
    const selected = resolvedRunnerOptionValues(runner, next, agentDefaults)
    for (const [otherId, allowed] of Object.entries(changedChoice.compatible_with)) {
      const other = selected[otherId]
      if (other === undefined || !allowed.length || allowed.includes(other)) continue
      next[otherId] = allowed[0]
    }
  }
  for (let pass = 0; pass < Object.keys(runner.options).length; pass += 1) {
    let changed = false
    for (const [otherId, otherSchema] of Object.entries(runner.options)) {
      if (otherId === optionId || otherSchema.type !== 'enum') continue
      const selected = resolvedRunnerOptionValues(runner, next, agentDefaults)
      const choices = runnerOptionChoices(runner, otherId, selected)
      if (!choices.length || choices.some((choice) => choice.value === selected[otherId])) continue
      next[otherId] = choices[0].value
      changed = true
    }
    if (!changed) break
  }
  return next
}

// translate a configured launch selection into only the values that override a
// runner's defaults. a fixed runner can satisfy its own defaults without an
// option schema; changing a value requires the runner to declare and accept it.
export function runnerOptionOverridesForValues(
  runner: ApiRunner,
  requested: Readonly<Record<string, ApiRunnerOptionValue | undefined>>,
): Record<string, ApiRunnerOptionValue> | undefined {
  const selected = resolvedRunnerOptionValues(runner, Object.fromEntries(
    Object.entries(requested).flatMap(([optionId, value]) => value === undefined ? [] : [[optionId, value]]),
  ))

  const defaults = resolvedRunnerOptionValues(runner, requested.model === undefined ? {} : { model: requested.model })
  const overrides: Record<string, ApiRunnerOptionValue> = {}
  for (const [optionId, value] of Object.entries(requested)) {
    if (value === undefined) continue
    const schema = runner.options?.[optionId]
    if (!schema) {
      if (runner.defaults[optionId] !== value) return undefined
      continue
    }
    if (!runnerOptionAccepts(schema.type, schema.values, value)) return undefined
    if (selected[optionId] === undefined) continue
    if (
      schema.type === 'enum'
      && !runnerOptionChoices(runner, optionId, selected).some((choice) => choice.value === value)
    ) return undefined
    if ((optionId === 'effort' ? defaults : runner.defaults)[optionId] !== value) overrides[optionId] = value
  }
  return overrides
}

function runnerOptionAccepts(
  type: 'enum' | 'string' | 'boolean',
  choices: readonly ApiRunnerOptionChoice[],
  value: ApiRunnerOptionValue,
) {
  if (type === 'string') return typeof value === 'string'
  if (type === 'boolean') return typeof value === 'boolean'
  return choices.some((choice) => choice.value === value)
}
