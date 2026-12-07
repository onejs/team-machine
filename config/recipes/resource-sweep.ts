import { execFile, spawnSync } from 'node:child_process'
import { lstatSync, mkdirSync, readFileSync, readdirSync, realpathSync, unlinkSync, rmdirSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { userInfo } from 'node:os'
import { promisify } from 'node:util'
import type { HookScriptInput, HookReply, ProcessSample, ScriptContext, StandingScriptInput } from 'team-machine'

const uuid = '[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}'
const deviceId = new RegExp(`^${uuid}$`, 'i')
const deviceArgument = new RegExp(uuid, 'gi')
const launchd = new RegExp(`^launchd_sim +/.+/Devices/(${uuid})/data/var/run/launchd_bootstrap\\.plist$`, 'i')
const loginEnv = { ...process.env, LC_ALL: 'C' }
const simctlTimeout = 60_000

type Device = { udid: string; name: string; state: string; dataPath?: string }
type Processes = { boots: Map<string, number>; attached: Set<string> }

export default function resourceSweep({ args, ctx }: Pick<HookScriptInput, 'args'> & {
  ctx: Pick<ScriptContext, 'loginHome' | 'platform'>
}): HookReply {
  const dryRun = args.includes('--dry-run')
  if (!dryRun) run(['tm', 'machine', 'disk', 'refresh'])
  if (ctx.platform !== 'darwin') return {}

  const simAge = milliseconds(args, '--sim-age-ms')
  const appIdle = milliseconds(args, '--app-cache-idle-ms')
  const reclaim = args.includes('--reclaim-simulator-caches')
  if (simAge === undefined && !reclaim) return {}

  const devices = simulatorDevices()
  const sessions = liveSessions()
  const claims = claimedDevices()
  const processes = processInventory()
  const now = Date.now()
  const deadline = performance.now() + 5 * 60_000
  const lines: string[] = []

  for (const device of devices.values()) {
    if (performance.now() >= deadline) break
    const { udid, name, state } = device
    const held = claims.has(udid) ? 'claimed'
      : namedForSession(name, sessions) ? 'named for a live session'
      : processes.attached.has(udid) ? 'has a process attached' : undefined
    if (dryRun && state === 'Booted' && (held || !oldBoot(processes, udid, simAge))) {
      const reason = held ?? (processes.boots.has(udid) ? 'inside boot age limit' : 'unknown boot age')
      lines.push(`retained simulator ${udid} ${name} (${reason})`)
    }
    if (held) continue
    if (state === 'Booted' && oldBoot(processes, udid, simAge)) {
      if (dryRun) {
        lines.push(`would shut down simulator ${udid} ${name}`)
      } else {
        underClaimsLock(() => {
          if (claimedDevices().has(udid)) return
          const device = simulatorDevices().get(udid)
          if (device?.state !== 'Booted' || namedForSession(device.name, liveSessions())) return
          const current = processInventory()
          if (oldBoot(current, udid, simAge) && !current.attached.has(udid)) {
            run(['xcrun', 'simctl', 'shutdown', udid], simctlTimeout)
            lines.push(`shut down simulator ${udid} ${device.name}`)
          }
        })
      }
    }
    if (state !== 'Shutdown' || !reclaim || processes.boots.has(udid)) continue
    const data = join(ctx.loginHome, 'Library/Developer/CoreSimulator/Devices', udid, 'data')
    if (device.dataPath !== data || !isRealDirectory(data)) continue
    const caches = simulatorCaches(data, appIdle === undefined ? undefined : now - appIdle)
    if (caches.length === 0) continue
    if (dryRun) {
      lines.push(`would reclaim ${caches.length} cache entries from simulator ${udid} ${name}`)
    } else {
      underClaimsLock(() => {
        if (claimedDevices().has(udid)) return
        const current = simulatorDevices().get(udid)
        if (current?.state !== 'Shutdown' || current.dataPath !== data || namedForSession(current.name, liveSessions())) return
        const removable = caches.filter((path) => isRealDirectory(dirname(path)))
        if (!removable.length) return
        const running = processInventory()
        if (running.attached.has(udid) || running.boots.has(udid)) return
        for (let i = 0; i < removable.length; i += 128) {
          run(['/bin/rm', '-rf', '--', ...removable.slice(i, i + 128)], 30_000)
        }
        lines.push(`reclaimed ${removable.length} cache entries from simulator ${udid} ${name}`)
      })
    }
  }
  return lines.length ? { output: lines.join('\n') } : {}
}

function milliseconds(args: string[], flag: string): number | undefined {
  const index = args.indexOf(flag)
  if (index < 0) return
  const value = args[index + 1]
  if (!value || !/^\d+$/.test(value) || !Number.isSafeInteger(Number(value))) throw new Error(`${flag} needs a millisecond duration`)
  return Number(value)
}

function run([cmd, ...args]: [string, ...string[]], timeout = 20_000): string {
  const result = spawnSync(cmd, args, { encoding: 'utf8', env: loginEnv, timeout, maxBuffer: 16 * 1024 * 1024 })
  if (result.error) throw result.error
  if (result.status !== 0) throw new Error(`${cmd} ${args.join(' ')}: ${result.stderr.trim() || result.status || result.signal}`)
  return result.stdout
}

function liveSessions(): Set<string> {
  const state = JSON.parse(run(['tm', 'list', '--machine', 'self', '--internal', '--json']))
  if (state.complete !== true || !Array.isArray(state.sessions)) throw new Error('local session inventory incomplete')
  return new Set(state.sessions.flatMap((row: { id?: string; live?: boolean; state?: string }) => {
    if (typeof row.id !== 'string' || !row.id) throw new Error('invalid local session inventory')
    return row.live === false || (row.live === undefined && row.state === 'exited') ? [] : [row.id]
  }))
}

function namedForSession(name: string, sessions: Set<string>): boolean {
  return [...sessions].some((id) => name.includes(id))
}

function claimedDevices(): Set<string> {
  return new Set(simulatorClaims().map(({ udid }) => udid))
}

function simulatorClaims(): { udid: string; owner: string; claimedAt: number }[] {
  let data: string
  try {
    data = readFileSync(process.env.SIM_CLAIM_FILE ?? '/tmp/team-machine-sim-claims.tsv', 'utf8')
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return []
    throw error
  }
  return data.trimEnd().split('\n').filter(Boolean).map((line) => {
    const [udid, , owner, , stamp, ...extra] = line.split('\t').map((field) => field.trim())
    if (extra.length || !udid || !owner || !stamp || !/^\d+$/.test(stamp)) {
      throw new Error('malformed simulator claim')
    }
    return { udid: udid.toUpperCase(), owner, claimedAt: Number(stamp) }
  })
}

function underClaimsLock(action: () => void) {
  const lock = process.env.SIM_CLAIM_LOCKDIR ?? '/tmp/team-machine-sim-claims.lock'
  const started = run(['/bin/ps', '-p', String(process.pid), '-o', 'lstart=']).trim()
  if (!started) throw new Error('cannot identify simulator claims lock holder')
  try {
    mkdirSync(lock)
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'EEXIST') return
    throw error
  }
  const pidFile = join(lock, 'pid')
  const owner = `${process.pid} ${started}\n`
  try {
    writeFileSync(pidFile, owner, { flag: 'wx' })
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== 'EEXIST') rmdirSync(lock)
    throw error
  }
  try {
    action()
  } finally {
    if (readFileSync(pidFile, 'utf8') === owner) {
      unlinkSync(pidFile)
      rmdirSync(lock)
    }
  }
}

