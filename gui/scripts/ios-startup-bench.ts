import { Database } from 'bun:sqlite'
import { execFileSync } from 'node:child_process'
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs'
import { join, resolve } from 'node:path'
import { parseArgs } from 'node:util'
import { LocalDataStore, createSQLiteLocalPersistence } from 'limesync/data'
import type { Row } from 'limesync/zero'
import { PNG } from 'pngjs'
import { teamMachineLocalSchema } from '../features/tm/localSchema'

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i

function expectNonEmptyString(value: unknown, label: string): string {
  if (typeof value !== 'string' || value.length === 0) throw new Error(`invalid ${label}`)
  return value
}

function expectPixel(value: unknown, label: string, positive = false): number {
  if (typeof value !== 'number' || !Number.isInteger(value) || value < (positive ? 1 : 0)) {
    throw new Error(`invalid ${label}`)
  }
  return value
}

function expectRegion(value: unknown, label: string): [number, number, number, number] {
  if (!Array.isArray(value) || value.length !== 4) throw new Error(`invalid ${label}`)
  return [
    expectPixel(value[0], `${label}[0]`),
    expectPixel(value[1], `${label}[1]`),
    expectPixel(value[2], `${label}[2]`, true),
    expectPixel(value[3], `${label}[3]`, true),
  ]
}

function expectStage(value: unknown, label: string): { image: string; region: [number, number, number, number] } {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw new Error(`invalid ${label}`)
  const record = value as Record<string, unknown>
  if (typeof record.image !== 'string') throw new Error(`invalid ${label}.image`)
  return { image: record.image, region: expectRegion(record.region, `${label}.region`) }
}

const rawOptions = parseArgs({
  options: {
    udid: { type: 'string' },
    bundle: { type: 'string' },
    seed: { type: 'string' },
    reference: { type: 'string' },
    out: { type: 'string' },
    axe: { type: 'string' },
    profiler: { type: 'boolean' },
  },
}).values
const udid = expectNonEmptyString(rawOptions.udid, 'udid')
if (!UUID_RE.test(udid)) throw new Error(`invalid udid: ${udid}`)
const options = {
  udid,
  bundle: expectNonEmptyString(rawOptions.bundle, 'bundle'),
  seed: expectNonEmptyString(rawOptions.seed, 'seed'),
  reference: expectNonEmptyString(rawOptions.reference, 'reference'),
  out: expectNonEmptyString(rawOptions.out, 'out'),
  axe: expectNonEmptyString(rawOptions.axe, 'axe'),
  profiler: rawOptions.profiler,
}

const rawReference = JSON.parse(readFileSync(join(options.reference, 'reference.json'), 'utf8')) as Record<string, unknown>
if (!rawReference || typeof rawReference !== 'object' || Array.isArray(rawReference) || !Array.isArray(rawReference.tap) || rawReference.tap.length !== 2) {
  throw new Error('invalid reference.json')
}
const reference = {
  splash: expectStage(rawReference.splash, 'splash'),
  chats: expectStage(rawReference.chats, 'chats'),
  detail: expectStage(rawReference.detail, 'detail'),
  tap: [expectPixel(rawReference.tap[0], 'tap[0]'), expectPixel(rawReference.tap[1], 'tap[1]')] as [number, number],
}

function simctl(...args: string[]) {
  return execFileSync('xcrun', ['simctl', ...args], {
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
    timeout: 12_000,
  }).trim()
}

const out = resolve(options.out)
mkdirSync(out)
const terminated = Bun.spawnSync(['xcrun', 'simctl', 'terminate', options.udid, options.bundle])
if (terminated.exitCode && !terminated.stderr.toString().includes('found nothing to terminate')) {
  throw new Error(terminated.stderr.toString())
}

