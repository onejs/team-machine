// web smoothness bench: rAF frame intervals, long animation frames (with script attribution),
// blank transcript samples and row jumps for scroll / resize / sidebar / switch / scrub, or
// markdown streaming with SHOWCASE=pure|stress, or cold/warm load milestones with LOADS=n [LATENCY_MS=80]. Serve a production build with web-serve.ts.
//   BASE=http://127.0.0.1:4392 SESSION=<id> [TICKS=900] [OUT=dir] bun gui/scripts/web-bench.ts scroll resize sidebar switch scrub idle
// fixture builds (VITE_TM_FIXTURE_ONLY=1 ONE_PUBLIC_TM_DEMO=1) need no daemon; demo-001 has 500 turns.
// BROWSER=chromium (full chromium, new headless, GPU raster; default) | shell (headless shell, software) | webkit.
// TRACE=1 (chromium) adds a per-scenario breakdown of main-thread and raster time from a devtools trace;
// PROFILE=1 adds the top JS self time (build with ONE_KEEP_NAMES=1 for readable names). CPU=<n> throttles chromium n-fold.
import { mkdirSync, writeFileSync } from 'node:fs'
import { launchChromium, loadPlaywright } from './playwright-launch'
import { readServeInfo } from './lib/daemon'

const base = process.env.BASE ?? 'http://127.0.0.1:4392'
const session = process.env.SESSION ?? ''
const scenarios = process.argv.slice(2).filter((a) => !a.startsWith('--'))
const out = process.env.OUT ?? `${process.env.HOME}/.scratch/web-bench`
mkdirSync(out, { recursive: true })
const info = readServeInfo()
const engine = process.env.BROWSER ?? 'chromium'
const browser = engine === 'webkit' ? await loadPlaywright().webkit.launch()
  : engine === 'shell' ? await launchChromium()
  : await launchChromium({ channel: 'chromium', args: ['--enable-gpu', '--use-angle=metal', '--enable-gpu-rasterization', '--ignore-gpu-blocklist'] })
const newContext = async () => {
const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 2, colorScheme: 'dark' })
await context.addInitScript((token: string) => {
  localStorage.setItem('agentbus:token', token)
  const w = window as any
  // load milestones: first time each surface has rows, and each websocket's open / first message
  w.__seen = {} as Record<string, number>
  const marks: [string, string][] = [['shell', '[data-testid^="overview-row:"]'], ['feed', '[data-testid^="session-feed-row:"]']]
  const watch = () => { for (const [k, q] of marks) if (!w.__seen[k] && document.querySelector(q)) w.__seen[k] = performance.now(); if (Object.keys(w.__seen).length < marks.length) requestAnimationFrame(watch) }
  requestAnimationFrame(watch)
  w.__loadLoaf = [] as any[]
  try { new PerformanceObserver((l) => w.__loadLoaf.push(...l.getEntries())).observe({ type: 'long-animation-frame', buffered: true }) } catch {}
  w.__ws = [] as any[]
  const WS = WebSocket
  w.WebSocket = class extends WS {
    constructor(url: string | URL, p?: string | string[]) {
      super(url, p)
      const r: any = { url: String(url).replace(/\?.*$/, ''), t0: performance.now(), msgs: 0, bytes: 0 }
      w.__ws.push(r)
      this.addEventListener('open', () => { r.open = performance.now() })
      this.addEventListener('message', (e: MessageEvent) => { r.first ??= performance.now(); r.msgs++; r.bytes += typeof e.data === 'string' ? e.data.length : (e.data.byteLength ?? e.data.size ?? 0) })
    }
  }
  w.__frames = [] as number[]
  w.__loaf = [] as any[]
  w.__blank = [] as number[]
  w.__rec = false
  const tick = (t: number) => { if (w.__rec) w.__frames.push(t); requestAnimationFrame(tick) }
  requestAnimationFrame(tick)
  try {
    new PerformanceObserver((list) => {
      if (!w.__rec) return
      for (const e of list.getEntries() as any[]) {
        w.__loaf.push({
          d: Math.round(e.duration), block: Math.round(e.blockingDuration ?? 0),
          render: Math.round((e.startTime + e.duration) - (e.renderStart || e.startTime + e.duration)),
          style: Math.round(e.styleAndLayoutStart ? (e.startTime + e.duration - e.styleAndLayoutStart) : 0),
          scripts: (e.scripts ?? []).slice(0, 3).map((s: any) => `${Math.round(s.duration)}ms ${s.invoker ?? ''} ${(s.sourceFunctionName ?? '')}@${(s.sourceURL ?? '').split('/').pop()}:${s.sourceCharPosition ?? ''}`),
        })
      }
    }).observe({ type: 'long-animation-frame', buffered: false })
  } catch {}
}, info.token)
return context
}
const context = await newContext()
const page = await context.newPage()
page.on('pageerror', (e) => console.log('pageerror', String(e).slice(0, 200)))

