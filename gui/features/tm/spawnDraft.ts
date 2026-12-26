import { useMemo, useState } from 'react'
import type { ApiAgent, ApiAgentCatalog, ApiExecutionTarget, ApiRunner, ApiRunnerOptionValue, ApiLaunchSpec } from './api'
import {
  launchEfforts,
  launchModels,
  launchProviders,
  launchRecipes,
  spawnPayloadFor,
} from './catalogProfiles'
import {
  constrainLaunchSelection,
  rankingPreferenceFromRecents,
  resolveLaunchSelection,
} from './launchSelection'
import { launchTargetOptions, smartRoutingTargetId } from './spawnModel'
import { placeholderSessionRow } from './sessionView'
import {
  resolvedRunnerOptionValues,
  runnerOptionOverridesForValues,
  runnerOptionOverridesWithChange,
} from './runnerOptions'
import { runnerApprovalOptions, runnerSpeedOptions, sessionServiceTier } from './sessionSpeed'
import { recordLaunchTargetUse, useLaunchTargetRecents } from './spawnRecents'
import type {
  AgentLaunchTargetOption,
  AgentSpawnKind,
  AgentSpawnMode,
} from './types'

export type SpawnProfile = {
  agent: AgentSpawnKind
  mode: AgentSpawnMode
  model?: string
  effort?: string
  harness?: string
  serviceTier: string
  approval?: string
}

export type SpawnDraft = {
  agentProfile?: string
  launchTargetId?: string
  executionTarget?: string
  agent?: AgentSpawnKind
  mode?: AgentSpawnMode
  compactAt?: number
  selectionsByAgent: Record<string, { model?: string; effort?: string; serviceTier?: string; approval?: string; harness?: string }>
  createTree: boolean
  branch: string
  path: string
}

export type ResolvedSpawnDraft = {
  profiles: ApiAgent[]
  agentProfile?: string
  launchTargets: AgentLaunchTargetOption[]
  selectedLaunchTargetId?: string
  executionLocalLabel?: string
  executionTargets: ApiExecutionTarget[]
  executionTarget?: string
  profile: SpawnProfile
  runner?: ApiRunner
  account?: string
  speedOptions: ReturnType<typeof runnerSpeedOptions>
  approvalOptions: ReturnType<typeof runnerApprovalOptions>
  intent?: ApiLaunchSpec
  replacementIntent?: ApiLaunchSpec
}

// the launch form already knows this identity. keep it while the daemon mints
// its session id, then let the ordinary Zero row replace it.
export function pendingLaunchSessionRow(draft: ResolvedSpawnDraft, target: {
  title: string
  machineId?: string
  projectId?: string
  treeId?: string
  cwd?: string
  parentId?: string
}) {
  return {
    ...placeholderSessionRow('', target.title),
    machine_id: target.machineId ?? null,
    project_id: target.projectId ?? null,
    worktree_id: target.treeId ?? null,
    cwd: target.cwd ?? '',
    parent_id: target.parentId ?? null,
    harness: draft.profile.harness ?? draft.runner?.adapter ?? '',
    runner: draft.runner?.id ?? null,
    runner_mode: draft.profile.mode,
    runner_options: { ...draft.runner?.defaults, ...draft.intent?.options },
    permissions: null,
    agent: draft.agentProfile ?? null,
    model: draft.profile.model ?? null,
    effort: draft.profile.effort ?? null,
    started_at_ms: Date.now(),
    launch_account: {
      provider: draft.profile.agent,
      requested: draft.account ?? 'auto',
      name: draft.account ?? 'Auto',
      strategy: draft.account ? 'fixed' : 'round_robin',
      status_at_start: 'pending',
    },
  }
}

export function emptySpawnDraft(): SpawnDraft {
  return {
    selectionsByAgent: {},
    createTree: false,
    branch: '',
    path: '',
  }
}

