import { expect, test } from 'bun:test'
import type { ApiAgentCatalog, ApiProviderCapabilityCatalog } from './api'
import catalogFixture from './fixtures/runner-catalog.json'
import {
  availableModels,
  axisOptions,
  capabilityDifferenceLine,
  capabilityForRunner,
  compactRouteSummary,
  compatibleRoutes,
  constrainLaunchSelection,
  degradedAction,
  groupedRoutes,
  rankingPreferenceFromRecents,
  rankedRoutes,
  resolveLaunchSelection,
} from './launchSelection'

const baseCatalog = catalogFixture as unknown as ApiAgentCatalog

function catalogWithCapabilities(
  capabilities: ApiProviderCapabilityCatalog,
  catalog: ApiAgentCatalog = baseCatalog,
): ApiAgentCatalog {
  return { ...catalog, provider_capabilities: capabilities }
}

function capabilityCatalog(): ApiProviderCapabilityCatalog {
  return {
    schema: 1,
    revision: 'cap-v1',
    entries: [
      {
        provider_id: 'claude',
        label: 'Claude',
        adapter: 'claude',
        runner_ids: ['claude'],
        harnesses: ['claude'],
        descriptor_source: 'compiled_adapter',
        descriptor_version: 1,
        available: true,
        transport: { kind: 'native_stdio' },
        models: {
          discovery: 'runner_configured',
          entries: [{
            id: 'opus',
            label: 'Opus',
            reasoning: { support: 'native', levels: ['low', 'high'], default: 'high', per_model: true, live_update: 'next_turn' },
          }],
          accepts_unknown_id: false,
          refresh: 'none',
        },
        input: {
          steer: { support: 'native', boundary: 'turn' },
          interrupt: { support: 'native', boundary: 'provider_boundary' },
        },
        history: { resume: { support: 'native', cursor_kind: 'harness_session_id' } },
        degraded: { state: 'none', lost: [], fallbacks: [], ui_policy: 'hide', raw_evidence_preserved: true },
      },
      {
        provider_id: 'deepseek',
        label: 'DeepSeek',
        adapter: 'claude',
        runner_ids: ['deepseek-v4'],
        harnesses: ['claude', 'pi'],
        descriptor_source: 'configured_overlay',
        descriptor_version: 1,
        available: true,
        auth: { owner: 'machine', account_provider: null, account_listing: 'unknown' },
        models: {
          discovery: 'runner_configured',
          entries: [{
            id: 'deepseek-v4',
            label: 'DeepSeek V4',
            reasoning: { support: 'emulated', levels: ['low', 'high'], default: 'high', per_model: true, live_update: 'restart' },
          }],
          accepts_unknown_id: false,
          refresh: 'none',
        },
        input: {
          steer: { support: 'best_effort', reason: 'Pi route queues after the current turn.' },
          interrupt: { support: 'best_effort', reason: 'signal fallback' },
        },
        history: { resume: { support: 'emulated', reason: 'relaunches the configured harness.' } },
        degraded: {
          state: 'partial',
          lost: ['steer'],
          fallbacks: [{ operation: 'steer', replacement: 'queue_next_turn', user_visible: true }],
          ui_policy: 'offer_fallback',
          raw_evidence_preserved: true,
        },
      },
      {
        provider_id: 'deepseek',
        label: 'DeepSeek via Pi',
        adapter: 'pi',
        runner_ids: ['deepseek-pi'],
        harnesses: ['pi'],
        descriptor_source: 'configured_overlay',
        descriptor_version: 1,
        available: true,
        models: {
          discovery: 'runner_configured',
          entries: [{ id: 'deepseek-v4', label: 'DeepSeek V4' }],
          accepts_unknown_id: false,
          refresh: 'none',
        },
        input: {
          steer: { support: 'native', boundary: 'turn' },
          interrupt: { support: 'native', boundary: 'immediate' },
        },
        history: { resume: { support: 'native', cursor_kind: 'harness_session_id' } },
        degraded: { state: 'none', lost: [], fallbacks: [], ui_policy: 'hide', raw_evidence_preserved: true },
      },
    ],
  }
}

