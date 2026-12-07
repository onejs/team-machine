import { expect, test } from 'bun:test'
import { apiSpawnBody } from './api'
import type { ApiAgent, ApiAgentCatalog } from './api'
import catalogFixture from './fixtures/runner-catalog.json'
import {
  emptySpawnDraft,
  patchDraftProfile,
  resolveSpawnDraft,
  setDraftAgentProfile,
  setDraftLaunchTarget,
  spawnDraftSeedForSession,
  type SpawnDraftSeed,
} from './spawnDraft'

const catalog = catalogFixture as unknown as ApiAgentCatalog

test('manual draft resolves provider model and effort to a bare configured recipe', () => {
  let draft = emptySpawnDraft()
  let resolved = resolveSpawnDraft(draft, catalog)
  const claude = resolved.launchTargets.find((target) => target.id === 'agent:claude')!
  draft = setDraftLaunchTarget(draft, claude)
  resolved = resolveSpawnDraft(draft, catalog)
  draft = patchDraftProfile(draft, resolved, { model: 'fable' })
  resolved = resolveSpawnDraft(draft, catalog)
  draft = patchDraftProfile(draft, resolved, { effort: 'high' })
  resolved = resolveSpawnDraft(draft, catalog)

  expect(resolved.runner?.id).toBe('claude')
  expect(resolved.intent).toEqual({
    runner: 'claude',
    accountStrategy: 'round_robin',
    options: { model: 'fable', effort: 'high' },
  })
  expect(resolved.intent).not.toHaveProperty('agent')
})

test('configurable runner selections reach spawn options including fast mode', () => {
  const configurableCatalog: ApiAgentCatalog = {
    ...catalog,
    runners: {
      ...catalog.runners,
      runners: catalog.runners.runners.map((runner) => runner.id === 'codex'
        ? {
            ...runner,
            defaults: { ...runner.defaults, 'service-tier': 'fast' },
            options: {
              ...runner.options,
              model: {
                type: 'enum' as const,
                label: 'Model',
                values: [
                  { value: 'gpt-5.6-sol', label: 'Sol', compatible_with: {} },
                  { value: 'gpt-5.6-luna', label: 'Luna', compatible_with: {} },
                ],
              },
              effort: {
                type: 'enum' as const,
                label: 'Effort',
                values: ['low', 'medium', 'high', 'xhigh', 'max', 'ultra'].map((value) => ({
                  value,
                  label: value,
                  compatible_with: {},
                })),
              },
              'service-tier': {
                type: 'enum' as const,
                label: 'Service tier',
                values: [
                  {
                    value: 'default',
                    label: 'Default',
                    compatible_with: { model: ['gpt-5.6-sol', 'gpt-5.6-luna'] },
                  },
                  {
                    value: 'fast',
                    label: 'Fast',
                    compatible_with: { model: ['gpt-5.6-sol'] },
                  },
                ],
              },
            },
          }
        : runner),
    },
  }
  let draft = emptySpawnDraft()
  let resolved = resolveSpawnDraft(draft, configurableCatalog)
  const codex = resolved.launchTargets.find((target) => target.id === 'agent:codex')!
  draft = setDraftLaunchTarget(draft, codex)
  resolved = resolveSpawnDraft(draft, configurableCatalog)
  expect(resolved.profile.effort).toBe('xhigh')
  expect(resolved.profile.serviceTier).toBe('default')
  expect(resolved.intent).toEqual({
    runner: 'codex',
    accountStrategy: 'round_robin',
    options: { 'service-tier': 'default' },
  })
  draft = patchDraftProfile(draft, resolved, { effort: 'low', serviceTier: 'fast' })
  resolved = resolveSpawnDraft(draft, configurableCatalog)

  expect(resolved.profile.serviceTier).toBe('fast')
  expect(resolved.speedOptions.some(({ id }) => id === 'fast')).toBeTrue()
  expect(resolved.intent).toEqual({
    runner: 'codex',
    accountStrategy: 'round_robin',
    options: { effort: 'low' },
  })

  draft = patchDraftProfile(draft, resolved, { model: 'gpt-5.6-luna' })
  resolved = resolveSpawnDraft(draft, configurableCatalog)
  expect(resolved.speedOptions.some(({ id }) => id === 'fast')).toBeFalse()
  expect(resolved.profile.serviceTier).toBe('default')
  expect(resolved.intent).toEqual({
    runner: 'codex',
    accountStrategy: 'round_robin',
    options: { model: 'gpt-5.6-luna', effort: 'low', 'service-tier': 'default' },
  })
})

