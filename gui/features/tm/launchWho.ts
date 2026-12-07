import type { ApiAgentCatalog } from './api'
import { launchGroups, launchModels, launchProviders, recipeFor } from './catalogProfiles'
import { effortDisplayLabel } from './effort'
import { modelDisplayLabel } from './spawnModel'

export type WhoMode = 'group' | 'model'

export type WhoFallbackEntry =
  | { id: string; kind: 'group'; groupId: string; effort?: string }
  | { id: string; kind: 'model'; providerId: string; modelId?: string; effort?: string }

let nextFallbackSeq = 1
export function newFallbackId(): string {
  return `fb-${nextFallbackSeq++}`
}

// compact effort labels so up to 5 options fit inside a single-row iOS segmented control.
export function compactEffortLabel(id: string, fallback?: string): string {
  switch (id.trim().toLowerCase()) {
    case 'none':
      return 'None'
    case 'minimal':
      return 'Min'
    case 'low':
      return 'Low'
    case 'medium':
    case 'med':
      return 'Med'
    case 'high':
      return 'High'
    case 'xhigh':
      return 'XHigh'
    case 'max':
      return 'Max'
    case 'light':
      return 'Light'
    case 'standard':
      return 'Standard'
    case 'hard':
      return 'Hard'
    default:
      return fallback || effortDisplayLabel(id) || id
  }
}

const EFFORT_LEVEL_ORDER = ['light', 'standard', 'hard', 'max'] as const

// sort effort levels in canonical ladder order (Light | Standard | Hard | Max)
// regardless of server map iteration order.
export function orderedEffortLevels(levels: readonly string[] | undefined): { value: string; label: string }[] {
  const source = levels?.length ? [...levels] : [...EFFORT_LEVEL_ORDER]
  const rank = (level: string) => {
    const idx = EFFORT_LEVEL_ORDER.indexOf(level.toLowerCase() as (typeof EFFORT_LEVEL_ORDER)[number])
    return idx >= 0 ? idx : EFFORT_LEVEL_ORDER.length
  }
  return source
    .sort((a, b) => rank(a) - rank(b))
    .map((level) => ({ value: level, label: compactEffortLabel(level) }))
}

// ultra-short effort suffix for the quiet 34pt slot row in Chats ("md, Std").
export function slotEffortTag(effort: string | undefined): string | undefined {
  const normalized = effort?.trim().toLowerCase()
  if (!normalized) return undefined
  if (normalized === 'standard' || normalized === 'medium') return 'Std'
  if (normalized === 'light' || normalized === 'low') return 'Light'
  if (normalized === 'hard' || normalized === 'high') return 'Hard'
  if (normalized === 'xhigh') return 'XHigh'
  if (normalized === 'max') return 'Max'
  return effortDisplayLabel(normalized)
}

export type ProviderDotTone = 'primary' | 'orange' | 'blue' | 'secondary' | 'purple' | 'green'

export function providerDotTone(providerId: string): ProviderDotTone {
  switch (providerId.toLowerCase()) {
    case 'claude':
      return 'orange'
    case 'gemini':
    case 'agy':
      return 'blue'
    case 'grok':
    case 'xai':
      return 'secondary'
    case 'muse':
    case 'meta':
      return 'purple'
    case 'opencode':
      return 'green'
    default:
      return 'primary'
  }
}

export function providerDotCssColor(providerId: string): string {
  switch (providerDotTone(providerId)) {
    case 'orange':
      return 'var(--orange9, #d97757)'
    case 'blue':
      return 'var(--blue9, #007aff)'
    case 'purple':
      return 'var(--purple9, #8b5cf6)'
    case 'green':
      return 'var(--green9, #34c759)'
    case 'secondary':
      return 'var(--color9)'
    default:
      return 'var(--color12)'
  }
}

// quiet rotation preview shown under a group ("Sol, Neon, Opus").
export function groupMembersPreview(catalog: ApiAgentCatalog, groupId: string, maxItems = 4): string | undefined {
  const group = catalog.groups?.find((item) => item.id === groupId)
  if (!group) return undefined
  const labels: string[] = []
  const seen = new Set<string>()
  const pushLabel = (raw: string | undefined) => {
    const label = raw?.trim()
    if (!label || seen.has(label)) return
    seen.add(label)
    labels.push(label)
  }
  for (const model of group.models ?? []) {
    pushLabel(model.label || modelDisplayLabel(model.id))
    if (labels.length >= maxItems) return labels.join(', ')
  }
  const rawMembers = (group.tiers ?? []).flat()
  if (rawMembers.length) {
    const runnerById = new Map(catalog.runners.runners.map((runner) => [runner.id, runner]))
    for (const raw of rawMembers) {
      const bare = raw.replace(/^(?:model|group|agent):/, '')
      const runner = runnerById.get(bare)
      const model = typeof runner?.defaults.model === 'string' ? runner.defaults.model : undefined
      pushLabel(model ? modelDisplayLabel(model) : runner?.presentation.label || modelDisplayLabel(bare))
      if (labels.length >= maxItems) break
    }
  }
  return labels.length ? labels.join(', ') : undefined
}

