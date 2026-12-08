import { execFile, execFileSync, spawnSync } from 'node:child_process'
import { createHash, randomUUID } from 'node:crypto'
import { closeSync, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, renameSync, rmSync, writeFileSync, writeSync } from 'node:fs'
import { dlopen, FFIType } from 'bun:ffi'
import { homedir } from 'node:os'
import { basename, isAbsolute, join } from 'node:path'
import { createInterface } from 'node:readline'
import { Readable } from 'node:stream'
import { promisify } from 'node:util'
import { fetchPhoneCommits } from './ios-v3-phone-paths.ts'

type PhoneSources = { frameworkSHA: string; appSHA: string }
type PhoneBuild = { number: string; device: string; profile: string; otaPublicKey: string; launchProfile: boolean }
type Job = PhoneSources & { workspace: string; build?: PhoneBuild; delivery?: string }
type Host = { label: string; disposition: string; score: number; local: boolean; reason: string }
type NativeInputs = { nativeSources?: string; nativeSurface?: string; nativeKey?: string }
type PhoneBuildReceipt = NativeInputs & { pair: string; number: string; otaPublicKey: string }

export const iosBundleId = 'dev.tamagui.agentbus.v3'
const phoneBuildDirectory = 'team-machine-iphone-builds'
const sshOptions = ['-o', 'BatchMode=yes', '-o', 'ConnectTimeout=5']
const quote = (value: string) => `'${value.replaceAll("'", "'\\''")}'`
const seconds = (since: number) => ((performance.now() - since) / 1000).toFixed(1)
const gitEnv = { ...process.env, GIT_TERMINAL_PROMPT: '0' }
const exec = promisify(execFile)

export async function checkoutPhoneSource(repo: string, tree: string, sha: string) {
  const head = existsSync(tree) ? spawnSync('git', ['rev-parse', '--verify', 'HEAD'], {
    cwd: tree, encoding: 'utf8', env: gitEnv,
  }) : undefined
  if (head?.status === 0 && head.stdout.trim() === sha) return
  await fetchPhoneCommits(repo, sha)
  if (head && head.status !== 0) {
    rmSync(tree, { recursive: true, force: true })
    execFileSync('git', ['worktree', 'prune'], { cwd: repo, env: gitEnv })
  }
  if (existsSync(tree)) {
    await exec('git', ['checkout', '--force', '--quiet', '--detach', sha], { cwd: tree, env: gitEnv })
  } else {
    await exec('git', ['worktree', 'add', '--quiet', '--detach', tree, sha], { cwd: repo, env: gitEnv })
  }
}

async function run(args: string[], cwd: string, env = process.env) {
  const status = await Bun.spawn(args, { cwd, env, stdout: 'inherit', stderr: 'inherit' }).exited
  if (status !== 0) throw new Error(`${args.slice(0, 3).join(' ')} exited with ${status}`)
}

async function installDependencies(cwd: string, framework: boolean) {
  const inputs = execFileSync('git', [
    'ls-files', '--stage', '-z', '--', 'bun.lock', 'bun.lockb', 'bunfig.toml',
    'package.json', ':(glob)**/package.json', 'patches', ...(framework ? [] : ['modules']),
  ], { cwd, env: gitEnv })
  const key = createHash('sha256').update(`${process.versions.bun}\0`).update(inputs).digest('hex')
  const receipt = join(cwd, 'node_modules', '.ios-v3-install')
  if (existsSync(receipt) && readFileSync(receipt, 'utf8') === key) return
  rmSync(receipt, { force: true })
  await run([process.execPath, 'install', '--frozen-lockfile', '--ignore-scripts'], cwd)
  mkdirSync(join(cwd, 'node_modules'), { recursive: true })
  writeFileSync(receipt, key)
}

function provisioningProfile(name: string) {
  return join(homedir(), 'Library/Developer/Xcode/UserData/Provisioning Profiles', name)
}