const scrollInfo = () => page.evaluate(() => {
  const rows = document.querySelectorAll('[data-testid^="session-feed-row:"]')
  const s = document.querySelector('[data-testid="session-feed"]') as HTMLElement | null
  return s ? { top: Math.round(s.scrollTop), height: s.scrollHeight, rows: rows.length } : { rows: rows.length }
})
// CPU=4 slows the renderer 4x (chromium), a stand-in for a 120Hz frame budget or a slower machine
const cdp = (process.env.TRACE || process.env.PROFILE || process.env.CPU) && engine !== 'webkit' ? await context.newCDPSession(page) : undefined
if (process.env.CPU) await cdp!.send('Emulation.setCPUThrottlingRate', { rate: Number(process.env.CPU) })
let traceEvents: any[] = []
cdp?.on('Tracing.dataCollected', (e: any) => traceEvents.push(...e.value))
const traceStart = async () => {
  if (process.env.PROFILE) { await cdp!.send('Profiler.enable'); await cdp!.send('Profiler.setSamplingInterval', { interval: 200 }); await cdp!.send('Profiler.start') }
  if (!process.env.TRACE) return
  traceEvents = []; await cdp?.send('Tracing.start', { categories: 'devtools.timeline,disabled-by-default-devtools.timeline,blink,cc,gpu,v8.execute', transferMode: 'ReportEvents' }) }
