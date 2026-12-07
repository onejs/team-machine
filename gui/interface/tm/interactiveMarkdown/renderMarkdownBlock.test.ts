import { describe, expect, test } from 'bun:test'
import { SHARE_MARKDOWN_COMPONENT_NAMES } from './types'
import { formatShareAnswerSummary, isShareFormValid } from './formModel'
import { shareContentDigest } from './digest'
import type { ComponentType } from 'react'
import { homedir } from 'node:os'
import { join } from 'node:path'

async function loadRenderMarkdownBlock() {
  const root = process.env.ONE_V3_ROOT ?? join(homedir(), 'contrast')
  const mod = (await import(`${root}/packages/one-v3/src/platform/markdownBlockCore.tsx`)) as {
    renderMarkdownBlock: (
      source: string,
      options: { components: Record<string, ComponentType<any>> },
    ) => Promise<{ __oneJSX: unknown }>
  }
  return mod.renderMarkdownBlock
}

function stubClient(name: string): ComponentType<any> {
  const fn = function Stub() {
    return null
  }
  Object.assign(fn, { __oneClientId: `tm-share#${name}` })
  return fn
}

const allowlist: Record<string, ComponentType<any>> = Object.fromEntries(
  SHARE_MARKDOWN_COMPONENT_NAMES.map((name) => [name, stubClient(name)]),
)

describe('Interactive Markdown share renderMarkdownBlock allowlist', () => {
  test('accepts the worked daily floating-task Markdown blocks', async () => {
    const renderMarkdownBlock = await loadRenderMarkdownBlock()
    const multiSelect = `<MultiSelect id="keep" prompt="Tasks to keep" size="list">
  <Task id="task-placement" lane="fleet-ops" reason="Daemon 500 on tm run placement" filedBy="fleet-ops" />
  <Task id="task-air16" lane="deploy" reason="Blocks macOS daemon promotion" filedBy="release-bot" />
  <Task id="task-linux" reason="Check already passed in prod" filedBy="rsi" />
  <Task id="task-pi" reason="Merged into shared Pi reply task" filedBy="pi-audit" />
</MultiSelect>`
    const yesNo = `<YesNo id="cancel-note" prompt="Post a cancel note on dropped tasks?" />`

    const multiEnv = await renderMarkdownBlock(multiSelect, { components: allowlist })
    expect(multiEnv.__oneJSX).toBeDefined()
    const multiJson = JSON.stringify(multiEnv)
    expect(multiJson).toContain('tm-share#MultiSelect')
    expect(multiJson).toContain('tm-share#Task')
    expect(multiJson).toContain('task-placement')
    expect(multiJson).toContain('fleet-ops')

    const yesNoEnv = await renderMarkdownBlock(yesNo, { components: allowlist })
    expect(JSON.stringify(yesNoEnv)).toContain('tm-share#YesNo')
  })

  test('accepts all 12 allowlisted interactive and read-only components', async () => {
    const renderMarkdownBlock = await loadRenderMarkdownBlock()
    const samples = [
      `<SingleChoice id="choice" prompt="Deploy target" required>\n  <Option value="canary" label="Canary" />\n  <Option value="prod" label="Production" />\n</SingleChoice>`,
      `<MultiSelectGrid id="hosts" prompt="Pick hosts" columns={2}>\n  <Machine id="studio" />\n  <Machine id="mbp" />\n</MultiSelectGrid>`,
      `<List size="compact">\n  <Session id="s-codex" note="Active" />\n  <Task id="demo-task-replay" />\n</List>`,
      `<Grid columns={2}>\n  <Machine id="studio" />\n  <Session id="s-claude" />\n</Grid>`,
      `<ImageGallery label="Captures" size="compact">\n  <Image shareId="showcase-latency" caption="Latency" />\n  <Image shareId="showcase-frames" caption="Frames" />\n</ImageGallery>`,
      `<MetricGrid columns={3}>\n  <Metric label="Cold start" value="14 ms" delta="-78%" tone="positive" sparkline="64,48,31,19,14" />\n  <Metric label="Frame p95" value="5.2 ms" delta="within 8ms" tone="positive" />\n  <Metric label="Hitches" value="0" delta="0%" />\n</MetricGrid>`,
      `<Chart type="bar" title="Cold start by framework" unit="ms" budget={20}>\n  <Bar label="One" value={14} highlight detail="AOT native" />\n  <Bar label="SwiftUI" value={18} />\n  <Bar label="Expo" value={142} />\n</Chart>`,
      `<Chart type="area" title="Frame p95" unit="ms" budget={8}>\n  <Series name="One" color="accent" points="5.2,5.4,5.1,5.0,4.9,5.1" />\n  <Series name="Baseline" color="muted" points="14.1,16.8,15.2,17.4,15.9,16.1" />\n</Chart>`,
      `<Flow direction="lr" title="Native frame path">\n  <Node id="input" label="OS Event" detail="Touch / scroll" />\n  <Node id="core" label="C++ Layout" detail="Zero JS" status="active" />\n  <Node id="gpu" label="Skia GPU" detail="120 fps" status="ok" />\n  <Edge from="input" to="core" label="once" />\n  <Edge from="core" to="gpu" label="commit" />\n</Flow>`,
      `<Diff file="src/app.tsx" language="tsx" before="const db = Database.open({ name })" after="const db = new Database(path)" />`,
    ]
    for (const block of samples) {
      const env = await renderMarkdownBlock(block, { components: allowlist })
      expect(env.__oneJSX).toBeDefined()
    }
  })

  test('rejects unknown tags and reserved keys', async () => {
    const renderMarkdownBlock = await loadRenderMarkdownBlock()
    await expect(
      renderMarkdownBlock(`<EvilWidget secret="1" />`, { components: allowlist }),
    ).rejects.toThrow(/Unknown Markdown component/)
    await expect(
      renderMarkdownBlock(`<Option value="x" __proto__="pollute" />`, { components: allowlist }),
    ).rejects.toThrow(/Invalid prop/)
  })

  test('formats summary, tally, validation, and deterministic digest', () => {
    const pickers = [
      {
        id: 'keep',
        kind: 'multi' as const,
        prompt: 'Tasks to keep',
        options: [
          { value: 't1', initialSelected: true },
          { value: 't2', initialSelected: true },
          { value: 't3', initialSelected: false },
          { value: 't4', initialSelected: false },
        ],
      },
      {
        id: 'cancel-note',
        kind: 'yesno' as const,
        prompt: 'Post a cancel note on dropped tasks?',
        yesLabel: 'Yes',
        noLabel: 'No',
        required: true,
        options: [],
      },
    ]
    const answers = { keep: ['t1', 't2'], 'cancel-note': true }
    expect(isShareFormValid(pickers, answers)).toBe(true)
    expect(isShareFormValid(pickers, { keep: ['t1'], 'cancel-note': null })).toBe(false)
    const { tally, summary } = formatShareAnswerSummary(pickers, answers, 'Ship after CI')
    expect(tally).toBe('Keep 2 · Drop 2 · Note: Yes')
    expect(summary).toContain('Keep (2/4): t1, t2')
    expect(summary).toContain('Note: Ship after CI')
    expect(shareContentDigest('hello')).toBe(
      '2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824',
    )
  })
})