// a launch sheet opened from an existing session (mobile New Child Session)
// starts from that session's settings. every field stays editable: explicit
// draft choices always win, the seed only fills what was not touched.
export type SpawnDraftSeed = {
  runnerId?: string
  provider?: string
  model?: string
  effort?: string
  harness?: string
  serviceTier?: string
}

export type SpawnDraftSeedSource = {
  runner?: string | null
  harness?: string | null
  runner_options?: Readonly<Record<string, ApiRunnerOptionValue>> | null
  launch_account?: {
    service_tier?: string | null
  } | null
}

function seedText(value: unknown): string | undefined {
  return typeof value === 'string' && value.trim() ? value : undefined
}

export function spawnDraftSeedForSession(
  session: SpawnDraftSeedSource | undefined,
): SpawnDraftSeed | undefined {
  if (!session) return undefined
  const options = session.runner_options ?? {}
  const runnerId = seedText(session.runner)
  const model = seedText(options['model'])
  const effort = seedText(options['effort'])
  const harness = seedText(options['harness']) ?? seedText(session.harness)
  const serviceTier = sessionServiceTier(session) === 'fast' ? 'fast' : undefined
  if (!runnerId && !model && !effort && !harness && !serviceTier) return undefined
  return { runnerId, model, effort, harness, serviceTier }
}