test('account selection pins the account without changing the recipe path', () => {
  const initial = resolveSpawnDraft(emptySpawnDraft(), catalog)
  const account = initial.launchTargets.find((target) => target.id === 'account:claude:work')!
  const resolved = resolveSpawnDraft(setDraftLaunchTarget(emptySpawnDraft(), account), catalog)
  expect(resolved.account).toBe('work')
  expect(resolved.intent).toMatchObject({ account: 'work' })
  expect(resolved.intent).not.toHaveProperty('agent')
})

test('model changes return account routing to Smart', () => {
  let draft = emptySpawnDraft()
  let resolved = resolveSpawnDraft(draft, catalog)
  const account = resolved.launchTargets.find((target) => target.id === 'account:claude:oss')!
  draft = setDraftLaunchTarget(draft, account)
  resolved = resolveSpawnDraft(draft, catalog)

  draft = patchDraftProfile(draft, resolved, { model: 'fable' })
  resolved = resolveSpawnDraft(draft, catalog)

  expect(resolved.selectedLaunchTargetId).toBe('agent:claude')
  expect(resolved.account).toBeUndefined()
  expect(resolved.intent).toMatchObject({
    options: { model: 'fable' },
  })
  expect(resolved.intent).not.toHaveProperty('account')
})

test('a shell target reaches a hook runner but never a named non-hook runner', () => {
  const withTargets: ApiAgentCatalog = {
    ...catalog,
    execution_targets: [{ id: 'linux-builder-2', label: 'Remote shell' }],
  }
  const claudeDraft = { ...emptySpawnDraft(), launchTargetId: 'agent:claude', executionTarget: 'linux-builder-2' }
  expect(resolveSpawnDraft(claudeDraft, withTargets).executionTarget).toBe('linux-builder-2')
  const opencodeDraft = { ...emptySpawnDraft(), launchTargetId: 'agent:opencode', executionTarget: 'linux-builder-2' }
  const resolved = resolveSpawnDraft(opencodeDraft, withTargets)
  expect(resolved.runner?.adapter).toBe('opencode')
  expect(resolved.executionTarget).toBeUndefined()
  expect(resolved.intent).not.toHaveProperty('executionTarget')
})

test('configured groups spawn with no named profile', () => {
  const initial = resolveSpawnDraft(emptySpawnDraft(), catalog)
  const group = initial.launchTargets.find((target) => target.id === 'group:lg')!
  const resolved = resolveSpawnDraft(setDraftLaunchTarget(emptySpawnDraft(), group), catalog)
  expect(resolved.intent).toEqual({
    group: 'lg',
    accountStrategy: 'round_robin',
  })
})

test('runner implementation names stay behind provider model and effort choices', () => {
  const initial = resolveSpawnDraft(emptySpawnDraft(), catalog)
  expect(initial.launchTargets.map((target) => target.kind)).not.toContain('runner')
  expect(initial.launchTargets.find((target) => target.id === 'agent:claude')?.label).toBe('Claude')
  expect(initial.launchTargets.find((target) => target.id === 'agent:codex')?.label).toBe('Codex')
})

test('an unavailable recipe never produces a spawn intent', () => {
  const unavailableCatalog: ApiAgentCatalog = {
    ...catalog,
    runners: {
      ...catalog.runners,
      runners: catalog.runners.runners.map((runner) => runner.id === 'opencode'
        ? { ...runner, available: false, unavailable_reason: 'not installed' }
        : runner),
    },
  }
  const initial = resolveSpawnDraft(emptySpawnDraft(), unavailableCatalog)
  const target = initial.launchTargets.find((candidate) => candidate.id === 'agent:opencode')!
  const resolved = resolveSpawnDraft(setDraftLaunchTarget(emptySpawnDraft(), target), unavailableCatalog)
  expect(resolved.runner?.id).toBe('opencode')
  expect(resolved.intent).toBeUndefined()
})

test('a configured string-model route with no explicit overrides still produces a runner intent', () => {
  const template = catalog.runners.runners.find((runner) => runner.id === 'opencode')!
  const lunaCatalog: ApiAgentCatalog = {
    ...catalog,
    runners: {
      ...catalog.runners,
      runners: [
        ...catalog.runners.runners,
        {
          ...template,
          id: 'luna-route',
          adapter: 'claude',
          options: {
            model: { type: 'string', label: 'Model', values: [] },
          },
          defaults: { model: 'luna' },
          available: true,
          unavailable_reason: null,
          account_provider: null,
          account_ids: [],
          active_account: null,
          default_account: null,
          presentation: { provider: 'luna', label: 'Luna', create_session: true },
        },
      ],
    },
  }
  const initial = resolveSpawnDraft(emptySpawnDraft(), lunaCatalog)
  const target = initial.launchTargets.find((candidate) => candidate.id === 'agent:luna')!
  const resolved = resolveSpawnDraft(setDraftLaunchTarget(emptySpawnDraft(), target), lunaCatalog)
  expect(resolved.runner?.id).toBe('luna-route')
  expect(resolved.profile.model).toBe('luna')
  expect(resolved.intent).toEqual({
    runner: 'luna-route',
  })
  expect(resolved.intent).not.toHaveProperty('options')
  expect(resolved.intent).not.toHaveProperty('account')
  expect(resolved.intent).not.toHaveProperty('accountStrategy')
})

