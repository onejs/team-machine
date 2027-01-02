import { execFile, execFileSync, spawnSync } from 'node:child_process'
import { chmodSync, closeSync, copyFileSync, createReadStream, existsSync, fstatSync, mkdirSync, mkdtempSync, openSync, readdirSync, readFileSync, renameSync, rmSync, statSync, utimesSync, writeFileSync } from 'node:fs'
import { homedir, hostname } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { parseArgs, promisify } from 'node:util'
import { checkoutPhoneSource, iosBundleId, placePhoneJob, plistValue, pruneBuildSymbols, readPhoneBuild } from './ios-v3-build.ts'
import { AppAdvanced, deviceCooldownMs, fetchPhoneCommits, isGitAncestor, macDeviceServiceExitCode, phoneDecision, phoneDeviceUnavailable, phoneUnreachableExitCode, remoteHeads, syncPhoneFramework, unavailableExitCode } from './ios-v3-phone-paths.ts'
import { readJournal } from './one-diagnostics-journal.ts'

const args = process.argv.slice(2)
const { values } = parseArgs({
  args,
  options: {
    'install-agent': { type: 'boolean' },
    'collect-profiler': { type: 'boolean' },
    'state-dir': { type: 'string' },
    'framework-repo': { type: 'string' },
    'framework-branch': { type: 'string' },
    'app-repo': { type: 'string' },
    device: { type: 'string' },
    profile: { type: 'string' },
    'crash-target': { type: 'string' },
  },
})
const deviceScope = 'iphone-physical'
if (values['collect-profiler']) {
  const { device } = values
  if (!values['state-dir'] || !device) throw new Error('specify --state-dir and --device')
  const grant = JSON.parse(execFileSync('tm', ['machine', 'grant', 'show', '--json'], { encoding: 'utf8' }))
  if (!grant.scopes?.includes(deviceScope)) throw new Error(`device read requires the ${deviceScope} window scope`)
  process.exit(collectProfiler(resolve(values['state-dir']), device))
}

const explicitCrashTarget = values['crash-target']
if (!values['state-dir'] || !values['framework-repo'] || !values['framework-branch'] ||
  !values['app-repo'] || !values.device || !values.profile) {
  throw new Error('specify --state-dir, --framework-repo, --framework-branch, --app-repo, --device and --profile')
}
const { device, profile } = values
const dir = resolve(values['state-dir'])
const buildLogPath = (build: string) => join(dir, `build-${build}.log`)
const service = join(homedir(), 'Library', 'Application Support', 'Team Machine', 'iphone-v3-updater')
const updatesLog = join(service, 'updates.log')
const framework = { repo: resolve(values['framework-repo']), branch: values['framework-branch'], tree: join(dir, 'framework') }
const app = { repo: resolve(values['app-repo']), branch: 'main', tree: join(dir, 'app') }
const label = 'dev.tamagui.agentbus.v3.updater'
const retryDelayMs = 3 * 60_000
const deliveryStallMs = 35 * 60_000
const skiaHoldMaxMs = 60 * 60_000
const slotBuildMs = 8 * 60_000
const out = join(dir, 'build')
const prepared = join(dir, 'prepared')
const stateFile = join(dir, 'state.json')
const launchProfileRequest = join(dir, 'profile-next-launch')
const gitEnv = { ...process.env, GIT_TERMINAL_PROMPT: '0' }
const exec = promisify(execFile)
const run = (command: string, args: string[], cwd?: string) =>
  execFileSync(command, args, { cwd, encoding: 'utf8', env: gitEnv }).trim()
async function readBranch(source: typeof app) {
  const [sha] = await remoteHeads(source.repo, source.branch)
  return sha
}
// an unmounted external volume leaves /Volumes/<name> missing or a plain folder on the boot disk;
// creating the state there fails (or fills the boot disk), so wait quietly, noting each episode once.
const volume = /^\/Volumes\/[^/]+/.exec(dir)?.[0]
if (volume) {
  const unmounted = join(service, 'volume-unmounted')
  const mounted = (() => {
    try {
      return statSync(volume).dev !== statSync('/Volumes').dev
    } catch {
      return false
    }
  })()
  if (!mounted) {
    if (!existsSync(unmounted)) {
      mkdirSync(service, { recursive: true, mode: 0o700 })
      writeFileSync(unmounted, `${new Date().toISOString()}\n`)
      console.error(`${volume} is not mounted; the updater waits for it`)
    }
    process.exit(0)
  }
  if (existsSync(unmounted)) {
    rmSync(unmounted)
    console.error(`${volume} is mounted again; resuming`)
  }
}
mkdirSync(dir, { recursive: true, mode: 0o700 })
if (values['install-agent']) {
  mkdirSync(service, { recursive: true, mode: 0o700 })
  const script = join(service, 'ios-v3-watch.ts')
  copyFileSync(join(import.meta.dir, 'ios-v3-updater.ts'), `${script}.new`)
  renameSync(`${script}.new`, script)
  const agents = join(homedir(), 'Library/LaunchAgents')
  const domain = `gui/${process.getuid?.()}`
  mkdirSync(agents, { recursive: true })
  const agentPath = [
    ...(process.env.PATH ?? '').split(':'),
    join(homedir(), '.local/share/mise/shims'),
    join(homedir(), '.local/bin'),
    '/opt/homebrew/bin',
    '/usr/local/bin',
    '/usr/bin',
    '/bin',
    '/usr/sbin',
    '/sbin',
  ].filter((entry, index, list) => entry && list.indexOf(entry) === index).join(':')
  const agent = {
    ProgramArguments: [
      join(homedir(), '.bun/bin/bun'), '--no-env-file', script,
      '--state-dir', dir, '--framework-repo', framework.repo, '--framework-branch', framework.branch,
      '--app-repo', app.repo, '--device', device, '--profile', resolve(profile),
      ...(explicitCrashTarget ? ['--crash-target', explicitCrashTarget] : []),
    ],
    WorkingDirectory: service,
    EnvironmentVariables: { PATH: agentPath },
    RunAtLoad: true,
    StartInterval: 10,
    StandardOutPath: updatesLog,
    StandardErrorPath: updatesLog,
  }
  // the phone takes native builds only, so there is no OTA worker
  const plist = join(agents, `${label}.plist`)
  if (spawnSync('launchctl', ['print', `${domain}/${label}`]).status === 0)
    run('launchctl', ['bootout', `${domain}/${label}`])
  execFileSync('plutil', ['-convert', 'xml1', '-o', plist, '--', '-'], { input: JSON.stringify({ ...agent, Label: label }) })
  run('launchctl', ['bootstrap', domain, plist])
  console.log(`Started ${label} with state in ${dir}`)
  process.exit(0)
}

type InstalledOTA = {
  sources: string
  nativeSources: string
  nativeSurface: string
  nativeKey?: string
  runtimeVersion: string
  publicKey: string
  url: string
}

