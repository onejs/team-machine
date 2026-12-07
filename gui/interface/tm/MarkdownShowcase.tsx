'use client'

import './markdown.css'
import { Markdown } from 'one/markdown'
import { One, style, useGlobalSearchParams, useHeaderHeight, type VirtualListHandle } from 'one'
import * as UI from 'one/ui'
import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { getBrowserLocation } from '~/features/tm/browserLocation'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'
import { ShareFormProvider } from './interactiveMarkdown/ShareFormContext'
import { ShareSubmitFooter } from './interactiveMarkdown/ShareSubmitFooter'
import { shareContentDigest } from './interactiveMarkdown/digest'
import { createShareMarkdownBlockRenderer } from './interactiveMarkdown/registry'
import type { ShareAnswerData } from './interactiveMarkdown/types'
import { useShowcasePhotos, type ResolvedShowcasePhoto } from './showcaseMedia'

export type ShowcaseMode = 'pure' | 'mdx' | 'stress'

function buildPureMarkdownScript(photos: readonly ResolvedShowcasePhoto[]): string {
  return `# Streaming Markdown Engine Benchmark

<img src="${photos[0]!.url}" alt="${photos[0]!.title}" align="right" width="136">
One v3 renders **streaming Markdown** natively through a single shared C++ parser and platform text pipeline across **macOS**, **iOS**, and **Web**. Tokens append incrementally without reparsing sealed blocks, keeping frame times flat while paragraphs, code fences, tables, and inline media settle into place.

## Incremental pipeline & typography

Every token delta passes through \`splitMarkdownBlocks\` and native incremental block repair so open emphasis, inline \`code spans\`, and [documentation links](https://team-machine.dev/docs/markdown) never flash raw syntax characters mid-stream.

> Smooth motion means newly arrived words ease in calmly while previous lines stay locked at their exact baseline — zero flicker, zero sudden pushes, and steady auto-scroll at display refresh rate.

### Platform performance targets

| Platform | Renderer | Target p95 | Gallery Transition |
| --- | --- | ---: | --- |
| macOS | CoreText + CALayer | < 8.0 ms | Native Overlay Zoom |
| iOS | CoreText + UIKit | < 8.0 ms | Quick Look Zoom |
| Web | Incremental DOM | < 8.0 ms | View Transitions |

### Verification checklist

- [x] Incremental append path without resetting sealed blocks
- [x] Syntax-highlighted code blocks for TypeScript and Rust
  - Preserves monospace alignment under live desktop window resize
  - Streams new lines without jumping scroll position
- [x] Floated inline artwork and horizontal multi-image galleries

\`\`\`typescript
export function scheduleTokenStream(source: string, charsPerSec: number, onSlice: (n: number) => void) {
  const startedAt = performance.now()
  let frame = 0
  const tick = (now: number) => {
    const target = Math.floor(((now - startedAt) / 1000) * charsPerSec)
    if (target >= source.length) return onSlice(source.length)
    const boundary = source.lastIndexOf(' ', target)
    onSlice(boundary > 0 ? boundary : target)
    frame = requestAnimationFrame(tick)
  }
  frame = requestAnimationFrame(tick)
  return () => cancelAnimationFrame(frame)
}
\`\`\`

\`\`\`rust
pub fn verify_share_digest(expected: Option<&str>, actual: &str) -> Result<(), &'static str> {
    match expected {
        Some(want) if want != actual => Err("share content changed since draft opened"),
        _ => Ok(()),
    }
}
\`\`\`

### Captured frames gallery

Tap any frame below to inspect full-screen with smooth gallery transitions:

![${photos[1]!.title}](${photos[1]!.url})
![${photos[2]!.title}](${photos[2]!.url})
![${photos[3]!.title}](${photos[3]!.url})

When streaming finishes, resizing the window continuously across narrow and wide widths should reflow every paragraph, code line, and table cell at full refresh rate with flat memory usage.
`
}

