import { spawnSync } from 'node:child_process'
import {
  appendFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { type ScriptContext, type HookScript } from 'team-machine'

const LOG_ROTATE_BYTES = 5 * 1024 * 1024
const LOCK_STALE_MS = 20 * 60 * 1000
const SWEEP_TIMEOUT_MS = 840_000

function freeSpaceUnderFloor(ctx: ScriptContext): boolean {
  const policyRes = spawnSync('tm', ['machine', 'policy', '--json'], {
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'ignore'],
  })
  let heavyDataDir: string | null = null
  let floorGib = 40
  if (policyRes.status === 0 && policyRes.stdout) {
    try {
      const policy = JSON.parse(policyRes.stdout)
      if (typeof policy?.heavy_data_dir === 'string' && policy.heavy_data_dir.trim()) {
        heavyDataDir = policy.heavy_data_dir.trim()
      }
      if (typeof policy?.maintenance_free_disk_gib === 'number' && policy.maintenance_free_disk_gib > 0) {
        floorGib = policy.maintenance_free_disk_gib
      }
    } catch {
      // fall back to default floor on loginHome
    }
  }
  const targets = heavyDataDir ? [ctx.loginHome, heavyDataDir] : [ctx.loginHome]
  const df = spawnSync('df', ['-k', ...targets], {
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'ignore'],
  })
  if (df.status !== 0 || !df.stdout) return false
  const availKbs = df.stdout
    .trim()
    .split('\n')
    .slice(1)
    .map((line) => Number(line.trim().split(/\s+/)[3]))
    .filter((value) => Number.isFinite(value))
  if (availKbs.length === 0) return false
  const minKb = Math.min(...availKbs)
  return minKb < floorGib * 1024 * 1024
}

function pidAlive(pid: number): boolean {
  if (!Number.isInteger(pid) || pid <= 0) return false
  try {
    process.kill(pid, 0)
    return true
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === 'EPERM'
  }
}

function tryAcquireLock(lockDir: string): boolean {
  const pidFile = join(lockDir, 'pid')
  try {
    mkdirSync(lockDir)
    writeFileSync(pidFile, `${process.pid}\n`)
    return true
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== 'EEXIST') throw error
    try {
      const ageMs = Date.now() - statSync(lockDir).mtimeMs
      let stale = ageMs > LOCK_STALE_MS
      if (!stale && existsSync(pidFile)) {
        const holder = Number(readFileSync(pidFile, 'utf8').trim())
        if (!pidAlive(holder)) stale = true
      }
      if (stale) {
        rmSync(lockDir, { recursive: true, force: true })
        mkdirSync(lockDir)
        writeFileSync(pidFile, `${process.pid}\n`)
        return true
      }
    } catch {
      // raced another process
    }
    return false
  }
}

export default (({ args, ctx }) => {
  const lowFreeOnly = args.includes('--low-free-only')
  const useAdmission = args.includes('--maintenance-admission')

  const dryRun = args.includes('--dry-run')
  if (lowFreeOnly && !dryRun && !freeSpaceUnderFloor(ctx)) {
    return
  }

  const script = fileURLToPath(new URL('./resource-sweep.ts', import.meta.url))
  const sweepArgs = args.filter((arg) => arg !== '--maintenance-admission' && arg !== '--low-free-only')
  if (dryRun) {
    const result = spawnSync(process.execPath, [script, ...sweepArgs], { encoding: 'utf8', timeout: SWEEP_TIMEOUT_MS })
    if (result.error) throw result.error
    if (result.status !== 0) throw new Error(result.stderr.trim() || 'resource sweep preview failed')
    return { output: result.stdout.trim() }
  }

  const logsDir = join(ctx.stateDir, 'logs')
  mkdirSync(logsDir, { recursive: true })
  const logPath = join(logsDir, 'disk-storage-sweep.log')
  if (existsSync(logPath)) {
    try {
      if (statSync(logPath).size > LOG_ROTATE_BYTES) {
        renameSync(logPath, `${logPath}.1`)
      }
    } catch {
      // best effort rotation
    }
  }

  const lockDir = join(ctx.stateDir, 'disk-sweep.lock.d')
  if (!tryAcquireLock(lockDir)) {
    return
  }

  try {
    const innerCmd: string[] = ['nice', '-n', '19']
    if (ctx.platform === 'darwin' && !lowFreeOnly) {
      innerCmd.push('taskpolicy', '-d', 'throttle')
    }
    innerCmd.push(process.execPath, script, ...sweepArgs)

    const admissionScript = join(ctx.stateDir, 'config/scripts/admission/maintenance-admission.ts')
    const argv =
      useAdmission && existsSync(admissionScript)
        ? ['bun', admissionScript, '--defer-ok', '--wait', '600', '--', ...innerCmd]
        : innerCmd

    const [cmd, ...cmdArgs] = argv
    const result = spawnSync(cmd!, cmdArgs, {
      encoding: 'utf8',
      timeout: SWEEP_TIMEOUT_MS,
      stdio: ['ignore', 'pipe', 'pipe'],
    })
    const output = `${result.stdout ?? ''}${result.stderr ?? ''}`
    if (output) appendFileSync(logPath, output)

    if (result.error && (result.error as NodeJS.ErrnoException).code === 'ETIMEDOUT') {
      return lowFreeOnly
        ? (() => {
            throw new Error(`disk sweep timed out after ${SWEEP_TIMEOUT_MS / 1000}s`)
          })()
        : undefined
    }
    const status = result.status ?? 1
    if (status === 0) return
    if (status === 75 && !lowFreeOnly) return { deferred: true }
    if ((status === 142 || status === 143) && !lowFreeOnly) return

    const tail = existsSync(logPath)
      ? readFileSync(logPath, 'utf8').trimEnd().split('\n').slice(-8).join('\n')
      : output.trimEnd().split('\n').slice(-8).join('\n')
    throw new Error(tail || `disk storage sweep exited ${status}`)
  } finally {
    try {
      rmSync(lockDir, { recursive: true, force: true })
    } catch {
      // best effort
    }
  }
}) satisfies HookScript
