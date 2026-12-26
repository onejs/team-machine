import type {
  ApiAgentCatalog,
  ApiCapabilitySupport,
  ApiProviderCapabilityEntry,
  ApiProviderCapabilityModel,
  ApiRunner,
  ApiRunnerOptionValue,
} from './api'
import {
  resolvedRunnerOptionValues,
  runnerOptionOverridesForValues,
} from './runnerOptions'

/**
 * The platform-neutral launch contract. `runnerId` is a concrete configured
 * recipe; the other fields are independent axes and may be selected before a
 * route is known. `presetId` is only a preference, never a second route.
 */
export type AccountStrategy = 'smart' | 'explicit'

export type LaunchRankingPreference = {
  routeIds?: readonly string[]
  providerIds?: readonly string[]
  scope?: 'machine' | 'machine-project'
}

export type LaunchSelection = {
  machineId: string
  projectId?: string
  presetId?: string
  runnerId?: string
  providerId?: string
  harnessId?: string
  modelId?: string
  accountId?: string
  accountStrategy?: AccountStrategy
  reasoning?: string
  mode?: string
  permissionSet?: string
  options?: Readonly<Record<string, ApiRunnerOptionValue>>
}

export type ResolvedLaunchSelection = LaunchSelection & {
  runnerId: string
  routeId?: string
  providerId: string
  harnessId: string
  mode: string
  options: Readonly<Record<string, ApiRunnerOptionValue>>
  catalogRevision: string
  capabilityRevision?: string
  capability?: ApiProviderCapabilityEntry
}

export type LaunchResolutionStatus = 'ready' | 'unknown' | 'degraded' | 'unsupported'

export type LaunchResolution = {
  status: LaunchResolutionStatus
  selection?: ResolvedLaunchSelection
  route?: ApiRunner
  capability?: ApiProviderCapabilityEntry
  reason?: string
  candidates: readonly LaunchRouteOption[]
}

export type LaunchRouteOption = {
  runner: ApiRunner
  capability?: ApiProviderCapabilityEntry
  model?: ApiProviderCapabilityModel
  score: number
  status: Exclude<LaunchResolutionStatus, 'ready'> | 'ready'
  reason?: string
  differences: readonly string[]
}

export type LaunchAxis =
  | 'preset'
  | 'provider'
  | 'harness'
  | 'model'
  | 'account'
  | 'reasoning'
  | 'mode'
  | 'permission'

export type LaunchOptionLabel = {
  title: string
  detail?: string
  status: LaunchResolutionStatus
  reason?: string
}

export type LaunchAxisOption = {
  id: string
  label: string
  detail?: string
  status: LaunchResolutionStatus
  reason?: string
  count: number
}

export type GroupedLaunchRoutes = {
  id: string
  label: string
  routes: readonly LaunchRouteOption[]
}

const SUPPORT_SCORE: Record<ApiCapabilitySupport, number> = {
  native: 40,
  emulated: 25,
  best_effort: 10,
  unknown: 0,
  unsupported: -100,
}

const OPERATION_LABELS: Record<string, string> = {
  steer: 'steering',
  interrupt: 'interrupts',
  resume: 'resume',
  attachments: 'attachments',
  sandbox: 'sandbox',
  tool_calls: 'tool details',
}

export function capabilityForRunner(
  catalog: ApiAgentCatalog,
  runner: ApiRunner | string,
): ApiProviderCapabilityEntry | undefined {
  const candidate = typeof runner === 'string'
    ? catalog.runners.runners.find((item) => item.id === runner)
    : runner
  if (!candidate) return undefined
  const entries = catalog.provider_capabilities?.entries ?? []
  // A capability snapshot belongs to a concrete configured route. Provider or
  // adapter matching would silently attach another route's descriptor when a
  // catalog is stale or incomplete; keep that state explicitly unknown.
  return entries.find((entry) => entry.runner_ids.includes(candidate.id))
}