const MDX_ESCALATION_SCRIPT = `## Interactive Fleet Triage & Native Visuals

Once pure Markdown streaming completes, **native JSX blocks** stream directly into the document via \`renderBlock\`. Charts, diagrams, metrics, diffs, and interactive fleet controls render natively with zero iframes and zero layout jump.

<MetricGrid columns={3}>
  <Metric label="Cold start" value="14 ms" delta="-78%" tone="positive" sparkline="64,48,31,19,14" />
  <Metric label="Frame p95" value="5.2 ms" delta="< 8 ms" tone="positive" sparkline="7.8,6.9,6.1,5.5,5.2" />
  <Metric label="Active fleet" value="10/10" delta="online" />
</MetricGrid>

<Chart type="bar" title="Cold launch comparison" unit="ms" budget={20}>
  <Bar label="One" value={14} highlight detail="AOT native core" />
  <Bar label="SwiftUI" value={18} detail="Native iOS" />
  <Bar label="Expo" value={142} detail="Metro + Hermes" />
</Chart>

<Chart type="area" title="Scroll frame p95 over 60s" unit="ms" budget={8} height={150}>
  <Series name="One" color="accent" points="5.6,5.4,5.2,5.3,5.0,4.9,5.1,5.0,5.2,4.8" />
  <Series name="Baseline" color="muted" points="14.2,16.8,15.1,18.4,15.9,16.4,17.2,15.6,16.1,15.8" />
</Chart>

<Flow direction="lr" title="Native frame path">
  <Node id="event" label="OS Event" detail="Touch & scroll" />
  <Node id="core" label="C++ Core" detail="Layout & paint" status="active" />
  <Node id="gpu" label="Skia GPU" detail="120 fps frame" status="ok" />
  <Edge from="event" to="core" label="down once" />
  <Edge from="core" to="gpu" label="commit" />
</Flow>

<Diff file="features/zero/kvStore.native.ts" language="ts" before="const db = Database.open({ name, location })" after="const db = new Database(location + '/' + name)" />

<MultiSelect id="keep" prompt="Tasks to keep" size="list">
  <Task id="demo-task-replay" lane="fleet-ops" reason="Compare warm resume, cold launch and reconnect against the same tile set" filedBy="fleet-ops" />
  <Task id="demo-task-scroll" lane="deploy" reason="Reopen tile list with saved workspace and preserve selected row" filedBy="release-bot" />
  <Task id="demo-task-samples" reason="Waiting for the next nightly trace" filedBy="rsi" />
  <Task id="demo-task-baseline" reason="Saved replay inputs and frame timings" filedBy="pi-audit" />
</MultiSelect>

<YesNo id="cancel-note" prompt="Post a cancel note on dropped tasks?" />

### Rollout strategy & live fleet health

Pick a deployment posture and inspect live machines and sessions below.

<SingleChoice id="rollout" prompt="Release rollout channel" size="list">
  <Option value="canary" label="Canary fleet first" detail="Deploy to mac-studio and build-1 for 20 minutes" badge="Recommended" />
  <Option value="all" label="Promote across all hosts" detail="Immediate rollout to every online machine" />
</SingleChoice>

<Grid columns={2} size="card">
  <Machine id="studio" note="Primary desktop build & profiling node" />
  <Session id="s-codex" note="Active streaming markdown & MDX polish run" />
</Grid>

<ImageGallery label="Cross-platform frame captures" size="compact">
  <Image shareId="showcase-latency" caption="Token latency" />
  <Image shareId="showcase-frames" caption="Frame pacing" />
  <Image shareId="showcase-fleet" caption="Fleet topology" />
  <Image shareId="showcase-memory" caption="Memory curve" />
</ImageGallery>

Every tap saves a local draft immediately. Submit once to settle structured \`answer_data\` with digest verification and freeze the form into a read-only receipt.
`