function deepseekPiCatalog(): ApiAgentCatalog {
  const configured = baseCatalog.runners.runners.find((runner) => runner.id === 'deepseek-v4')!
  const deepseek = {
    ...configured,
    options: {
      ...configured.options,
      harness: {
        type: 'enum' as const,
        label: 'Harness',
        values: [
          { value: 'claude', label: 'Claude', description: null, compatible_with: {} },
          { value: 'pi', label: 'Pi', description: null, compatible_with: {} },
        ],
      },
    },
    defaults: { ...configured.defaults, harness: 'claude' },
  }
  const { harness: _harness, ...piOptions } = deepseek.options
  const { harness: _defaultHarness, ...piDefaults } = deepseek.defaults
  const pi = {
    ...deepseek,
    id: 'deepseek-pi',
    adapter: 'pi',
    options: piOptions,
    defaults: piDefaults,
    account_provider: null,
    account_ids: [],
    active_account: null,
    default_account: null,
    presentation: { ...deepseek.presentation, provider: 'deepseek', label: 'DeepSeek via Pi' },
  }
  return {
    ...catalogWithCapabilities(capabilityCatalog()),
    runners: {
      ...baseCatalog.runners,
      runners: [...baseCatalog.runners.runners.filter((runner) => runner.id !== deepseek.id), deepseek, pi],
    },
  }
}

test('model-first selection exposes every compatible harness route', () => {
  const catalog = deepseekPiCatalog()
  const routes = compatibleRoutes(catalog, {
    machineId: 'machine-a',
    providerId: 'deepseek',
    modelId: 'deepseek-v4',
  })
  expect(routes.map((route) => route.runner.id)).toEqual(['deepseek-pi', 'deepseek-v4'])
  expect(routes.map((route) => route.runner.adapter)).toEqual(['pi', 'claude'])
})

test('harness-first selection narrows to the provider and model without a name branch', () => {
  const routes = compatibleRoutes(deepseekPiCatalog(), {
    machineId: 'machine-a',
    harnessId: 'pi',
    providerId: 'deepseek',
    modelId: 'deepseek-v4',
  })
  expect(routes.map((route) => route.runner.id)).toEqual(['deepseek-pi', 'deepseek-v4'])
})

test('one selectable route resolves its alternate harness into runner options', () => {
  const catalog = deepseekPiCatalog()
  const result = resolveLaunchSelection(catalog, {
    machineId: 'machine-a',
    runnerId: 'deepseek-v4',
    providerId: 'deepseek',
    harnessId: 'pi',
    modelId: 'deepseek-v4',
  })

  expect(result.status).toBe('degraded')
  expect(result.selection).toMatchObject({
    runnerId: 'deepseek-v4',
    harnessId: 'pi',
    options: { harness: 'pi', model: 'deepseek-v4' },
  })
  expect(axisOptions(catalog, {
    machineId: 'machine-a',
    runnerId: 'deepseek-v4',
    providerId: 'deepseek',
    modelId: 'deepseek-v4',
  }, 'harness').map((option) => option.id)).toEqual(['pi', 'claude'])
})

test('explicit accounts are required for account-backed routes', () => {
  const catalog = catalogWithCapabilities(capabilityCatalog())
  expect(resolveLaunchSelection(catalog, {
    machineId: 'machine-a',
    runnerId: 'claude',
    providerId: 'claude',
    modelId: 'opus',
  }).reason).toBe('Choose an account for this route before launching.')
  expect(resolveLaunchSelection(catalog, {
    machineId: 'machine-a',
    runnerId: 'claude',
    providerId: 'claude',
    modelId: 'opus',
    accountId: 'personal',
    reasoning: 'high',
  }).status).toBe('ready')
})

