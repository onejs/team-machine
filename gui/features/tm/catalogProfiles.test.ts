import { expect, test } from 'bun:test'
import type { ApiAgentCatalog } from './api'
import catalogFixture from './fixtures/runner-catalog.json'
import {
  launchAccounts,
  launchEfforts,
  launchGroups,
  launchModels,
  launchProviders,
  launchRecipes,
  recipeFor,
  spawnPayloadFor,
} from './catalogProfiles'

// a real captured catalog from the canonical provider-axis configuration.
const catalog = catalogFixture as unknown as ApiAgentCatalog

// the defect these axes exist to prevent. routing selection through agent
// definitions reaches only the runners those three agents happen to list.
test('only provider-axis runners are directly selectable', () => {
  const recipes = launchRecipes(catalog)
  expect(recipes.map((recipe) => recipe.id)).toEqual([
    'claude',
    'codex',
    'deepseek-v4',
    'opencode',
    'pi',
    'shell',
  ])
})

test('providers come from configured presentation providers in engine order', () => {
  const providers = launchProviders(catalog).map((provider) => provider.id)
  expect(providers).toEqual(['claude', 'codex', 'deepseek', 'opencode', 'pi', 'shell'])
})

test('models and efforts are whatever configuration declares', () => {
  const claudeModels = launchModels(catalog, 'claude').map((model) => model.id)
  expect(claudeModels).toEqual(['opus', 'sonnet', 'haiku', 'fable'])
  expect(claudeModels.some((model) => model.includes('deepseek'))).toBeFalse()
  expect(launchModels(catalog, 'deepseek').map((model) => model.id))
    .toEqual(['deepseek-v4'])
  const codexModels = launchModels(catalog, 'codex').map((model) => model.id)
  expect(codexModels).toEqual(['gpt-5.6-sol', 'gpt-5.6-luna'])
})

test('efforts only come from runners that accept the selected model', () => {
  const fixedModelCatalog: ApiAgentCatalog = {
    ...catalog,
    runners: {
      ...catalog.runners,
      runners: ([['sun', 'low'], ['moon', 'high']] as const).map(([model, effort], index) => ({
        ...catalog.runners.runners[index],
        id: `${model}-${effort}`,
        adapter: 'claude',
        defaults: { model, effort },
        options: {
          model: {
            type: 'enum' as const,
            label: 'Model',
            values: [{ value: model, label: model, compatible_with: {} }],
          },
          effort: {
            type: 'enum' as const,
            label: 'Effort',
            values: [
              { value: '', label: 'Default effort', compatible_with: {} },
              { value: effort, label: effort, compatible_with: {} },
            ],
          },
        },
        presentation: { provider: 'claude', label: model, create_session: true },
      })),
    },
  }
  expect(launchEfforts(fixedModelCatalog, 'claude', 'sun').map((effort) => effort.id))
    .toEqual(['low'])
})

test('configurable runners contribute every compatible model and effort choice', () => {
  expect(launchEfforts(catalog, 'codex', 'gpt-5.6-sol'))
    .toEqual([
      { id: 'low', label: 'Low' },
      { id: 'medium', label: 'Medium' },
      { id: 'high', label: 'High' },
      { id: 'xhigh', label: 'XHigh' },
      { id: 'max', label: 'Max' },
      { id: 'ultra', label: 'Ultra' },
    ])
  expect(launchEfforts(catalog, 'codex', 'gpt-5.6-luna').map((effort) => effort.id))
    .toEqual(['low', 'medium', 'high', 'xhigh', 'max'])
  expect(recipeFor(catalog, {
    provider: 'codex',
    model: 'gpt-5.6-sol',
    effort: 'low',
  })?.id).toBe('codex')
  expect(recipeFor(catalog, {
    provider: 'codex',
    model: 'gpt-5.6-luna',
    effort: 'ultra',
  })).toBeUndefined()
})

test('a provider+model+effort selection resolves to a real configured runner', () => {
  expect(recipeFor(catalog, { provider: 'claude', model: 'sonnet', effort: 'low' })?.id)
    .toBe('claude')
  expect(recipeFor(catalog, {
    provider: 'deepseek',
    model: 'deepseek-v4',
    effort: 'xhigh',
  })?.id).toBe('deepseek-v4')
  expect(recipeFor(catalog, { provider: 'codex', model: 'gpt-5.6-sol', effort: 'xhigh' })?.id)
    .toBe('codex')
})

test('accounts come from the configured provider', () => {
  expect(launchAccounts(catalog, 'claude')).toEqual(['oss', 'personal', 'work'])
  expect(launchAccounts(catalog, 'codex')).toEqual(['personal', 'tamagui', 'work'])
  expect(launchAccounts(catalog, 'deepseek')).toEqual([])
})

test('duplicate legacy runners claudedsf, claudedsp, and coordinator-ds are absent', () => {
  const runnerIds = catalog.runners.runners.map((r) => r.id)
  expect(runnerIds).not.toContain('coordinator-ds')
  expect(runnerIds).not.toContain('claudedsf')
  expect(runnerIds).not.toContain('claudedsp')
  const deepseek = catalog.runners.runners.find((r) => r.id === 'deepseek-v4')!
  expect(deepseek.account_provider).toBeNull()
  expect(deepseek.account_ids).toEqual([])
  expect(deepseek.compaction).toEqual({
    context_window: 1048576,
    compact_at: 300000,
  })
})

test('smart mode offers the configured groups including the custom ones', () => {
  const groups = launchGroups(catalog).map((group) => group.id)
  for (const id of ['xs', 'sm', 'md', 'lg', 'xl', 'xxl']) expect(groups).toContain(id)
})

test('the spawn payload carries the profile alongside the runner or group', () => {
  expect(spawnPayloadFor({ runner: 'fable-high', agent: 'global:lead' })).toEqual({
    runner: 'fable-high',
    agent: 'global:lead',
  })
  expect(spawnPayloadFor({ group: 'lg', account: 'work' })).toEqual({
    group: 'lg',
    account: 'work',
  })
  expect(spawnPayloadFor({ agent: 'global:lead' })).toBeUndefined()
})