type PushClock = { sha: string; observedAt: number; pushedAt?: number }
type DeliveryProblem = 'refs' | 'framework' | 'build' | 'delivery' | 'stall' | 'device-service' | 'contrast'
type State = {
  observed?: string
  observedAt?: number
  build: number
  prepared?: { pair: string; build: number }
  failedBuildPair?: string
  installAfter?: number
  deployed?: string
  installedOTA?: InstalledOTA
  skipped?: string
  installedAt?: number
  checkedSources?: string
  retryAfter?: number
  lastDiagnosticsAt?: number
  seenCrashes?: string[]
  pinRetry?: { advertised: string; observedAt: number; after: number }
  skiaCheck?: { sha: string; published: boolean; nextCheckAt?: number; heldSince?: number }
  frameworkPin?: { app: string; source: string }
  pushClock?: PushClock
  deliveryAlerts?: Partial<Record<DeliveryProblem, string>>
  unreachable?: { since: number; native?: true; reported?: true }
  deviceService?: { hungSince: number; restartedAt?: number }
  lastGood?: { build: string; sources: string; installedOTA?: InstalledOTA }
  installCrashes?: number[]
  reportedRenderErrorAt?: number
  reportedRelaunchAt?: number
  lastMergedMainSHA?: string
}
function readNativeState(): State {
  return existsSync(stateFile) ? JSON.parse(readFileSync(stateFile, 'utf8')) : { build: 1 }
}
function writeState(path: string, value: State) {
  writeFileSync(path + '.new', JSON.stringify(value) + '\n', { mode: 0o600 })
  renameSync(path + '.new', path)
}
const state = readNativeState()
const save = () => writeState(stateFile, state)
function collectProfiler(stateDir: string, udid: string): number {
  mkdirSync(stateDir, { recursive: true, mode: 0o700 })
  const temp = mkdtempSync(join(stateDir, '.profiler-'))
  try {
    const copyFromDevice = (source: string, destination: string) => spawnSync('xcrun', [
      'devicectl', 'device', 'copy', 'from', '--device', udid, '--timeout', '10',
      '--domain-type', 'appDataContainer', '--domain-identifier', iosBundleId,
      '--source', source, '--destination', destination,
    ], { stdio: 'inherit', timeout: 12_000 })
    const journal = join(temp, 'journal.jsonl')
    if (copyFromDevice('Documents/team-machine-diagnostics.jsonl', journal).status !== 0) {
      const unavailable = phoneDeviceUnavailable(udid)
      return unavailable ? unavailableExitCode(unavailable) : 0
    }
    const snapshots: string[] = []
    const launches: string[] = []
    const renderErrors: string[] = []
    let capture: string | undefined
    for (const line of readFileSync(journal, 'utf8').split('\n')) {
      if (!/"(?:perf\.one_profiler|perf\.launch_profile|ota\.launch|react\.render_error)"/.test(line)) continue
      try {
        const entry = JSON.parse(line)
        if (entry?.name === 'perf.one_profiler') snapshots.push(line)
        if (entry?.name === 'ota.launch') launches.push(line)
        if (entry?.name === 'react.render_error') renderErrors.push(line)
        if (entry?.name === 'perf.launch_profile' && typeof entry.details?.capture === 'string' &&
            /^\d{13}$/.test(entry.details.capture)) capture = entry.details.capture
      } catch {
        continue
      }
    }
    writeFileSync(join(temp, 'ota-launches.jsonl'), launches.join('\n'), { mode: 0o600 })
    renameSync(join(temp, 'ota-launches.jsonl'), join(stateDir, 'ota-launches.jsonl'))
    writeFileSync(join(temp, 'render-errors.jsonl'), renderErrors.slice(-50).join('\n'), { mode: 0o600 })
    renameSync(join(temp, 'render-errors.jsonl'), join(stateDir, 'render-errors.jsonl'))
    // each launch moves the last process's timeline aside; keep one copy per launch
    const previous = join(stateDir, 'previous-timeline')
    const launchedAt = launches.length ? JSON.parse(launches.at(-1)!).tsMs as number : 0
    if (launchedAt > (existsSync(previous) ? statSync(previous).mtimeMs : 0) &&
        copyFromDevice('Library/Application Support/OneDiagnostics.previous', join(temp, 'previous-timeline')).status === 0) {
      renameSync(join(temp, 'previous-timeline'), previous)
      utimesSync(previous, launchedAt / 1000, launchedAt / 1000)
    }
    if (snapshots.length > 0) {
      const staged = join(temp, 'profiler.jsonl')
      writeFileSync(staged, `${snapshots.join('\n')}\n`, { mode: 0o600 })
      renameSync(staged, join(stateDir, 'profiler.jsonl'))
    }
    if (capture) {
      const profiles = join(stateDir, 'launch-profiles')
      const published = join(profiles, capture)
      const staged = join(temp, capture)
      if (existsSync(published)) return 0
      if (copyFromDevice(`Documents/team-machine-launch-profile/${capture}`, staged).status !== 0) return 75
      const files = ['launch.summary.json', 'launch.trace.json', 'launch.cpuprofile']
      if (files.some((name) => !existsSync(join(staged, name)))) return 75
      mkdirSync(profiles, { recursive: true, mode: 0o700 })
      chmodSync(staged, 0o700)
      for (const name of files) chmodSync(join(staged, name), 0o600)
      renameSync(staged, published)
      console.log(`Collected launch profile ${capture} in ${published}`)
    }
    return 0
  } finally {
    rmSync(temp, { recursive: true, force: true })
  }
}

function alertPhoneLane(text: string, crash?: string) {
  const { appLane } = require(join(process.env.TM_HOME ?? join(homedir(), '.team-machine'), 'config/lib/app-lane.ts'))
  const tm = (...args: string[]) => spawnSync('tm', args, { encoding: 'utf8', env: gitEnv, timeout: 15_000 })
  const note = () => {
    const result = tm('task', 'update', appLane, '--note', text)
    if (result.status !== 0) console.error('Could not note', appLane, result.stderr || result.error || result.status)
    return result.status === 0
  }
  const noted = crash && note()
  const task = tm('task', 'show', appLane, '--no-notes', '--json')
  const owner: string | null = task.status === 0 ? JSON.parse(task.stdout).claimed_by : null
  for (const target of new Set([crash && explicitCrashTarget, owner])) {
    if (!target) continue
    const sent = tm('send', '--unverified', target, ...(crash ? ['--urgent'] : []), text)
    if (sent.status === 0) {
      console.log('Reported', crash ?? 'delivery issue', '->', target)
      return true
    }
    console.error('Phone alert could not reach', target, sent.stderr || sent.error || sent.status)
  }
  return crash ? noted : note()
}

function findSymbolBinary(uuid?: string, fallbackBinary?: string): string | undefined {
  if (uuid) {
    const dsym = join(out, 'ios', `OneNativeSymbols-${uuid.toUpperCase()}.dSYM`, 'Contents', 'Resources', 'DWARF', 'PeachCoreHost')
    if (existsSync(dsym)) return dsym
  }
  return fallbackBinary && existsSync(fallbackBinary) ? fallbackBinary : undefined
}

function symbolicateOffsets(binary: string, offsets: number[]): string[] | undefined {
  if (!offsets.length || !existsSync(binary)) return undefined
  const addrs = offsets.map((off) => `0x${(0x100000000 + off).toString(16)}`)
  const sym = spawnSync('atos', ['-o', binary, '-arch', 'arm64', '-l', '0x100000000', ...addrs], {
    encoding: 'utf8', timeout: 10_000,
  })
  if (sym.status !== 0) return undefined
  return sym.stdout.trim().split('\n')
}

// the crash's own time, so a report harvested late never counts against a newer install.
function reportCrashSummary(summary: string, label: string, crashedAt: number) {
  if (!/^JetsamEvent/i.test(label) && Number.isFinite(crashedAt)) {
    state.installCrashes = [...(state.installCrashes ?? []), crashedAt].sort((a, b) => a - b).slice(-10)
    save()
  }
  alertPhoneLane(summary, `crash ${label}`)
}

async function githubPushTime(source: typeof app, sha: string) {
  try {
    const remote = run('git', ['remote', 'get-url', 'origin'], source.repo)
    const repository = /^(?:https:\/\/github\.com\/|git@github\.com:|ssh:\/\/git@github\.com\/)([\w.-]+\/[\w.-]+?)(?:\.git)?$/.exec(remote)?.[1]
    if (!repository) return
    const query = new URLSearchParams({ ref: `refs/heads/${source.branch}`, per_page: '30' })
    const { stdout } = await exec('gh', ['api', `/repos/${repository}/activity?${query}`], {
      encoding: 'utf8', env: gitEnv, timeout: 8_000,
    })
    const activities = JSON.parse(stdout) as { after: string; timestamp: string }[]
    const time = Date.parse(activities.find((activity) => activity.after === sha)?.timestamp ?? '')
    if (Number.isFinite(time)) return time
  } catch (error) {
    console.error(`GitHub push time unavailable for ${sha}: ${error instanceof Error ? error.message : error}`)
  }
}

