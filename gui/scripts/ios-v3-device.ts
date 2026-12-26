import { execFileSync, spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { homedir, tmpdir } from 'node:os'
import { join } from 'node:path'
import { iosDirectBundleId } from '../app.config'
import { fetchPhoneCommits, isGitAncestor, macDeviceServiceExitCode, phoneDeviceUnavailable, phoneUnreachableExitCode, remoteHeads, unavailableExitCode } from './ios-v3-phone-paths'

export { iosDirectBundleId }
const deviceCooldownMs = 20 * 60_000
const scope = 'iphone-physical'
const staleExitCode = 76
const cooldownExitCode = 77
const inUseExitCode = 78
const pauseMs = 60_000
const longestHoldMs = 10 * 60_000
const deployDir = join(homedir(), 'Library', 'Application Support', 'Team Machine', 'iphone-deploy')
const attemptFile = (device: string) => join(deployDir, `${device.toLowerCase()}.timestamp`)
type InstallPins = readonly [
  frameworkRepo: string, frameworkBranch: string, frameworkSHA: string,
  appRepo: string, appBranch: string, appSHA: string,
]

function installAfter(device: string) {
  const last = attemptFile(device)
  const previousAttempt = existsSync(last) ? Number(readFileSync(last, 'utf8')) : 0
  if (!Number.isSafeInteger(previousAttempt) || previousAttempt < 0)
    throw new Error('Invalid iPhone deployment timestamp')
  return previousAttempt + deviceCooldownMs
}

// when the current stretch of touches and dictation began, from the app's own log
export function inUseSince(log: string, now: number) {
  const times: number[] = []
  for (const line of log.split('\n')) {
    const voice = line.includes('"name":"voice.')
    if (!voice && !line.includes('"name":"perf.one_profiler"')) continue
    try {
      const { tsMs, details } = JSON.parse(line)
      if (voice) times.push(tsMs)
      else for (const span of details?.spans ?? [])
        if (/^(?:tap|press|type|scroll|navigate)$/.test(span.kind)) times.push(span.startWallMs ?? details.startWallMs)
    } catch {}
  }
  let since = now
  for (const time of times.sort((a, b) => b - a)) {
    if (since - time >= pauseMs) break
    since = Math.min(since, time)
  }
  return since < now ? since : undefined
}

// an install closes the app, so it waits for a minute without a touch, at most ten minutes into one stretch of use.
function appInUse(device: string, bundle: string, app: string) {
  const copy = mkdtempSync(join(tmpdir(), 'phone-log-'))
  try {
    const log = join(copy, 'log.jsonl')
    execFileSync('xcrun', [
      'devicectl', 'device', 'copy', 'from', '--device', device, '--timeout', '15',
      '--domain-type', 'appDataContainer', '--domain-identifier', bundle,
      '--source', 'Documents/team-machine-diagnostics.jsonl', '--destination', log,
    ], { stdio: 'ignore', timeout: 20_000 })
    const now = Date.now()
    const since = inUseSince(readFileSync(log, 'utf8'), now)
    const ready = Math.max(statSync(app).ctimeMs, installAfter(device))
    return since !== undefined && now - Math.max(since, ready) < longestHoldMs
  } catch (error) {
    console.log(`Could not read whether the app is in use: ${error}`)
    return false
  } finally {
    rmSync(copy, { recursive: true, force: true })
  }
}

export async function installPreparedDevice(
  framework: string,
  app: string,
  device: string,
  { launch = false, rollback = false, pins }: { launch?: boolean; rollback?: boolean; pins?: InstallPins } = {},
) {
  const mode = rollback ? 'rollback' : launch ? 'launch' : 'install-only'
  const job = Bun.spawn([
    'tm', 'run', '--window', 'narrow', '--here', '--wait', '--param', `scope=${scope}`,
    '--wait-timeout', '15m', '--max', '3m', '--', process.execPath, '--no-env-file',
    import.meta.path, framework, app, device, mode, ...(pins ?? []),
  ], { stdin: 'inherit', stdout: 'inherit', stderr: 'inherit' })
  const status = await job.exited
  if (status === 75) return false
  if (status === phoneUnreachableExitCode) return 'unreachable'
  if (status === macDeviceServiceExitCode) return 'mac'
  if (status === staleExitCode) return 'stale'
  if (status === cooldownExitCode) return { retryAt: installAfter(device) }
  if (status === inUseExitCode) return { retryAt: Date.now() + 20_000 }
  if (status !== 0) throw new Error('iPhone deployment failed')
  return true
}

if (import.meta.main) {
  const [framework, app, device, mode, ...pins] = process.argv.slice(2)
  if (!framework || !app || !device || !/^(?:[0-9a-f]{8}-[0-9a-f]{16}|[0-9a-f]{40})$/i.test(device))
    throw new Error('Expected the framework checkout, signed app path and iPhone UDID')
  if (mode !== 'launch' && mode !== 'install-only' && mode !== 'rollback')
    throw new Error('Expected launch, install-only or rollback')
  const admission = spawnSync('tm', ['machine', 'grant', 'show', '--json'], { encoding: 'utf8' })
  const grant = admission.status === 0 ? JSON.parse(admission.stdout) : null
  if (grant?.kind !== 'heavy' || !grant.scopes?.includes(scope))
    throw new Error(`Physical deployment requires a Team Machine heavy window scoped to ${scope}`)
  const bundle = execFileSync('plutil', ['-extract', 'CFBundleIdentifier', 'raw', '-o', '-', join(app, 'Info.plist')], {
    encoding: 'utf8',
  }).trim()
  if (bundle !== iosDirectBundleId) throw new Error(`Expected the ${iosDirectBundleId} app`)

  if (mode !== 'rollback' && Date.now() < installAfter(device)) {
    console.log('iPhone deployment is in its 20-minute cooldown')
    process.exit(cooldownExitCode)
  }
  const unavailable = phoneDeviceUnavailable(device)
  if (unavailable) {
    console.log(unavailable === 'mac' ? "This Mac's CoreDeviceService is not answering" : 'iPhone is unavailable or locked')
    process.exit(unavailableExitCode(unavailable))
  }
  if (mode === 'install-only' && appInUse(device, bundle, app)) {
    console.log('Waiting for a pause: the iPhone app is in use')
    process.exit(inUseExitCode)
  }

  if (pins.length) {
    const [frameworkRepo, frameworkBranch, frameworkSHA, appRepo, appBranch, appSHA] = pins
    if (pins.length !== 6 || !frameworkRepo || !frameworkBranch || !appRepo || !appBranch ||
        ![frameworkSHA, appSHA].every((sha) => typeof sha === 'string' && /^[0-9a-f]{40}$/.test(sha))) {
      throw new Error('Expected the framework and app source refs for the prepared build')
    }
    const [[liveFramework], [liveApp]] = await Promise.all([
      remoteHeads(frameworkRepo, frameworkBranch),
      remoteHeads(appRepo, appBranch),
    ])
    await Promise.all([fetchPhoneCommits(frameworkRepo, frameworkSHA, liveFramework), fetchPhoneCommits(appRepo, appSHA, liveApp)])
    if (!isGitAncestor(frameworkRepo, liveFramework, frameworkSHA) || !isGitAncestor(appRepo, liveApp, appSHA)) {
      console.log(`Prepared iPhone sources are stale. Current refs are ${liveFramework} ${liveApp}`)
      process.exit(staleExitCode)
    }
    if (liveApp !== appSHA) console.log(`Prepared iPhone app remains current at Team Machine ${liveApp}`)
  }

  if (mode === 'launch') {
    const { deployIOSApp } = await import(join(framework, 'packages/one-v3/src/build/ios/iosDevice.ts'))
    await deployIOSApp(app, bundle, device)
  } else {
    execFileSync('xcrun', ['devicectl', 'device', 'install', 'app', '--device', device, '--timeout', '120', app], {
      stdio: 'inherit',
    })
  }
  // a failed install leaves the app half replaced, so only a finished one starts the cooldown.
  mkdirSync(deployDir, { recursive: true, mode: 0o700 })
  const last = attemptFile(device)
  writeFileSync(last + '.new', `${Date.now()}\n`, { mode: 0o600 })
  renameSync(last + '.new', last)
}