test('a selectable harness choice reaches the spawn intent', () => {
  const template = catalog.runners.runners.find((runner) => runner.id === 'opencode')!
  const choices = (values: string[]) => values.map((value) => ({ value, label: value, compatible_with: {} }))
  const museCatalog: ApiAgentCatalog = {
    ...catalog,
    runners: {
      ...catalog.runners,
      runners: [
        ...catalog.runners.runners,
        {
          ...template,
          id: 'muse',
          adapter: 'codex',
          options: {
            harness: { type: 'enum', label: 'Harness', values: choices(['codex', 'claude']) },
            model: { type: 'enum', label: 'Model', values: choices(['muse-spark']) },
          },
          defaults: { harness: 'codex', model: 'muse-spark' },
          available: true,
          unavailable_reason: null,
          account_provider: null,
          account_ids: [],
          active_account: null,
          default_account: null,
          presentation: { provider: 'meta', label: 'Muse', create_session: true },
        },
      ],
    },
    provider_capabilities: {
      schema: 1,
      revision: 'muse',
      entries: [{
        provider_id: 'meta',
        label: 'Muse',
        adapter: 'codex',
        runner_ids: ['muse'],
        harnesses: ['codex', 'claude'],
        descriptor_source: 'configured_overlay',
        descriptor_version: 1,
        available: true,
        models: { discovery: 'runner_configured', entries: [{ id: 'muse-spark', label: 'Muse' }], accepts_unknown_id: false, refresh: 'none' },
        input: {
          steer: { support: 'native', boundary: 'turn' },
          interrupt: { support: 'native', boundary: 'immediate' },
        },
        history: { resume: { support: 'native', cursor_kind: 'harness_session_id' } },
        degraded: { state: 'none', lost: [], fallbacks: [], ui_policy: 'hide', raw_evidence_preserved: true },
      }],
    },
  }
  let draft = emptySpawnDraft()
  let resolved = resolveSpawnDraft(draft, museCatalog)
  draft = setDraftLaunchTarget(draft, resolved.launchTargets.find((target) => target.id === 'agent:meta')!)
  resolved = resolveSpawnDraft(draft, museCatalog)
  expect(resolved.intent).toEqual({ runner: 'muse' })

  draft = patchDraftProfile(draft, resolved, { harness: 'claude' })
  resolved = resolveSpawnDraft(draft, museCatalog)
  expect(resolved.intent).toEqual({
    runner: 'muse',
    options: { harness: 'claude' },
  })
})

test('a Fable source seeds the model and effort with Smart routing, even from a fixed account', () => {
  const source = {
    runner: 'fable-high',
    harness: 'claude',
    runner_options: { approval: 'bypass', effort: 'high', model: 'fable' },
    launch_account: { strategy: 'fixed', name: 'oss', service_tier: null },
  }
  const seed = spawnDraftSeedForSession(source)
  const resolved = resolveSpawnDraft(emptySpawnDraft(), catalog, ['agent:codex'], seed)
  expect(resolved.selectedLaunchTargetId).toBe('agent:claude')
  expect(resolved.profile.agent).toBe('claude')
  expect(resolved.profile.model).toBe('fable')
  expect(resolved.profile.effort).toBe('high')
  expect(resolved.runner?.id).toBe('claude')
  expect(resolved.intent).toEqual({
    runner: 'claude',
    accountStrategy: 'round_robin',
    options: { model: 'fable', effort: 'high' },
  })
  expect(resolved.replacementIntent).toEqual({})
  const pinned = resolved.launchTargets.find((target) => target.id === 'account:claude:oss')!
  const explicit = resolveSpawnDraft(setDraftLaunchTarget(emptySpawnDraft(), pinned), catalog, [], seed)
  expect(explicit.replacementIntent).toEqual({
    runner: 'claude',
    account: 'oss',
    options: { model: 'fable', effort: 'high' },
  })
})