export function supportFor(
  capability: ApiProviderCapabilityEntry | undefined,
  operation: string,
): ApiCapabilitySupport {
  if (!capability) return 'unknown'
  const path = operation.includes('.')
    ? operation
    : ({ steer: 'input.steer', interrupt: 'input.interrupt', attachments: 'attachments', sandbox: 'sandbox' }[operation] ?? operation)
  const value = path.split('.').reduce<unknown>((current, key) => {
    if (!current || typeof current !== 'object') return undefined
    return (current as Record<string, unknown>)[key]
  }, capability)
  if (isCapabilitySupport(value)) return value
  if (value && typeof value === 'object' && 'support' in value) {
    const support = (value as { support?: unknown }).support
    if (isCapabilitySupport(support)) return support
  }
  return 'unknown'
}

export function availableModels(
  catalog: ApiAgentCatalog,
  selection: Pick<LaunchSelection, 'providerId' | 'harnessId' | 'runnerId'> = {},
  preference?: LaunchRankingPreference,
): ApiProviderCapabilityModel[] {
  const seen = new Set<string>()
  const models: ApiProviderCapabilityModel[] = []
  for (const option of rankedRoutes(catalog, selection, preference).filter((item) => item.status !== 'unsupported')) {
    for (const model of modelsForRoute(option)) {
      if (seen.has(model.id)) continue
      seen.add(model.id)
      models.push(model)
    }
  }
  return models
}

/** Return configured routes that can honor the currently selected axes. */
export function compatibleRoutes(
  catalog: ApiAgentCatalog,
  selection: LaunchSelection,
  preference?: LaunchRankingPreference,
): LaunchRouteOption[] {
  return rankedRoutes(catalog, selection, preference).filter((option) => option.status !== 'unsupported')
}

/**
 * Rank routes without provider/harness branches. Preference order is stable:
 * explicit route, preset, available route, native semantics, then catalog
 * order. Catalog order is the final tie-breaker so every client agrees.
 * Per-machine recents are ranking input only; they never authorize a route.
 */
export function rankedRoutes(
  catalog: ApiAgentCatalog,
  selection: Pick<LaunchSelection, 'presetId' | 'runnerId' | 'providerId' | 'harnessId' | 'modelId' | 'accountId' | 'accountStrategy' | 'reasoning' | 'options'>,
  preference?: LaunchRankingPreference,
): LaunchRouteOption[] {
  const routes = catalog.runners.runners.filter((runner) => runner.presentation.create_session)
  return routes
    .map((runner, index) => routeOption(catalog, runner, selection, index, preference))
    .sort((left, right) => right.score - left.score || routeIndex(routes, left.runner) - routeIndex(routes, right.runner))
}

/** Resolve to one actual configured recipe, never an assembled matrix row. */
export function resolveLaunchSelection(
  catalog: ApiAgentCatalog,
  selection: LaunchSelection,
  preference?: LaunchRankingPreference,
): LaunchResolution {
  if (!selection.machineId.trim()) {
    return { status: 'unsupported', reason: 'Choose a machine before launching.', candidates: [] }
  }
  const candidates = compatibleRoutes(catalog, selection, preference)
  const accountPinned = !!selection.accountId || selection.accountStrategy === 'smart'
  const best = (accountPinned ? candidates : candidates.filter((option) => !option.runner.account_ids.length))[0]
    ?? candidates[0]
  if (!best) {
    const attempted = attemptedRoute(rankedRoutes(catalog, selection, preference), selection)
    return {
      status: 'unsupported',
      route: attempted?.runner,
      capability: attempted?.capability,
      reason: attempted?.reason ?? 'No configured route supports this selection.',
      candidates: [],
    }
  }
  if (best.runner.account_ids.length && !selection.accountId && selection.accountStrategy !== 'smart') {
    return {
      status: 'unsupported',
      route: best.runner,
      capability: best.capability,
      reason: 'Choose an account for this route before launching.',
      candidates,
    }
  }
  const resolved = normalizeSelection(catalog, selection, best.runner, best.capability)
  const status = best.status
  return {
    status,
    route: best.runner,
    capability: best.capability,
    selection: resolved,
    reason: best.reason,
    candidates,
  }
}