export function resolveSpawnDraft(
  draft: SpawnDraft,
  catalog: ApiAgentCatalog,
  recentTargetIds: readonly string[] = [],
  seed?: SpawnDraftSeed,
): ResolvedSpawnDraft {
  const profiles = catalog.agents.filter((agent) => agent.presentation.create_session)
  const selectedProfile = profiles.find((agent) => agent.id === draft.agentProfile)
  const launchTargets = launchTargetOptions(catalog)
  const providers = launchProviders(catalog)
  const providerIds = new Set(providers.map((provider) => provider.id))
  // a signed-out or paused provider stays listed and launchable if picked,
  // but a ready provider wins the default selection
  const ready = new Set(
    catalog.runners.runners
      .filter((runner) => runner.available && !runner.agent_refusal)
      .map((runner) => runner.presentation.provider),
  )
  const launchable = new Set(
    catalog.runners.runners
      .filter((runner) => runner.available)
      .map((runner) => runner.presentation.provider),
  )
  const defaultProvider = (
    providers.find((provider) => ready.has(provider.id))
    ?? providers.find((provider) => launchable.has(provider.id))
    ?? providers[0]
  )?.id
  const sourceProvider = catalog.runners.runners.find((runner) => runner.id === seed?.runnerId)
    ?.presentation.provider ?? seed?.provider
  const seedProvider = sourceProvider && providerIds.has(sourceProvider) ? sourceProvider : undefined
  const preferred = catalog.runners.runners.find(runner => runner.options?.model?.values.some(choice => choice.new_chat))
  const preferredProvider = preferred?.presentation.provider
  const selectedLaunchTarget =
    launchTargets.find((target) => target.id === draft.launchTargetId)
    ?? (seedProvider ? launchTargets.find((target) => target.id === `agent:${seedProvider}`) : undefined)
    ?? (preferredProvider && !draft.agent ? launchTargets.find(target => target.id === `agent:${preferredProvider}`) : undefined)
    ?? recentTargetIds.map((id) => launchTargets.find((target) => target.id === smartRoutingTargetId(id))).find(Boolean)
    ?? launchTargets.find((target) => target.id === `agent:${draft.agent ?? defaultProvider}`)
    ?? launchTargets[0]
  const executionTargets = catalog.execution_targets ?? []
  const common = {
    profiles,
    agentProfile: selectedProfile?.id,
    launchTargets,
    selectedLaunchTargetId: selectedLaunchTarget?.id,
    executionLocalLabel: catalog.execution_local_label,
    executionTargets,
  }
  const targetProvider = selectedLaunchTarget?.kind === 'group'
    ? undefined
    : selectedLaunchTarget?.agent
  const agent = targetProvider && providerIds.has(targetProvider)
    ? targetProvider
    : draft.agent && providerIds.has(draft.agent)
      ? draft.agent
      : seedProvider ?? defaultProvider ?? ''
  const explicitSelection = draft.selectionsByAgent[agent] ?? {}
  const seededSelection = seedProvider === agent ? seed : undefined
  const storedSelection = {
    model: explicitSelection.model ?? seededSelection?.model
      ?? (preferredProvider === agent ? preferred?.options.model?.values.find(choice => choice.new_chat)?.value as string | undefined : undefined),
    effort: explicitSelection.effort ?? seededSelection?.effort,
    serviceTier: explicitSelection.serviceTier ?? seededSelection?.serviceTier,
    harness: explicitSelection.harness ?? seededSelection?.harness,
  }
  const selectedRecipe = selectedLaunchTarget?.kind === 'runner'
    ? launchRecipes(catalog).find((recipe) => recipe.id === selectedLaunchTarget.runner)
    : undefined
  const preference = rankingPreferenceFromRecents(catalog, recentTargetIds)
  const accountStrategy = selectedLaunchTarget?.account ? 'explicit' as const : 'smart' as const
  const recommended = agent && selectedLaunchTarget?.kind !== 'group'
    ? resolveLaunchSelection(catalog, constrainLaunchSelection(catalog, {
        machineId: 'local',
        providerId: agent,
        harnessId: storedSelection.harness,
        runnerId: selectedRecipe?.id,
        accountId: selectedLaunchTarget?.account,
        accountStrategy,
      }, preference), preference)
    : undefined
  const modelOptions = agent ? launchModels(catalog, agent) : []
  const model = selectedRecipe
    ? selectedRecipe.model
    : modelOptions.some((option) => option.id === storedSelection.model)
      ? storedSelection.model
      : modelOptions.some((option) => option.id === recommended?.selection?.modelId)
        ? recommended?.selection?.modelId
        : modelOptions[0]?.id
  const effortOptions = agent ? launchEfforts(catalog, agent, model) : []
  const start = catalog.runners.runners.find(runner => runner.presentation.provider === agent
    && runner.options?.model?.values.some(choice => choice.value === model))?.options.model.values.find(choice => choice.value === model)?.starts_at
  const effort = selectedRecipe
    ? selectedRecipe.effort
    : effortOptions.some((option) => option.id === storedSelection.effort)
      ? storedSelection.effort
      : start && effortOptions.some(option => option.id === start) ? start
      : effortOptions.some((option) => option.id === recommended?.selection?.reasoning)
        ? recommended?.selection?.reasoning
        : effortOptions[0]?.id
  const resolved = agent && selectedLaunchTarget?.kind !== 'group'
    ? resolveLaunchSelection(catalog, constrainLaunchSelection(catalog, {
        machineId: 'local',
        providerId: agent,
        harnessId: storedSelection.harness,
        modelId: model,
        runnerId: selectedRecipe?.id,
        accountId: selectedLaunchTarget?.account,
        accountStrategy,
        reasoning: effort,
      }, preference), preference)
    : undefined
  const runner = selectedLaunchTarget?.kind === 'group' ? undefined : resolved?.route
  const speedOptions = runnerSpeedOptions(runner, { ...runner?.defaults, ...(model ? { model } : {}), ...(effort ? { effort } : {}) })
  const serviceTier = speedOptions.find((option) => option.id === storedSelection.serviceTier)?.id ?? 'default'
  const approvalOptions = runnerApprovalOptions(runner, { ...runner?.defaults })
  const defaultApproval = runner?.defaults.approval
  const approval = approvalOptions.find((option) => option.id === explicitSelection.approval)?.id
    ?? (typeof defaultApproval === 'string' ? defaultApproval : undefined)
  const profile: SpawnProfile = {
    agent,
    mode: draft.mode ?? runner?.mode ?? 'control',
    model,
    effort,
    harness: storedSelection.harness ?? resolved?.selection?.harnessId ?? runner?.adapter,
    serviceTier,
    approval,
  }
  let compatibleOverrides: Record<string, string | boolean> = {}
  if (runner && model !== undefined) {
    compatibleOverrides = runnerOptionOverridesWithChange(runner, compatibleOverrides, 'model', model)
  }
  if (runner && effort !== undefined) {
    compatibleOverrides = runnerOptionOverridesWithChange(runner, compatibleOverrides, 'effort', effort)
  }
  if (runner?.options?.['service-tier']?.type === 'enum') {
    if (speedOptions.some((choice) => choice.id === serviceTier)) {
      compatibleOverrides = runnerOptionOverridesWithChange(
        runner,
        compatibleOverrides,
        'service-tier',
        serviceTier,
      )
    }
  }
  const compatibleValues = resolvedRunnerOptionValues(runner, compatibleOverrides)
  const optionOverrides = runner
    ? runnerOptionOverridesForValues(runner, {
        harness: runner.options?.harness ? profile.harness : undefined,
        model,
        effort,
        'service-tier': runner.options?.['service-tier'] ? compatibleValues['service-tier'] : undefined,
        approval: runner.options?.approval ? approval : undefined,
      })
    : undefined
  // only Claude/Codex harnesses take a shell target. a named non-hook runner
  // (Gemini/agy, grok, …) runs on the session machine, so a remote shell pick made
  // for another provider never reaches its launch and never fails it.
  const shellTargetSupported = !runner || runner.adapter === 'claude' || runner.adapter === 'codex'
  // a stale pick (another machine's catalog) falls back to the session machine
  const executionTarget = shellTargetSupported && executionTargets.some((target) => target.id === draft.executionTarget)
    ? draft.executionTarget
    : undefined
  const baseIntent = selectedLaunchTarget?.kind === 'group'
    ? spawnPayloadFor({
        group: selectedLaunchTarget.agent,
        agent: selectedProfile?.id,
        accountStrategy: 'round_robin',
      })
    : runner?.available && resolved?.status !== 'unsupported'
      ? spawnPayloadFor({
          runner: runner.id,
          agent: selectedProfile?.id,
          account: selectedLaunchTarget?.account,
          accountStrategy: selectedLaunchTarget?.account || accountStrategy !== 'smart'
            || !runner.account_provider
            ? undefined
            : 'round_robin',
          options: optionOverrides && Object.keys(optionOverrides).length ? optionOverrides : undefined,
        })
      : undefined
  const intent = baseIntent && executionTarget ? { ...baseIntent, executionTarget } : baseIntent
  const choseRunner = draft.launchTargetId || explicitSelection.serviceTier !== undefined
    || explicitSelection.approval !== undefined

  return {
    ...common,
    executionTarget,
    profile,
    runner,
    account: selectedLaunchTarget?.account,
    speedOptions,
    approvalOptions,
    intent,
    replacementIntent: choseRunner ? intent : selectedProfile ? { agent: selectedProfile.id } : {},
  }
}

