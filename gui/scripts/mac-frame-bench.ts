import { execFileSync } from 'node:child_process'
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { parseArgs } from 'node:util'

const { positionals, values } = parseArgs({
  args: process.argv.slice(2),
  allowPositionals: true,
  options: {
    width: { type: 'string' },
    scroll: { type: 'string' },
    mode: { type: 'string' },
    stress: { type: 'boolean' },
  },
})
const [bundle, directory, home, captureHelper] = positionals
const width = values.width === undefined ? undefined : Number(values.width)
if (width !== undefined && (!Number.isSafeInteger(width) || width < 360)) throw new Error('width must be at least 360 points')
const scroll = values.scroll
if (scroll !== undefined && scroll !== 'sidebar' && scroll !== 'detail') throw new Error('--scroll takes sidebar or detail')
const mode = values.mode
if (mode !== undefined && mode !== 'resize' && mode !== 'scrub' && mode !== 'open-close') {
  throw new Error('--mode takes resize, scrub, or open-close')
}
if (scroll && mode) throw new Error('pass either --scroll or --mode, not both')
if (!bundle || !directory || !home) {
  throw new Error(
    'usage: mac-frame-bench.ts <benchmark.app> <new result directory> <isolated app home> [mac-resize-capture] [--width points] [--scroll sidebar|detail] [--mode resize|scrub|open-close] [--stress]',
  )
}
const app = resolve(bundle)
const id = execFileSync('plutil', ['-extract', 'CFBundleIdentifier', 'raw', join(app, 'Contents/Info.plist')], { encoding: 'utf8' }).trim()
if (id !== 'dev.teammachine.one-v3.benchmark') throw new Error('expected a nonactivating --benchmark build')
const launcher = resolve(import.meta.dirname, '../../scripts/dev/launch-test-app.ts')

type RunSpec = {
  label: string
  outDir: string
  homeDir: string
  scroll?: string
  mode?: string
}

