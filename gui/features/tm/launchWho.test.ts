import { describe, expect, test } from 'bun:test'
import type { ApiAgentCatalog } from './api'
import {
  compactEffortLabel,
  describeWhoFallback,
  encodeWhoFallbacks,
  groupMembersPreview,
  moveFallback,
  orderedEffortLevels,
  slotEffortTag,
  suggestedNextFallback,
  type WhoFallbackEntry,
} from './launchWho'

const catalog: ApiAgentCatalog = {
  revision: 'rev-1',
  runners: {
    revision: 'r1',
    runners: [
      {
        id: 'codex',
        source: 'global',
        adapter: 'codex',
        mode: 'control',
        capture_provider_raw: true,
        options: {
          model: {
            type: 'enum',
            label: 'Model',
            values: [
              { value: 'gpt-5.6-sol', label: 'Sol', compatible_with: {} },
              { value: 'gpt-6-astra', label: 'Astra', compatible_with: {} },
            ],
          },
          effort: {
            type: 'enum',
            label: 'Effort',
            values: [
              { value: 'medium', label: 'Medium', compatible_with: {} },
              { value: 'high', label: 'High', compatible_with: {} },
              { value: 'xhigh', label: 'Extra high', compatible_with: {} },
            ],
          },
        },
        defaults: { model: 'gpt-5.6-sol', effort: 'high' },
        available: true,
        account_ids: ['work'],
        presentation: { provider: 'codex', label: 'Codex', create_session: true },
      },
      {
        id: 'claude',
        source: 'global',
        adapter: 'claude',
        mode: 'control',
        capture_provider_raw: true,
        options: {
          model: {
            type: 'enum',
            label: 'Model',
            values: [{ value: 'claude-opus-5-5', label: 'Opus', compatible_with: {} }],
          },
          effort: {
            type: 'enum',
            label: 'Effort',
            values: [{ value: 'high', label: 'High', compatible_with: {} }],
          },
        },
        defaults: { model: 'claude-opus-5-5', effort: 'high' },
        available: true,
        account_ids: ['personal'],
        presentation: { provider: 'claude', label: 'Claude', create_session: true },
      },
    ],
  },
  agents: [
    {
      id: 'global:lead',
      name: 'lead',
      source: 'global',
      permissions: 'workspace',
      runners: ['codex', 'claude'],
      default_runner: 'claude',
      option_defaults: {},
      lifecycle: { activation: 'manual', placement: 'local', restart: 'never', auto_reap: false, project_activity: false },
      presentation: { label: 'Lead', create_session: true, pinned: false, parked: false },
      runtime: { running: false, session_ids: [], stopped: false },
    },
  ],
  groups: [
    { id: 'lg', tiers: [['codex', 'claude']], keep: 1 },
    { id: 'md', tiers: [['codex']], keep: 1 },
  ],
  effort_levels: ['light', 'standard', 'hard', 'max'],
}

describe('launchWho', () => {
  test('encodes mixed fallback entries into daemon who selectors', () => {
    const entries: WhoFallbackEntry[] = [
      { id: '1', kind: 'model', providerId: 'codex', modelId: 'gpt-5.6-sol', effort: 'xhigh' },
      { id: '2', kind: 'group', groupId: 'lg', effort: 'hard' },
    ]
    expect(encodeWhoFallbacks(entries, catalog)).toEqual([
      'model:gpt-5.6-sol:xhigh',
      'group:lg',
    ])
  })

  test('describes fallback rows and group member previews cleanly', () => {
    expect(groupMembersPreview(catalog, 'lg')).toBe('Sol, Opus')
    expect(
      describeWhoFallback({ id: '1', kind: 'group', groupId: 'lg', effort: 'hard' }, catalog),
    ).toEqual({
      title: 'lg',
      kindLabel: 'Group',
      subtitle: 'Sol, Opus',
      effortLabel: 'Hard',
    })
    expect(
      describeWhoFallback(
        { id: '2', kind: 'model', providerId: 'codex', modelId: 'gpt-5.6-sol', effort: 'xhigh' },
        catalog,
      ),
    ).toEqual({
      title: 'Sol',
      kindLabel: 'Model',
      effortLabel: 'XHigh',
    })
  })

  test('reorders fallbacks and suggests a distinct next fallback', () => {
    const first: WhoFallbackEntry = { id: 'a', kind: 'model', providerId: 'codex', modelId: 'gpt-5.6-sol', effort: 'high' }
    const second = suggestedNextFallback([first], catalog)
    expect(second.kind).toBe('model')
    if (second.kind === 'model') expect(second.providerId).toBe('claude')

    const third = suggestedNextFallback([first, second], catalog)
    expect(third.kind).toBe('group')

    const moved = moveFallback([first, second, third], 2, -1)
    expect(moved.map((item) => item.id)).toEqual([first.id, third.id, second.id])
  })

  test('formats compact effort labels, slot effort tags, and routing disclosure summaries', () => {
    expect(compactEffortLabel('medium')).toBe('Med')
    expect(compactEffortLabel('xhigh')).toBe('XHigh')
    expect(orderedEffortLevels(['hard', 'light', 'max', 'standard']).map((o) => o.label)).toEqual([
      'Light',
      'Standard',
      'Hard',
      'Max',
    ])
    expect(slotEffortTag('standard')).toBe('Std')
  })
})