function simulatorDevices(): Map<string, Device> {
  return parseSimulatorDevices(run(['xcrun', 'simctl', 'list', 'devices', '--json'], simctlTimeout))
}

function parseSimulatorDevices(text: string): Map<string, Device> {
  const { devices } = JSON.parse(text)
  if (!devices || typeof devices !== 'object' || Array.isArray(devices)) throw new Error('invalid simulator inventory')
  const catalog = new Map<string, Device>()
  for (const group of Object.values(devices)) {
    if (!Array.isArray(group)) throw new Error('invalid simulator device group')
    for (const row of group) {
      if (typeof row?.udid !== 'string' || !deviceId.test(row.udid) ||
          typeof row.name !== 'string' || typeof row.state !== 'string') throw new Error('invalid simulator device')
      const udid = row.udid.toUpperCase()
      if (catalog.has(udid)) throw new Error(`repeated simulator device ${udid}`)
      catalog.set(udid, { udid, name: row.name, state: row.state, dataPath: typeof row.dataPath === 'string' ? row.dataPath : undefined })
    }
  }
  return catalog
}

function isSimulatorLogManager(pid: number): boolean {
  // ps can report only the basename for this system helper on a mounted runtime.
  const files = spawnSync('/usr/sbin/lsof', ['-nP', '-a', '-p', String(pid), '-d', 'txt', '-Fn'], {
    encoding: 'utf8', timeout: 2000,
  })
  const executable = files.stdout?.split('\n').find((line) => line.startsWith('n'))?.slice(1)
  return files.status === 0 && executable !== undefined &&
    executable.endsWith('/Contents/Resources/RuntimeRoot/usr/sbin/aslmanager') &&
    (executable.startsWith('/Library/Developer/CoreSimulator/Volumes/') ||
      executable.startsWith('/private/var/run/com.apple.security.cryptexd/mnt/com.apple.iPhoneOS.SimulatorRuntime-'))
}