// encode one fallback stack entry to the daemon's `who` LaunchSelector syntax.
export function encodeWhoFallback(entry: WhoFallbackEntry, catalog: ApiAgentCatalog): string | undefined {
  if (entry.kind === 'group') {
    return entry.groupId ? `group:${entry.groupId}` : undefined
  }
  const matched = recipeFor(catalog, {
    provider: entry.providerId,
    model: entry.modelId,
    effort: entry.effort,
  })
  const base = entry.modelId?.trim() || matched?.id || entry.providerId
  if (!base) return undefined
  if (entry.modelId?.trim() && entry.effort?.trim()) {
    return `model:${base}:${entry.effort.trim()}`
  }
  return `model:${base}`
}

export function encodeWhoFallbacks(entries: readonly WhoFallbackEntry[], catalog: ApiAgentCatalog): string[] {
  return entries
    .map((entry) => encodeWhoFallback(entry, catalog))
    .filter((value): value is string => !!value)
}

export type FallbackRowDisplay = {
  title: string
  kindLabel: string
  subtitle?: string
  effortLabel?: string
}

export function describeWhoFallback(entry: WhoFallbackEntry, catalog: ApiAgentCatalog): FallbackRowDisplay {
  if (entry.kind === 'group') {
    return {
      title: entry.groupId,
      kindLabel: 'Group',
      subtitle: groupMembersPreview(catalog, entry.groupId),
      effortLabel: entry.effort ? compactEffortLabel(entry.effort) : undefined,
    }
  }
  const models = launchModels(catalog, entry.providerId)
  const modelLabel = entry.modelId
    ? models.find((item) => item.id === entry.modelId)?.label ?? modelDisplayLabel(entry.modelId)
    : launchProviders(catalog).find((item) => item.id === entry.providerId)?.label ?? entry.providerId
  return {
    title: modelLabel,
    kindLabel: 'Model',
    effortLabel: entry.effort ? compactEffortLabel(entry.effort) : undefined,
  }
}

export function suggestedNextFallback(
  existing: readonly WhoFallbackEntry[],
  catalog: ApiAgentCatalog,
): WhoFallbackEntry {
  const usedGroups = new Set(existing.filter((e) => e.kind === 'group').map((e) => e.groupId))
  const usedModels = new Set(
    existing.filter((e) => e.kind === 'model').map((e) => `${e.providerId}:${e.modelId ?? ''}`),
  )
  const providers = launchProviders(catalog)
  const groups = launchGroups(catalog)
  // if we have fewer than 2 model picks and another provider is available, suggest it first;
  // otherwise fall back to a runner group (matches the approved Handoff sketch).
  if (existing.every((e) => e.kind === 'model') && existing.length === 1) {
    const otherProvider = providers.find((provider) => provider.id !== existing[0].providerId)
    if (otherProvider) {
      const firstModel = launchModels(catalog, otherProvider.id)[0]
      if (!usedModels.has(`${otherProvider.id}:${firstModel?.id ?? ''}`)) {
        return {
          id: newFallbackId(),
          kind: 'model',
          providerId: otherProvider.id,
          modelId: firstModel?.id,
          effort: existing[0].effort,
        }
      }
    }
  }
  const nextGroup = groups.find((group) => !usedGroups.has(group.id))
  if (nextGroup) {
    return {
      id: newFallbackId(),
      kind: 'group',
      groupId: nextGroup.id,
      effort: 'standard',
    }
  }
  for (const provider of providers) {
    for (const model of launchModels(catalog, provider.id)) {
      if (!usedModels.has(`${provider.id}:${model.id}`)) {
        return {
          id: newFallbackId(),
          kind: 'model',
          providerId: provider.id,
          modelId: model.id,
        }
      }
    }
  }
  const fallbackGroup = groups[0]
  if (fallbackGroup) {
    return { id: newFallbackId(), kind: 'group', groupId: fallbackGroup.id, effort: 'standard' }
  }
  const fallbackProvider = providers[0]
  return {
    id: newFallbackId(),
    kind: 'model',
    providerId: fallbackProvider?.id ?? 'claude',
    modelId: fallbackProvider ? launchModels(catalog, fallbackProvider.id)[0]?.id : undefined,
  }
}

export function moveFallback(
  list: readonly WhoFallbackEntry[],
  index: number,
  delta: -1 | 1,
): WhoFallbackEntry[] {
  const target = index + delta
  if (index < 0 || index >= list.length || target < 0 || target >= list.length) return [...list]
  const next = [...list]
  const [item] = next.splice(index, 1)
  next.splice(target, 0, item)
  return next
}