async function runJob(job: Job) {
  const policy = JSON.parse(execFileSync('tm', ['machine', 'policy', '--json'], { encoding: 'utf8' }))
  const root = join(policy.heavy_data_dir ?? join(homedir(), 'builders'), phoneBuildDirectory, job.workspace)
  mkdirSync(root, { recursive: true, mode: 0o700 })
  const lock = openSync(join(root, 'job.lock'), 'a')
  const libc = dlopen(process.platform === 'darwin' ? '/usr/lib/libSystem.B.dylib' : 'libc.so.6', {
    flock: { args: [FFIType.i32, FFIType.i32], returns: FFIType.i32 },
  })
  try {
    if (libc.symbols.flock(lock, 2 | 4) !== 0) process.exit(75)
    const started = performance.now()
    const framework = join(root, 'framework')
    const app = join(root, 'app')
    const gui = join(app, 'gui')
    console.log(`Phone sources on ${policy.label}: ${job.frameworkSHA} ${job.appSHA}`)
    try {
      await Promise.all([
        checkoutPhoneSource(join(homedir(), 'contrast'), framework, job.frameworkSHA),
        checkoutPhoneSource(join(homedir(), 'team-machine'), app, job.appSHA),
      ])
    } catch (error) {
      if (!(error instanceof Error && 'killed' in error && error.killed)) throw error
      console.error('Phone source fetch on ' + policy.label + ' timed out: ' + error.message)
      process.exit(75)
    }
    await Promise.all([installDependencies(framework, true), installDependencies(gui, false)])
    const environment = { ...process.env, ONE_V3_ROOT: framework, MISE_TRUSTED_CONFIG_PATHS: `${framework}:${app}` }
    if (!job.build) {
      await run([process.execPath, 'scripts/typecheck-one-ui.ts', framework, '--ios'], gui, environment)
      console.log(`Phone Linux generate and typecheck on ${policy.label}: ${seconds(started)}s`)
      return
    }

    const { number, device, profile, otaPublicKey, launchProfile } = job.build
    Object.assign(process.env, environment, {
      TM_IOS_DIRECT_INSTALL: '1', TM_ONE_STANDALONE_IOS: '1', VITE_TM_PROFILE_TELEMETRY: '1',
      VITE_TM_PROFILE_LAUNCH: launchProfile ? '1' : '0', ...(otaPublicKey && { ONE_UPDATES_PUBLIC_KEY: otaPublicKey }),
    })
    const { ensureGuiNativeInstall } = await import(join(gui, 'scripts/ensure-gui-native-install.ts'))
    ensureGuiNativeInstall(gui)
    const cache = join(framework, 'packages/peach-engine/core-abi/closure/ios-native-link-cache.ts')
    const nativeSources = existsSync(cache) ? (await import(cache)).iosNativeSourceKey(framework, gui) as string | undefined : undefined
    const surface = nativeSources && otaPublicKey ? await import(join(gui, 'scripts/native-surface.ts')) : undefined
    const nativeSurface: string | undefined = surface && (await surface.nativeSurface()).fingerprint
    const nativeKey = nativeSources && nativeSurface
      ? createHash('sha256').update(nativeSources).update(nativeSurface).digest('hex').slice(0, 24) : undefined
    const nativeRuntimeVersion = surface && `${surface.readRuntimeVersion()}-${nativeKey}-v3-direct`
    const output = join(root, 'native')
    const nativeStarted = performance.now()
    await run([
      process.execPath, 'run', 'ios:release:v3', '--out', output, '--build-number', number,
      '--install-device', device, '--provisioning-profile', provisioningProfile(profile), '--prepare-device',
    ], gui, { ...process.env, TM_IOS_DIRECT_NATIVE_KEY: nativeKey ?? '' })
    console.log(`Phone native build and sign on ${policy.label}: ${seconds(nativeStarted)}s`)

    const signed = join(output, `${iosBundleId}.app`)
    const plist = join(signed, 'Info.plist')
    if (plistValue(plist, 'CFBundleVersion') !== number || (nativeRuntimeVersion &&
        (plistValue(plist, 'OneUpdatesRuntimeVersion') !== nativeRuntimeVersion || plistValue(plist, 'OneUpdatesPublicKey') !== otaPublicKey))) {
      throw new Error('Prepared iPhone app has an unexpected build number or OTA runtime')
    }
    const smokeStarted = performance.now()
    await run(
      [process.execPath, '--no-env-file', 'scripts/ios-v3-boot-smoke.ts', join(root, 'simulator')],
      gui,
      {
        ...process.env,
        ...environment,
        TM_BOOT_SMOKE_NO_WINDOW: '1',
        PATH: `/opt/homebrew/bin:${process.env.PATH ?? ''}`,
      },
    )
    console.log(`Phone boot smoke on ${policy.label}: ${seconds(smokeStarted)}s`)
    const delivery = join(root, `delivery-${job.delivery}`)
    mkdirSync(join(delivery, 'ios'), { recursive: true })
    try {
      execFileSync('/bin/cp', ['-cRp', signed, delivery])
      const uuid = execFileSync('dwarfdump', ['--uuid', join(signed, 'PeachCoreHost')], { encoding: 'utf8' })
        .match(/UUID: ([0-9A-F-]{36})/i)?.[1]?.toUpperCase()
      for (const name of [`OneJavaScriptSourceMaps-${uuid}.json`, `OneNativeSymbols-${uuid}.dSYM`]) {
        const path = join(output, 'ios', name)
        if (existsSync(path)) execFileSync('/bin/cp', ['-cRp', path, join(delivery, 'ios')])
      }
      const receipt: PhoneBuildReceipt = { pair: `${job.frameworkSHA} ${job.appSHA}${launchProfile ? ' launch-profile' : ''}`, number, otaPublicKey, nativeSources, nativeSurface, nativeKey }
      writeFileSync(join(delivery, 'receipt.json'), JSON.stringify(receipt))
    } catch (error) {
      rmSync(delivery, { recursive: true, force: true })
      throw error
    }
    console.log(`Phone Mac preparation on ${policy.label}: ${seconds(started)}s`)
    console.log(`Phone delivery directory: ${delivery}`)
  } finally {
    closeSync(lock)
    libc.close()
  }
}