export function degradedAction(
  capability: ApiProviderCapabilityEntry | undefined,
  operation: string,
): { label: string; reason: string } | undefined {
  const support = supportFor(capability, operation)
  if (support !== 'emulated' && support !== 'best_effort' && support !== 'unknown') return undefined
  const fallback = capability?.degraded?.fallbacks.find((item) => item.operation === operation)
  if (fallback) return { label: fallback.replacement, reason: capability?.degraded?.state === 'partial' ? 'This route is partially degraded.' : 'The capability is not fully known.' }
  const label = OPERATION_LABELS[operation] ?? operation
  return {
    label: support === 'unknown' ? `Use ${label} with unknown semantics` : `Use ${label} best effort`,
    reason: capability?.degraded?.lost.includes(operation)
      ? `${label} is degraded on this route.`
      : `The route does not publish a complete ${label} contract.`,
  }
}

/**
 * Values actually present on configured routes for one axis. The query ignores
 * that axis so the row can show alternatives; it never invents combinations.
 */
export function axisOptions(
  catalog: ApiAgentCatalog,
  selection: LaunchSelection,
  axis: LaunchAxis,
  preference?: LaunchRankingPreference,
): LaunchAxisOption[] {
  const query = selectionWithoutAxis(selection, axis)
  const routes = rankedRoutes(catalog, query, preference).filter((option) => option.status !== 'unsupported')
  const options: LaunchAxisOption[] = []
  const seen = new Set<string>()
  for (const route of routes) {
    for (const value of axisValues(route, axis, query)) {
      if (seen.has(value.id)) {
        const existing = options.find((option) => option.id === value.id)
        if (existing) existing.count += 1
        continue
      }
      seen.add(value.id)
      options.push({ ...value, count: 1 })
    }
  }
  return options
}

export function groupedRoutes(
  catalog: ApiAgentCatalog,
  selection: LaunchSelection,
  axis: LaunchAxis,
  preference?: LaunchRankingPreference,
): GroupedLaunchRoutes[] {
  const query = selectionWithoutAxis(selection, axis)
  const groups: GroupedLaunchRoutes[] = []
  const indexById = new Map<string, number>()
  for (const route of compatibleRoutes(catalog, query, preference)) {
    for (const value of axisValues(route, axis, query)) {
      const existing = indexById.get(value.id)
      if (existing === undefined) {
        indexById.set(value.id, groups.length)
        groups.push({ id: value.id, label: value.label, routes: [route] })
        continue
      }
      const group = groups[existing]
      groups[existing] = { ...group, routes: [...group.routes, route] }
    }
  }
  return groups
}

/**
 * Keep user-set axes when a concrete route still exists. Auto-fill a harness
 * only when exactly one configured harness remains; otherwise leave the
 * conflict visible instead of silently switching routes.
 */
export function constrainLaunchSelection(
  catalog: ApiAgentCatalog,
  selection: LaunchSelection,
  preference?: LaunchRankingPreference,
): LaunchSelection {
  if (compatibleRoutes(catalog, selection, preference).length) return selection
  if (!selection.harnessId) return selection
  const withoutHarness = { ...selection, harnessId: undefined }
  const harnesses = axisOptions(catalog, withoutHarness, 'harness', preference)
  if (harnesses.length === 1) return { ...selection, harnessId: harnesses[0].id }
  return selection
}

export function compactRouteSummary(option: LaunchRouteOption | undefined): LaunchOptionLabel {
  if (!option) {
    return {
      title: 'No configured route',
      status: 'unsupported',
      reason: 'No configured route supports this selection.',
    }
  }
  const model = modelLabelFor(option)
  const harness = harnessLabelFor(option)
  const title = model ? `${model}, ${harness}` : harness
  const steer = supportFor(option.capability, 'steer')
  const fallback = degradedAction(option.capability, 'steer')
  const detail = steer === 'native'
    ? `${harness}, native steer`
    : fallback
      ? `${harness}, ${fallback.label}`
      : option.reason
  return { title, detail, status: option.status, reason: option.reason }
}

