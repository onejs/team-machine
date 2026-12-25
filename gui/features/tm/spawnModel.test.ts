import { expect, test } from 'bun:test'
import type { ApiAgentCatalog, ApiRunner } from './api'
import {
  createSessionAgents,
  defaultRunnerForAgent,
  effortDisplayLabel,
  effortOptionsForHarness,
  modelChipLabel,
  modelFullLabel,
  resolvedRunnerOptionValues,
  runnerOptionChoices,
  runnerOptionOverridesWithChange,
  runnerOptionValuesCompatible,
  smartRoutingLaunchTargets,
  launchTargetOptions,
  preferredAccountTarget,
  runnersForAgent,
  spawnIntent,
  spawnIntentForSession,
  nextChildSlug,
} from './spawnModel'
import { runnerOptionOverridesForValues } from './runnerOptions'

const codexRunner: ApiRunner = {
  id: 'codex-sol',
  source: 'global',
  adapter: 'codex',
  mode: 'control',
  capture_provider_raw: true,
  options: {
    effort: {
      type: 'enum',
      label: 'Effort',
      values: [
        { value: 'medium', label: 'Medium', compatible_with: {} },
        { value: 'ultra', label: 'Ultra', compatible_with: { model: ['gpt-5.6-sol'] } },
      ],
    },
    fast: { type: 'boolean', label: 'Fast', values: [] },
    model: {
      type: 'enum',
      label: 'Model',
      values: [
        { value: 'gpt-5.6-sol', label: 'Sol', compatible_with: {} },
        { value: 'gpt-5.6-luna', label: 'Luna', compatible_with: {} },
      ],
    },
    note: { type: 'string', label: 'Note', values: [] },
  },
  defaults: { model: 'gpt-5.6-sol', effort: 'medium', fast: false, note: '' },
  available: true,
  account_ids: ['work'],
  presentation: { provider: 'codex', label: 'Codex', create_session: true },
}

const terminalRunner: ApiRunner = {
  ...codexRunner,
  id: 'terminal',
  source: 'global',
  adapter: 'shell',
  mode: 'terminal',
  options: {},
  defaults: {},
  available: false,
  unavailable_reason: 'zsh is missing',
  account_ids: [],
  presentation: { provider: 'shell', label: 'Terminal', create_session: true },
}

const catalog: ApiAgentCatalog = {
  revision: 'rev-1',
  runners: { revision: 'rev-1', runners: [codexRunner, terminalRunner] },
  agents: [
    {
      id: 'project:reviewer',
      name: 'reviewer',
      source: 'project',
      permissions: 'review',
      runners: ['terminal', 'codex-sol'],
      default_runner: 'codex-sol',
      option_defaults: { effort: 'ultra' },
      lifecycle: {
        activation: 'manual',
        placement: 'project',
        restart: 'never',
        auto_reap: true,
        project_activity: false,
      },
      presentation: { label: 'Reviewer', create_session: true, pinned: false, parked: false },
      runtime: { running: false, session_ids: [], stopped: false },
    },
    {
      id: 'global:indexer',
      name: 'indexer',
      source: 'global',
      permissions: 'service',
      runners: ['codex-sol'],
      default_runner: 'codex-sol',
      option_defaults: {},
      lifecycle: {
        activation: 'always',
        placement: 'network',
        restart: 'always',
        auto_reap: false,
        project_activity: false,
      },
      presentation: { label: 'Indexer', create_session: false, pinned: true, parked: false },
      runtime: { running: true, session_ids: ['indexer-1'], stopped: false },
    },
  ],
}

test('catalog selection preserves agent runner order and skips hidden service agents', () => {
  const agents = createSessionAgents(catalog)
  expect(agents.map((agent) => agent.id)).toEqual(['project:reviewer'])
  expect(runnersForAgent(catalog, agents[0]).map((runner) => runner.id)).toEqual([
    'terminal',
    'codex-sol',
  ])
  expect(defaultRunnerForAgent(catalog, agents[0])?.id).toBe('codex-sol')
})

test('runner option compatibility filters both sides and updates dependent values', () => {
  expect(runnerOptionChoices(codexRunner, 'effort', {
    model: 'gpt-5.6-luna',
    effort: 'medium',
  }).map((choice) => choice.value)).toEqual(['medium'])
  expect(runnerOptionChoices(codexRunner, 'model', {
    model: 'gpt-5.6-sol',
    effort: 'ultra',
  }).map((choice) => choice.value)).toEqual(['gpt-5.6-sol'])

  const overrides = runnerOptionOverridesWithChange(
    codexRunner,
    { model: 'gpt-5.6-sol', effort: 'ultra' },
    'model',
    'gpt-5.6-luna',
  )
  expect(overrides).toEqual({ model: 'gpt-5.6-luna', effort: 'medium' })
  expect(resolvedRunnerOptionValues(codexRunner, { fast: true })).toEqual({
    model: 'gpt-5.6-sol',
    effort: 'medium',
    fast: true,
    note: '',
  })
})