const container = simctl('get_app_container', options.udid, options.bundle, 'data')
const documents = join(container, 'Documents')
const sqlite = join(documents, 'SQLite')
mkdirSync(sqlite, { recursive: true })
if (realpathSync(sqlite) === realpathSync(options.seed)) {
  throw new Error('the seed must live outside the measured SQLite directory')
}
const rawFiles: unknown = JSON.parse(readFileSync(join(options.seed, 'files.json'), 'utf8'))
if (!Array.isArray(rawFiles) || rawFiles.length < 2 || !rawFiles.every((f): f is string => typeof f === 'string')) {
  throw new Error('invalid files.json')
}
const files: string[] = rawFiles
const main = files.find((file) => /^rep_zero_team_machine_[a-zA-Z0-9_]+$/.test(file))
if (!main || !files.includes('replicache_dbs_v0') || new Set(files).size !== files.length) {
  throw new Error('expected one Team Machine Zero database and its registry')
}
for (const name of files) {
  if (![main, 'replicache_dbs_v0'].some((file) => name === file || name === file + '-wal')) {
    throw new Error(`unexpected SQLite seed filename: ${name}`)
  }
}
const db = new Database(join(options.seed, main), { readonly: true })
const rawInfo = db
  .query(
    'select page_count, freelist_count, page_size from pragma_page_count, pragma_freelist_count, pragma_page_size',
  )
  .get() as Record<string, unknown> | null
if (!rawInfo || typeof rawInfo !== 'object') throw new Error('missing sqlite pragma info')
const info = {
  page_count: expectPixel(rawInfo.page_count, 'page_count'),
  freelist_count: expectPixel(rawInfo.freelist_count, 'freelist_count'),
  page_size: expectPixel(rawInfo.page_size, 'page_size', true),
}
db.close()
const liveBytes = (info.page_count - info.freelist_count) * info.page_size
if (liveBytes < 5 * 1024 ** 2 || liveBytes > 20 * 1024 ** 2) {
  throw new Error(`expected 5–20 MiB of live SQLite pages, got ${liveBytes} bytes`)
}
for (const file of [main, 'replicache_dbs_v0', 'team-machine-local.db']) {
  for (const suffix of ['', '-wal', '-shm', '-journal']) {
    rmSync(join(sqlite, file + suffix), { force: true })
  }
}
for (const file of files) copyFileSync(join(options.seed, file), join(sqlite, file))
const uiState = join(options.seed, 'ui-state.json')
if (existsSync(uiState)) {
  const parsed = JSON.parse(readFileSync(uiState, 'utf8')) as Record<string, unknown>
  const localDb = new Database(join(sqlite, 'team-machine-local.db'))
  try {
    const persistence = createSQLiteLocalPersistence({
      exec: (sql) => {
        localDb.exec(sql)
      },
      all: (sql, params = []) => localDb.query(sql).all(...(params as never[])) as Row[],
      run: (sql, params = []) => localDb.query(sql).run(...(params as never[])),
    })
    const localStore = new LocalDataStore(teamMachineLocalSchema, persistence)
    const now = Date.now()
    await localStore.transaction(async (tx) => {
      for (const [key, value] of Object.entries(parsed)) {
        await tx.mutate.ui_state.upsert({ key, value: value as never, updated_at: now })
      }
    })
    await localStore.close()
  } finally {
    localDb.close()
  }
}
const routerStorage = join(options.seed, 'router-storage.log')
if (existsSync(routerStorage)) {
  const directory = join(container, 'Library', 'Application Support', 'One')
  mkdirSync(directory, { recursive: true })
  copyFileSync(routerStorage, join(directory, 'storage.log'))
}

function readImage(file: string) {
  return PNG.sync.read(readFileSync(file))
}

const templates = Object.fromEntries(
  (['splash', 'chats', 'detail'] as const).map((name) => {
    const target = reference[name]
    const image = readImage(join(options.reference, target.image))
    const [x, y, width, height] = target.region
    if (x + width > image.width || y + height > image.height) {
      throw new Error(`${name} region is outside the reference image`)
    }
    return [name, { image, region: target.region }]
  }),
)

function matches(image: PNG, name: 'splash' | 'chats' | 'detail') {
  const template = templates[name]
  const [x, y, width, height] = template.region
  if (image.width !== template.image.width || image.height !== template.image.height) {
    throw new Error('simulator and reference dimensions differ')
  }
  let error = 0
  let samples = 0
  for (let row = y; row < y + height; row += 2) {
    for (let col = x; col < x + width; col += 2) {
      const offset = (row * image.width + col) * 4
      for (let channel = 0; channel < 3; channel++) {
        error += Math.abs(image.data[offset + channel] - template.image.data[offset + channel])
      }
      samples += 3
    }
  }
  return error / samples < 3
}