export function setDraftLaunchTarget(
  draft: SpawnDraft,
  target: AgentLaunchTargetOption,
): SpawnDraft {
  return {
    ...draft,
    launchTargetId: target.id,
    ...(target.kind === 'group' ? null : { agent: target.agent }),
  }
}

export function setDraftAgentProfile(
  draft: SpawnDraft,
  agentProfile: string | undefined,
): SpawnDraft {
  return draft.agentProfile === agentProfile ? draft : { ...draft, agentProfile }
}

export function patchDraftProfile(
  draft: SpawnDraft,
  resolved: ResolvedSpawnDraft,
  patch: Partial<SpawnProfile>,
): SpawnDraft {
  const agent = patch.agent ?? resolved.profile.agent
  const current = draft.selectionsByAgent[agent] ?? {}
  const changesRecipe = patch.agent !== undefined || patch.model !== undefined || patch.effort !== undefined
    || patch.harness !== undefined
  // changing the recipe (provider, model, effort, harness) drops any pinned
  // account back to Smart for the new recipe. an account picked after the
  // recipe is the one that launches.
  return {
    ...draft,
    agent,
    launchTargetId: changesRecipe
      ? `agent:${agent}`
      : draft.launchTargetId,
    mode: patch.mode ?? draft.mode,
    selectionsByAgent: {
      ...draft.selectionsByAgent,
      [agent]: {
        model: patch.model === undefined ? current.model : patch.model || undefined,
        effort: patch.effort === undefined ? current.effort : patch.effort || undefined,
        serviceTier: patch.serviceTier ?? current.serviceTier,
        approval: patch.approval ?? current.approval,
        harness: patch.agent !== undefined && patch.harness === undefined
          ? undefined
          : patch.harness === undefined ? current.harness : patch.harness || undefined,
      },
    },
  }
}