function processInventory(): Processes {
  const boots = new Map<string, number>()
  const attached = new Set<string>()
  const rows = run(['/bin/ps', '-axww', '-o', 'pid=,ppid=,stat=,etime=,args=']).trim().split('\n')
  const executables = new Map<number, string>()
  for (const row of run(['/bin/ps', '-axww', '-o', 'pid=,comm=']).trim().split('\n')) {
    const match = row.match(/^\s*(\d+)\s+(.+)$/)
    if (!match?.[2]) throw new Error('unreadable process executable')
    executables.set(Number(match[1]), match[2])
    for (const id of match[2].matchAll(deviceArgument)) attached.add(id[0].toUpperCase())
  }

  const parentByPid = new Map<number, number>()
  const bootByPid = new Map<number, string>()
  for (const row of rows) {
    const match = row.match(/^\s*(\d+)\s+(\d+)\s+(\S+)\s+(?:(\d+)-)?(?:(\d+):)?(\d+):(\d+)\s+(.+)$/)
    if (!match) throw new Error('unreadable process inventory')
    const [, pid, parent, state, days, hours, minutes, seconds, command] = match
    if (state?.startsWith('Z')) continue
    const executable = executables.get(Number(pid))
    if (!command || /^\([^)]*\)$/.test(command)) {
      if (executable === undefined) continue
      throw new Error(`unreadable command for live process ${pid}`)
    }
    parentByPid.set(Number(pid), Number(parent))
    const boot = (executable === 'launchd_sim' || executable?.endsWith('/launchd_sim'))
      ? launchd.exec(command)?.[1]?.toUpperCase() : undefined
    if (boot) {
      const age = 1000 * (86400 * Number(days ?? 0) + 3600 * Number(hours ?? 0) + 60 * Number(minutes) + Number(seconds))
      bootByPid.set(Number(pid), boot)
      boots.set(boot, Math.min(boots.get(boot) ?? Infinity, age))
      continue
    }
    for (const udid of command.matchAll(deviceArgument)) attached.add(udid[0].toUpperCase())
  }
  // a guest whose executable path disappeared still pins its boot.
  for (const [pid, parent] of parentByPid) {
    const executable = executables.get(pid)
    if (executable?.startsWith('/')) continue
    let ancestor = parent
    for (let depth = 0; depth < 64 && ancestor > 1; depth++) {
      const udid = bootByPid.get(ancestor)
      if (udid) {
        if (executable !== 'aslmanager' || !isSimulatorLogManager(pid)) attached.add(udid)
        break
      }
      ancestor = parentByPid.get(ancestor) ?? 0
    }
  }
  return { boots, attached }
}

function oldBoot(processes: Processes, udid: string, age: number | undefined): boolean {
  const elapsed = processes.boots.get(udid)
  return age !== undefined && elapsed !== undefined && elapsed >= age
}