const screenshot = join(out, 'current.png')
const captureDirectory = mkdtempSync('/tmp/ios-startup-bench-')
process.on('exit', () => rmSync(captureDirectory, { recursive: true, force: true }))
const capturePath = join(captureDirectory, 'frame.png')
const capture = () => {
  const start = performance.now() - launchedAt
  simctl('io', options.udid, 'screenshot', '--display', 'internal', '--type=png', capturePath)
  const end = performance.now() - launchedAt
  const bytes = readFileSync(capturePath)
  return { image: PNG.sync.read(bytes), bytes, start, end }
}
const startedWallMs = Date.now()
const launchedAt = performance.now()
const trace = options.profiler
  ? Bun.spawn(
      [
        'xcrun',
        'xctrace',
        'record',
        '--template',
        'Time Profiler',
        '--device',
        options.udid,
        '--no-prompt',
        '--time-limit',
        '18s',
        '--output',
        join(out, 'startup.trace'),
        '--env',
        'ONE_PROFILE=1',
        '--env',
        'ONE_PROFILE_DURATION=12',
        '--launch',
        '--',
        options.bundle,
        '-OneProfile',
        '1',
        '-OneProfileDuration',
        '12',
      ],
      { stdout: Bun.file(join(out, 'xctrace.log')), stderr: 'inherit' },
    )
  : undefined
const launch = trace ? undefined : simctl('launch', options.udid, options.bundle)
const launchCommandMs = launch ? performance.now() - launchedAt : undefined

type Interval = { afterMs: number; byMs: number }
let lastSplash: number | undefined
let splashDeparture: Interval | undefined
let lastWithoutChats = 0
let chats: Interval | undefined
const deadline = launchedAt + (trace ? 24_000 : 17_000)
let lastCapture: Buffer | undefined
while (performance.now() < deadline && !chats) {
  const sample = capture()
  lastCapture = sample.bytes
  if (matches(sample.image, 'splash')) {
    lastSplash = sample.start
  } else if (lastSplash !== undefined && !splashDeparture) {
    splashDeparture = { afterMs: lastSplash, byMs: sample.end }
  }
  if (matches(sample.image, 'chats')) {
    chats = { afterMs: lastWithoutChats, byMs: sample.end }
    writeFileSync(join(out, 'chats.png'), sample.bytes)
  } else {
    lastWithoutChats = sample.start
  }
}
if (!chats) {
  if (lastCapture) writeFileSync(screenshot, lastCapture)
  throw new Error(`Chats never matched the populated reference; see ${screenshot}`)
}

const tapRequestedMs = performance.now() - launchedAt
execFileSync(
  options.axe,
  ['tap', '--udid', options.udid, '-x', String(reference.tap[0]), '-y', String(reference.tap[1])],
  { timeout: 12_000 },
)
const tapReturnedMs = performance.now() - launchedAt
let lastWithoutDetail = tapRequestedMs
let detail: Interval | undefined
while (performance.now() < deadline && !detail) {
  const sample = capture()
  lastCapture = sample.bytes
  if (matches(sample.image, 'detail')) {
    detail = { afterMs: lastWithoutDetail, byMs: sample.end }
    writeFileSync(join(out, 'detail.png'), sample.bytes)
  } else {
    lastWithoutDetail = sample.start
  }
}
if (!detail) {
  if (lastCapture) writeFileSync(screenshot, lastCapture)
  throw new Error(`the first tap never opened the reference chat; see ${screenshot}`)
}
if (trace) {
  const saveBoundMs = 18_000 + 90_000
  const remaining = saveBoundMs - (performance.now() - launchedAt)
  let status: number | 'timeout' = await Promise.race([
    trace.exited,
    Bun.sleep(Math.max(1_000, remaining)).then(() => 'timeout' as const),
  ])
  if (status === 'timeout') {
    trace.kill('SIGINT')
    status = await Promise.race([
      trace.exited,
      Bun.sleep(20_000).then(() => 'timeout' as const),
    ])
    if (status === 'timeout') {
      trace.kill('SIGKILL')
      await trace.exited
      throw new Error('Time Profiler save exceeded the wall bound')
    }
  }
  if (status) throw new Error('Time Profiler capture failed')
  const profileDir = join(container, 'Library', 'Application Support', 'OneProfiler')
  const summary = readdirSync(profileDir).find(
    (name) => Number(/^one-profile-(\d+)\.summary\.json$/.exec(name)?.[1]) >= startedWallMs,
  )
  if (!summary) throw new Error('One.Profiler did not write a summary for this launch')
  const prefix = summary.replace(/\.summary\.json$/, '')
  for (const suffix of ['.summary.json', '.trace.json', '.cpuprofile']) {
    copyFileSync(join(profileDir, prefix + suffix), join(out, 'one' + suffix))
  }
}