export type SpawnDraftController = ResolvedSpawnDraft & {
  draft: SpawnDraft
  createTree: boolean
  branch: string
  path: string
  error: string
  spawning: boolean
  setAgent: (agent: AgentSpawnKind) => void
  setLaunchTarget: (target: AgentLaunchTargetOption) => void
  setAgentProfile: (profile: string | undefined) => void
  setExecutionTarget: (target: string | undefined) => void
  patchProfile: (patch: Partial<SpawnProfile>) => void
  compactAt?: number
  setCompactAt: (tokens: number | undefined) => void
  setCreateTree: (createTree: boolean) => void
  setBranch: (branch: string) => void
  setPath: (path: string) => void
  setError: (error: string) => void
  setSpawning: (spawning: boolean) => void
}

export function useSpawnDraft(
  catalog: ApiAgentCatalog,
  open: boolean,
  seed?: SpawnDraftSeed,
  // the model and effort last picked per provider; a seeded open ignores them
  remembered?: SpawnDraft['selectionsByAgent'],
  // a failed launch reopens the sheet with exactly the draft it was submitted with
  restore?: SpawnDraft,
): SpawnDraftController {
  const launchTargetRecents = useLaunchTargetRecents()
  const openingDraft = () => restore ?? ({
    ...emptySpawnDraft(),
    selectionsByAgent: seed ? {} : { ...remembered },
  })
  const [draft, setDraft] = useState<SpawnDraft>(() => open ? openingDraft() : emptySpawnDraft())
  const [wasOpen, setWasOpen] = useState(open)
  const [error, setError] = useState('')
  const [spawning, setSpawning] = useState(false)
  // commit the opening draft with the sheet's first native tree and hold it through dismissal.
  if (open !== wasOpen) {
    setWasOpen(open)
    if (open) {
      setDraft(openingDraft())
      setError('')
      setSpawning(false)
    }
  }
  const resolved = useMemo(
    () => resolveSpawnDraft(draft, catalog, launchTargetRecents, seed),
    [catalog, draft, launchTargetRecents, seed],
  )

  return {
    ...resolved,
    draft,
    compactAt: draft.compactAt,
    createTree: draft.createTree,
    branch: draft.branch,
    path: draft.path,
    error,
    spawning,
    setAgent: (agent) => {
      const target = resolved.launchTargets.find((candidate) => candidate.id === `agent:${agent}`)
      if (target) recordLaunchTargetUse(target.id)
      setDraft((current) => patchDraftProfile(current, resolved, { agent }))
    },
    setLaunchTarget: (target) => {
      recordLaunchTargetUse(target.id)
      setDraft((current) => setDraftLaunchTarget(current, target))
    },
    setAgentProfile: (agentProfile) => setDraft((current) => setDraftAgentProfile(current, agentProfile)),
    setExecutionTarget: (executionTarget) => setDraft((current) => ({ ...current, executionTarget })),
    patchProfile: (patch) => setDraft((current) => patchDraftProfile(current, resolved, patch)),
    setCompactAt: (compactAt) => setDraft((current) => ({ ...current, compactAt })),
    setCreateTree: (createTree) => setDraft((current) => ({ ...current, createTree })),
    setBranch: (branch) => setDraft((current) => ({ ...current, branch })),
    setPath: (path) => setDraft((current) => ({ ...current, path })),
    setError,
    setSpawning,
  }
}
