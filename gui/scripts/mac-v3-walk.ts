import { execFile, spawn } from 'node:child_process'
import { createHash } from 'node:crypto'
import { once } from 'node:events'
import { closeSync, mkdirSync, openSync, readFileSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { setTimeout as sleep } from 'node:timers/promises'
import { parseArgs, promisify } from 'node:util'

const { values, positionals: [input, contrast, output] } = parseArgs({
  allowPositionals: true,
  options: { 'screenshots-only': { type: 'boolean' }, appearance: { type: 'string' } },
})
if (!input || !contrast || !output) {
  throw new Error('usage: bun gui/scripts/mac-v3-walk.ts <fixture.app> <Contrast checkout> <new output dir> [--screenshots-only] [--appearance dark|light]')
}
const run = promisify(execFile)
const out = resolve(output)
const session = 'mac-v3-walk-' + process.pid
const app = join(out, 'Team Machine QA.app')
const appLog = join(out, 'app.log')
const register = '/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister'
const bundleId = (plist: string) => run('plutil', ['-extract', 'CFBundleIdentifier', 'raw', '-o', '-', plist])
const source = resolve(input)
if ((await bundleId(join(source, 'Contents/Info.plist'))).stdout.trim() !== 'dev.teammachine.one-v3.fixture') {
  throw new Error('expected an app built with build:v3 --fixture')
}
mkdirSync(out, { mode: 0o700 })
const issues: string[] = []
const steps: { name: string; ms: number; rssMiB?: number; start?: number; end?: number }[] = []

type Bounds = { x: number; y: number; width: number; height: number }
type Window = { title: string; window_id: number }
type Box = { x: number; y: number; w: number; h: number }
type Element = { element_token: string; role: string; label?: string; value?: string; frame?: Box; screenshot_frame?: Box }
type State = { elements: Element[]; tree_markdown: string; screenshot_width: number; screenshot_height: number; screenshot_scale: number }
type RigReply = { ok: boolean; error?: string; t1: number; firstPts: number; frames: number; dropped: number; rect: number[]; scale: number; refreshHz: number }
let pid = 0
let main = 0
let settings = 0
let rig: ReturnType<typeof startRig> | undefined
let trace: ReturnType<typeof startTrace> | undefined
let recording: RigReply | undefined
let video: unknown
let initialBounds: Bounds | undefined

async function call<T>(tool: string, args: Record<string, unknown> = {}, timeout = 6000): Promise<T> {
  const { stdout } = await run('cua-driver', ['call', tool, JSON.stringify({ session, ...args })], {
    timeout, maxBuffer: 8 * 1024 * 1024,
  }).catch((error: Error & { stdout?: string; stderr?: string }) => {
    throw new Error(tool + ': ' + (error.stderr?.trim() || error.stdout?.trim() || error.message).slice(0, 500))
  })
  return JSON.parse(stdout)
}

function startRig(binary: string) {
  const child = spawn(binary, [String(pid), out], { stdio: ['pipe', 'pipe', 'inherit'] })
  const exited = once(child, 'exit')
  const lines = createInterface({ input: child.stdout })
  const responses = lines[Symbol.asyncIterator]()
  return {
    async call(op: string, options?: { appOnly?: boolean; excludedWindow?: number }) {
      child.stdin.write(JSON.stringify({ op, ...options }) + '\n')
      let timeout: ReturnType<typeof setTimeout> | undefined
      const deadline = new Promise<never>((_, reject) => {
        timeout = setTimeout(() => {
          child.kill('SIGTERM')
          reject(new Error('film rig timed out during ' + op))
        }, 10_000)
      })
      const response = await Promise.race([responses.next(), deadline]).finally(() => clearTimeout(timeout))
      if (response.done) throw new Error('film rig exited')
      const result: RigReply = JSON.parse(response.value)
      if (!result.ok) throw new Error(result.error ?? 'film rig failed')
      return result
    },
    async close() {
      child.stdin.end()
      await exited
    },
  }
}

function startTrace() {
  const file = openSync(join(out, 'frames.ndjson'), 'w')
  const child = spawn('/usr/bin/log', [
    'stream', '--style', 'ndjson', '--signpost', '--process', String(pid),
    '--predicate', 'subsystem == "dev.peach.mac"',
  ], { stdio: ['ignore', file, 'inherit'] })
  closeSync(file)
  const exited = once(child, 'exit')
  return async () => {
    child.kill('SIGTERM')
    await exited
  }
}

function frameDurations() {
  const path = join(out, 'frames.ndjson')
  const begins = new Map<string, number>()
  const durations: number[] = []
  for (const line of readFileSync(path, 'utf8').split('\n')) {
    if (!line.startsWith('{') || !line.endsWith('}')) continue
    const event = JSON.parse(line)
    if (event.signpostName !== 'Frame' || typeof event.timestamp !== 'string') continue
    const time = Date.parse(event.timestamp) + Number(event.timestamp.slice(23, 26)) / 1000
    if (!Number.isFinite(time)) continue
    const id = event.threadID + ':' + event.signpostID
    if (event.signpostType === 'begin') begins.set(id, time)
    if (event.signpostType === 'end') {
      const start = begins.get(id)
      if (start !== undefined && time >= start) durations.push(time - start)
      begins.delete(id)
    }
  }
  durations.sort((a, b) => a - b)
  return {
    count: durations.length,
    p95Ms: durations.length ? Math.round(durations[Math.ceil(durations.length * 0.95) - 1] * 10) / 10 : undefined,
  }
}

function windows() {
  return call<{ windows: Window[] }>('list_windows', { pid })
}

async function state(window_id = main, file?: string) {
  // a window whose accessibility tree is not resolved yet comes back with no elements
  const snapshot = await call<State>('get_window_state', {
    pid, window_id, include_screenshot: !!file, max_image_dimension: 0,
    max_depth: 30, max_elements: 4200, timeout_ms: 2500, tree_format: 'both',
    ...(file ? { screenshot_out_file: join(out, file) } : {}),
  })
  return { ...snapshot, elements: snapshot.elements ?? [], tree_markdown: snapshot.tree_markdown ?? '' }
}

function action(window_id: number, tool: string, args: Record<string, unknown>) {
  return call(tool, { pid, window_id, ...args })
}

function button(snapshot: State, label: string) {
  return snapshot.elements.find((element) =>
    element.label === label && (element.role === 'AXButton' || element.role === 'AXRadioButton'))
}

async function click(element: Element | undefined, window = main) {
  if (!element) throw new Error('expected accessibility control is missing')
  await action(window, 'click', { element_token: element.element_token })
}

async function until<T>(read: () => Promise<T>, ready: (value: T) => unknown, message: string, ms = 3000) {
  const deadline = performance.now() + ms
  do {
    const value = await read()
    if (ready(value)) return value
    await sleep(80)
  } while (performance.now() < deadline)
  throw new Error(message)
}

async function rss() {
  const { stdout } = await run('ps', ['-o', 'rss=', '-p', String(pid)])
  return Math.round(Number(stdout.trim()) / 1024)
}

async function checkpoint(name: string, window: number) {
  const image = name + '.png'
  const snapshot = await state(window, image)
  const { elements, tree_markdown, ...geometry } = snapshot
  writeFileSync(join(out, name + '.json'), JSON.stringify({ ...geometry, elements, tree_markdown }))
  const { stdout } = await run('ffmpeg', [
    '-v', 'error', '-i', join(out, image), '-vf', 'scale=64:64,format=gray',
    '-frames:v', '1', '-f', 'rawvideo', '-',
  ], { encoding: 'buffer', timeout: 5000 })
  if (Math.max(...stdout) - Math.min(...stdout) < 12) issues.push(name + ': nearly uniform window image')
  for (const { role, label, screenshot_frame: frame } of elements) {
    if (!frame || (role !== 'AXTextArea' && !/^(?:Settings|New Chat|Send(?: message)?|Offline message)$/.test(label ?? ''))) continue
    if (frame.w < 8 || frame.h < 8 || frame.x < -3 || frame.y < -3 ||
        frame.x + frame.w > snapshot.screenshot_width + 3 || frame.y + frame.h > snapshot.screenshot_height + 3) {
      issues.push(name + ': clipped ' + (label || role))
    }
  }
}

async function step(name: string, perform: () => Promise<unknown>, window: () => number = () => main) {
  const start = recording ? (await rig!.call('now')).t1 : undefined
  const before = performance.now()
  try {
    await perform()
  } catch (error) {
    const issue = name + ': ' + String(error)
    issues.push(issue)
    console.error(issue)
  }
  const end = recording ? (await rig!.call('now')).t1 : undefined
  const ms = Math.round(performance.now() - before)
  const sample: typeof steps[number] = { name, ms, start, end }
  steps.push(sample)
  try {
    if (pid) sample.rssMiB = await rss()
    if (window()) await checkpoint(name, window())
  } catch (error) {
    issues.push(name + ' evidence: ' + String(error))
  }
  console.log(name, ms + ' ms')
  if (recording) await sleep(550)
}

// appkit selects a source list row itself, so a chat row is its table cell and is chosen with a click, not AXPress
function rows(snapshot: State) {
  return snapshot.elements.filter((element) =>
    (element.role === 'AXCell' || element.role === 'AXButton') && /\(demo-\d+\)/.test(element.label ?? ''))
}

async function clickRow(row: Element) {
  const frame = row.screenshot_frame
  if (!frame) throw new Error('chat row has no screenshot frame')
  await action(main, 'click', { x: frame.x + frame.w / 2, y: frame.y + frame.h / 2 })
}

function windowElement(snapshot: State) {
  return snapshot.elements.find(({ role }) => role === 'AXWindow')
}

function visibleRows(snapshot: State) {
  const window = windowElement(snapshot)?.frame
  if (!window) throw new Error('Chats window bounds unavailable')
  const code = button(snapshot, 'Code')?.frame
  const top = code ? code.y + code.h : window.y + 100
  return rows(snapshot).filter(({ frame }) => frame && frame.y >= top &&
    frame.y + frame.h < window.y + window.h - 35)
}

function chatShown(snapshot: State, chat: string) {
  const title = windowElement(snapshot)?.label
  return (title === chat || title?.startsWith(chat + ' – ')) &&
    snapshot.elements.some(({ role }) => role === 'AXTextArea')
}

async function sidebarPixels(snapshot: State, file: string) {
  const chats = button(snapshot, 'Chats')?.screenshot_frame
  const code = button(snapshot, 'Code')?.screenshot_frame
  if (!chats || !code) throw new Error('source navigation geometry missing')
  const { stdout } = await run('ffmpeg', [
    '-v', 'error', '-i', join(out, file),
    '-vf', `crop=${chats.w}:${code.y + code.h - chats.y}:${chats.x}:${chats.y},scale=128:80,format=gray`,
    '-frames:v', '1', '-f', 'rawvideo', '-',
  ], { encoding: 'buffer', timeout: 5000 })
  return stdout
}

async function selectChat(index: number) {
  // the screenshot anchors the row's pixel frame for the click
  const row = visibleRows(await state(main, 'select-row-' + index + '.png'))[index]
  const title = row?.label?.split(' (demo-')[0]?.split(', ').at(-1)?.replace(/^Sub-agent /, '')
  const chat = title?.toLowerCase().replaceAll(' ', '-')
  if (!row || !chat) throw new Error('no visible demo chat at row ' + index)
  await clickRow(row)
  await until(state, (snapshot) => chatShown(snapshot, chat), 'chat detail did not show ' + chat)
  return chat
}

const FEED_FILTER = 'AXRadioButton (Needs you)'

async function navigate(label: string) {
  const source = await until(state, (snapshot) => button(snapshot, label), 'source list did not show ' + label)
  await click(button(source, label))
  await until(state, (snapshot) => {
    // wide Feed titles the window with the share it opens
    if (label !== 'Feed' && windowElement(snapshot)?.label !== label) return false
    if (label === 'Dashboard') return snapshot.tree_markdown.includes('AXStaticText = "Machines"')
    if (label === 'Tasks') return snapshot.tree_markdown.includes('Verify tile cache replay')
    if (label === 'Code') return snapshot.tree_markdown.includes('AXRadioButton (Commits)')
    return snapshot.tree_markdown.includes(FEED_FILTER)
  }, 'detail did not show ' + label)
}

async function key(key: string, window = main, ...modifiers: string[]) {
  await state(window)
  await action(window, 'hotkey', { keys: ['cmd', ...modifiers, key] })
}

async function resize(width: number) {
  const { x, y, height } = initialBounds!
  const result = await action(main, 'set_window_frame', { x, y, width, height })
  return result
}

const originalBinary = join(source, 'Contents/MacOS/One')
try {
  await run('cp', ['-cR', source, app])

  await step('cold-launch', async () => {
    const launcher = join(resolve(import.meta.dirname, '../..'), 'scripts/dev/launch-test-app.ts')
    const { stdout } = await run('bun', [
      launcher, '--stdout', appLog, '--stderr', appLog,
      ...(values.appearance ? ['--env', 'ONE_TEST_APPEARANCE=' + values.appearance] : []), app,
      '--peach-app-home', join(out, 'app-home'), '-ApplePersistenceIgnoreState', 'YES',
    ], { timeout: 20000, maxBuffer: 8 * 1024 * 1024 })
    const launched: { pid?: unknown } = JSON.parse(stdout)
    if (typeof launched.pid !== 'number' || !Number.isSafeInteger(launched.pid) || launched.pid <= 0) {
      throw new Error('fixture launcher did not report a process ID')
    }
    pid = launched.pid
    const ready = await until(() => {
      process.kill(pid, 0)
      return windows()
    // the kernel pages in the freshly cloned 170 MB binary before dyld runs; the step's ms still records it
    }, (value) => value.windows.length, 'fixture window did not appear', 15000)
    main = ready.windows[0].window_id
    const populated = await until(state, (snapshot) => {
      const frame = windowElement(snapshot)?.frame
      return frame && frame.w > 0 && frame.h > 0 && rows(snapshot).length >= 4
    }, 'populated Chats did not appear')
    const { x, y, w, h } = windowElement(populated)!.frame!
    initialBounds = { x, y, width: w, height: h }
  })
  if (!pid || !main || !initialBounds || issues.length) throw new Error('cannot drive fixture')
  trace = startTrace()
  if (!values['screenshots-only']) {
    const binary = join(out, 'film-rig')
    await run('swiftc', ['-O', '-o', binary, join(resolve(contrast), 'scripts/ops/team-machine-film/rig.swift')])
    rig = startRig(binary)
    recording = await rig.call('record', { appOnly: true })
    await sleep(700)
  }

  await step('chats-scroll', async () => {
    const beforeImage = 'sidebar-before-scroll.png'
    const before = await state(main, beforeImage)
    const [row] = visibleRows(before)
    if (!row) throw new Error('no visible Chats scroll target')
    await action(main, 'scroll', { element_token: row.element_token, direction: 'down', amount: 12 })
    await until(state, (snapshot) => visibleRows(snapshot)[0]?.label !== row.label, 'wheel did not move the Chats rows')
    const afterImage = 'sidebar-after-scroll.png'
    const after = await state(main, afterImage)
    const [oldPixels, newPixels] = await Promise.all([sidebarPixels(before, beforeImage), sidebarPixels(after, afterImage)])
    const changed = oldPixels.reduce((count, value, index) => count + Number(Math.abs(value - newPixels[index]) > 16), 0)
    if (changed > oldPixels.length * 0.02) issues.push('Chats scroll changed pixels in the fixed source navigation')
  })

  let first: string | undefined
  let second: string | undefined
  await step('open-chat', async () => { first = await selectChat(1) })
  await step('switch-chat', async () => { second = await selectChat(2) })
  const draft = 'Review the next benchmark sample.'
  await step('composer-type', async () => {
    const editor = (await state()).elements.find((element) => element.role === 'AXTextArea')
    if (!editor) throw new Error('composer missing')
    await action(main, 'type_text', { element_token: editor.element_token, text: draft })
    await until(state, (snapshot) => snapshot.elements.some((element) => element.role === 'AXTextArea' && element.value?.includes(draft)), 'draft missing from composer')
  })

  await step('settings-shortcut', async () => {
    await key(',')
    const locate = (value: { windows: Window[] }) => value.windows.find(({ title }) => title === 'Team Machine Settings')
    settings = locate(await until(windows, locate, 'Cmd+, did not open Settings'))!.window_id
    await until(() => state(settings), (snapshot) => button(snapshot, 'Connection'), 'Settings did not render')
  }, () => settings)
  if (settings) await step('close-settings', async () => {
    await rig?.call('excludeWindow', { excludedWindow: settings })
    const closeButton = (snapshot: State) => {
      const window = windowElement(snapshot)?.frame
      return window && snapshot.elements.find(({ role, label, frame }) =>
        role === 'AXButton' && !label && frame && frame.x >= window.x && frame.x < window.x + 18 &&
        frame.y >= window.y && frame.y < window.y + 18)
    }
    const snapshot = await until(() => state(settings), closeButton, 'Settings close button was not exposed')
    await click(closeButton(snapshot), settings).catch(async (error) => {
      if ((await windows()).windows.some(({ window_id }) => window_id === settings)) throw error
    })
    await until(windows, (value) => !value.windows.some(({ window_id }) => window_id === settings), 'close button did not close Settings')
  })

  await step('dashboard', () => navigate('Dashboard'))
  await step('tasks', async () => {
    await navigate('Tasks')
    const snapshot = await state()
    const task = button(snapshot, 'Verify tile cache replay')
    await click(task)
    await until(state, (detail) =>
      detail.tree_markdown.includes('Compare warm resume, cold launch and reconnect'),
    'task detail did not open')
    await until(state, (detail) => button(detail, 'Worker reconnect backoff'), 'task sidebar disappeared')
  })
  await step('code', () => navigate('Code'))
  await step('feed', () => navigate('Feed'))
  await step('sidebar-toggle', async () => {
    // appkit's own toggle sidebar toolbar item, pressed the way voiceover presses it
    await click(button(await state(), 'Sidebar'))
    await until(state, (snapshot) =>
      button(snapshot, 'Dashboard') && !snapshot.tree_markdown.includes(FEED_FILTER), 'sidebar did not close')
    await click(button(await state(), 'Sidebar'))
    await until(state, (snapshot) => snapshot.tree_markdown.includes(FEED_FILTER), 'sidebar did not reopen')
  })
  await step('return-to-chats', async () => {
    const source = await until(state, (snapshot) => button(snapshot, 'Chats'), 'source list did not show Chats')
    await click(button(source, 'Chats'))
    const chat = second
    if (!chat) throw new Error('second fixture chat did not open')
    await until(state, (snapshot) => chatShown(snapshot, chat), 'last opened chat did not return')
    if (!(await state()).elements.some((element) => element.role === 'AXTextArea' && element.value === draft)) {
      throw new Error('draft did not survive leaving Chats')
    }
  })
  await step('resize-narrow', async () => {
    for (const width of [800, 760, 680, 560, 420]) await resize(width)
    await until(state, (snapshot) => windowElement(snapshot)?.frame?.w === 420, 'native window did not reach 420 points')
    const chat = second
    if (!chat) throw new Error('second fixture chat did not open')
    await until(state, (snapshot) => chatShown(snapshot, chat), 'narrow Chats lost the title or composer')
  })
  await step('resize-wide', async () => {
    for (const width of [560, 680, 760, initialBounds!.width]) await resize(width)
    await until(state, (snapshot) => button(snapshot, 'Dashboard'), 'wide Chats lost source list navigation')
    if (second && !chatShown(await state(), second)) throw new Error('wide Chats lost the selected chat')
  })
  await step('previous-chat-shortcut', async () => {
    const chat = first
    if (!chat) throw new Error('first fixture chat did not open')
    await key('[')
    await until(state, (snapshot) => chatShown(snapshot, chat), 'Cmd+[ did not return to the previous chat')
  })
  await step('next-chat-shortcut', async () => {
    const chat = second
    if (!chat) throw new Error('second fixture chat did not open')
    await key(']')
    await until(state, (snapshot) => chatShown(snapshot, chat), 'Cmd+] did not restore the next chat')
  })

  await step('terminal', async () => {
    await click(button(await state(), 'Show terminal'))
    await until(state, (snapshot) =>
      snapshot.tree_markdown.includes('AXTextArea (Terminal)') &&
        !/connecting terminal|terminal unavailable/i.test(snapshot.tree_markdown),
      'fixture terminal did not finish loading')
  })
  await step('return-to-chat', async () => {
    await click(button(await state(), 'Show chat'))
    await until(state, (snapshot) =>
      snapshot.elements.some(({ role }) => role === 'AXTextArea'),
      'chat composer did not return')
  })

  const stopped = await rig?.call('stop')
  try {
    const warm = await rss()
    const passes: number[] = []
    for (let i = 0; i < 3; i++) {
      for (const tab of ['Dashboard', 'Tasks', 'Feed']) await navigate(tab)
      const source = await until(state, (snapshot) => button(snapshot, 'Chats'), 'source list did not show Chats')
      await click(button(source, 'Chats'))
      await sleep(500)
      passes.push(await rss())
    }
    const growth = passes.at(-1)! - warm
    if (growth > 64 && passes.every((value, index) => value > (passes[index - 1] ?? warm))) {
      issues.push('resident memory kept growing across identical passes: +' + growth + ' MiB')
    }
    writeFileSync(join(out, 'memory.json'), JSON.stringify({ warm, passes, growth }))
  } catch (error) {
    issues.push('memory navigation: ' + String(error))
  }
  if (recording && stopped) {
    const { scale, rect, firstPts, refreshHz } = recording
    const { x, y, width, height } = initialBounds
    const crop = [width, height, x - rect[0], y - rect[1]].map((points) => Math.floor(points * scale / 2) * 2)
    const movie = join(out, 'walkthrough.mp4')
    const { stderr: encodeLog } = await run('ffmpeg', [
      '-hide_banner', '-nostats', '-i', join(out, 'take.mov'), '-an',
      '-vf', 'crop=' + crop.join(':') + ',blackdetect=d=0.03:pix_th=0.08',
      '-fps_mode', 'vfr', '-c:v', 'libx264', '-preset', 'fast', '-crf', '18', '-pix_fmt', 'yuv420p',
      '-movflags', '+faststart', movie,
    ])
    const black = encodeLog.split('\n').filter((line) => line.includes('black_start:'))
    if (black.length) issues.push('video contains ' + black.length + ' black intervals')
    const probe = await run('ffprobe', [
      '-v', 'error', '-select_streams', 'v:0', '-show_entries', 'frame=best_effort_timestamp_time',
      '-of', 'csv=p=0', movie,
    ])
    const times = probe.stdout.trim().split('\n').map((line) => Number.parseFloat(line)).filter(Number.isFinite)
    const gaps = steps.flatMap(({ name, start, end }) => {
      if (start === undefined || end === undefined) return []
      const updates = times.filter((time) => time + firstPts >= start && time + firstPts <= end)
      const gapsMs = updates.slice(1).map((time, i) => Math.round((time - updates[i]) * 1000)).sort((a, b) => a - b)
      return [{ name, presentedUpdates: updates.length, p95GapMs: gapsMs[Math.ceil(gapsMs.length * 0.95) - 1] }]
    })
    video = { width: crop[0], height: crop[1], refreshHz, frames: stopped.frames, writerDrops: stopped.dropped, black, gaps }
    if (stopped.dropped) issues.push('capture writer dropped ' + stopped.dropped + ' frames')
  }

} catch (error) {
  issues.push(String(error))
} finally {
  if (rig) await rig.close()
  if (trace) await trace()
  if (pid) {
    try { process.kill(pid, 'SIGTERM') } catch (error) { if ((error as NodeJS.ErrnoException).code !== 'ESRCH') throw error }
  }
  const cleanup = await Promise.allSettled([run(register, ['-u', app]), call('end_session')])
  for (const result of cleanup) {
    if (result.status === 'rejected') issues.push('cleanup: ' + String(result.reason))
  }
  const log = await Bun.file(appLog).exists() ? readFileSync(appLog, 'utf8') : ''
  const errors = log.split('\n').filter((line) => /\b(?:error:|exception|unhandled rejection|mac frame refused|mac javascript:|failed to mount|render crashed:|bun entry refused)/i.test(line))
  if (errors.length) issues.push('app log contains ' + errors.length + ' possible runtime errors')
  const nativeFrames = trace ? frameDurations() : undefined
  if (video && !nativeFrames?.count) issues.push('native frame trace contained no complete Frame intervals')
  writeFileSync(join(out, 'receipt.json'), JSON.stringify({
    binarySha256: createHash('sha256').update(readFileSync(originalBinary)).digest('hex'),
    pid, steps, issues, errors, video, nativeFrames,
  }, null, 2))
}
if (issues.length) process.exitCode = 1