test('changing a model replaces an incompatible carried service tier', () => {
  const constrainedRunner: ApiRunner = {
    ...codexRunner,
    options: {
      ...codexRunner.options,
      'service-tier': {
        type: 'enum',
        label: 'Service tier',
        values: [
          { value: 'default', label: 'Default', compatible_with: {} },
          {
            value: 'fast',
            label: 'Fast',
            compatible_with: { model: ['gpt-5.6-sol'] },
          },
        ],
      },
    },
    defaults: {
      ...codexRunner.defaults,
      'service-tier': 'fast',
    },
  }
  const requested = runnerOptionOverridesWithChange(
    constrainedRunner,
    { 'service-tier': 'fast' },
    'model',
    'gpt-5.6-luna',
  )

  expect(requested).toEqual({ model: 'gpt-5.6-luna', 'service-tier': 'default' })
  expect(runnerOptionOverridesForValues(constrainedRunner, requested)).toEqual({
    model: 'gpt-5.6-luna',
    'service-tier': 'default',
  })
})

test('spawn intent pins the server-selected runner and sends caller option overrides', () => {
  const agent = catalog.agents[0]
  expect(spawnIntent(agent, codexRunner, { fast: false, note: '' }, undefined)).toEqual({
    agent: 'project:reviewer',
    runner: 'codex-sol',
    options: { fast: false, note: '' },
  })
  expect(spawnIntent(agent, codexRunner, { effort: 'ultra' }, 'work')).toEqual({
    agent: 'project:reviewer',
    runner: 'codex-sol',
    options: { effort: 'ultra' },
    account: 'work',
  })
  expect(spawnIntent(agent, terminalRunner, {}, undefined)).toBeUndefined()
})

test('incompatible free-form runner options disable spawn', () => {
  const constrainedRunner: ApiRunner = {
    ...codexRunner,
    options: {
      ...codexRunner.options,
      model: {
        ...codexRunner.options.model,
        values: codexRunner.options.model.values.map((choice) => ({
          ...choice,
          compatible_with: { note: [''] },
        })),
      },
    },
  }
  const selected = resolvedRunnerOptionValues(constrainedRunner, { note: 'custom' })
  expect(runnerOptionValuesCompatible(constrainedRunner, selected)).toBeFalse()
  expect(spawnIntent(catalog.agents[0], constrainedRunner, { note: 'custom' }, undefined))
    .toBeUndefined()
})

test('session copy requires qualified captured agent and runner', () => {
  expect(spawnIntentForSession({
    agent: 'project:reviewer',
    runner: 'codex-sol',
    runner_options: { fast: false, note: '' },
  })).toEqual({
    agent: 'project:reviewer',
    runner: 'codex-sol',
    options: { fast: false, note: '' },
  })
  expect(spawnIntentForSession({ agent: 'project:reviewer' })).toBeUndefined()
  expect(spawnIntentForSession({ agent: 'codex', runner: 'codex-sol' })).toBeUndefined()
})

test('session copy falls back to permissions when no agent was captured', () => {
  expect(spawnIntentForSession({
    agent: null,
    permissions: 'global:worker',
    runner: 'muse-max',
    runner_options: { effort: 'max' },
  })).toEqual({
    permissions: 'global:worker',
    runner: 'muse-max',
    options: { effort: 'max' },
  })
  expect(spawnIntentForSession({
    agent: 'codex',
    permissions: 'global:worker',
    runner: 'codex-sol',
  })).toEqual({
    permissions: 'global:worker',
    runner: 'codex-sol',
  })
  expect(spawnIntentForSession({ runner: 'codex-sol' })).toBeUndefined()
  expect(spawnIntentForSession({ permissions: '  ', runner: 'codex-sol' })).toBeUndefined()
})

test('smart routing keeps one row per provider while preserving groups', () => {
  expect(
    smartRoutingLaunchTargets([
      {
        id: 'agent:claude',
        kind: 'agent',
        agent: 'claude',
        label: 'Claude',
        detail: 'Smart routing',
      },
      {
        id: 'account:claude:work',
        kind: 'account',
        agent: 'claude',
        label: 'Claude work',
        detail: 'work',
        account: 'work',
      },
      {
        id: 'account:claude:personal',
        kind: 'account',
        agent: 'claude',
        label: 'Claude personal',
        detail: 'personal',
        account: 'personal',
      },
      {
        id: 'group:wave-reader',
        kind: 'group',
        agent: 'wave-reader',
        label: 'wave-reader',
        detail: 'Size group',
      },
    ]).map((target) => target.id),
  ).toEqual(['agent:claude', 'group:wave-reader'])
})