test('explicit picks override the seed piecemeal and a model edit returns to Smart', () => {
  const seed = spawnDraftSeedForSession({
    runner: 'fable-high',
    harness: 'claude',
    runner_options: { effort: 'high', model: 'fable' },
  })!
  let draft = emptySpawnDraft()
  let resolved = resolveSpawnDraft(draft, catalog, [], seed)
  draft = patchDraftProfile(draft, resolved, { model: 'sonnet' })
  resolved = resolveSpawnDraft(draft, catalog, [], seed)
  expect(resolved.profile.model).toBe('sonnet')
  expect(resolved.profile.effort).toBe('high')
  expect(resolved.selectedLaunchTargetId).toBe('agent:claude')
  expect(resolved.intent).toMatchObject({ options: { model: 'sonnet' } })
  expect(resolved.intent).not.toHaveProperty('account')

  const codex = resolved.launchTargets.find((target) => target.id === 'agent:codex')!
  draft = setDraftLaunchTarget(draft, codex)
  resolved = resolveSpawnDraft(draft, catalog, [], seed)
  expect(resolved.selectedLaunchTargetId).toBe('agent:codex')
  expect(resolved.profile.agent).toBe('codex')
  expect(resolved.intent).not.toHaveProperty('account')
})

test('switching provider drops the seeded model and effort', () => {
  const seed: SpawnDraftSeed = { runnerId: 'fable-high', model: 'fable', effort: 'high' }
  let draft = emptySpawnDraft()
  let resolved = resolveSpawnDraft(draft, catalog, [], seed)
  expect(resolved.selectedLaunchTargetId).toBe('agent:claude')
  draft = patchDraftProfile(draft, resolved, { agent: 'codex' })
  resolved = resolveSpawnDraft(draft, catalog, [], seed)
  expect(resolved.profile.agent).toBe('codex')
  expect(resolved.selectedLaunchTargetId).toBe('agent:codex')
  expect(resolved.profile.model).not.toBe('fable')
})

test('an unknown parent runner falls back to recents and defaults', () => {
  const seed: SpawnDraftSeed = { runnerId: 'retired-runner', model: 'fable' }
  const resolved = resolveSpawnDraft(emptySpawnDraft(), catalog, ['agent:codex'], seed)
  expect(resolved.selectedLaunchTargetId).toBe('agent:codex')
  expect(resolved.profile.agent).toBe('codex')
  const fresh = resolveSpawnDraft(emptySpawnDraft(), catalog, [], seed)
  expect(fresh.selectedLaunchTargetId).toBe('agent:claude')
})

test('a recent account keeps the provider but opens the next chat on Smart', () => {
  const resolved = resolveSpawnDraft(emptySpawnDraft(), catalog, ['account:codex:work'])
  expect(resolved.selectedLaunchTargetId).toBe('agent:codex')
  expect(resolved.intent).toMatchObject({ accountStrategy: 'round_robin' })
  expect(resolved.intent).not.toHaveProperty('account')
})

test('sessions without reusable settings produce no seed', () => {
  expect(spawnDraftSeedForSession(undefined)).toBeUndefined()
  expect(spawnDraftSeedForSession({})).toBeUndefined()
  expect(spawnDraftSeedForSession({ runner: '  ', runner_options: { model: '' } })).toBeUndefined()
})

test('a profile rides alongside the resolved runner', () => {
  const profile = {
    id: 'global:reviewer',
    default_runner: 'fable-high',
    presentation: { create_session: true },
  } as ApiAgent
  const catalogWithProfile = { ...catalog, agents: [profile] }
  const draft = setDraftAgentProfile(emptySpawnDraft(), profile.id)
  const resolved = resolveSpawnDraft(draft, catalogWithProfile)
  expect(resolved.agentProfile).toBe(profile.id)
  expect(resolved.intent).toMatchObject({ agent: profile.id, runner: resolved.runner?.id })
  expect(resolved.runner).toBeDefined()
})

test('first-composer default skips a signed-out provider with agent_refusal in favor of the first ready provider', () => {
  const firstAvailable = catalog.runners.runners.find((runner) => runner.available)!
  const firstProvider = firstAvailable.presentation.provider
  const catalogWithSignedOutFirst = {
    ...catalog,
    runners: {
      ...catalog.runners,
      runners: catalog.runners.runners.map((runner) =>
        runner.presentation.provider === firstProvider
          ? { ...runner, agent_refusal: `${firstProvider} is not signed in on this machine` }
          : { ...runner, agent_refusal: null },
      ),
    },
  }
  const resolved = resolveSpawnDraft(emptySpawnDraft(), catalogWithSignedOutFirst)
  expect(resolved.profile.agent).not.toBe(firstProvider)
  expect(resolved.runner?.agent_refusal).toBeNull()

  // explicit pick of the signed-out provider still stays launchable for a person
  const explicit = resolveSpawnDraft(
    { ...emptySpawnDraft(), launchTargetId: `agent:${firstProvider}` },
    catalogWithSignedOutFirst,
  )
  expect(explicit.profile.agent).toBe(firstProvider)
  expect(explicit.runner?.presentation.provider).toBe(firstProvider)
})