function reportDeliveryProblem(kind: DeliveryProblem, key: string, message: string) {
  console.error(message)
  if (state.deliveryAlerts?.[kind] === key || !alertPhoneLane(message)) return
  const alerts = state.deliveryAlerts ??= {}
  alerts[kind] = key
  save()
}

function logDelivery(event: 'build-installed', sources: string, at: number, clock: PushClock, details: string, heldUntil = 0) {
  const start = clock.pushedAt ?? clock.observedAt
  const elapsed = (at - start) / 1000
  const time = new Date(start).toISOString()
  const held = Math.max(0, (heldUntil - start) / 1000)
  const message = `Phone delivery ${event} ${details} sources="${sources}" trigger=${clock.sha} ${clock.pushedAt === undefined ? 'first-observed' : 'push'}=${time} delivered=${new Date(at).toISOString()} elapsed=${elapsed.toFixed(1)}s${held ? ` cooldown=${held.toFixed(1)}s` : ''}`
  console.log(message)
  // the install cooldown is deliberate; only the time after it can be slow.
  if (elapsed - held > 20 * 60) alertPhoneLane(message)
}

function recordReachability(reachable: boolean, pendingNative = false) {
  if (reachable) {
    if (!state.unreachable) return
    delete state.unreachable
    save()
    return
  }
  if (!pendingNative && !state.unreachable) return
  const now = Date.now()
  const unreachable = state.unreachable ??= { since: now }
  if (pendingNative) unreachable.native = true
  if (!unreachable.reported && now - unreachable.since >= 30 * 60_000) {
    unreachable.reported = true
    save()
    const message = `iPhone unavailable for delivery since ${new Date(unreachable.since).toISOString()}`
    console.error(message)
    alertPhoneLane(message)
  } else {
    save()
  }
}

// devicectl stalls for a few minutes and recovers on its own; one restart clears a lasting hang.
const deviceServiceGraceMs = 10 * 60_000

function recordDeviceService(answering: boolean) {
  if (answering) {
    if (state.deviceService === undefined) return
    delete state.deviceService
    save()
    return
  }
  const now = Date.now()
  const hung = state.deviceService ??= { hungSince: now }
  save()
  if (now - (hung.restartedAt ?? hung.hungSince) < deviceServiceGraceMs) return
  if (hung.restartedAt === undefined) {
    hung.restartedAt = now
    save()
    const restart = spawnSync('launchctl', ['kickstart', '-k', `user/${process.getuid!()}/com.apple.CoreDevice.CoreDeviceService`], { encoding: 'utf8', timeout: 30_000 })
    console.error(`restarted CoreDeviceService after devicectl stopped answering at ${new Date(hung.hungSince).toISOString()}: exit ${restart.status} ${restart.stderr.trim()}`)
    return
  }
  reportDeliveryProblem('device-service', String(hung.hungSince), `${hostname()}'s CoreDeviceService stopped answering devicectl at ${new Date(hung.hungSince).toISOString()} and still does ${Math.round((now - hung.restartedAt) / 60_000)} minutes after the watcher restarted it, so no build can reach the phone; the phone is not at fault.`)
}

function summarizeCrash(raw: string, file: string, savedPath: string, preservedBinary?: string): string | null {
  const jetsamFile = /^JetsamEvent/i.test(file)
  const nl = raw.indexOf('\n')
  if (nl < 0) return jetsamFile ? null : `Auto-reported iPhone Air crash ${file} saved at ${savedPath} (unparsed IPS).`
  const hdr = JSON.parse(raw.slice(0, nl)) as Record<string, unknown>
  const payload = raw.slice(nl + 1).trimStart()
  if (jetsamFile || String(hdr.bug_type) === '298') {
    const report = JSON.parse(payload) as {
      date?: string
      largestProcess?: string
      memoryStatus?: { pageSize?: number }
      processes?: { name?: string; reason?: string; uuid?: string; rpages?: number }[]
    }
    const matching = (report.processes ?? []).filter(
      (process) => process.name === 'PeachCoreHost' || process.name === iosBundleId,
    )
    const killed = matching.find((process) => typeof process.reason === 'string' && process.reason.trim() !== '')
    const isLargest = report.largestProcess === 'PeachCoreHost' || report.largestProcess === iosBundleId
    const largest = isLargest
      ? matching.reduce<(typeof matching)[number] | undefined>(
          (best, cur) => ((cur.rpages ?? 0) > (best?.rpages ?? -1) ? cur : best),
          undefined,
        )
      : undefined
    const app = killed ?? largest
    if (!app) return null
    const pageSize = report.memoryStatus?.pageSize
    const resident = typeof pageSize === 'number' && typeof app.rpages === 'number'
      ? ((pageSize * app.rpages) / 1024 ** 2).toFixed(1)
      : undefined
    return [
      killed
        ? `[auto-crash] iPhone Air jettisoned ${app.name} (${String(hdr.timestamp ?? report.date ?? '')})`
        : `[auto-memory] iPhone Air Jetsam pressure with ${app.name} as largestProcess (${String(hdr.timestamp ?? report.date ?? '')})`,
      `File: ${savedPath}`,
      `Jetsam reason: ${killed ? app.reason : 'largestProcess (frontmost, not killed)'}`,
      app.uuid && `Executable UUID: ${app.uuid}`,
      resident && `Resident memory: ${resident} MiB`,
    ].filter(Boolean).join('\n')
  }
  const resource = payload.startsWith('Date/Time:')
    ? payload.match(/^Event:[ \t]+([^\r\n]+)/m)?.[1]
    : undefined
  if (resource) {
    const action = payload.match(/^Action taken:[ \t]+([^\r\n]+)/m)?.[1]
    const usage = payload.match(/^(CPU|Writes|Wakeups|Memory):[ \t]+([^\r\n]+)/m)
    const stack = payload.split('Heaviest stack for the target process:\n')[1]?.split('\n\n')[0] ?? ''
    const offsets = [...stack.matchAll(/\(PeachCoreHost \+ (\d+)\)/g)].slice(0, 16).map(match => Number(match[1]))
    const uuid = typeof hdr.slice_uuid === 'string' ? hdr.slice_uuid : undefined
    const symbols = findSymbolBinary(uuid, preservedBinary)
    const frames = symbols ? symbolicateOffsets(symbols, offsets) : undefined
    return [
      `[auto-resource] iPhone Air Build ${String(hdr.build_version ?? '?')} ${resource} (${String(hdr.timestamp ?? '')})`,
      `File: ${savedPath}${symbols ? ` (symbols: ${symbols})` : ''}`,
      action && `Action taken: ${action}`,
      usage && `${usage[1]}: ${usage[2]}`,
      ...offsets.map((offset, index) => `${index}: PeachCoreHost + 0x${offset.toString(16)}${frames?.[index] ? ` ${frames[index]}` : ''}`),
    ].filter(Boolean).join('\n')
  }
  const body = JSON.parse(payload) as {
    exception?: { type?: string; signal?: string }
    termination?: { indicator?: string }
    faultingThread?: number
    threads?: { queue?: string; name?: string; frames?: { imageIndex?: number; imageOffset?: number; symbol?: string }[] }[]
    usedImages?: { name?: string; uuid?: string }[]
  }
  const imgs = body.usedImages ?? []
  const pch = imgs.find((img) => img.name === 'PeachCoreHost')
  const idx = body.faultingThread ?? 0
  const thread = body.threads?.[idx]
  const rawFrames = (thread?.frames ?? []).slice(0, 28)
  let resolvedByIndex: Map<number, string> | undefined
  const symbolBinary = findSymbolBinary(pch?.uuid, preservedBinary)
  if (symbolBinary) {
    const pchFrameIndices: number[] = []
    const pchOffsets: number[] = []
    for (let i = 0; i < rawFrames.length; i += 1) {
      const f = rawFrames[i]
      const img = f.imageIndex !== undefined ? imgs[f.imageIndex] : undefined
      if (img?.name === 'PeachCoreHost' && typeof f.imageOffset === 'number') {
        pchFrameIndices.push(i)
        pchOffsets.push(f.imageOffset)
      }
    }
    const lines = symbolicateOffsets(symbolBinary, pchOffsets)
    if (lines) {
      resolvedByIndex = new Map()
      for (let i = 0; i < pchFrameIndices.length && i < lines.length; i += 1) {
        resolvedByIndex.set(pchFrameIndices[i], lines[i])
      }
    }
  }
  const frames = rawFrames.map((f, i) => {
    const img = f.imageIndex !== undefined ? imgs[f.imageIndex] : undefined
    const symbol = resolvedByIndex?.get(i) ?? f.symbol
    return `${i}: ${img?.name ?? '?'} + 0x${(f.imageOffset ?? 0).toString(16)}${symbol ? ` ${symbol}` : ''}`
  })
  return [
    `[auto-crash] iPhone Air Build ${String(hdr.build_version ?? '?')} crashed (${String(hdr.timestamp ?? '')})`,
    `File: ${savedPath}${symbolBinary ? ` (symbols: ${symbolBinary})` : ''}`,
    `Signal: ${body.exception?.type ?? '?'} / ${body.exception?.signal ?? '?'} (${body.termination?.indicator ?? '?'})`,
    `Thread ${idx} (${thread?.queue ?? thread?.name ?? 'unnamed'}), PeachCoreHost UUID: ${pch?.uuid ?? '?'}`,
    ...frames,
  ].join('\n')
}