function buildStressTurn(turnIndex: number, photos: readonly ResolvedShowcasePhoto[]): string {
  const n = turnIndex + 1
  const photo = photos[turnIndex % photos.length]!
  const base = `## Turn ${n}: Streaming Telemetry & Layout Check

Turn **#${n}** validates incremental Markdown parsing, overlapping word-by-word fade-in, and steady resident memory across long multi-turn agent transcripts. Each turn mixes prose, inline \`code_tokens_${n}\`, structured tables, and live interactive MDX blocks.

| Metric | Turn ${n} | Budget | Status |
| --- | ---: | ---: | --- |
| Frame p95 | ${(5.2 + (turnIndex % 4) * 0.4).toFixed(1)} ms | 8.0 ms | Pass |
| Height drops | 0 | 0 | Pass |
| Cache entries | ${12 + turnIndex * 2} | 128 | Bounded |

- Streaming token delta stays on the append fast-path without resetting prior lines.
- Reflows stay smooth when dragging the macOS window from \`960px\` down to \`420px\`.

\`\`\`typescript
const turn${n} = { index: ${n}, mode: 'stress', boundedCache: true }
\`\`\`

![${photo.title} (Turn ${n})](${photo.url})
`
  if (turnIndex % 3 === 2) {
    return `${base}
<List size="compact">
  <Task id="demo-task-replay" lane="fleet-ops" reason="Turn ${n} regression verification" filedBy="bench-bot" />
  <Machine id="studio" note="Turn ${n} host metrics snapshot" />
</List>
`
  }
  return base
}

type FrameTelemetry = {
  frameCount: number
  p50Ms: number
  p95Ms: number
  maxMs: number
  hitchesOver24Ms: number
  heightDrops: number
  charsRendered: number
  totalChars: number
  completedTurns: number
  totalTurns: number
  heapMb: number | null
}

const rootShell = style(column, fill, {
  backgroundColor: 'var(--color1)',
  minHeight: 0,
})

const topBar = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  gap: 8,
  paddingTop: 10,
  paddingBottom: 10,
  paddingLeft: 14,
  paddingRight: 14,
  borderWidth: 0,
  borderBottomWidth: 1,
  borderStyle: 'solid',
  borderBottomColor: 'var(--color4)',
  backgroundColor: 'var(--color2)',
  flexWrap: 'wrap',
})

const barGroup = style(row, {
  alignItems: 'center',
  gap: 6,
  flexWrap: 'wrap',
})

const modeButton = style(row, {
  alignItems: 'center',
  justifyContent: 'center',
  paddingTop: 5,
  paddingBottom: 5,
  paddingLeft: 10,
  paddingRight: 10,
  borderRadius: 14,
  borderWidth: 1,
  borderStyle: 'solid',
})

const modeLabel = style(textSize[2], {
  fontWeight: '600',
})

const telemetryStrip = style(row, {
  alignItems: 'center',
  gap: 10,
  paddingTop: 6,
  paddingBottom: 6,
  paddingLeft: 14,
  paddingRight: 14,
  borderWidth: 0,
  borderBottomWidth: 1,
  borderStyle: 'solid',
  borderBottomColor: 'var(--color3)',
  backgroundColor: 'var(--color1)',
  flexWrap: 'wrap',
})

const telemetryText = style(textSize[1], singleLine, {
  color: 'var(--color10)',
  fontFamily: 'var(--f-family-mono)',
  fontSize: 11,
})

const turnCard = style(column, {
  paddingTop: 14,
  paddingBottom: 14,
  paddingLeft: 16,
  paddingRight: 16,
  width: '100%',
  maxWidth: 820,
  alignSelf: 'center',
})

const receiptBanner = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  paddingTop: 8,
  paddingBottom: 8,
  paddingLeft: 14,
  paddingRight: 14,
  backgroundColor: 'rgba(48, 209, 88, 0.12)',
  borderWidth: 0,
  borderTopWidth: 1,
  borderStyle: 'solid',
  borderTopColor: 'rgba(48, 209, 88, 0.35)',
})

const receiptBannerText = style(textSize[2], {
  color: '#30d158',
  fontWeight: '600',
})