export function plistValue(plist: string, key: string) {
  const value = spawnSync('plutil', ['-extract', key, 'raw', '-o', '-', plist], { encoding: 'utf8' })
  return value.status === 0 ? value.stdout.trim() : undefined
}

export function readPhoneBuild(directory: string, pair: string, number: string, otaPublicKey: string): PhoneBuildReceipt | undefined {
  const receipt = join(directory, 'receipt.json')
  if (!existsSync(receipt)) return
  const value: PhoneBuildReceipt = JSON.parse(readFileSync(receipt, 'utf8'))
  if (value.pair === pair && value.number === number && value.otaPublicKey === otaPublicKey &&
      plistValue(join(directory, `${iosBundleId}.app`, 'Info.plist'), 'CFBundleVersion') === number) return value
}

export async function placePhoneJob(sources: PhoneSources, stateDir: string, log: number, build?: PhoneBuild) {
  if (![sources.frameworkSHA, sources.appSHA].every((sha) => /^[0-9a-f]{40}$/.test(sha)))
    throw new Error('Phone jobs require full app and framework commit IDs')
  const place = (...args: string[]) => {
    const placement = spawnSync('tm', ['machine', 'place', '--json', '--cores', '2', ...args], { encoding: 'utf8', timeout: 15_000 })
    if (placement.status !== 0 && placement.status !== 75) {
      throw placement.error ?? new Error('Could not place phone job: ' + placement.stderr.trim())
    }
    return JSON.parse(placement.stdout) as Host[]
  }
  // a host without a GPU is `never` under `--gpu`; the rest are the Macs, and the typecheck-only job runs on every other host
  const macs = place('--gpu').filter(({ disposition }) => disposition !== 'never').map(({ label }) => label)
  const eligible = place(...(build ? ['--min-os', '26'] : [])).filter(
    (host) => !host.local && macs.includes(host.label) === Boolean(build),
  )
  const admitted = eligible.filter(({ disposition }) => disposition === 'admit')
  for (const { label, disposition, reason } of eligible)
    if (disposition !== 'admit') writeSync(log, `Phone placement skipped ${label}: ${reason}\n`)
  if (!admitted.length) return false
  const bundle = await Bun.build({ entrypoints: [import.meta.path], target: 'bun' })
  if (!bundle.success) throw new AggregateError(bundle.logs, 'Cannot bundle the phone job')
  const code = await bundle.outputs[0]!.text()
  const workspace = createHash('sha256').update(stateDir).digest('hex').slice(0, 16)
  const remoteBuild = build && { ...build, profile: basename(build.profile) }
  for (const host of admitted) {
    const cores = build ? Math.min(6, Math.floor(host.score)) : 2
    if (remoteBuild) {
      const profile = 'test -r "$HOME/Library/Developer/Xcode/UserData/Provisioning Profiles/"' + quote(remoteBuild.profile)
      // a host that never built the phone app compiles every native dependency, which outlasts the job deadline.
      const warm = [
        'PATH="$HOME/.local/bin:/opt/homebrew/bin:$PATH"',
        'data=$(tm machine policy --json | jq -r ".heavy_data_dir // empty")',
        'root="${data:-$HOME/builders}/' + phoneBuildDirectory + '/' + workspace + '"',
        'test -x "$root/native/ios/PeachReactHost.app/PeachCoreHost"',
      ].map((step) => ' && ' + step).join('')
      if (spawnSync('ssh', [...sshOptions, host.label, profile + warm], {
        stdio: 'ignore', timeout: 6_000,
      }).status !== 0) {
        writeSync(log, 'Phone placement skipped ' + host.label + ': requires a provisioning profile and a previous phone build\n')
        continue
      }
    }
    const delivery = build && randomUUID()
    const job: Job = { ...sources, workspace, build: remoteBuild, delivery }
    const started = performance.now()
    writeSync(log, `Phone placement selected ${host.label} for ${build ? 'native build and sign' : 'generate and typecheck'} (${cores} cores)\n`)
    const child = Bun.spawn([
      'tm', 'run', '--machine', host.label, '--cwd', '/', '--window', 'heavy', '--cores', String(cores),
      '--param', 'wait=false', '--wait', '--wait-timeout', build ? '40m' : '10m', '--stdin', '--',
      'bun', '--no-env-file', 'run', '-', JSON.stringify(job),
    ], { stdin: Buffer.from(code), stdout: 'pipe', stderr: log })
    const marker = 'Phone delivery directory: '
    let remote: string | undefined
    const lines = createInterface({ input: Readable.from(child.stdout), crlfDelay: Infinity })
    for await (const line of lines) {
      writeSync(log, line + '\n')
      if (line.startsWith(marker)) remote = line.slice(marker.length)
    }
    const status = await child.exited
    if (status === 75 || status === 69) continue
    if (status !== 0) throw new Error(`Phone job on ${host.label} exited with ${status}`)
    writeSync(log, `Phone ${build ? 'Mac' : 'Linux'} job on ${host.label}, including admission: ${seconds(started)}s\n`)
    if (!build) return true

    if (!remote || !isAbsolute(remote) || !remote.endsWith(`/delivery-${delivery}`)) throw new Error(`Missing phone artifacts on ${host.label}`)
    const copiedAt = performance.now()
    const staged = mkdtempSync(join(stateDir, '.phone-build-'))
    const prepared = join(stateDir, 'prepared', build.number)
    try {
      const copy = Bun.spawn([
        'rsync', '-az', '--compress-level=1', '-e', `ssh ${sshOptions.join(' ')}`, '--', `${host.label}:${quote(remote + '/')}`, `${staged}/`,
      ], { stdout: log, stderr: log })
      if (await copy.exited !== 0) throw new Error(`Could not copy the phone build from ${host.label}`)
      const pair = `${sources.frameworkSHA} ${sources.appSHA}${build.launchProfile ? ' launch-profile' : ''}`
      if (!readPhoneBuild(staged, pair, build.number, build.otaPublicKey)) throw new Error('Phone build receipt does not match the requested sources')
      execFileSync('codesign', ['--verify', '--deep', '--strict', join(staged, `${iosBundleId}.app`)])
      mkdirSync(join(stateDir, 'prepared'), { recursive: true })
      rmSync(prepared, { recursive: true, force: true })
      renameSync(staged, prepared)
      writeSync(log, `Phone artifact copy from ${host.label}: ${seconds(copiedAt)}s\n`)
    } finally {
      rmSync(staged, { recursive: true, force: true })
      spawnSync('ssh', [...sshOptions, host.label, `rm -rf -- ${quote(remote)}`], { stdio: ['ignore', log, log], timeout: 10_000 })
    }
    return true
  }
  return false
}

if (import.meta.main) await runJob(JSON.parse(process.argv[2]!))