async function runOne(spec: RunSpec) {
  const out = resolve(spec.outDir)
  mkdirSync(out, { recursive: true, mode: 0o700 })
  const runHome = resolve(spec.homeDir)
  mkdirSync(runHome, { recursive: true, mode: 0o700 })
  const trace = join(out, 'frames.ndjson')
  const { pid } = JSON.parse(
    execFileSync(
      'bun',
      [
        launcher,
        '--stdout',
        trace,
        '--stderr',
        join(out, 'app.log'),
        app,
        '--peach-app-home',
        runHome,
        '-ApplePersistenceIgnoreState',
        'YES',
        ...(width === undefined ? [] : ['-TMResizeWidth', String(width)]),
        ...(spec.scroll === undefined ? [] : ['-TMBenchScroll', spec.scroll]),
        ...(spec.mode && spec.mode !== 'resize' ? ['-TMBenchMode', spec.mode] : []),
      ],
      { encoding: 'utf8' },
    ),
  )
  const capturePath = join(out, 'compositor.tsv')
  const capture = captureHelper
    ? Bun.spawn([resolve(captureHelper), String(pid)], {
        stdout: Bun.file(capturePath),
        stderr: Bun.file(join(out, 'capture.log')),
      })
    : undefined
  const deadline = performance.now() + 24000
  for (;;) {
    try {
      process.kill(pid, 0)
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === 'ESRCH') break
      throw error
    }
    if (performance.now() > deadline) {
      process.kill(pid, 'SIGTERM')
      throw new Error(`benchmark window (${spec.label}) did not finish its trace`)
    }
    await Bun.sleep(100)
  }
  const events = readFileSync(trace, 'utf8')
    .split('\n')
    .filter((line) => line.startsWith('{'))
    .map((line) => JSON.parse(line))
  const contentMs = events.find((event) => typeof event.contentMs === 'number')?.contentMs
  const ticks = events.filter((event) => event.budget > 0)
  const finished = events.find((event) => event.finished)
  const end = finished?.hostTime
  if (!contentMs || ticks.length < 2 || !end) throw new Error(`incomplete benchmark trace (${spec.label})`)
  const start = ticks[0].hostTime
  const gaps = ticks.map(({ hostTime }, index) => ((ticks[index + 1]?.hostTime ?? end) - hostTime) * 1000)
  const missedDisplayTicks = gaps.reduce((sum, gap, i) => sum + Math.max(0, Math.round(gap / ticks[i].budget) - 1), 0)
  gaps.sort((a, b) => a - b)
  const modeMetrics = spec.scroll
    ? {
        maxScrollMs: Math.max(...ticks.map((tick) => tick.scrollMs)),
        travel: Math.max(...ticks.map((t) => t.offset)) - Math.min(...ticks.map((t) => t.offset)),
      }
    : spec.mode === 'scrub'
      ? {
          scrubSteps: finished.scrubSteps ?? 0,
          maxScrubMs: Math.max(...ticks.map((tick) => tick.scrubMs ?? 0)),
          detailHeights: new Set(ticks.map((tick) => tick.detailDocH).filter((h: number) => h > 0)).size,
        }
      : spec.mode === 'open-close'
        ? {
            toggles: finished.toggles ?? 0,
            maxToggleMs: Math.max(...ticks.map((tick) => tick.toggleMs ?? 0)),
            sidebarWidthDelta:
              Math.max(...ticks.map((tick) => tick.sidebarW ?? 0)) -
              Math.min(...ticks.map((tick) => tick.sidebarW ?? 0)),
          }
        : (() => {
            const edgeLags = ticks.map((tick) => tick.edgeLagPt ?? 0).sort((a, b) => a - b)
            return {
              maxSetFrameMs: Math.max(...ticks.map((tick) => tick.setFrameMs)),
              maxEdgeLagPt: edgeLags.at(-1) ?? 0,
              p95EdgeLagPt: edgeLags[Math.ceil(edgeLags.length * 0.95) - 1] ?? 0,
              laggingTicks: edgeLags.filter((lag) => lag > 1).length,
            }
          })()
  const receipt = {
    scenario: spec.label,
    ...events.find((event) => event.mainMs !== undefined),
    ...events.find((event) => event.chatContentMs !== undefined),
    ...events.find((event) => event.idleMissedDisplayTicks !== undefined),
    ...events.find((event) => event.windowViews !== undefined),
    ...modeMetrics,
    maxWidth: Math.max(...ticks.map((tick) => tick.width)),
    minWidth: Math.min(...ticks.map((tick) => tick.width)),
    contentMs,
    ticks: ticks.length,
    maxGapMs: gaps.at(-1),
    p95GapMs: gaps[Math.ceil(gaps.length * 0.95) - 1],
    missedDisplayTicks,
  }
  const receiptPath = join(out, 'receipt.json')
  writeFileSync(receiptPath, JSON.stringify(receipt, null, 2))
  let presentation
  if (capture) {
    if ((await capture.exited) !== 0) throw new Error(`Window capture failed (${spec.label}). See capture.log`)
    const samples = readFileSync(capturePath, 'utf8')
      .trim()
      .split('\n')
      .map((line) => line.split(' ').map(Number))
    const updates = samples.filter(([time, status]) => status === 0 && time >= start && time <= end)
    if (updates.length < 2 || samples[0][0] > start || samples.at(-1)![0] < end) {
      throw new Error(`capture did not cover the run (${spec.label})`)
    }
    const gap = (a: number, b: number) => (b - a) * 1000
    if (spec.scroll) {
      const moving = ticks.filter((tick, i) => i > 0 && tick.offset !== ticks[i - 1].offset).map(({ hostTime }) => hostTime)
      const holds = updates
        .slice(1)
        .map(([time], i) => [updates[i][0], time])
        .filter(([from, to]) => moving.some((tick) => tick > from && tick < to))
        .map(([from, to]) => gap(from, to))
      presentation = { completeUpdates: updates.length, movingTicks: moving.length, maxMovingHoldMs: Math.max(0, ...holds) }
    } else if (!spec.mode || spec.mode === 'resize') {
      const changes = updates.filter(([, , w, h], i) => i === 0 || updates[i - 1][2] !== w || updates[i - 1][3] !== h)
      if (changes.length < 2) throw new Error('no window size changes captured')
      presentation = {
        completeUpdates: updates.length,
        sizeChanges: changes.length - 1,
        maxSizeHoldMs: Math.max(
          ...[start, ...changes.map(([time]) => time)].map((time, i) => gap(time, changes[i]?.[0] ?? end)),
        ),
      }
    } else {
      const holds = updates.slice(1).map(([time], i) => gap(updates[i][0], time))
      presentation = { completeUpdates: updates.length, maxUpdateHoldMs: Math.max(0, ...holds) }
    }
    writeFileSync(receiptPath, JSON.stringify({ ...receipt, presentation }, null, 2))
  }
  return { ...receipt, presentation }
}

if (values.stress) {
  const rootOut = resolve(directory)
  mkdirSync(rootOut, { recursive: true, mode: 0o700 })
  const specs: RunSpec[] = [
    { label: 'resize', outDir: join(rootOut, 'resize'), homeDir: join(home, 'resize'), mode: 'resize' },
    { label: 'scrub', outDir: join(rootOut, 'scrub'), homeDir: join(home, 'scrub'), mode: 'scrub' },
    { label: 'scroll-detail', outDir: join(rootOut, 'scroll-detail'), homeDir: join(home, 'scroll-detail'), scroll: 'detail' },
    { label: 'scroll-sidebar', outDir: join(rootOut, 'scroll-sidebar'), homeDir: join(home, 'scroll-sidebar'), scroll: 'sidebar' },
    { label: 'open-close', outDir: join(rootOut, 'open-close'), homeDir: join(home, 'open-close'), mode: 'open-close' },
  ]
  const summary: Record<string, unknown> = {}
  for (const spec of specs) {
    summary[spec.label] = await runOne(spec)
  }
  writeFileSync(join(rootOut, 'stress-summary.json'), JSON.stringify(summary, null, 2))
  console.log(JSON.stringify(summary, null, 2))
} else {
  const label = scroll ? `scroll-${scroll}` : (mode ?? 'resize')
  const result = await runOne({ label, outDir: directory, homeDir: home, scroll, mode })
  console.log(JSON.stringify(result))
}