type BenchEvent = {
  name: string
  tsMs: number
  details?: {
    sessionRows?: number
    rowsMs?: number | null
    mountedMs?: number | null
  }
}

function parseBenchEvent(value: unknown): BenchEvent | undefined {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return undefined
  const record = value as Record<string, unknown>
  if (typeof record.name !== 'string' || typeof record.tsMs !== 'number') return undefined
  let details: BenchEvent['details']
  if (record.details !== undefined) {
    if (!record.details || typeof record.details !== 'object' || Array.isArray(record.details)) return undefined
    const d = record.details as Record<string, unknown>
    const sessionRows = d.sessionRows
    const rowsMs = d.rowsMs
    const mountedMs = d.mountedMs
    if (
      (sessionRows !== undefined && typeof sessionRows !== 'number') ||
      (rowsMs !== undefined && rowsMs !== null && typeof rowsMs !== 'number') ||
      (mountedMs !== undefined && mountedMs !== null && typeof mountedMs !== 'number')
    ) {
      return undefined
    }
    details = {
      sessionRows,
      rowsMs,
      mountedMs,
    }
  }
  return { name: record.name, tsMs: record.tsMs, details }
}
const log = join(documents, 'team-machine-diagnostics.jsonl')
function readEvents() {
  if (!existsSync(log)) return []
  const contents = readFileSync(log, 'utf8')
  return contents
    .split('\n')
    .slice(0, -1)
    .flatMap((line) => {
      const parsed = parseBenchEvent(JSON.parse(line))
      return parsed && parsed.tsMs >= startedWallMs ? [parsed] : []
    })
}
const flushDeadline = performance.now() + 1_800
let events = readEvents()
while (
  !events.some((entry) => entry.name === 'perf.chat_open') &&
  performance.now() < flushDeadline
) {
  await Bun.sleep(150)
  events = readEvents()
}
const jsLaunch = events.find((entry) => entry.name === 'ota.launch')
const config = events.find((entry) => entry.name === 'config.hydrated')
const populatedQuery = events.find(
  (entry) => entry.name === 'zero.query' && (entry.details?.sessionRows ?? 0) > 0,
)
const chatOpen = events.find((entry) => entry.name === 'perf.chat_open')
const sinceLaunch = (entry: BenchEvent | undefined) =>
  entry ? entry.tsMs - startedWallMs : undefined
const result = {
  bundle: options.bundle,
  liveBytes,
  seedBytes: files.reduce((total, file) => total + statSync(join(options.seed, file)).size, 0),
  startedWallMs,
  launch,
  launchCommandMs,
  splashDeparture,
  chats,
  tapRequestedMs,
  tapReturnedMs,
  detail,
  diagnostics: {
    jsLaunchMs: sinceLaunch(jsLaunch),
    configReadyMs: sinceLaunch(config),
    populatedQueryMs: sinceLaunch(populatedQuery),
    sessionRows: populatedQuery?.details?.sessionRows,
    tapHandlerToRowsMs: chatOpen?.details?.rowsMs,
    tapHandlerToMountMs: chatOpen?.details?.mountedMs,
  },
}
await Bun.write(join(out, 'result.json'), JSON.stringify(result, null, 2) + '\n')
console.log(JSON.stringify(result))