type MetricKitFrame = {
  binaryName?: string
  offsetIntoBinaryTextSegment?: number
  subFrames?: MetricKitFrame[]
}

function summarizeMetricKitCrash(
  details: Record<string, unknown>,
  name: string,
  savedPath: string,
): string | null {
  if (details.reason !== 'native-crash') return null
  const uuid = typeof details.executableUUID === 'string' ? details.executableUUID : undefined
  const rawTree = details.crashStackTree
  const tree = (typeof rawTree === 'string' ? JSON.parse(rawTree) : rawTree) as {
    callStacks?: { threadAttributed?: boolean; callStackRootFrames?: MetricKitFrame[] }[]
  } | undefined
  const stack = tree?.callStacks?.find((entry) => entry.threadAttributed) ?? tree?.callStacks?.[0]
  const rawFrames: { binary: string; offset: number }[] = []
  let node = stack?.callStackRootFrames?.[0]
  while (node && rawFrames.length < 32) {
    rawFrames.push({
      binary: node.binaryName ?? '?',
      offset: typeof node.offsetIntoBinaryTextSegment === 'number' ? node.offsetIntoBinaryTextSegment : 0,
    })
    node = node.subFrames?.[0]
  }
  const symbolBinary = findSymbolBinary(uuid)
  const tmPackagesBinary = join(out, `${iosBundleId}.app`, 'Frameworks', 'TeamMachineIOSPackages.framework', 'TeamMachineIOSPackages')
  const resolvedByIndex = new Map<number, string>()
  const resolveImage = (imageName: string, binaryPath: string | undefined) => {
    if (!binaryPath || !existsSync(binaryPath)) return
    const indices: number[] = []
    const offsets: number[] = []
    for (let i = 0; i < rawFrames.length; i += 1) {
      if (rawFrames[i].binary === imageName) {
        indices.push(i)
        offsets.push(rawFrames[i].offset)
      }
    }
    const lines = symbolicateOffsets(binaryPath, offsets)
    if (!lines) return
    for (let i = 0; i < indices.length && i < lines.length; i += 1) {
      resolvedByIndex.set(indices[i], lines[i])
    }
  }
  resolveImage('PeachCoreHost', symbolBinary)
  resolveImage('TeamMachineIOSPackages', tmPackagesBinary)
  const routes = Array.isArray(details.routes) ? details.routes : []
  const routeIdx = typeof details.routeAtCapture === 'number' ? details.routeAtCapture : -1
  const route = routeIdx >= 0 && routeIdx < routes.length ? String(routes[routeIdx]) : '?'
  const ts = typeof details.timeMs === 'number' ? new Date(details.timeMs).toISOString() : '?'
  const frames = rawFrames.map((f, i) => {
    const sym = resolvedByIndex.get(i)
    return `${i}: ${f.binary} + 0x${f.offset.toString(16)}${sym ? ` ${sym}` : ''}`
  })
  return [
    `[auto-crash] iPhone Air Build ${String(details.build ?? '?')} MetricKit native-crash (${ts})`,
    `File: ${savedPath}${symbolBinary ? ` (symbols: ${symbolBinary})` : ''}`,
    `Signal: ${String(details.signal ?? '?')} / exc ${String(details.exceptionType ?? '?')}, upMs=${String(details.windowEndMs ?? '?')}, route=${route}`,
    `PeachCoreHost UUID: ${uuid ?? '?'} (${name})`,
    ...frames,
  ].join('\n')
}

function harvestDeviceCrashes() {
  const list = spawnSync('xcrun', [
    'devicectl', 'device', 'info', 'files', '--device', device,
    '--domain-type', 'systemCrashLogs', '--subdirectory', '',
  ], { encoding: 'utf8', env: gitEnv, timeout: 10_000 })
  if (list.status !== 0) return
  const files = list.stdout
    .split('\n')
    .map((line) => line.trim().split(/\s+/)[0] ?? '')
    .filter((name) => /^(?:PeachCoreHost|JetsamEvent)\S*\.ips$/i.test(name))
  if (!state.seenCrashes) {
    state.seenCrashes = files
    save()
    return
  }
  const seen = new Set(state.seenCrashes)
  const fresh = files.filter((name) => !seen.has(name))
  if (!fresh.length) return
  const crashDir = join(dir, 'crashes')
  mkdirSync(crashDir, { recursive: true, mode: 0o700 })
  const currentBinary = join(out, `${iosBundleId}.app`, 'PeachCoreHost')
  for (const file of fresh) {
    const dest = join(crashDir, file)
    const copy = spawnSync('xcrun', [
      'devicectl', 'device', 'copy', 'from', '--device', device,
      '--domain-type', 'systemCrashLogs', '--source', file, '--destination', dest,
    ], { encoding: 'utf8', env: gitEnv, timeout: 15_000 })
    if (copy.status !== 0 || !existsSync(dest)) continue
    seen.add(file)
    state.seenCrashes = [...seen]
    save()
    try {
      const raw = readFileSync(dest, 'utf8')
      let preservedBinary: string | undefined
      if (!/^JetsamEvent/i.test(file) && existsSync(currentBinary)) {
        const uuids = spawnSync('dwarfdump', ['--uuid', currentBinary], { encoding: 'utf8', timeout: 5_000 })
        const match = raw.match(/"name"\s*:\s*"PeachCoreHost"[\s\S]{0,200}?"uuid"\s*:\s*"([0-9a-f-]+)"/i)
          ?? raw.match(/"uuid"\s*:\s*"([0-9a-f-]+)"[\s\S]{0,200}?"name"\s*:\s*"PeachCoreHost"/i)
        if (match && uuids.stdout.toLowerCase().includes(match[1].toLowerCase())) {
          preservedBinary = join(crashDir, `${file}.PeachCoreHost`)
          copyFileSync(currentBinary, preservedBinary)
        }
      }
      const summary = summarizeCrash(raw, file, dest, preservedBinary)
      if (!summary) {
        rmSync(dest, { force: true })
        continue
      }
      // ips headers read like "2026-11-15 21:38:20.00 -1000".
      const stamp = String(JSON.parse(raw.slice(0, raw.indexOf('\n'))).timestamp ?? '')
      reportCrashSummary(summary, file, Date.parse(stamp.replace(' ', 'T').replace(/ ([+-]\d\d)(\d\d)$/, '$1:$2')))
    } catch (error) {
      console.error(`Crash report parse failed for ${file}: ${error}`)
    }
  }
}