function advanceStreamCursor(
  turns: readonly string[],
  current: number,
  step: number,
  total: number,
): number {
  const rawNext = Math.min(total, current + step)
  if (rawNext >= total) return total
  let offset = 0
  for (const turnText of turns) {
    const turnEnd = offset + turnText.length
    if (rawNext <= turnEnd) {
      const local = rawNext - offset
      // if the cursor lands inside an inline `data:image/...` URI, jump atomically
      // to the end of the image tag/link so base64 payloads never trickle char-by-char.
      const prevData = turnText.lastIndexOf('data:image/', local)
      if (prevData !== -1) {
        const afterTag = turnText.indexOf('\n', prevData)
        const jumpEnd = afterTag === -1 ? turnText.length : afterTag + 1
        if (local < jumpEnd) {
          return Math.min(total, offset + jumpEnd)
        }
      }
      // snap to nearby word boundary so chunks mimic token streaming
      const space = turnText.indexOf(' ', local)
      const snapped = space !== -1 && space - local <= 12 ? offset + space + 1 : rawNext
      return Math.max(current + 1, Math.min(total, snapped))
    }
    offset = turnEnd
  }
  return rawNext
}
function computePercentile(sorted: number[], pct: number): number {
  if (!sorted.length) return 0
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil(sorted.length * pct) - 1))
  return Math.round(sorted[idx]! * 10) / 10
}

function readHeapMb(): number | null {
  const perf = performance as Performance & { memory?: { usedJSHeapSize?: number } }
  const used = perf.memory?.usedJSHeapSize
  return typeof used === 'number' && Number.isFinite(used)
    ? Math.round((used / (1024 * 1024)) * 10) / 10
    : null
}

function parseInitialMode(raw: unknown): ShowcaseMode {
  if (raw === 'pure' || raw === 'mdx' || raw === 'stress') return raw
  const search = getBrowserLocation()?.search
  if (search) {
    const param = new URLSearchParams(search).get('mode')
    if (param === 'pure' || param === 'mdx' || param === 'stress') return param
  }
  return 'mdx'
}

type TurnItem = {
  readonly id: string
  readonly fullText: string
  readonly visibleLength: number
  readonly streaming: boolean
}

const ShowcaseTurnRow = memo(function ShowcaseTurnRow({
  item,
  renderBlock,
  onHeightSample,
}: {
  item: TurnItem
  renderBlock?: (source: string) => Promise<any>
  onHeightSample?: (id: string, height: number) => void
}) {
  const containerRef = useRef<HTMLDivElement>(null)

  useEffect(() => {
    if (One.platform !== 'web' || !onHeightSample || !containerRef.current) return
    const el = containerRef.current
    const observer = new ResizeObserver((entries) => {
      const h = entries[0]?.contentRect.height
      if (typeof h === 'number' && h > 0) onHeightSample(item.id, h)
    })
    observer.observe(el)
    return () => observer.disconnect()
  }, [item.id, onHeightSample])

  const visibleSource =
    item.visibleLength >= item.fullText.length
      ? item.fullText
      : item.fullText.slice(0, item.visibleLength)

  return (
    <div
      ref={containerRef}
      {...turnCard}
      data-testid={`showcase-turn:${item.id}`}
    >
      <Markdown
        source={visibleSource}
        streaming={item.streaming}
        className="tm-md-showcase"
        renderBlock={renderBlock}
      />
    </div>
  )
})