export function capabilityDifferenceLine(
  current: LaunchRouteOption | undefined,
  alternative: LaunchRouteOption | undefined,
): string | undefined {
  if (!current || !alternative || current.runner.id === alternative.runner.id) return undefined
  const left = routeCapabilityHint(current)
  const right = routeCapabilityHint(alternative)
  if (left === right) return undefined
  return `${left}; ${right}`
}

export function rankingPreferenceFromRecents(
  catalog: ApiAgentCatalog,
  recentTargetIds: readonly string[],
): LaunchRankingPreference {
  const providerIds: string[] = []
  const routeIds: string[] = []
  const seenProviders = new Set<string>()
  const seenRoutes = new Set<string>()
  const runners = catalog.runners.runners
  for (const recent of recentTargetIds) {
    if (recent.startsWith('agent:')) {
      const provider = recent.slice('agent:'.length)
      if (!provider || seenProviders.has(provider)) continue
      seenProviders.add(provider)
      providerIds.push(provider)
      continue
    }
    if (recent.startsWith('account:')) {
      const provider = recent.slice('account:'.length).split(':')[0]
      if (!provider || seenProviders.has(provider)) continue
      seenProviders.add(provider)
      providerIds.push(provider)
      continue
    }
    if (runners.some((runner) => runner.id === recent) && !seenRoutes.has(recent)) {
      seenRoutes.add(recent)
      routeIds.push(recent)
    }
  }
  return { providerIds, routeIds, scope: 'machine' }
}

function routeOption(
  catalog: ApiAgentCatalog,
  runner: ApiRunner,
  selection: Pick<LaunchSelection, 'presetId' | 'runnerId' | 'providerId' | 'harnessId' | 'modelId' | 'accountId' | 'accountStrategy' | 'reasoning' | 'options'>,
  index: number,
  preference?: LaunchRankingPreference,
): LaunchRouteOption {
  const capability = capabilityForRunner(catalog, runner)
  const model = modelsForRoute({ runner, capability })
    .find((entry) => entry.id === selection.modelId)
  const differences: string[] = []
  let score = 0
  if (selection.runnerId) {
    if (selection.runnerId === runner.id) score += 10_000
    else return unsupportedRoute(runner, capability, 'The selected route is different.', index)
  }
  if (selection.presetId === runner.id) score += 2_000
  if (preference?.routeIds?.length) {
    const preferredIndex = preference.routeIds.indexOf(runner.id)
    if (preferredIndex >= 0) score += 1_500 - preferredIndex
  }
  if (preference?.providerIds?.length) {
    const preferredIndex = preference.providerIds.indexOf(runner.presentation.provider)
    if (preferredIndex >= 0) score += 400 - preferredIndex
  }
  if (selection.providerId && selection.providerId !== runner.presentation.provider) {
    return unsupportedRoute(runner, capability, 'This route uses a different provider.', index)
  }
  if (selection.harnessId && !routeHarnesses({ runner, capability }).includes(selection.harnessId)) {
    return unsupportedRoute(runner, capability, 'This route uses a different harness.', index)
  }
  if (!runner.available) return unsupportedRoute(runner, capability, runner.unavailable_reason || 'This route is unavailable.', index)
  score += 1_000
  if (!runner.agent_refusal) score += 300
  if (capability?.degraded?.state === 'none') score += 100
  else if (capability?.degraded?.state === 'partial') {
    score += 40
    differences.push('partially degraded')
  } else if (capability?.degraded?.state === 'unavailable') {
    differences.push('capability unavailable')
  } else {
    differences.push('capability unknown')
  }
  for (const operation of ['steer', 'interrupt', 'resume']) score += SUPPORT_SCORE[supportFor(capability, operation === 'resume' ? 'history.resume' : operation)]
  if (selection.accountId) {
    if (!runner.account_ids.includes(selection.accountId)) return unsupportedRoute(runner, capability, 'The selected account is not available for this route.', index)
  } else if (runner.account_ids.length && selection.accountStrategy !== 'smart') {
    differences.push('account required')
  }
  if (selection.modelId) {
    if (!runnerConfiguresValue(runner, 'model', selection.modelId) && !capability?.models?.accepts_unknown_id) {
      return unsupportedRoute(runner, capability, 'This model is not configured for the route.', index)
    }
    if (model) score += 120
    else if (capability?.models?.accepts_unknown_id || runner.options.model?.type === 'string') {
      differences.push('model availability not probed')
    }
  }
  if (selection.reasoning) {
    const reasoningOption = runner.options.effort ? 'effort' : 'reasoning'
    if (!runnerConfiguresValue(runner, reasoningOption, selection.reasoning)) {
      return unsupportedRoute(runner, capability, 'This reasoning level is not configured for the route.', index)
    }
    if (
      selection.modelId
      && !selectedAxesCompatible(runner, selection.modelId, selection.reasoning)
    ) {
      return unsupportedRoute(runner, capability, 'This reasoning level is not configured for the route.', index)
    }
    if (capability?.models?.entries.some((entry) => entry.id === selection.modelId && entry.reasoning?.levels.includes(selection.reasoning!))) score += 80
  }
  if (selection.options && !runnerOptionOverridesForValues(runner, selection.options)) {
    return unsupportedRoute(runner, capability, 'One or more selected options are not configured for the route.', index)
  }
  return {
    runner,
    capability,
    model,
    score,
    status: capabilityStatus(capability, differences),
    reason: differences.length ? differences.join('; ') : undefined,
    differences,
  }
}