test('turning smart routing off selects the configured active account', () => {
  const accountCatalog: ApiAgentCatalog = {
    ...catalog,
    runners: {
      ...catalog.runners,
      runners: catalog.runners.runners.map((runner) => runner.adapter === 'codex'
        ? { ...runner, account_ids: ['oss', 'personal', 'work'], active_account: 'personal', default_account: 'personal' }
        : runner),
    },
  }
  const targets = launchTargetOptions(accountCatalog)
  expect(preferredAccountTarget(targets, 'codex')?.id).toBe('account:codex:personal')
})

// The session model chip and the wordy surfaces beside it (stage header,
// composer) state two facts: which model is running and how hard it thinks.
// Both come from `session.model` / `session.effort`, which the daemon projects
// on every session row, so these labels are the whole vocabulary the chip draws.
test('a model id reads as the model, not its implementation slug', () => {
  expect(modelFullLabel('claude-opus-5')).toBe('Opus 5')
  expect(modelFullLabel('claude-opus-4-8')).toBe('Opus 4.8')
  expect(modelFullLabel('gpt-5.6-sol')).toBe('Sol')
  expect(modelFullLabel('gpt-6-astra')).toBe('Astra')
  // a numbered gpt with no codename keeps the family label
  expect(modelFullLabel('gpt-5.5')).toBe('GPT 5.5')
  expect(modelFullLabel('gemini-3.7-flash')).toBe('Gemini 3.7 Flash')
  expect(modelFullLabel('gemini-3.1-pro')).toBe('Gemini 3.1 Pro')
  expect(modelFullLabel('deepseek-v4')).toBe('DeepSeek V4')
  // muse sessions read as the model name, not the provider: spark is "Spark",
  // and wonder and wonder-full share "Wonder" with no further distinction.
  expect(modelFullLabel('muse-spark-1.3-contributor')).toBe('Spark')
  expect(modelFullLabel('muse-wonder-1.0-contributor')).toBe('Wonder')
  expect(modelFullLabel('muse-wonder-full-1.0-contributor')).toBe('Wonder')
  expect(modelFullLabel('deepseek-r1')).toBe('deepseek-r1')
  expect(modelFullLabel('deepseek-chat')).toBe('deepseek-chat')
  // an unreleased model nobody has catalogued still shows its real name
  expect(modelFullLabel('claude-nimbus-9')).toBe('claude-nimbus-9')
})

test('the chip is always one letter, whatever the model family', () => {
  expect(modelChipLabel('claude-opus-5')).toBe('O')
  expect(modelChipLabel('claude-fable-5')).toBe('F')
  // codex codenames and numbered gpts get the same single glyph as everything
  // else: the chip is sized for one, and one rule needs no per-family decision
  expect(modelChipLabel('gpt-5.6-sol')).toBe('S')
  expect(modelChipLabel('gpt-5.6-luna')).toBe('L')
  expect(modelChipLabel('gpt-5.5')).toBe('G')
  // derive initials from the model name rather than the provider prefix.
  expect(modelChipLabel('gpt-6-astra')).toBe('A')
  expect(modelChipLabel('gpt-7-vega')).toBe('V')
  // a provider the app has never been taught still resolves to its initial
  expect(modelChipLabel('grok-4.7')).toBe('G')
  expect(modelChipLabel('gemini-3.7-flash')).toBe('F')
  expect(modelChipLabel('gemini-3.1-pro')).toBe('P')
  expect(modelChipLabel('gemini-4-carbon')).toBe('C')
  expect(modelChipLabel('deepseek-v4')).toBe('D')
  expect(modelChipLabel('deepseek-r1')).toBe('D')
  expect(modelChipLabel('deepseek-chat')).toBe('D')
  // use the same initial for the normalized display labels.
  expect(modelChipLabel('muse-spark-1.3-contributor')).toBe('S')
  expect(modelChipLabel('muse-wonder-1.0-contributor')).toBe('W')
  expect(modelChipLabel('muse-wonder-full-1.0-contributor')).toBe('W')
})