test('unsupported model and reasoning combinations cannot resolve', () => {
  const catalog = catalogWithCapabilities(capabilityCatalog())
  const result = resolveLaunchSelection(catalog, {
    machineId: 'machine-a',
    runnerId: 'claude',
    accountId: 'personal',
    modelId: 'missing-model',
    reasoning: 'high',
  })
  expect(result.status).toBe('unsupported')
  expect(result.reason).toMatch(/model|configured/i)
})

test('missing capability data stays unknown instead of becoming unsupported', () => {
  const result = resolveLaunchSelection(baseCatalog, {
    machineId: 'machine-a',
    runnerId: 'opencode',
  })
  expect(result.status).toBe('unknown')
  expect(result.selection?.providerId).toBe('opencode')
})

test('native semantics win deterministic route ranking, with catalog order as tie-breaker', () => {
  const catalog = deepseekPiCatalog()
  const routes = compatibleRoutes(catalog, {
    machineId: 'machine-a',
    providerId: 'deepseek',
    modelId: 'deepseek-v4',
  })
  expect(routes[0]?.runner.id).toBe('deepseek-pi')
  expect(routes[0]?.score).toBeGreaterThan(routes[1]?.score ?? 0)
})

test('resolved selection exposes the configured route without building a receipt', () => {
  const catalog = catalogWithCapabilities(capabilityCatalog())
  const result = resolveLaunchSelection(catalog, {
    machineId: 'machine-a',
    projectId: 'project-a',
    runnerId: 'claude',
    providerId: 'claude',
    accountId: 'personal',
    modelId: 'opus',
    reasoning: 'high',
    permissionSet: 'global:worker',
  })
  expect(result.status).toBe('ready')
  expect(result.selection).toMatchObject({
    machineId: 'machine-a',
    projectId: 'project-a',
    runnerId: 'claude',
    providerId: 'claude',
    modelId: 'opus',
    catalogRevision: baseCatalog.revision,
    capabilityRevision: 'cap-v1',
  })
  expect(result.capability?.runner_ids).toEqual(['claude'])
})

test('degraded routes provide a visible fallback and models stay bounded', () => {
  const catalog = deepseekPiCatalog()
  const capability = capabilityForRunner(catalog, 'deepseek-v4')!
  expect(degradedAction(capability, 'steer')).toEqual({
    label: 'queue_next_turn',
    reason: 'This route is partially degraded.',
  })
  expect(availableModels(catalog, { providerId: 'deepseek' }).map((model) => model.id))
    .toEqual(['deepseek-v4'])
})

test('smart routing can resolve an account-backed route without pinning an account', () => {
  const catalog = catalogWithCapabilities(capabilityCatalog())
  const result = resolveLaunchSelection(catalog, {
    machineId: 'machine-a',
    runnerId: 'claude',
    providerId: 'claude',
    modelId: 'opus',
    accountStrategy: 'smart',
    reasoning: 'high',
  })
  expect(result.status).toBe('ready')
  expect(result.selection?.accountId).toBeUndefined()
  expect(result.reason ?? '').not.toMatch(/account required/i)
})

test('smart routing does not require an account when capability is unknown', () => {
  const selection = {
    machineId: 'machine-a',
    runnerId: 'claude',
    providerId: 'claude',
    accountStrategy: 'smart' as const,
  }
  const result = resolveLaunchSelection(baseCatalog, selection)
  expect(result.status).toBe('unknown')
  expect(result.selection?.runnerId).toBe('claude')
  expect(result.selection?.accountId).toBeUndefined()
  expect(result.reason).toMatch(/unknown/i)
  expect(result.reason).not.toMatch(/account required/i)
  expect(rankedRoutes(baseCatalog, selection)[0]?.differences).not.toContain('account required')

  const explicit = resolveLaunchSelection(baseCatalog, {
    machineId: 'machine-a',
    runnerId: 'claude',
    providerId: 'claude',
  })
  expect(explicit.status).toBe('unsupported')
  expect(explicit.reason).toBe('Choose an account for this route before launching.')
})