function normalizeSelection(
  catalog: ApiAgentCatalog,
  selection: LaunchSelection,
  runner: ApiRunner,
  capability: ApiProviderCapabilityEntry | undefined,
): ResolvedLaunchSelection {
  const requested = {
    ...selection.options,
    ...(selection.harnessId ? { harness: selection.harnessId } : {}),
    ...(selection.modelId ? { model: selection.modelId } : {}),
    ...(selection.reasoning
      ? runner.options.effort
        ? { effort: selection.reasoning }
        : { reasoning: selection.reasoning }
      : {}),
  }
  const overrides = runnerOptionOverridesForValues(runner, requested)
  const options = resolvedRunnerOptionValues(runner, overrides ?? {})
  return {
    ...selection,
    runnerId: runner.id,
    routeId: capability?.route_id,
    providerId: runner.presentation.provider,
    harnessId: stringValue(options.harness) ?? selection.harnessId ?? runner.adapter,
    modelId: stringValue(options.model) ?? selection.modelId,
    reasoning: stringValue(options.effort) ?? stringValue(options.reasoning) ?? selection.reasoning,
    mode: selection.mode ?? runner.mode,
    options,
    catalogRevision: catalog.revision,
    capabilityRevision: catalog.provider_capabilities?.revision,
    capability,
  }
}

function capabilityStatus(capability: ApiProviderCapabilityEntry | undefined, differences: string[]): LaunchResolutionStatus {
  if (!capability) return 'unknown'
  if (capability.degraded?.state === 'partial' || capability.degraded?.state === 'unavailable') return 'degraded'
  return differences.some((value) => value.includes('unknown')) ? 'unknown' : 'ready'
}

function unsupportedRoute(
  runner: ApiRunner,
  capability: ApiProviderCapabilityEntry | undefined,
  reason: string,
  index: number,
): LaunchRouteOption {
  return { runner, capability, score: -10_000 - index, status: 'unsupported', reason, differences: [] }
}

function attemptedRoute(
  ranked: readonly LaunchRouteOption[],
  selection: LaunchSelection,
): LaunchRouteOption | undefined {
  if (selection.runnerId) {
    return ranked.find((option) => option.runner.id === selection.runnerId)
  }
  if (selection.providerId) {
    return ranked.find((option) => option.runner.presentation.provider === selection.providerId)
  }
  return ranked[0]
}