function isRealDirectory(path: string): boolean {
  return lstatSync(path, { throwIfNoEntry: false })?.isDirectory() === true && realpathSync(path) === path
}

function entries(path: string): string[] {
  return isRealDirectory(path) ? readdirSync(path).map((name) => join(path, name)) : []
}

function simulatorCaches(data: string, appCutoff?: number): string[] {
  const candidates = entries(join(data, 'tmp'))
  function wallpaper(path: string, depth: number) {
    if (depth === 0) return
    for (const child of entries(path)) {
      if (child.endsWith('/scratch/SnapshotCache.cachedb') && isRealDirectory(child)) candidates.push(child)
      else wallpaper(child, depth - 1)
    }
  }
  const root = join(data, 'Library/Application Support/PRBPosterExtensionDataStore')
  wallpaper(root, 13)
  if (appCutoff !== undefined) {
    for (const app of entries(join(data, 'Containers/Data/Application'))) {
      if (isRealDirectory(app) && idleTree(app, appCutoff)) {
        candidates.push(...entries(join(app, 'Library/Caches')), ...entries(join(app, 'tmp')))
      }
    }
  }
  return candidates
}

function idleTree(path: string, cutoff: number): boolean {
  const meta = lstatSync(path, { throwIfNoEntry: false })
  return meta !== undefined && meta.mtimeMs < cutoff &&
    (!meta.isDirectory() || readdirSync(path).every((name) => idleTree(join(path, name), cutoff)))
}

if (import.meta.main) {
  const result = resourceSweep({
    args: process.argv.slice(2),
    ctx: { loginHome: userInfo().homedir, platform: process.platform },
  })
  if (result.output) console.log(result.output)
}

const execResource = promisify(execFile)

async function resourceCommand([command, ...args]: [string, ...string[]], timeout: number) {
  const { stdout } = await execResource(command, args, { env: loginEnv, timeout, maxBuffer: 16 * 1024 * 1024 })
  return stdout
}

type Session = Pick<Awaited<ReturnType<StandingScriptInput['tm']['sessions']['show']>>,
  'state' | 'live' | 'local' | 'exited_at_ms' | 'last_state_change_ms'>
type LookupSession = (id: string) => Promise<Session | undefined>

export function endedBefore(record: Session | undefined, cutoff: number) {
  const exited = record?.exited_at_ms ?? record?.last_state_change_ms
  return record?.state === 'exited' && !record.live && exited != null && exited <= cutoff
}

const retryMs = 10 * 60_000

function pidClaimLive(owner: string) {
  const match = /^pid:([1-9]\d*)$/.exec(owner)
  if (!match || Number(match[1]) <= 1) return true
  const stat = spawnSync('/bin/ps', ['-p', match[1]!, '-o', 'stat='], { encoding: 'utf8', timeout: 2000 })
  if (stat.error) throw stat.error
  if (stat.status === 1 && !stat.stdout.trim()) return false
  if (stat.status !== 0 || !stat.stdout.trim()) throw new Error(`cannot verify ${owner}`)
  return !stat.stdout.trim().startsWith('Z')
}

export class ClaimedResources {
  private seenBooted = new Set<string>()
  private retry = new Map<string, number>()