test('arbitrary configured model identifiers resolve without a vendor matrix', () => {
  const deepseek = baseCatalog.runners.runners.find((runner) => runner.id === 'deepseek-v4')!
  const catalog = catalogWithCapabilities({
    schema: 1,
    revision: 'cap-v1',
    entries: [{
      ...capabilityCatalog().entries[1],
      runner_ids: ['kimi-route'],
      models: {
        discovery: 'runner_configured',
        entries: [{ id: 'kimi-k2.5', label: 'Kimi' }],
        accepts_unknown_id: true,
        refresh: 'none',
      },
    }],
  }, {
    ...baseCatalog,
    runners: {
      ...baseCatalog.runners,
      runners: [{
        ...deepseek,
        id: 'kimi-route',
        adapter: 'claude',
        presentation: { ...deepseek.presentation, provider: 'moonshot', label: 'Kimi via Claude-compatible' },
        options: {
          ...deepseek.options,
          model: { type: 'string', label: 'Model', values: [] },
        },
        defaults: { ...deepseek.defaults, model: 'kimi-k2.5' },
      }],
    },
  })
  const result = resolveLaunchSelection(catalog, {
    machineId: 'machine-a',
    providerId: 'moonshot',
    modelId: 'kimi-k2.5',
  })
  expect(result.status).toBe('degraded')
  expect(result.selection?.runnerId).toBe('kimi-route')
  expect(result.selection?.harnessId).toBe('claude')
  expect(axisOptions(catalog, { machineId: 'machine-a', providerId: 'moonshot' }, 'model').map((option) => option.id))
    .toEqual(['kimi-k2.5'])
})

test('axis options and grouping only emit concrete configured routes', () => {
  const catalog = deepseekPiCatalog()
  const selection = { machineId: 'machine-a', providerId: 'deepseek', modelId: 'deepseek-v4' }
  expect(axisOptions(catalog, selection, 'harness').map((option) => option.id)).toEqual(['pi', 'claude'])
  expect(groupedRoutes(catalog, selection, 'harness').map((group) => ({
    id: group.id,
    routes: group.routes.map((route) => route.runner.id),
  }))).toEqual([
    { id: 'pi', routes: ['deepseek-pi', 'deepseek-v4'] },
    { id: 'claude', routes: ['deepseek-v4'] },
  ])
  expect(axisOptions(catalog, selection, 'model').map((option) => option.id))
    .toEqual(['deepseek-v4'])
  expect(axisOptions(catalog, { machineId: 'machine-a', providerId: 'deepseek' }, 'harness')
    .some((option) => option.id === 'codex')).toBeFalse()
})

test('default ranking prefers native harness, recents only reorder configured routes', () => {
  const catalog = deepseekPiCatalog()
  const selection = { machineId: 'machine-a', providerId: 'deepseek', modelId: 'deepseek-v4' }
  const native = resolveLaunchSelection(catalog, { ...selection, accountStrategy: 'smart' })
  expect(native.selection?.harnessId).toBe('pi')
  expect(compactRouteSummary(native.candidates[0]).title).toBe('DeepSeek V4, Pi')
  const recents = rankingPreferenceFromRecents(catalog, ['agent:deepseek', 'deepseek-v4'])
  const preferred = resolveLaunchSelection(catalog, { ...selection, accountStrategy: 'smart' }, recents)
  expect(preferred.selection?.runnerId).toBe('deepseek-v4')
  expect(preferred.selection?.harnessId).toBe('claude')
})

test('an explicit provider does not fall back to another provider when no route matches', () => {
  const result = resolveLaunchSelection(baseCatalog, {
    machineId: 'machine-a',
    providerId: 'opencode',
    modelId: 'missing-model',
  })
  expect(result.status).toBe('unsupported')
  expect(result.route?.presentation.provider).toBe('opencode')
  expect(result.route?.id).toBe('opencode')
  expect(result.reason).toMatch(/model|configured/i)
})