function routeIndex(routes: readonly ApiRunner[], runner: ApiRunner): number {
  return routes.findIndex((item) => item.id === runner.id)
}

function stringValue(value: ApiRunnerOptionValue | undefined): string | undefined {
  return typeof value === 'string' && value.trim() ? value : undefined
}

function isCapabilitySupport(value: unknown): value is ApiCapabilitySupport {
  return value === 'native'
    || value === 'emulated'
    || value === 'best_effort'
    || value === 'unsupported'
    || value === 'unknown'
}

function selectionWithoutAxis(selection: LaunchSelection, axis: LaunchAxis): LaunchSelection {
  if (axis === 'preset') return { ...selection, presetId: undefined, runnerId: undefined }
  if (axis === 'provider') return { ...selection, providerId: undefined, runnerId: undefined }
  if (axis === 'harness') return { ...selection, harnessId: undefined, runnerId: undefined }
  if (axis === 'model') return { ...selection, modelId: undefined, runnerId: undefined }
  if (axis === 'account') return { ...selection, accountId: undefined }
  if (axis === 'reasoning') return { ...selection, reasoning: undefined }
  if (axis === 'mode') return { ...selection, mode: undefined }
  return { ...selection, permissionSet: undefined }
}

function axisValues(route: LaunchRouteOption, axis: LaunchAxis, selection: LaunchSelection): LaunchAxisOption[] {
  const status = route.status === 'unsupported' ? 'unsupported' : route.status
  if (axis === 'provider') {
    return [{
      id: route.runner.presentation.provider,
      label: displayName(route.runner.presentation.provider),
      status,
      reason: route.reason,
      count: 1,
    }]
  }
  if (axis === 'harness') {
    return routeHarnesses(route).map((harness) => ({
      id: harness,
      label: displayName(harness),
      detail: harness === route.runner.adapter ? routeCapabilityHint(route) : `${displayName(harness)}, configured`,
      status,
      reason: route.reason,
      count: 1,
    }))
  }
  if (axis === 'model') {
    return modelsForRoute(route).map((model) => ({
      id: model.id,
      label: model.label || displayName(model.id),
      status,
      reason: route.reason,
      count: 1,
    }))
  }
  if (axis === 'account') {
    return route.runner.account_ids.map((account) => ({
      id: account,
      label: displayName(account),
      status,
      reason: route.reason,
      count: 1,
    }))
  }
  if (axis === 'reasoning') {
    const configured = reasoningValues(route).filter(value => !selection.modelId || selectedAxesCompatible(route.runner, selection.modelId, value.id))
    return configured.map((value) => ({
      id: value.id,
      label: value.label,
      status,
      reason: route.reason,
      count: 1,
    }))
  }
  if (axis === 'mode') {
    return [{
      id: route.runner.mode,
      label: displayName(route.runner.mode),
      status,
      reason: route.reason,
      count: 1,
    }]
  }
  return []
}

function modelsForRoute(route: Pick<LaunchRouteOption, 'runner' | 'capability'>): ApiProviderCapabilityModel[] {
  const models: ApiProviderCapabilityModel[] = []
  const seen = new Set<string>()
  const schema = route.runner.options?.model
  const acceptUnknown = schema?.type === 'string' || !!route.capability?.models?.accepts_unknown_id
  if (schema?.type === 'enum') {
    for (const choice of schema.values) {
      const id = stringValue(choice.value)
      if (!id || seen.has(id)) continue
      seen.add(id)
      const capabilityModel = route.capability?.models?.entries.find((entry) => entry.id === id)
      models.push(capabilityModel ?? { id, label: choice.label && choice.label !== id ? choice.label : displayName(id) })
    }
  }
  const configured = stringValue(route.runner.defaults.model)
  if (configured && !seen.has(configured)) {
    seen.add(configured)
    const capabilityModel = route.capability?.models?.entries.find((entry) => entry.id === configured)
    models.push(capabilityModel ?? { id: configured, label: displayName(configured) })
  }
  if (acceptUnknown) {
    for (const entry of route.capability?.models?.entries ?? []) {
      if (seen.has(entry.id)) continue
      seen.add(entry.id)
      models.push(entry)
    }
  }
  return models
}