test('a configured effort enum drives the ladder for an unknown provider', () => {
  const configured = [
    { id: 'low', label: 'Low' },
    { id: 'high', label: 'High' },
    { id: 'max', label: 'Max' },
  ]
  expect(effortOptionsForHarness('grok', 'grok-4.7', 'high', undefined, configured))
    .toEqual(configured)
  // claude and codex keep their model-dependent ceilings, which no single
  // runner schema can express
  expect(effortOptionsForHarness('codex', 'gpt-5.5', 'high', undefined, configured)
    .map((option) => option.id)).toEqual(['low', 'medium', 'high', 'xhigh'])
  // astra runs low..max (~/.team-machine/runners/codex-astra-*.yaml), so the
  // pie draws five slices. uncatalogued it stopped at the unknown-codex `xhigh`
  // floor, so an astra session drew its fill against the wrong denominator.
  // asserted at a MIDDLE effort on purpose: a session already reporting `max`
  // extends the ladder on its own, which hid this for the top step.
  expect(effortOptionsForHarness('codex', 'gpt-6-astra', 'medium', undefined, configured)
    .map((option) => option.id)).toEqual(['low', 'medium', 'high', 'xhigh', 'max'])
  expect(effortOptionsForHarness('codex', 'gpt-6.2-astra', 'medium', undefined, configured)
    .map((option) => option.id)).toEqual(['low', 'medium', 'high', 'xhigh', 'max'])
  expect(effortOptionsForHarness('codex', 'gpt-6.2-sol', 'high', undefined, configured)
    .map((option) => option.id)).toEqual(['low', 'medium', 'high', 'xhigh', 'max'])
  expect(effortOptionsForHarness('codex', 'gpt-6-luna', 'high', undefined, configured)
    .map((option) => option.id)).toEqual(['low', 'medium', 'high', 'xhigh', 'max'])
})

// the pie draws one slice per step the model actually offers and fills up to the
// active one, so two sessions on different ceilings are not drawn as equals.
test('effort steps stop at what the model actually supports', () => {
  expect(effortOptionsForHarness('claude').map((option) => option.id))
    .toEqual(['low', 'medium', 'high', 'xhigh', 'max'])
  expect(effortOptionsForHarness('codex', 'gpt-5.6-sol').map((option) => option.id))
    .toEqual(['low', 'medium', 'high', 'xhigh', 'max'])
  expect(effortOptionsForHarness('codex', 'gpt-5.5').map((option) => option.id))
    .toEqual(['low', 'medium', 'high', 'xhigh'])
  // a dated runtime variant resolves to the same ceiling as its base model
  expect(effortOptionsForHarness('codex', 'gpt-5.6-sol-2026-04-01').map((option) => option.id))
    .toEqual(['low', 'medium', 'high', 'xhigh', 'max'])
  // grok/gemini still get a ladder when the session row has no runner schema
  expect(effortOptionsForHarness('grok').map((option) => option.id))
    .toEqual(['low', 'medium', 'high', 'xhigh'])
  expect(effortOptionsForHarness('agy').map((option) => option.id))
    .toEqual(['low', 'medium', 'high', 'xhigh'])
  // a shell has no effort axis, so the chip draws no pie
  expect(effortOptionsForHarness('shell')).toEqual([])
  // muse reports max in the wild, so it gets the full ladder and the chip pie
  expect(effortOptionsForHarness('muse', 'muse-spark-1.3-contributor', 'max').map((option) => option.id))
    .toEqual(['low', 'medium', 'high', 'xhigh', 'max'])
  expect(effortOptionsForHarness('muse-spark', 'muse-spark-1.3').map((option) => option.id))
    .toEqual(['low', 'medium', 'high', 'xhigh', 'max'])
})

test('an effort value reads as a label even when the model ceiling excludes it', () => {
  expect(effortDisplayLabel('xhigh')).toBe('XHigh')
  expect(effortDisplayLabel('ultra')).toBe('Ultra')
  expect(effortOptionsForHarness('codex', 'gpt-future', 'ultra').map((option) => option.id))
    .toEqual(['low', 'medium', 'high', 'xhigh', 'max', 'ultra'])
  expect(effortOptionsForHarness('codex', 'gpt-future', 'extreme', 'Extreme').at(-1))
    .toEqual({ id: 'extreme', label: 'Extreme' })
  expect(effortDisplayLabel(null)).toBeUndefined()
})

test('a first child takes the parent slug plus 2', () => {
  expect(nextChildSlug('river-deneb', [])).toBe('river-deneb-2')
})

test('taken numbers climb to the smallest free one', () => {
  expect(nextChildSlug('river-deneb', ['river-deneb-2', 'river-deneb-3'])).toBe(
    'river-deneb-4'
  )
})

test('a gap in the numbers fills from the bottom', () => {
  expect(nextChildSlug('river-deneb', new Set(['river-deneb-3', 'river-deneb-2']))).toBe(
    'river-deneb-4'
  )
  expect(nextChildSlug('river-deneb', ['river-deneb-3'])).toBe('river-deneb-2')
})

test('a blank parent slug falls back to session', () => {
  expect(nextChildSlug('  ', [])).toBe('session-2')
})