// total ms per (thread, event) for complete events, children included, so nested names overlap
async function traceStop(name: string) {
  if (process.env.PROFILE) {
    const { profile } = await cdp!.send('Profiler.stop')
    writeFileSync(`${out}/${name}.cpuprofile`, JSON.stringify(profile))
    const dt = new Map<number, number>()
    profile.samples.forEach((id: number, i: number) => dt.set(id, (dt.get(id) ?? 0) + (profile.timeDeltas[i] ?? 0) / 1000))
    const self = new Map<string, number>()
    for (const n of profile.nodes) {
      const f = n.callFrame
      const k = `${f.functionName || '(anon)'}@${f.url.split('/').pop()}:${f.lineNumber + 1}:${f.columnNumber + 1}`
      self.set(k, (self.get(k) ?? 0) + (dt.get(n.id) ?? 0))
    }
    for (const [k, ms] of [...self].filter(([k]) => !/^\((idle|program|root)\)/.test(k)).sort((a, b) => b[1] - a[1]).slice(0, 25)) console.log(`  self ${ms.toFixed(0).padStart(5)}ms ${k}`)
  }
  if (!process.env.TRACE) return
  const done = new Promise((r) => cdp.once('Tracing.tracingComplete', r))
  await cdp.send('Tracing.end'); await done
  writeFileSync(`${out}/${name}.trace.json`, JSON.stringify(traceEvents))
  const threads = new Map<string, string>()
  for (const e of traceEvents) if (e.ph === 'M' && e.name === 'thread_name') threads.set(`${e.pid}:${e.tid}`, e.args.name)
  const sums = new Map<string, { ms: number; n: number; max: number }>()
  for (const e of traceEvents) {
    if (e.ph !== 'X' || !e.dur) continue
    const k = `${(threads.get(`${e.pid}:${e.tid}`) ?? '?').replace(/\d+$/, '')} ${e.name}`
    const v = sums.get(k) ?? { ms: 0, n: 0, max: 0 }
    v.ms += e.dur / 1000; v.n++; v.max = Math.max(v.max, e.dur / 1000); sums.set(k, v)
  }
  const keep = /^(CrRendererMain|Compositor|CompositorTileWorker|VizCompositorThread|CrGpuMain) (RunTask|Layout|UpdateLayoutTree|Paint|PrePaint|Layerize|UpdateLayer|Commit|RasterTask|FunctionCall|EventDispatch|ProfileCall|TimerFire|FireAnimationFrame|HitTest|ScrollLayer|Decode Image|ImageDecodeTask|ParseHTML|v8.callFunction|GPUTask|ThreadController::Task|DrawFrame|BeginFrame|ProxyMain::BeginMainFrame|LayerTreeHostImpl::PrepareToDraw|SkiaOutputSurfaceImplOnGpu::FinishPaintCurrentFrame|DisplayScheduler::DrawAndSwap)$/
  const rows = [...sums].filter(([k]) => keep.test(k)).sort((a, b) => b[1].ms - a[1].ms).slice(0, 18)
  for (const [k, v] of rows) console.log(`  trace ${k.padEnd(60)} ${v.ms.toFixed(0).padStart(6)}ms n=${v.n} max=${v.max.toFixed(1)}`)
}
const start = async () => { await traceStart(); console.log('  before', JSON.stringify(await scrollInfo())); await page.evaluate(() => { const w = window as any; w.__frames = []; w.__loaf = []; w.__blank = []; w.__jumps = []; w.__prevYs = null; w.__rec = true }) }
async function stop(name: string) {
  console.log('  after', JSON.stringify(await scrollInfo()))
  const r = await page.evaluate(() => { const w = window as any; w.__rec = false; return { f: w.__frames, loaf: w.__loaf, blank: w.__blank, jumps: w.__jumps } })
  await traceStop(name)
  const iv = r.f.slice(1).map((t: number, i: number) => t - r.f[i])
  const sorted = [...iv].sort((a, b) => a - b)
  const q = (p: number) => sorted.length ? +sorted[Math.min(sorted.length - 1, Math.floor(p * sorted.length))].toFixed(1) : 0
  const span = r.f.length > 1 ? r.f[r.f.length - 1] - r.f[0] : 0
  const summary = {
    name, frames: r.f.length, spanMs: Math.round(span), fps: span ? +((r.f.length - 1) / (span / 1000)).toFixed(1) : 0,
    p50: q(0.5), p95: q(0.95), p99: q(0.99), max: q(1), over25: iv.filter((x: number) => x > 25).length, over50: iv.filter((x: number) => x > 50).length,
    loafCount: r.loaf.length, loafMax: Math.max(0, ...r.loaf.map((l: any) => l.d)),
    blankSamples: r.blank.length, blankMaxFrac: r.blank.length ? Math.max(...r.blank) : 0, blankFrames: r.blank.filter((x: number) => x > 0.15).length, jumps: r.jumps,
  }
  console.log(JSON.stringify({ engine, ...summary }))
  writeFileSync(`${out}/${name}.json`, JSON.stringify({ summary, intervals: iv, loaf: r.loaf, blank: r.blank }, null, 1))
  const top = [...r.loaf].sort((a: any, b: any) => b.d - a.d).slice(0, 4)
  for (const l of top) console.log('  loaf', l.d, 'style+layout', l.style, l.scripts.join(' | '))
  return summary
}