function reasoningValues(route: LaunchRouteOption): Array<{ id: string; label: string }> {
  const schema = route.runner.options?.effort ?? route.runner.options?.reasoning
  const values: Array<{ id: string; label: string }> = []
  const seen = new Set<string>()
  if (schema?.type === 'enum') {
    for (const choice of schema.values) {
      const id = stringValue(choice.value)
      if (!id || seen.has(id)) continue
      seen.add(id)
      values.push({ id, label: choice.label && choice.label !== id ? choice.label : displayName(id) })
    }
  }
  const configured = stringValue(route.runner.defaults.effort) ?? stringValue(route.runner.defaults.reasoning)
  if (configured && !seen.has(configured)) {
    seen.add(configured)
    values.push({ id: configured, label: displayName(configured) })
  }
  for (const level of route.capability?.models?.entries.flatMap((entry) => entry.reasoning?.levels ?? []) ?? []) {
    if (seen.has(level)) continue
    seen.add(level)
    values.push({ id: level, label: displayName(level) })
  }
  return values
}

function modelLabelFor(option: LaunchRouteOption): string | undefined {
  if (option.model?.label) return option.model.label
  const configured = stringValue(option.runner.defaults.model)
  const match = configured
    ? modelsForRoute(option).find((model) => model.id === configured)
    : modelsForRoute(option)[0]
  return match?.label || configured
}

function harnessLabelFor(option: Pick<LaunchRouteOption, 'runner' | 'capability'>): string {
  return displayName(routeHarnesses(option)[0] ?? option.runner.adapter)
}

function routeHarnesses(option: Pick<LaunchRouteOption, 'runner' | 'capability'>): string[] {
  const configured = option.capability?.harnesses.filter((harness) => harness.trim()) ?? []
  return configured.length ? configured : [option.runner.adapter]
}

function routeCapabilityHint(option: LaunchRouteOption): string {
  const harness = harnessLabelFor(option)
  const steer = supportFor(option.capability, 'steer')
  if (steer === 'native') return `${harness}, native steer`
  const fallback = degradedAction(option.capability, 'steer')
  if (fallback) return `${harness}, ${fallback.label}`
  if (steer === 'unknown' || !option.capability) return `${harness}, capability unknown`
  return `${harness}, ${steer.replaceAll('_', ' ')}`
}

function displayName(value: string): string {
  const trimmed = value.trim()
  if (!trimmed) return trimmed
  return trimmed.charAt(0).toUpperCase() + trimmed.slice(1)
}

function runnerConfiguresValue(runner: ApiRunner, optionId: string, value: string): boolean {
  const schema = runner.options?.[optionId]
  if (!schema) return stringValue(runner.defaults[optionId]) === value
  if (schema.type === 'string') return !!value.trim()
  if (schema.type === 'enum') return schema.values.some((choice) => choice.value === value)
  return false
}

function selectedAxesCompatible(runner: ApiRunner, modelId: string, reasoning: string): boolean {
  const modelChoice = runner.options.model?.type === 'enum'
    ? runner.options.model.values.find((choice) => choice.value === modelId)
    : undefined
  const allowedEffort = modelChoice?.compatible_with.effort ?? modelChoice?.compatible_with.reasoning
  if (allowedEffort?.length && !allowedEffort.includes(reasoning)) return false
  const reasoningOption = runner.options.effort ? 'effort' : 'reasoning'
  const reasoningChoice = runner.options[reasoningOption]?.type === 'enum'
    ? runner.options[reasoningOption]?.values.find((choice) => choice.value === reasoning)
    : undefined
  const allowedModel = reasoningChoice?.compatible_with.model
  if (allowedModel && !allowedModel.includes(modelId)) return false
  return true
}