  async tick(sample: ProcessSample, now: number, ctx: ScriptContext, session: LookupSession) {
    if (!sample.simulator_boots.length && !this.seenBooted.size && !sample.emulators.length) return
    const claims = simulatorClaims()
    const idle = new Set(sample.idle_sessions)
    const ended = (record: Session | undefined) => endedBefore(record, now - sample.ended_grace_ms)
    const ready = (key: string) => now >= (this.retry.get(key) ?? 0)
    const attempt = async (key: string, command: [string, ...string[]], timeout: number) => {
      try {
        await resourceCommand(command, timeout)
        console.log(`${key} completed`)
      } catch (error) {
        this.retry.set(key, now + retryMs)
        console.error(`${key}: ${error}`)
      }
    }

    for (const [key, at] of this.retry) if (now >= at) this.retry.delete(key)
    const byDevice = new Map<string, typeof claims>()
    for (const claim of claims) {
      const rows = byDevice.get(claim.udid)
      if (rows) rows.push(claim)
      else byDevice.set(claim.udid, [claim])
    }
    for (const udid of this.seenBooted) if (!byDevice.has(udid)) this.seenBooted.delete(udid)
    const lookAtIos = sample.simulator_boots.length > 0 || this.seenBooted.size > 0
    const devices = lookAtIos
      ? parseSimulatorDevices(await resourceCommand(['xcrun', 'simctl', 'list', 'devices', '--json'], simctlTimeout))
      : new Map<string, Device>()
    for (const [udid, device] of devices) if (device.state === 'Booted' && byDevice.has(udid)) this.seenBooted.add(udid)

    for (const { udid, boot_ms, owner } of sample.simulator_boots) {
      const device = devices.get(udid)
      if (device?.state !== 'Booted') continue
      const held = byDevice.get(udid) ?? []
      const record = owner ? await session(owner) : undefined
      const ownerEnded = ended(record)
      const abandoned = !owner && held.length > 0 && held.every(({ owner }) => !pidClaimLive(owner))
      if (!abandoned && !ownerEnded && !(owner && idle.has(owner))) continue
      // the native stop rechecks the boot, claims and attached processes under their lock.
      const dedicated = owner && ownerEnded && namedForSession(device.name, new Set([owner]))
        ? ['--dedicated-owner', owner] : []
      const key = `simulator stop ${udid}:${boot_ms}`
      if (ready(key)) await attempt(key, ['tm', '_resource-stop', 'simulator', udid, String(boot_ms),
        String(sample.ended_grace_ms), ...dedicated], 90_000)
    }

    const missing = [...this.seenBooted].filter((udid) => devices.get(udid)?.state === 'Shutdown')
    if (!missing.length && !sample.emulators.length) return
    const policy = JSON.parse(run(['tm', 'machine', 'policy', '--json'])) as {
      quiet_blocks_simulators?: boolean
      emulator_idle_minutes?: number
    }
    if (missing.length) {
      const window = policy.quiet_blocks_simulators
        ? JSON.parse(run(['tm', 'window', 'status', '--json'])) as { grants: { kind: string }[]; pending: { kind: string }[] }
        : undefined
      if (!window || ![...window.grants, ...window.pending].some(({ kind }) => kind === 'quiet')) {
        for (const udid of missing) {
          const key = `simulator keep ${udid}`
          if (!ready(key)) continue
          const owners = new Set(byDevice.get(udid)?.map(({ owner }) => owner))
          if (owners.size !== 1) continue
          const [owner] = owners
          if (!owner) continue
          const pid = owner.startsWith('pid:') ? owner.slice(4) : undefined
          if (pid ? !/^([1-9]\d*)$/.test(pid) || Number(pid) <= 1 || !pidClaimLive(owner)
            : !(await session(owner))?.live || idle.has(owner)) continue
          const script = process.env.SIM_CLAIM_SCRIPT ?? join(ctx.home, 'team-machine/scripts/sim-claim.sh')
          await attempt(key, ['bash', script, 'keep', udid, pid ? '--pid' : '--session', pid ?? owner], 90_000)
        }
      }
    }

    const idleMs = (policy.emulator_idle_minutes ?? 0) * 60_000
    if (idleMs <= 0) return
    for (const { serial, pid, started_ms, quiet_since_ms } of sample.emulators) {
      if (now - quiet_since_ms < idleMs) continue
      const held = byDevice.get(serial.toUpperCase()) ?? []
      const owner = held[0]?.owner
      if (!owner || owner.startsWith('pid:') || held.some((claim) => claim.owner !== owner)) continue
      const claimedAt = Math.max(...held.map((claim) => claim.claimedAt))
      if (now - claimedAt * 1000 < idleMs) continue
      const record = await session(owner)
      if (!record?.local || (!record.live && !ended(record))) continue
      const key = `emulator stop ${serial}:${started_ms}`
      if (ready(key)) await attempt(key, ['tm', '_resource-stop', 'emulator', serial, String(pid), String(started_ms),
        owner, String(claimedAt), String(sample.ended_grace_ms)], 20_000)
    }
  }
}