// fraction of the transcript column that shows no content: sample points down the
// middle of the scroller and check whether they land in a rendered row.
async function armBlankSampler() {
  await page.evaluate(() => {
    const w = window as any
    const sample = () => {
      if (!w.__rec) return requestAnimationFrame(sample)
      const rows = document.querySelectorAll('[data-testid^="session-feed-row:"]')
      if (!rows.length) { requestAnimationFrame(sample); return }
      const scroller = document.querySelector('[data-testid="session-feed"]') as HTMLElement | null
      if (!scroller) { requestAnimationFrame(sample); return }
      const box = scroller.getBoundingClientRect()
      // union of row rects inside the scroller viewport
      const spans: [number, number][] = []
      for (const r of rows) { const b = r.getBoundingClientRect(); if (b.bottom > box.top && b.top < box.bottom) spans.push([Math.max(b.top, box.top), Math.min(b.bottom, box.bottom)]) }
      spans.sort((a, b) => a[0] - b[0])
      let covered = 0, cur = box.top
      for (const [a, b] of spans) { if (b > cur) { covered += b - Math.max(a, cur); cur = b } }
      // rows are separated by small gaps; ignore gaps < 48px, and the space above a short chat's first row
      let gap = 0; cur = box.top
      for (const [a, b] of spans) { if (a - cur > 48 && (cur > box.top || scroller.scrollTop > 4)) gap += a - cur; cur = Math.max(cur, b) }
      if (box.bottom - cur > 48 && scroller.scrollTop + scroller.clientHeight < scroller.scrollHeight - 4) gap += box.bottom - cur
      w.__blank.push(+(gap / box.height).toFixed(3))
      const ys = new Map<string, number>()
      for (const r of rows) ys.set(r.getAttribute('data-testid')!, r.getBoundingClientRect().top)
      if (w.__prevYs) { let worst = 0; for (const [k, y] of ys) { const p = w.__prevYs.get(k); if (p !== undefined && Math.abs(y - p) > Math.abs(worst)) worst = y - p } if (Math.abs(worst) > 450) w.__jumps.push(Math.round(worst)) }
      w.__prevYs = ys
      requestAnimationFrame(sample)
    }
    requestAnimationFrame(sample)
  })
}