export function MarkdownShowcase({
  initialMode: initialModeProp,
}: {
  initialMode?: ShowcaseMode
} = {}) {
  const params = useGlobalSearchParams<{ mode?: string }>()
  const [mode, setMode] = useState<ShowcaseMode>(() =>
    initialModeProp ?? parseInitialMode(params.mode),
  )
  const [runId, setRunId] = useState(1)
  const [paused, setPaused] = useState(false)
  const [submittedReceipt, setSubmittedReceipt] = useState<ShareAnswerData | null>(null)
  const listRef = useRef<VirtualListHandle>(null)
  const nativeHeaderHeight = useHeaderHeight()
  const headerHeight = One.platform === 'ios' ? nativeHeaderHeight : 0
  const photos = useShowcasePhotos()

  const pureScript = useMemo(
    () => (photos.length >= 4 ? buildPureMarkdownScript(photos) : ''),
    [photos],
  )
  const combinedScript = useMemo(
    () => (pureScript ? `${pureScript}\n${MDX_ESCALATION_SCRIPT}` : ''),
    [pureScript],
  )

  const turnsSource = useMemo<readonly string[]>(() => {
    if (photos.length < 4) return []
    if (mode === 'pure') return [pureScript]
    if (mode === 'mdx') return [combinedScript]
    return Array.from({ length: 12 }, (_, idx) => buildStressTurn(idx, photos))
  }, [combinedScript, mode, photos, pureScript])

  const totalChars = useMemo(
    () => turnsSource.reduce((acc, text) => acc + text.length, 0),
    [turnsSource],
  )

  const [streamProgress, setStreamProgress] = useState(0)
  const streamProgressRef = useRef(0)
  const frameDeltasRef = useRef<number[]>([])
  const hitchesRef = useRef(0)
  const heightDropsRef = useRef(0)
  const maxTurnHeightRef = useRef(new Map<string, number>())
  const [telemetry, setTelemetry] = useState<FrameTelemetry>({
    frameCount: 0,
    p50Ms: 0,
    p95Ms: 0,
    maxMs: 0,
    hitchesOver24Ms: 0,
    heightDrops: 0,
    charsRendered: 0,
    totalChars,
    completedTurns: 0,
    totalTurns: turnsSource.length,
    heapMb: readHeapMb(),
  })

  const resetMetrics = useCallback(
    (nextTotal: number, nextTurns: number) => {
      frameDeltasRef.current = []
      hitchesRef.current = 0
      heightDropsRef.current = 0
      maxTurnHeightRef.current.clear()
      streamProgressRef.current = 0
      setStreamProgress(0)
      setSubmittedReceipt(null)
      setTelemetry({
        frameCount: 0,
        p50Ms: 0,
        p95Ms: 0,
        maxMs: 0,
        hitchesOver24Ms: 0,
        heightDrops: 0,
        charsRendered: 0,
        totalChars: nextTotal,
        completedTurns: 0,
        totalTurns: nextTurns,
        heapMb: readHeapMb(),
      })
    },
    [],
  )

  const selectMode = useCallback((next: ShowcaseMode) => {
    setMode(next)
    setPaused(false)
    setRunId((id) => id + 1)
  }, [])

  const replay = useCallback(() => {
    setPaused(false)
    setRunId((id) => id + 1)
  }, [])

  const jumpToEnd = useCallback(() => {
    streamProgressRef.current = totalChars
    setStreamProgress(totalChars)
    setPaused(false)
  }, [totalChars])

  // reset telemetry on mode/run changes
  useEffect(() => {
    resetMetrics(totalChars, turnsSource.length)
  }, [resetMetrics, runId, totalChars, turnsSource.length])

  // streaming + rAF frame timing loop
  useEffect(() => {
    if (paused || totalChars === 0) return
    let rafId = 0
    let lastNow = performance.now()
    let lastEmit = lastNow
    const charsPerSec = mode === 'stress' ? 780 : 190

    const tick = (now: number) => {
      const dt = now - lastNow
      lastNow = now
      if (dt > 0 && dt < 500) {
        frameDeltasRef.current.push(dt)
        if (frameDeltasRef.current.length > 1200) {
          frameDeltasRef.current.shift()
        }
        if (dt > 24) hitchesRef.current += 1
      }

      let currentChars = streamProgressRef.current
      if (currentChars < totalChars) {
        const step = Math.max(1, Math.round((dt / 1000) * charsPerSec))
        currentChars = advanceStreamCursor(turnsSource, currentChars, step, totalChars)
        streamProgressRef.current = currentChars
        setStreamProgress(currentChars)
      }

      if (now - lastEmit >= 250 || currentChars >= totalChars) {
        lastEmit = now
        const sorted = [...frameDeltasRef.current].sort((a, b) => a - b)
        let rem = currentChars
        let doneTurns = 0
        for (const t of turnsSource) {
          if (rem >= t.length) {
            doneTurns += 1
            rem -= t.length
          } else {
            break
          }
        }
        setTelemetry({
          frameCount: sorted.length,
          p50Ms: computePercentile(sorted, 0.5),
          p95Ms: computePercentile(sorted, 0.95),
          maxMs: sorted.length ? Math.round(sorted[sorted.length - 1]! * 10) / 10 : 0,
          hitchesOver24Ms: hitchesRef.current,
          heightDrops: heightDropsRef.current,
          charsRendered: currentChars,
          totalChars,
          completedTurns: doneTurns,
          totalTurns: turnsSource.length,
          heapMb: readHeapMb(),
        })
      }

      if (currentChars < totalChars) {
        rafId = requestAnimationFrame(tick)
      }
    }

    rafId = requestAnimationFrame(tick)
    return () => cancelAnimationFrame(rafId)
  }, [mode, paused, runId, totalChars, turnsSource])

  const onHeightSample = useCallback((id: string, height: number) => {
    const prev = maxTurnHeightRef.current.get(id) ?? 0
    // ignore tiny sub-pixel rounding; count real upward->downward collapse jumps
    if (prev > 0 && height < prev - 6) {
      heightDropsRef.current += 1
    }
    if (height > prev) {
      maxTurnHeightRef.current.set(id, height)
    }
  }, [])

  const turnItems = useMemo<TurnItem[]>(() => {
    const items: TurnItem[] = []
    let remaining = streamProgress
    for (let i = 0; i < turnsSource.length; i++) {
      const fullText = turnsSource[i]!
      if (i > 0 && remaining <= 0) break
      const visibleLength = Math.min(fullText.length, Math.max(0, remaining))
      remaining -= fullText.length
      items.push({
        id: `${mode}-${runId}-turn-${i}`,
        fullText,
        visibleLength,
        streaming: visibleLength < fullText.length,
      })
    }
    return items
  }, [mode, runId, streamProgress, turnsSource])

  const shareDigest = useMemo(() => shareContentDigest(combinedScript), [combinedScript])
  const renderBlock = useMemo(
    () =>
      mode === 'pure'
        ? undefined
        : createShareMarkdownBlockRenderer({
            shareId: `markdown-showcase-${mode}`,
            shareDigest,
          }),
    [mode, shareDigest],
  )

  const handleFormSubmit = useCallback(
    async ({ answerData }: { text: string; answerData: ShareAnswerData }) => {
      setSubmittedReceipt(answerData)
      return true
    },
    [],
  )

  // expose deterministic automation handle for web Playwright measurement
  useEffect(() => {
    if (One.platform !== 'web') return
    ;(globalThis as any).__tmMarkdownShowcase = {
      setMode: selectMode,
      replay,
      jumpToEnd,
      getStats: () => ({
        mode,
        paused,
        submitted: Boolean(submittedReceipt),
        ...telemetry,
      }),
    }
    return () => {
      delete (globalThis as any).__tmMarkdownShowcase
    }
  }, [jumpToEnd, mode, paused, replay, selectMode, submittedReceipt, telemetry])

  const galleryItems = useMemo(
    () => photos.map((item) => ({ id: item.id, url: item.url, title: item.title })),
    [photos],
  )

  const keyFor = useCallback((item: TurnItem) => item.id, [])
  const renderItem = useCallback(
    (item: TurnItem) => (
      <ShowcaseTurnRow
        item={item}
        renderBlock={renderBlock}
        onHeightSample={onHeightSample}
      />
    ),
    [onHeightSample, renderBlock],
  )

  const listNode = (
    <UI.VirtualList
      ref={listRef}
      data-testid="markdown-showcase-list"
      style={{ flex: 1, minHeight: 0 }}
      items={turnItems}
      itemKey={keyFor}
      estimatedRowHeight={360}
      initialRowCount={4}
      followEnd
      renderItem={renderItem}
    />
  )

  const content = <UI.MediaViewer items={galleryItems}>{listNode}</UI.MediaViewer>

  const isStreaming = streamProgress < totalChars && !paused
  const telemetrySummary =
    `mode=${mode} ${telemetry.charsRendered}/${telemetry.totalChars}ch ` +
    `p50=${telemetry.p50Ms}ms p95=${telemetry.p95Ms}ms max=${telemetry.maxMs}ms ` +
    `hitches=${telemetry.hitchesOver24Ms} drops=${telemetry.heightDrops}` +
    (telemetry.heapMb != null ? ` heap=${telemetry.heapMb}MB` : '')

  return (
    <ShareFormProvider
      shareId={`markdown-showcase-${mode}-${runId}`}
      shareDigest={shareDigest}
      submittedData={submittedReceipt}
      onSubmit={handleFormSubmit}
    >
      <div
        {...rootShell}
        data-testid="markdown-showcase-screen"
        style={headerHeight > 0 ? { paddingTop: headerHeight } : undefined}
      >
        <div {...topBar}>
          <div {...barGroup}>
            {(['pure', 'mdx', 'stress'] as const).map((entry) => {
              const active = mode === entry
              const label =
                entry === 'pure' ? 'Pure MD' : entry === 'mdx' ? 'MD + MDX' : 'Stress 12x'
              return (
                <div
                  key={entry}
                  {...modeButton}
                  role="button"
                  aria-pressed={active}
                  data-testid={`showcase-mode:${entry}`}
                  onClick={() => selectMode(entry)}
                  style={{
                    backgroundColor: active ? '#0a84ff' : 'var(--color3)',
                    borderColor: active ? '#0a84ff' : 'var(--color5)',
                  }}
                >
                  <span
                    {...modeLabel}
                    style={{ color: active ? '#ffffff' : 'var(--color11)' }}
                  >
                    {label}
                  </span>
                </div>
              )
            })}
          </div>
          <div {...barGroup}>
            <div
              {...modeButton}
              role="button"
              data-testid="showcase-toggle-pause"
              onClick={() => setPaused((p) => !p)}
              style={{ backgroundColor: 'var(--color3)', borderColor: 'var(--color5)' }}
            >
              <span {...modeLabel} style={{ color: 'var(--color11)' }}>
                {paused ? 'Resume' : isStreaming ? 'Pause' : 'Done'}
              </span>
            </div>
            <div
              {...modeButton}
              role="button"
              data-testid="showcase-replay"
              onClick={replay}
              style={{ backgroundColor: 'var(--color3)', borderColor: 'var(--color5)' }}
            >
              <span {...modeLabel} style={{ color: 'var(--color11)' }}>
                Replay
              </span>
            </div>
            <div
              {...modeButton}
              role="button"
              data-testid="showcase-complete"
              onClick={jumpToEnd}
              style={{ backgroundColor: 'var(--color3)', borderColor: 'var(--color5)' }}
            >
              <span {...modeLabel} style={{ color: 'var(--color11)' }}>
                Finish
              </span>
            </div>
          </div>
        </div>
        <div {...telemetryStrip}>
          <span
            {...telemetryText}
            data-testid="showcase-telemetry"
            aria-label={telemetrySummary}
          >
            {telemetrySummary}
          </span>
        </div>
        <div style={{ flex: 1, minHeight: 0, overflow: 'hidden', display: 'flex', flexDirection: 'column' }}>
          {content}
        </div>
        {submittedReceipt ? (
          <div {...receiptBanner} data-testid="showcase-receipt-banner">
            <span {...receiptBannerText}>
              {`Settled v${submittedReceipt.version}, digest ${submittedReceipt.shareDigest.slice(0, 8)}`}
            </span>
          </div>
        ) : null}
        <ShareSubmitFooter />
      </div>
    </ShareFormProvider>
  )
}