function harvestOneDiagnosticsCrashes() {
  const seen = new Set(state.seenCrashes ?? [])
  const crashDir = join(dir, 'crashes')
  mkdirSync(crashDir, { recursive: true, mode: 0o700 })
  const list = spawnSync('xcrun', [
    'devicectl', 'device', 'info', 'files', '--device', device,
    '--domain-type', 'appDataContainer', '--domain-identifier', iosBundleId,
    '--subdirectory', 'Library/Application Support/OneDiagnostics',
  ], { encoding: 'utf8', env: gitEnv, timeout: 10_000 })
  if (list.status === 0) {
    const files = list.stdout
      .split('\n')
      .map((line) => line.trim().split(/\s+/)[0] ?? '')
      .filter((name) => /^one-ios-\S+\.json$/i.test(name) && !seen.has(name))
    for (const file of files) {
      const dest = join(crashDir, file)
      const copy = spawnSync('xcrun', [
        'devicectl', 'device', 'copy', 'from', '--device', device,
        '--domain-type', 'appDataContainer', '--domain-identifier', iosBundleId,
        '--source', `Library/Application Support/OneDiagnostics/${file}`, '--destination', dest,
      ], { encoding: 'utf8', env: gitEnv, timeout: 15_000 })
      if (copy.status !== 0 || !existsSync(dest)) continue
      seen.add(file)
      state.seenCrashes = [...seen]
      save()
      try {
        const parsed = JSON.parse(readFileSync(dest, 'utf8')) as { events?: { details?: Record<string, unknown> }[] }
        const details = parsed.events?.[0]?.details
        const summary = details ? summarizeMetricKitCrash(details, file, dest) : null
        if (!summary) {
          rmSync(dest, { force: true })
          continue
        }
        reportCrashSummary(summary, file, Number(details?.timeMs))
      } catch (error) {
        console.error(`MetricKit crash parse failed for ${file}: ${error}`)
      }
    }
  }
  const uploadedLog = join(homedir(), '.team-machine', 'device-logs', 'one-v3-ios.jsonl')
  if (existsSync(uploadedLog)) {
    const lines = readFileSync(uploadedLog, 'utf8').split('\n')
    for (const line of lines) {
      if (!line.includes('"native-crash"')) continue
      try {
        const parsed = JSON.parse(line) as { name?: string; details?: Record<string, unknown> }
        const name = typeof parsed.name === 'string' ? parsed.name : ''
        if (!name || seen.has(name) || parsed.details?.reason !== 'native-crash') continue
        seen.add(name)
        state.seenCrashes = [...seen]
        save()
        const dest = join(crashDir, name)
        writeFileSync(dest, `${line}\n`, { mode: 0o600 })
        const summary = summarizeMetricKitCrash(parsed.details, name, dest)
        if (summary) reportCrashSummary(summary, name, Number(parsed.details?.timeMs))
      } catch {}
    }
  }
}

const installedApp = join(dir, 'installed.app')
const lastGoodApp = join(dir, 'last-good.app')

function readJournalRows(file: string): { tsMs: number; details?: { message?: string; stack?: string } }[] {
  if (!existsSync(file)) return []
  return readFileSync(file, 'utf8').split('\n').filter(Boolean).map((line) => JSON.parse(line))
}

function installedBuildUUID() {
  const binary = join(installedApp, 'PeachCoreHost')
  if (!existsSync(binary)) return
  const result = spawnSync('dwarfdump', ['--uuid', binary], { encoding: 'utf8', timeout: 5_000 })
  return result.stdout?.match(/UUID: ([0-9A-F-]{36})/i)?.[1]?.toUpperCase()
}

function symbolicateRenderError(stack: string) {
  const uuid = installedBuildUUID()
  const maps = uuid && join(out, 'ios', `OneJavaScriptSourceMaps-${uuid}.json`)
  if (!maps || !existsSync(maps)) return stack
  const stackFile = join(dir, 'render-error-stack.log')
  writeFileSync(stackFile, stack, { mode: 0o600 })
  const result = spawnSync(process.execPath, [
    '--no-env-file', join(framework.tree, 'packages/one-native-engine/src/symbolicate-aot.ts'), uuid, maps, stackFile,
  ], { encoding: 'utf8', timeout: 20_000 })
  return result.status === 0 && result.stdout.trim() ? result.stdout.trim() : stack
}

// a render error or two crashes within five minutes on the installed build put the
// last build that ran clean back on the phone; a build that ran two minutes after
// its first launch without either becomes the new last good build
async function checkInstalledHealth() {
  const { installedAt, deployed } = state
  if (!installedAt || !deployed) return
  const errors = readJournalRows(join(dir, 'render-errors.jsonl')).filter((row) => row.tsMs > installedAt)
  const fresh = errors.filter((row) => row.tsMs > (state.reportedRenderErrorAt ?? 0))
  if (fresh.length) {
    state.reportedRenderErrorAt = fresh.at(-1)!.tsMs
    save()
    const { message = 'render error', stack = '' } = fresh.at(-1)!.details ?? {}
    alertPhoneLane(`iPhone ${deployed} hit "${message}" ${fresh.length}x since install:\n${symbolicateRenderError(stack)}`, 'render error')
  }
  const launches = readJournalRows(join(dir, 'ota-launches.jsonl')).filter((row) => row.tsMs > installedAt)
  const latest = launches.at(-1)
  const reportedAt = Math.max(state.reportedRelaunchAt ?? 0, installedAt)
  const previous = join(dir, 'previous-timeline')
  let startupCrash = false
  if (latest && latest.tsMs > reportedAt && existsSync(previous) && Math.round(statSync(previous).mtimeMs) >= latest.tsMs) {
    const journal = await readJournal(previous)
    // a JS host reload also emits ota.launch. only a new native process rotates the journal.
    const launch = launches.find(row => row.tsMs > journal.lastEventAt)
    // only a run that ends while the app is active is unexpected: swiping it away, or iOS clearing it, ends one
    // that is inactive, resuming or in the background, and a crash there still leaves an .ips report.
    if (launch && journal.start >= installedAt && journal.lastEventAt >= reportedAt && journal.lastLifecycle() === 1) {
      const lifetimeMs = Math.max(0, journal.lastEventAt - journal.start)
      const gapS = Math.round((launch.tsMs - journal.start) / 1000)
      alertPhoneLane(
        `[auto-relaunch] iPhone ${deployed} relaunched at ${new Date(launch.tsMs).toISOString()} after the previous process started at ${new Date(journal.start).toISOString()} (${gapS}s apart, lived ${Math.round(lifetimeMs / 1000)}s). Inspect OneDiagnostics.previous and team-machine-diagnostics.jsonl on pro-64.`,
        'unexpected relaunch',
      )
      // Bun's crash handler can exit before iOS writes an .ips report; count active foreground deaths as crashes.
      const recorded = state.installCrashes ?? []
      if (!recorded.includes(journal.lastEventAt)) {
        state.installCrashes = [...recorded, journal.lastEventAt].sort((a, b) => a - b)
      }
      if (lifetimeMs < 15_000) startupCrash = true
    }
    state.reportedRelaunchAt = latest.tsMs
    save()
  }
  const crashes = (state.installCrashes ?? []).filter((at) => at > installedAt)
  const crashLoop = crashes.some((at, index) => index > 0 && at - crashes[index - 1]! < 5 * 60_000)
  if (errors.length || startupCrash || crashLoop) {
    await rollBack(errors.length ? 'a render error' : startupCrash ? 'a startup crash' : 'two crashes')
    return
  }
  const launch = launches[0]
  if (!launch || crashes.length > 0 || Date.now() - launch.tsMs < 2 * 60_000 || state.lastGood?.sources === deployed || !existsSync(installedApp)) return
  // require live profiler telemetry after launch so a dead or startup-crashing build never overwrites lastGood.
  const ranHealthy = readJournalRows(join(dir, 'profiler.jsonl')).some((row) => row.tsMs >= launch.tsMs + 60_000)
  if (!ranHealthy) return
  rmSync(lastGoodApp, { recursive: true, force: true })
  renameSync(installedApp, lastGoodApp)
  const build = plistValue(join(lastGoodApp, 'Info.plist'), 'CFBundleVersion') ?? '?'
  state.lastGood = { build, sources: deployed, installedOTA: state.installedOTA }
  save()
  console.log(`Build ${build} from ${deployed} is the last good iPhone build`)
}