// LOADS=n: n fresh contexts, each a cold load then a warm reload of the session (or overview) route
const loads = Number(process.env.LOADS ?? 0)
if (loads) {
  const target = base + (session ? `/session/${session}` : '/')
  const wait = session ? 'feed' : 'shell'
  const measure = async (p: typeof page, label: string) => {
    await p.waitForFunction((k: string) => (window as any).__seen?.[k], wait, { timeout: 60000, polling: 50 })
    await p.waitForTimeout(1500)
    const m = await p.evaluate(() => {
      const w = window as any
      const nav = performance.getEntriesByType('navigation')[0] as PerformanceNavigationTiming
      const resources = performance.getEntriesByType('resource') as PerformanceResourceTiming[]
      const js = resources.filter((r) => r.name.endsWith('.js'))
      const fcp = performance.getEntriesByName('first-contentful-paint')[0]?.startTime ?? 0
      const loaf = (w.__loadLoaf as any[]).filter((l) => l.startTime < (w.__seen.feed ?? w.__seen.shell))
      return {
        dcl: Math.round(nav.domContentLoadedEventEnd), fcp: Math.round(fcp), pull: Math.round(resources.find((r) => r.name.includes('/zero/pull'))?.startTime ?? -1), shell: Math.round(w.__seen.shell ?? -1), feed: Math.round(w.__seen.feed ?? -1),
        js: js.length, jsLastEnd: Math.round(Math.max(0, ...js.map((r) => r.responseEnd))), jsKB: Math.round(js.reduce((a, r) => a + r.transferSize, 0) / 1024),
        busyBefore: Math.round(loaf.reduce((a, l) => a + l.duration, 0)), loafs: loaf.map((l) => Math.round(l.duration)),
        ws: w.__ws.map((r: any) => `${r.url.replace(/^.*\/\/[^/]+/, '')} t0=${Math.round(r.t0)} open=${Math.round(r.open ?? -1)} first=${Math.round(r.first ?? -1)} msgs=${r.msgs} kB=${Math.round(r.bytes / 1024)}`),
        heapMB: Math.round(((performance as any).memory?.usedJSHeapSize ?? 0) / 1e6), dom: document.getElementsByTagName('*').length,
      }
    })
    console.log(label, JSON.stringify(m))
    return { label, ...m }
  }
  const results: any[] = []
  for (let i = 0; i < loads; i++) {
    const ctx = await newContext()
    const p = await ctx.newPage()
    // LATENCY_MS: round-trip delay per request, as a remote browser on a tunnel sees it
    if (process.env.LATENCY_MS) await (await ctx.newCDPSession(p)).send('Network.emulateNetworkConditions', { offline: false, latency: Number(process.env.LATENCY_MS), downloadThroughput: -1, uploadThroughput: -1 })
    await p.goto(target, { waitUntil: 'commit' })
    results.push(await measure(p, 'cold'))
    await p.reload({ waitUntil: 'commit' })
    results.push(await measure(p, 'warm'))
    await ctx.close()
  }
  const med = (label: string, k: string) => { const a = results.filter((r) => r.label === label).map((r) => r[k]).sort((x, y) => x - y); return a[a.length >> 1] }
  for (const label of ['cold', 'warm']) console.log('median', label, JSON.stringify(Object.fromEntries(['dcl', 'fcp', 'pull', 'shell', 'feed', 'busyBefore', 'jsKB', 'heapMB'].map((k) => [k, med(label, k)]))))
  writeFileSync(`${out}/load.json`, JSON.stringify(results, null, 1))
  await browser.close()
  process.exit(0)
}
const showcase = process.env.SHOWCASE
if (showcase) {
  await page.goto(base + `/share/markdown-showcase?mode=${showcase}`, { waitUntil: 'load' })
  await page.waitForTimeout(600)
  await start()
  await page.waitForTimeout(Number(process.env.STREAM_MS ?? 15000))
  const r = await stop('stream-' + showcase)
  console.log(await page.evaluate(() => (document.querySelector('[data-testid="showcase-telemetry"]') ?? document.body).textContent?.slice(0, 300)))
  await page.screenshot({ path: `${out}/stream-${showcase}.png` })
  await browser.close()
  process.exit(0)
}
await page.goto(base + (session ? `/session/${session}` : '/'), { waitUntil: 'load' })
await page.waitForSelector('[data-testid^="session-feed-row:"]', { timeout: 60000 })
await page.waitForTimeout(3000)
await armBlankSampler()