test('model-only missing model keeps the top-ranked attempted route', () => {
  const selection = { machineId: 'machine-a', modelId: 'missing-model' }
  const result = resolveLaunchSelection(baseCatalog, selection)
  const attempted = rankedRoutes(baseCatalog, selection)[0]
  expect(result.status).toBe('unsupported')
  expect(result.route?.id).toBe(attempted?.runner.id)
  expect(result.reason).toBe(attempted?.reason)
  expect(result.reason).toMatch(/model|configured/i)
  expect(result.reason).not.toBe('No configured route supports this selection.')
})

test('an explicit missing runner or provider does not fall back to the top-ranked route', () => {
  const missingRunner = resolveLaunchSelection(baseCatalog, {
    machineId: 'machine-a',
    runnerId: 'missing-runner',
    modelId: 'missing-model',
  })
  expect(missingRunner.status).toBe('unsupported')
  expect(missingRunner.route).toBeUndefined()
  expect(missingRunner.reason).toBe('No configured route supports this selection.')

  const missingProvider = resolveLaunchSelection(baseCatalog, {
    machineId: 'machine-a',
    providerId: 'missing-provider',
    modelId: 'missing-model',
  })
  expect(missingProvider.status).toBe('unsupported')
  expect(missingProvider.route).toBeUndefined()
  expect(missingProvider.reason).toBe('No configured route supports this selection.')
})

test('unavailable and unknown routes stay visible instead of being replaced', () => {
  const catalog: typeof baseCatalog = {
    ...baseCatalog,
    runners: {
      ...baseCatalog.runners,
      runners: baseCatalog.runners.runners.map((runner) => runner.id === 'opencode'
        ? { ...runner, available: false, unavailable_reason: 'offline' }
        : runner),
    },
  }
  const offline = resolveLaunchSelection(catalog, { machineId: 'machine-a', runnerId: 'opencode' })
  expect(offline.status).toBe('unsupported')
  expect(offline.reason).toMatch(/offline|unavailable/i)
  const unknown = resolveLaunchSelection(baseCatalog, { machineId: 'machine-a', runnerId: 'opencode' })
  expect(unknown.status).toBe('unknown')
  expect(unknown.reason).toMatch(/unknown/i)
})

test('two compatible harnesses are not silently collapsed onto the recommended one', () => {
  const catalog = deepseekPiCatalog()
  const pinned = constrainLaunchSelection(catalog, {
    machineId: 'machine-a',
    providerId: 'deepseek',
    harnessId: 'claude',
    modelId: 'missing-model',
  })
  expect(pinned.harnessId).toBe('claude')
  expect(resolveLaunchSelection(catalog, pinned).status).toBe('unsupported')
  const onlyPi = constrainLaunchSelection(catalog, {
    machineId: 'machine-a',
    providerId: 'deepseek',
    harnessId: 'codex',
    modelId: 'deepseek-v4',
  })
  expect(onlyPi.harnessId).toBe('codex')
  const unique = constrainLaunchSelection(catalog, {
    machineId: 'machine-a',
    providerId: 'pi',
    harnessId: 'claude',
  })
  expect(unique.harnessId).toBe('pi')
})

test('capability difference names the actual harness semantics', () => {
  const catalog = deepseekPiCatalog()
  const routes = compatibleRoutes(catalog, {
    machineId: 'machine-a',
    providerId: 'deepseek',
    modelId: 'deepseek-v4',
  })
  expect(capabilityDifferenceLine(routes[0], routes[1])).toBe(
    'Pi, native steer; Claude, queue_next_turn',
  )
})