async function rollBack(reason: string) {
  const good = state.lastGood
  const bad = state.deployed
  if (!good || !bad || good.sources === bad || !existsSync(lastGoodApp)) return
  const { installPreparedDevice } = await import(join(app.tree, 'gui/scripts/ios-v3-device.ts'))
  if (await installPreparedDevice(framework.tree, lastGoodApp, device, { rollback: true }) !== true) return
  state.skipped = bad
  state.deployed = good.sources
  if (good.installedOTA) state.installedOTA = good.installedOTA
  else delete state.installedOTA
  state.installedAt = Date.now()
  state.installCrashes = []
  rmSync(installedApp, { recursive: true, force: true })
  save()
  alertPhoneLane(`Rolled the iPhone back to build ${good.build} (${good.sources}) after ${reason} on ${bad}; that pair stays skipped until main moves.`, 'rollback')
}

async function collectDiagnostics() {
  const now = Date.now()
  if (now - (state.lastDiagnosticsAt ?? 0) < 60_000) return
  state.lastDiagnosticsAt = now
  save()
  for (const harvest of [harvestDeviceCrashes, harvestOneDiagnosticsCrashes]) {
    try {
      harvest()
    } catch (error) {
      console.error('iPhone crash collection failed', error)
    }
  }
  const collection = spawnSync('tm', [
    'run', '--here', '--window', 'narrow', '--wait', '--param', 'wait=false', '--param', `scope=${deviceScope}`,
    '--max', '28s', '--wait-timeout', '30s', '--', process.execPath, '--no-env-file', import.meta.path,
    '--collect-profiler', '--state-dir', dir, '--device', device,
  // tm needs a few seconds past --max to stop the collection and report; a tighter bound killed it 312 times
  ], { env: gitEnv, encoding: 'utf8', timeout: 45_000 })
  if (collection.status === macDeviceServiceExitCode) recordDeviceService(false)
  else if (collection.status === 0 || collection.status === phoneUnreachableExitCode) recordDeviceService(true)
  if (collection.status === phoneUnreachableExitCode) recordReachability(false)
  else if (collection.status === 0 && !state.unreachable?.native) recordReachability(true)
  else if (collection.status !== 0 && collection.status !== 75)
    console.error('iPhone profiler collection failed', collection.error ?? collection.stderr)
  await checkInstalledHealth()
}

// the landing queue's head, so Contrast work reaches the phone once it is queued, not once it is promoted.
async function syncFrameworkBranchWithLanding() {
  if (framework.branch === 'main') return
  // the queue moves every few minutes; a new merge would abandon the build already running,
  // unless the current framework commit already failed a build and needs a queued fix.
  const failedPair = state.failedBuildPair ?? state.deliveryAlerts?.build
  if (state.observed && state.observed !== failedPair && state.observed !== state.deployed &&
    state.prepared?.pair !== state.observed && Date.now() - (state.observedAt ?? 0) < 45 * 60_000) return
  const [mainSHA, branchSHA] = await remoteHeads(framework.repo, 'landing', framework.branch)
  if (mainSHA === branchSHA || state.lastMergedMainSHA === mainSHA) return
  await fetchPhoneCommits(framework.repo, mainSHA, branchSHA)
  if (isGitAncestor(framework.repo, branchSHA, mainSHA)) {
    state.lastMergedMainSHA = mainSHA
    save()
    return
  }
  // the branch follows landing: a conflict takes landing's side instead of stopping framework updates.
  const merged = spawnSync('git', ['merge-tree', '--write-tree', '-X', 'theirs', branchSHA, mainSHA], {
    cwd: framework.repo, encoding: 'utf8', env: gitEnv, maxBuffer: 16 * 1024 * 1024,
  })
  if (merged.status === 0) {
    const tree = merged.stdout.trim().split('\n')[0]
    if (!tree || !/^[0-9a-f]{40}$/.test(tree)) {
      throw new Error(`unexpected merge-tree output merging origin/landing into ${framework.branch}`)
    }
    const commit = execFileSync('git', ['commit-tree', tree, '-p', branchSHA, '-p', mainSHA], {
      cwd: framework.repo, encoding: 'utf8', env: gitEnv,
      input: `merge origin/landing into ${framework.branch}\n`,
    }).trim()
    run('git', ['push', 'origin', `${commit}:refs/heads/${framework.branch}`], framework.repo)
    state.lastMergedMainSHA = mainSHA
    if (state.deliveryAlerts?.framework?.startsWith('merge:')) delete state.deliveryAlerts.framework
    save()
    console.log(`Merged Contrast origin/landing (${mainSHA.slice(0, 10)}) into ${framework.branch} -> ${commit.slice(0, 10)}`)
    return
  }
  const conflicts = (merged.stdout || '').split('\n').filter((line) => line.startsWith('CONFLICT ')).slice(0, 8).join('; ')
  // merge-tree exits 1 for a conflict; anything else is a git failure the next round retries
  const detail = merged.status === 1 && conflicts
    ? `conflict: ${conflicts}`
    : `git merge-tree failed (${merged.error?.message ?? merged.signal ?? `exit ${merged.status}`}): ${(merged.stderr ?? "").trim().split('\n')[0] ?? ''}`
  reportDeliveryProblem(
    'framework',
    `merge:${mainSHA}`,
    `Cannot auto-merge Contrast origin/landing (${mainSHA.slice(0, 10)}) into ${framework.branch} (${branchSHA.slice(0, 10)}): ${detail}. Building ${framework.branch} as-is until resolved.`,
  )
}

// Contrast installs on the same phone from its own delivered builds; its script does nothing until there is a newer one.
function updateContrast() {
  const contrastDir = join(dir, 'contrast')
  const checked = join(contrastDir, 'checked')
  const now = new Date()
  if (now.getTime() - (statSync(checked, { throwIfNoEntry: false })?.mtimeMs ?? 0) < 5 * 60_000) return
  mkdirSync(contrastDir, { recursive: true, mode: 0o700 })
  writeFileSync(checked, '')
  const update = spawnSync(process.execPath, [
    '--env-file=.env.production', 'scripts/ops/contrast-phone-update.ts', '--device', device, '--dir', contrastDir,
  ], { cwd: framework.repo, env: gitEnv, stdio: ['ignore', 'inherit', 'inherit'], timeout: 25 * 60_000 })
  if (update.status !== 0)
    reportDeliveryProblem('contrast', now.toISOString().slice(0, 10), `Contrast phone update failed (${update.error?.message ?? update.signal ?? `exit ${update.status}`}). See ${updatesLog} on ${hostname()}. Contrast owns the fix: @contrast-lead`)
}