const results: any[] = []
for (const s of scenarios) {
  if (s === 'scroll') {
    await page.mouse.move(1100, 450)
    await start()
    // fling up through history, then back down
    for (let i = 0; i < Number(process.env.TICKS ?? 240); i++) { await page.mouse.wheel(0, -120); await page.waitForTimeout(16) }
    results.push(await stop('scroll-up'))
    await start()
    for (let i = 0; i < 240; i++) { await page.mouse.wheel(0, 160); await page.waitForTimeout(16) }
    results.push(await stop('scroll-down'))
  } else if (s === 'idle') {
    // live fleet traffic with no input: what Zero updates alone cost the main thread
    await start()
    await page.waitForTimeout(Number(process.env.IDLE_MS ?? 60000))
    results.push(await stop('idle'))
  } else if (s === 'resize') {
    await start()
    for (let i = 0; i < 120; i++) {
      const w = Math.round(1100 + 340 * Math.sin(i / 10))
      await page.setViewportSize({ width: w, height: 900 })
      await page.waitForTimeout(16)
    }
    await page.setViewportSize({ width: 1440, height: 900 })
    results.push(await stop('resize'))
  } else if (s === 'resize-cross') {
    await start()
    for (let i = 0; i < 120; i++) {
      const w = Math.round(900 + 400 * Math.sin(i / 10))
      await page.setViewportSize({ width: w, height: 900 })
      await page.waitForTimeout(16)
    }
    await page.setViewportSize({ width: 1440, height: 900 })
    results.push(await stop('resize-cross'))
  } else if (s === 'sidebar') {
    const toggle = page.getByRole('button', { name: /sidebar/i }).first()
    await start()
    for (let i = 0; i < 6; i++) { await toggle.click(); await page.waitForTimeout(600) }
    results.push(await stop('sidebar'))
  } else if (s === 'scrub') {
    const boxes: { id: string; y: number; x: number }[] = await page.evaluate(() => [...document.querySelectorAll('[data-testid^="overview-row:"]')].slice(0, 12).map(e => { const b = e.getBoundingClientRect(); return { id: e.getAttribute('data-testid')!.slice(13), x: b.x + b.width / 2, y: b.y + b.height / 2 } }))
    await page.evaluate(() => { const w = window as any; w.__shown = []; const feed = () => document.querySelector('[data-testid="session-feed"] [data-testid^="session-feed-row:"]')?.getAttribute('data-testid'); let last = ''; const tick = () => { const f = feed() ?? ''; if (f !== last) { last = f; w.__shown.push([performance.now(), f]) } requestAnimationFrame(tick) }; requestAnimationFrame(tick) })
    await start()
    const first = boxes[0]!, last = boxes.at(-1)!
    await page.mouse.move(first.x, first.y); await page.mouse.down()
    const marks: [number, string][] = []
    for (let pass = 0; pass < 2; pass++) for (let i = 0; i < boxes.length; i++) {
      const b = pass ? boxes[boxes.length - 1 - i]! : boxes[i]!
      await page.mouse.move(b.x, b.y, { steps: 6 })
      marks.push([await page.evaluate(() => performance.now()), b.id])
      await page.waitForTimeout(220)
    }
    await page.mouse.up()
    await page.waitForTimeout(400)
    const r = await stop('scrub')
    const shown: [number, string][] = await page.evaluate(() => (window as any).__shown)
    // per row: time from arriving on the row to the transcript showing that chat
    const lat = marks.map(([t, id]) => { const hit = shown.find(([st, f]) => st >= t && f.includes(id)); return hit ? Math.round(hit[0] - t) : -1 })
    console.log('scrub arrive->transcript ms', JSON.stringify(lat))
    results.push({ ...r, lat })
  } else if (s === 'switch') {
    const ids: string[] = await page.evaluate(() => [...document.querySelectorAll('[data-testid^="overview-row:"]')].map(e => e.getAttribute('data-testid')!.slice(13)).slice(0, Number((window as any).__n ?? 12)))
    const times: Record<string, number> = {}
    await start()
    for (const pass of [0, 1]) for (const id of ids) {
      const ms = await page.evaluate((id: string) => new Promise<number>((resolve) => {
        const row = document.querySelector(`[data-testid="overview-row:${id}"]`) as HTMLElement
        const t0 = performance.now()
        row.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true })); row.dispatchEvent(new PointerEvent('pointerup', { bubbles: true })); row.click()
        const check = () => {
          const feed = document.querySelector('[data-testid="session-feed"]')
          if (feed && feed.querySelector(`[data-testid*=":${id}:"], [data-testid$=":${id}"]`)) resolve(Math.round(performance.now() - t0))
          else if (performance.now() - t0 > 5000) resolve(-1)
          else requestAnimationFrame(check)
        }
        requestAnimationFrame(check)
      }), id)
      times[(pass ? 'warm:' : 'cold:') + id] = ms
      await page.waitForTimeout(250)
    }
    const r = await stop('switch')
    const cold = Object.entries(times).filter(([k]) => k.startsWith('cold')).map(([, v]) => v)
    const warm = Object.entries(times).filter(([k]) => k.startsWith('warm')).map(([, v]) => v)
    const med = (a: number[]) => [...a].sort((x, y) => x - y)[a.length >> 1]
    console.log('switch cold', JSON.stringify(cold), 'median', med(cold), '| warm', JSON.stringify(warm), 'median', med(warm))
    results.push({ ...r, cold, warm })
  }
}
writeFileSync(`${out}/summary.json`, JSON.stringify(results, null, 1))
await browser.close()