test('canonical deepseek-v4 is decoupled from claude accounts and remains launchable with claude accounts paused', () => {
  // 1. Prove deepseek-v4 has no Claude account provider or account ids in the catalog
  const deepseekRunner = baseCatalog.runners.runners.find((r) => r.id === 'deepseek-v4')!
  expect(deepseekRunner).toBeDefined()
  expect(deepseekRunner.account_provider).toBeNull()
  expect(deepseekRunner.account_ids).toEqual([])
  expect(deepseekRunner.active_account).toBeNull()
  expect(deepseekRunner.default_account).toBeNull()
  expect(deepseekRunner.compaction).toEqual({
    context_window: 1048576,
    compact_at: 300000,
  })

  // 2. Prove capability catalog auth has no Claude account provider
  const deepseekCap = capabilityCatalog().entries.find((e) => e.provider_id === 'deepseek' && e.adapter === 'claude')!
  expect(deepseekCap.auth?.account_provider).toBeNull()

  // 3. Resolve DeepSeek: resolves to ready without requiring any account
  const catalog = catalogWithCapabilities(capabilityCatalog(), baseCatalog)
  const result = resolveLaunchSelection(catalog, {
    machineId: 'machine-a',
    providerId: 'deepseek',
    modelId: 'deepseek-v4',
  })
  expect(result.status).toBe('degraded')
  expect(result.selection?.runnerId).toBe('deepseek-v4')
  expect(result.selection?.accountId).toBeUndefined()
  expect(result.route?.compaction).toEqual({
    context_window: 1048576,
    compact_at: 300000,
  })

  // 4. Paused Claude accounts scenario: simulate Claude accounts paused/unavailable
  const pausedClaudeCatalog: ApiAgentCatalog = {
    ...catalog,
    runners: {
      ...catalog.runners,
      runners: catalog.runners.runners.map((r) => {
        if (r.id === 'claude') {
          return {
            ...r,
            available: false,
            unavailable_reason: 'Claude accounts are paused',
            account_ids: [],
            active_account: null,
          }
        }
        return r
      }),
    },
  }

  // Claude cannot launch because accounts are paused
  const claudeResult = resolveLaunchSelection(pausedClaudeCatalog, {
    machineId: 'machine-a',
    runnerId: 'claude',
    providerId: 'claude',
  })
  expect(claudeResult.status).toBe('unsupported')

  // DeepSeek remains selectable, supported, and ready with compaction intact
  const deepseekResult = resolveLaunchSelection(pausedClaudeCatalog, {
    machineId: 'machine-a',
    providerId: 'deepseek',
    modelId: 'deepseek-v4',
  })
  expect(deepseekResult.status).toBe('degraded')
  expect(deepseekResult.selection?.runnerId).toBe('deepseek-v4')
  expect(deepseekResult.selection?.accountId).toBeUndefined()
  expect(deepseekResult.route?.compaction).toEqual({
    context_window: 1048576,
    compact_at: 300000,
  })
})

test('ready runners outrank runners with agent_refusal by default while staying launchable when picked explicitly', () => {
  const firstRunner = baseCatalog.runners.runners.find((r) => r.available)!
  const secondRunner = baseCatalog.runners.runners.find((r) => r.available && r.id !== firstRunner.id)!
  const catalog: ApiAgentCatalog = {
    ...baseCatalog,
    runners: {
      ...baseCatalog.runners,
      runners: [
        { ...firstRunner, agent_refusal: `${firstRunner.id} is not signed in on this machine` },
        { ...secondRunner, agent_refusal: null },
      ],
    },
  }

  const ranked = rankedRoutes(catalog, {})
  expect(ranked[0]?.runner.id).toBe(secondRunner.id)

  const resolvedDefault = resolveLaunchSelection(catalog, { machineId: 'machine-a', accountStrategy: 'smart' })
  expect(resolvedDefault.selection?.runnerId).toBe(secondRunner.id)

  // explicit person selection of a runner with agent_refusal stays launchable
  const explicitSignedOut = resolveLaunchSelection(catalog, {
    machineId: 'machine-a',
    runnerId: firstRunner.id,
    accountStrategy: 'smart',
  })
  expect(explicitSignedOut.status).not.toBe('unsupported')
  expect(explicitSignedOut.selection?.runnerId).toBe(firstRunner.id)
})