updateContrast()
const updateStarted = performance.now()
await syncFrameworkBranchWithLanding().catch((error) => {
  console.error(`Framework branch sync with origin/landing failed: ${error}`)
})
const [advertisedFramework, advertisedApp] = await Promise.all([
  readBranch(framework), process.env.TM_PHONE_UPDATER_REVISION ?? readBranch(app),
]).catch((error) => {
  reportDeliveryProblem('refs', 'heads', `Phone source sync failed: ${error}`)
  throw error
})
if (state.deliveryAlerts?.refs) {
  delete state.deliveryAlerts.refs
  save()
}
const advertised = `${advertisedFramework} ${advertisedApp}`
const observedAt = (state.pinRetry?.advertised === advertised ? state.pinRetry.observedAt : undefined) ?? Date.now()
const launchProfile = existsSync(launchProfileRequest)
const [deliveredFramework, deliveredApp] = state.deployed?.split(' ') ?? []
if (!launchProfile && (advertised === state.deployed ||
  (advertised === state.skipped && (!state.prepared || Date.now() < (state.installAfter ?? 0))))) {
  await collectDiagnostics()
  process.exit(0)
}
if (state.pinRetry?.advertised === advertised && Date.now() < state.pinRetry.after) {
  await collectDiagnostics()
  process.exit(0)
}
const pinned = await syncPhoneFramework(app.repo, advertisedApp, framework.repo, framework.branch, advertisedFramework).catch((error) => {
  state.pinRetry = { advertised, observedAt, after: Date.now() + 30_000 }
  save()
  if (!(error instanceof AppAdvanced)) reportDeliveryProblem('framework', advertised, `Phone framework sync failed for ${advertised}: ${error}`)
  return undefined
})
if (!pinned) {
  await collectDiagnostics()
  process.exit(1)
}
delete state.pinRetry
const { tip: latestFramework, required } = pinned
if (required && (state.frameworkPin?.app !== advertisedApp || state.frameworkPin.source !== required)) {
  state.frameworkPin = { app: advertisedApp, source: required }
  save()
}
async function nativeSkiaPublished(sha: string): Promise<boolean> {
  const cached = state.skiaCheck
  if (cached?.sha === sha && (cached.published || Date.now() < (cached.nextCheckAt ?? 0))) {
    return cached.published
  }
  await checkoutPhoneSource(framework.repo, framework.tree, sha)
  const script = join(framework.tree, 'packages/peach-engine/core-abi/closure/prepare-native.ts')
  if (!existsSync(script)) return true
  const results = await Promise.all(['ios', 'ios-simulator'].map(async (target) => {
    try {
      const { stdout } = await exec(process.execPath, ['--no-env-file', script, target, '--check'], {
        cwd: framework.tree, encoding: 'utf8', env: gitEnv, timeout: 15_000,
      })
      return stdout.trim()
    } catch {
      return undefined
    }
  }))
  if (results.some((value) => value !== 'true' && value !== 'false')) return true
  const published = results.every((value) => value === 'true')
  state.skiaCheck = published
    ? { sha, published: true }
    : { sha, published: false, nextCheckAt: Date.now() + 60_000, heldSince: cached?.heldSince }
  save()
  return published
}

const publicKeyFile = join(dir, 'ota-public-key.b64')
const otaPublicKey = existsSync(publicKeyFile) ? readFileSync(publicKeyFile, 'utf8').trim() : ''
const preparedBuild = state.prepared ?? { pair: state.observed, build: state.build }
const preparedPair = preparedBuild.pair
const [preparedFramework, preparedApp, preparedProfile] = preparedPair?.split(' ') ?? []
let targetFramework = latestFramework
let coldSkia = false
if (latestFramework !== deliveredFramework && latestFramework !== state.prepared?.pair.split(' ')[0]) {
  const wasHolding = state.skiaCheck?.sha === latestFramework && !state.skiaCheck.published && state.skiaCheck.heldSince !== undefined
  if (await nativeSkiaPublished(latestFramework)) {
    if (state.skiaCheck?.heldSince !== undefined) {
      delete state.skiaCheck.heldSince
      save()
    }
  } else {
    const canHold = Boolean(deliveredFramework && (!required || isGitAncestor(framework.repo, deliveredFramework, required)))
    const now = Date.now()
    const heldSince = state.skiaCheck?.heldSince ?? now
    if (canHold && now - heldSince < skiaHoldMaxMs) {
      if (state.skiaCheck && state.skiaCheck.heldSince === undefined) {
        state.skiaCheck.heldSince = heldSince
        save()
      }
      targetFramework = deliveredFramework!
      if (!wasHolding) {
        console.log(`Holding phone framework at ${deliveredFramework!.slice(0, 10)} while ${latestFramework.slice(0, 10)} native Skia archives publish`)
      }
    } else {
      coldSkia = true
      if (canHold && state.skiaCheck?.heldSince !== undefined && state.observed !== `${latestFramework} ${advertisedApp}`) {
        console.log(`Phone framework Skia hold reached ${Math.round((now - heldSince) / 60_000)}m; building ${latestFramework.slice(0, 10)} cold with boosted cores`)
      }
    }
  }
} else if (state.skiaCheck?.heldSince !== undefined) {
  delete state.skiaCheck.heldSince
  save()
}
const latestPair = `${targetFramework} ${advertisedApp}`
const viablePrepared = !launchProfile && preparedPair && !preparedProfile && preparedFramework && preparedApp &&
  preparedPair !== state.deployed && preparedPair !== state.skipped &&
  readPhoneBuild(join(prepared, String(preparedBuild.build)), preparedPair, String(preparedBuild.build), otaPublicKey) &&
  isGitAncestor(framework.repo, targetFramework, preparedFramework) &&
  (!required || isGitAncestor(framework.repo, preparedFramework, required)) &&
  await fetchPhoneCommits(app.repo, preparedApp, advertisedApp).then(() => isGitAncestor(app.repo, advertisedApp, preparedApp))
if (viablePrepared && preparedPair && !state.prepared) {
  state.prepared = { pair: preparedPair, build: preparedBuild.build }
  state.installAfter ??= state.retryAfter
  delete state.retryAfter
  save()
}
// perf: one build per install slot, started late enough to hold the newest sources. building every push in the
// cooldown compiled twice as many builds as the phone could take (Jan 2027: every other one was replaced).
const nextSlot = launchProfile ? 0 : (state.installedAt ?? 0) + deviceCooldownMs
const builtForSlot = Date.now() < nextSlot && (state.observedAt ?? 0) > (state.installedAt ?? 0)
// a locked phone takes no install, so keep retrying the finished build and refresh it once an hour.
const waitingToInstall = Date.now() < (state.installAfter ?? 0)
const heldByLock = state.unreachable?.native && preparedPair === state.observed &&
  Date.now() - Math.max(state.unreachable.since, state.observedAt ?? 0) < 60 * 60_000
const canReusePrepared = viablePrepared && (preparedPair === latestPair || !waitingToInstall || heldByLock || builtForSlot)
const frameworkSHA = canReusePrepared ? preparedFramework : targetFramework
const appSHA = canReusePrepared ? preparedApp : advertisedApp
const sources = `${frameworkSHA} ${appSHA}`
const pair = launchProfile ? `${sources} launch-profile` : sources
if (!launchProfile && (sources === state.deployed ||
  (sources === state.skipped && (!state.prepared || Date.now() < (state.installAfter ?? 0))))) {
  await collectDiagnostics()
  process.exit(0)
}
if ((canReusePrepared && waitingToInstall) ||
  (!canReusePrepared && Date.now() < nextSlot - slotBuildMs) ||
  (state.observed === pair && Date.now() < (state.retryAfter ?? 0))) {
  await collectDiagnostics()
  process.exit(0)
}
const repos = [
  { name: 'team-machine', role: 'app', path: app.repo, installed: deliveredApp, next: appSHA },
  { name: 'contrast', role: 'framework', path: framework.repo, installed: deliveredFramework, next: frameworkSHA },
] as const
let appDecision: ReturnType<typeof phoneDecision> | undefined
const getAppDecision = () => appDecision ??= phoneDecision([repos[0]])
if (!launchProfile && !canReusePrepared && state.observed !== pair) {
  await fetchPhoneCommits(framework.repo, frameworkSHA)
  const decision = phoneDecision(viablePrepared
    ? repos.map((repo) => ({ ...repo, installed: repo.role === 'app' ? preparedApp : preparedFramework }))
    : repos)
  if (!decision.build) {
    state.skipped = sources
    save()
    console.log(`Skipped phone build for ${frameworkSHA.slice(0, 10)} ${appSHA.slice(0, 10)}: ${decision.reason}`)
    await collectDiagnostics()
    process.exit(0)
  }
  console.log(`Phone update: ${decision.reason}`)
}
const pushSource = appSHA !== deliveredApp && getAppDecision().build ? app : framework
const triggerSHA = pushSource === app ? appSHA : frameworkSHA
const pushClock = state.pushClock?.sha === triggerSHA ? state.pushClock : { sha: triggerSHA, observedAt }
const pushedAt = pushClock.pushedAt === undefined ? githubPushTime(pushSource, triggerSHA) : undefined
async function deliveryClock() {
  pushClock.pushedAt ??= await pushedAt
  return pushClock
}
if (!canReusePrepared || state.observed === pair) state.pushClock = pushClock
if (!canReusePrepared && state.observed !== pair) {
  state.observed = pair
  state.observedAt = Date.now()
  state.build += 1
  delete state.failedBuildPair
  delete state.retryAfter
  delete state.skipped
  save()
  console.log(`Observed build ${state.build} from ${pair} at ${new Date().toISOString()}`)
}
const build = String(canReusePrepared ? preparedBuild.build : state.build)
// a build held by the install cooldown is not stalled: the clock starts once an install is allowed.
const stallAt = (launchProfile ? Date.now() : Math.max(pushClock.observedAt, state.installAfter ?? 0)) + deliveryStallMs
let phase: 'build' | 'delivery' = 'build'
const currentLog = () => phase === 'build' ? buildLogPath(build) : updatesLog
const stallTimer = setTimeout(() => {
  reportDeliveryProblem('stall', pair, `Phone delivery stalled for build ${build} from ${pair}. See ${currentLog()}`)
}, Math.max(0, stallAt - Date.now())).unref()
async function prepareBuild(build: string, directory: string) {
  const cached = readPhoneBuild(directory, pair, build, otaPublicKey)
  if (cached) return cached
  const logPath = buildLogPath(build)
  const log = openSync(logPath, 'a', 0o600)
  const start = fstatSync(log).size
  const pins = { frameworkSHA, appSHA }
  try {
    if (state.checkedSources !== sources) {
      if (!await placePhoneJob(pins, dir, log)) return
      state.checkedSources = sources
      save()
    }
    if (!await placePhoneJob(pins, dir, log, { number: build, device, profile, otaPublicKey, launchProfile, coldSkia })) return
    const receipt = readPhoneBuild(directory, pair, build, otaPublicKey)
    if (!receipt) throw new Error('Prepared phone artifacts are missing')
    return receipt
  } finally {
    closeSync(log)
    const lines = createInterface({ input: createReadStream(logPath, { start }), crlfDelay: Infinity })
    for await (const line of lines)
      if (/^Phone (?:placement selected|.*(?:on |from ).*: \d+(?:\.\d+)?s)/.test(line))
        console.log('Build ' + build + ' ' + line)
  }
}

try {
  const directory = join(prepared, build)
  const receipt = await prepareBuild(build, directory)
  phase = 'delivery'
  if (!receipt) {
    state.retryAfter = Date.now() + 30_000
    save()
    console.log('Waiting for a phone build host. See ' + buildLogPath(build))
    await collectDiagnostics()
    process.exit(0)
  }
  if (state.prepared?.build !== Number(build)) {
    state.prepared = { pair, build: Number(build) }
    if (state.failedBuildPair === pair) delete state.failedBuildPair
    save()
    for (const previous of readdirSync(prepared)) {
      if (/^\d+$/.test(previous) && previous !== build)
        rmSync(join(prepared, previous), { recursive: true, force: true })
    }
  }
  if (Date.now() < (state.installAfter ?? 0)) {
    await collectDiagnostics()
    process.exit(0)
  }
  const { nativeSources, nativeSurface, nativeKey } = receipt
  const signed = join(directory, iosBundleId + '.app')
  const plist = join(signed, 'Info.plist')
  await Promise.all([
    checkoutPhoneSource(framework.repo, framework.tree, frameworkSHA),
    checkoutPhoneSource(app.repo, app.tree, advertisedApp),
  ])
  const { installPreparedDevice } = await import(join(app.tree, 'gui/scripts/ios-v3-device.ts'))
  const installStarted = performance.now()
  console.log(`Installing build ${build} at ${new Date().toISOString()}`)
  const installation = await installPreparedDevice(framework.tree, signed, device, {
    pins: [framework.repo, framework.branch, frameworkSHA, app.repo, app.branch, appSHA],
  })
  if (installation === 'stale') {
    recordReachability(true)
    console.log(`Discarded stale build ${build} from ${pair}`)
    if (state.observed === pair) {
      delete state.observed
      delete state.retryAfter
    }
    delete state.prepared
    save()
    process.exit(0)
  }
  if (installation !== true) {
    if (installation === 'unreachable') recordReachability(false, true)
    if (installation === 'mac') recordDeviceService(false)
    state.installAfter = typeof installation === 'object' ? installation.retryAt : Date.now() + retryDelayMs
    save()
    process.exit(0)
  }
  rmSync(installedApp, { recursive: true, force: true })
  run('cp', ['-cR', signed, installedApp])
  state.installCrashes = []
  const changedSources = state.deployed !== sources
  state.deployed = sources
  const runtimeVersion = plistValue(plist, 'OneUpdatesRuntimeVersion')
  const publicKey = plistValue(plist, 'OneUpdatesPublicKey')
  const url = plistValue(plist, 'OneUpdatesURL')
  if (nativeSources && nativeSurface && nativeKey && runtimeVersion && publicKey && url) {
    state.installedOTA = { sources, nativeSources, nativeSurface, nativeKey, runtimeVersion, publicKey, url }
  } else {
    delete state.installedOTA
  }
  state.installedAt = Date.now()
  clearTimeout(stallTimer)
  delete state.unreachable
  delete state.prepared
  const heldUntil = state.installAfter
  delete state.installAfter
  if (state.observed === pair) delete state.retryAfter
  save()
  // the prepared directory owns the symbols until the install succeeds.
  mkdirSync(out, { recursive: true })
  run('cp', ['-cRp', join(directory, 'ios'), out])
  pruneBuildSymbols(join(out, 'ios'), installedBuildUUID())
  // keep the logs of the last few builds so a failure stays readable after the next build starts
  const logs = readdirSync(dir).filter((name) => /^build-\d+\.log$/.test(name))
    .sort((x, y) => Number(y.slice(6, -4)) - Number(x.slice(6, -4)))
  for (const old of logs.slice(5)) rmSync(join(dir, old), { force: true })
  if (launchProfile) rmSync(launchProfileRequest, { force: true })
  const totalSeconds = ((performance.now() - updateStarted) / 1000).toFixed(1)
  const installSeconds = ((performance.now() - installStarted) / 1000).toFixed(1)
  console.log(`Installed build ${build} from ${pair} at ${new Date().toISOString()} in ${totalSeconds}s (${installSeconds}s for device admission and installation)`)
  if (changedSources) logDelivery('build-installed', sources, state.installedAt, await deliveryClock(), `build=${build}`, heldUntil)
  await collectDiagnostics()
} catch (error) {
  if (state.observed === pair) {
    state.retryAfter = Date.now() + retryDelayMs
    if (phase === 'build' && state.prepared?.pair !== pair) state.failedBuildPair = pair
  } else state.installAfter = Date.now() + retryDelayMs
  save()
  reportDeliveryProblem(phase, pair, `Phone ${phase} failed for version ${build} from ${pair}. See ${currentLog()}\n${error}`)
  process.exitCode = 1
} finally {
  clearTimeout(stallTimer)
}
