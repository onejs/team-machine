import { execFile, execFileSync, spawnSync } from 'node:child_process'
import { createHash, randomUUID } from 'node:crypto'
import { closeSync, existsSync, mkdirSync, mkdtempSync, openSync, readdirSync, readFileSync, realpathSync, renameSync, rmSync, statSync, writeFileSync, writeSync } from 'node:fs'
import { dlopen, FFIType } from 'bun:ffi'
import { homedir } from 'node:os'
import { basename, isAbsolute, join } from 'node:path'
import { createInterface } from 'node:readline'
import { Readable } from 'node:stream'
import { promisify } from 'node:util'
import { fetchPhoneCommits } from './ios-v3-phone-paths.ts'

type PhoneSources = { frameworkSHA: string; appSHA: string }
type PhoneBuild = { number: string; device: string; profile: string; otaPublicKey: string; launchProfile: boolean; coldSkia?: boolean }
type Job = PhoneSources & { workspace: string; build?: PhoneBuild; delivery?: string }
type Host = { label: string; disposition: string; score: number | null; local: boolean; reason: string; minimum_free_disk_gib: number }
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

// a reboot relocks a host's dedicated signing keychain, and codesign then waits on a GUI prompt nobody sees
// every call takes the password on the command line and fails on a wrong one; a check that can
// prompt (show-keychain-info on a locked keychain in a GUI session) holds securityd for the whole host
function unlockSigningKeychains() {
  // only the signing keychains codesign searches; a stale copy outside the list is never touched
  const keychains = execFileSync('security', ['list-keychains', '-d', 'user'], { encoding: 'utf8' })
    .split('\n')
    .map((line) => line.trim().replace(/^"|"$/g, ''))
    .filter((path) => /\/tm-signing[^/]*\.keychain-db$/.test(path))
  if (!keychains.length) return
  const pass = readFileSync(join(homedir(), '.tm-signing/pass'), 'utf8').trim()
  // the password stays out of every error, so a failure never writes it to a build log
  const security = (args: string[], what: string) => {
    try {
      execFileSync('security', args, { stdio: 'ignore' })
    } catch {
      throw new Error(`security ${what} failed for ${args.at(-1)}`)
    }
  }
  for (const keychain of keychains) {
    security(['unlock-keychain', '-p', pass, keychain], 'unlock-keychain')
    security(['set-keychain-settings', keychain], 'set-keychain-settings')
    // codesign may use the key without asking
    security(['set-key-partition-list', '-S', 'apple-tool:,apple:,codesign:', '-s', '-k', pass, keychain], 'set-key-partition-list')
  }
}

export async function oneFramework(dev: boolean) {
  const root = process.env.ONE_V3_ROOT
  if (!root) throw new Error('Set ONE_V3_ROOT to the One v3 checkout')
  const framework = realpathSync(root)
  // leave a developer's full Contrast install alone. a bare pin only needs the locked packages.
  if (dev) await installDependencies(framework, 'dev')
  return framework
}

async function installDependencies(cwd: string, target: 'app' | 'framework' | 'dev') {
  const modules = join(cwd, 'node_modules')
  const receipt = join(modules, '.ios-v3-install')
  if (target === 'dev' && existsSync(modules) && !existsSync(receipt)) return
  const inputs = execFileSync('git', [
    'ls-files', '--stage', '-z', '--', 'bun.lock', 'bun.lockb', 'bunfig.toml',
    'package.json', ':(glob)**/package.json', 'patches', ...(target === 'app' ? ['modules'] : []),
  ], { cwd, env: gitEnv })
  const key = createHash('sha256').update(`${process.versions.bun}\0`).update(inputs).digest('hex')
  if (existsSync(receipt) && readFileSync(receipt, 'utf8') === key) return
  mkdirSync(modules, { recursive: true })
  writeFileSync(receipt, '')
  await run([process.execPath, 'install', '--frozen-lockfile', '--ignore-scripts'], cwd)
  writeFileSync(receipt, key)
}

function provisioningProfile(name: string) {
  return join(homedir(), 'Library/Developer/Xcode/UserData/Provisioning Profiles', name)
}

// keep each map with its symbols, including a reused build with an older timestamp.
export function pruneBuildSymbols(iosOut: string, current?: string) {
  if (!existsSync(iosOut)) return
  const builds = new Map<string, { modified: number; paths: string[] }>()
  for (const entry of readdirSync(iosOut, { withFileTypes: true })) {
    const match = entry.isFile() ? /^OneJavaScriptSourceMaps-(.+)\.json$/.exec(entry.name)
      : entry.isDirectory() && /^OneNativeSymbols-(.+)\.dSYM$/.exec(entry.name)
    const uuid = match && match[1]?.toUpperCase()
    if (!uuid || !/^[0-9A-F]{8}(?:-[0-9A-F]{4}){3}-[0-9A-F]{12}$/.test(uuid)) continue
    const path = join(iosOut, entry.name)
    const build = builds.get(uuid) ?? { modified: 0, paths: [] }
    build.modified = Math.max(build.modified, statSync(path).mtimeMs)
    build.paths.push(path)
    builds.set(uuid, build)
  }
  const stale = [...builds].sort((a, b) => b[1].modified - a[1].modified).slice(15).filter(([uuid]) => uuid !== current)
  if (!stale.length) return
  // retire them in one rename each; disk-cleanup's paced drain deletes the retired directory under the
  // volume lock, holds and transfer turns (ops/disk.yaml retired preset).
  const retired = join(iosOut, `.tm-retired-cache-${randomUUID()}`)
  mkdirSync(retired)
  for (const [, build] of stale) for (const path of build.paths) renameSync(path, join(retired, basename(path)))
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
    await Promise.all([installDependencies(framework, 'framework'), installDependencies(gui, 'app')])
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
    unlockSigningKeychains()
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
    const smoke = await Bun.spawn([process.execPath, '--no-env-file', 'scripts/ios-v3-boot-smoke.ts', join(root, 'simulator')], {
      cwd: gui, stdout: 'inherit', stderr: 'inherit',
      env: {
        ...process.env,
        ...environment,
        TM_BOOT_SMOKE_NO_WINDOW: '1',
        // let the ~2m phone-build boot smoke go one over the simulator cap so two active test runs never discard a finished build.
        ...(Number.isInteger(policy.simulators) && policy.simulators > 0 && { SIM_CLAIM_MAX: String(policy.simulators + 1) }),
        PATH: `/opt/homebrew/bin:${process.env.PATH ?? ''}`,
      },
    }).exited
    if (smoke === 75) process.exit(75)
    if (smoke !== 0) throw new Error(`Phone boot smoke exited with ${smoke}`)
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
      try {
        pruneBuildSymbols(join(output, 'ios'), uuid)
        // the boot smoke's simulator build writes a map and symbols per image too.
        pruneBuildSymbols(join(root, 'simulator', 'ios-simulator'))
      } catch (error) {
        console.warn('Phone builder retained old symbols:', error)
      }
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
    // a machine too loaded to answer has no host to offer yet
    if (placement.error && 'code' in placement.error && placement.error.code === 'ETIMEDOUT') {
      writeSync(log, 'Phone placement timed out\n')
      return []
    }
    if (placement.status !== 0 && placement.status !== 75) {
      throw placement.error ?? new Error('Could not place phone job: ' + placement.stderr.trim())
    }
    return JSON.parse(placement.stdout) as Host[]
  }
  // a host without a GPU is `never` under `--gpu`; the rest are the Macs, and the typecheck-only job runs on every other host
  const macs = new Map(place('--gpu').filter(({ disposition }) => disposition !== 'never')
    .map(host => [host.label, host.minimum_free_disk_gib]))
  // a native build writes ~10 GiB of outputs and symbols; a Mac near its 20 GiB heavy floor runs every phase 2-5x slower.
  const eligible = place(...(build ? ['--min-os', '26', '--min-free-disk-gib', '30'] : [])).filter(
    (host) => !host.local && macs.has(host.label) === Boolean(build),
  )
  // place ranks free hosts first. queue only where the grant itself enforces the native disk floor. the typecheck
  // takes seconds in a narrow window, so a builder whose heavy slots are all held still takes it.
  const candidates = eligible.filter(({ label, disposition, reason }) => {
    if (disposition === 'admit' || (disposition === 'wait' && (!build || (macs.get(label) ?? 0) >= 30))) return true
    writeSync(log, `Phone placement skipped ${label}: ${reason}\n`)
    return false
  })
  if (!candidates.length) return false
  const bundle = await Bun.build({ entrypoints: [import.meta.path], target: 'bun' })
  if (!bundle.success) throw new AggregateError(bundle.logs, 'Cannot bundle the phone job')
  const code = await bundle.outputs[0]!.text()
  const workspace = createHash('sha256').update(stateDir).digest('hex').slice(0, 16)
  const remoteBuild = build && { ...build, profile: basename(build.profile) }
  const ordered: { host: (typeof candidates)[number]; busySims?: string }[] = []
  if (remoteBuild) {
    const busySims: typeof ordered = []
    for (const host of candidates) {
      const profile = 'test -r "$HOME/Library/Developer/Xcode/UserData/Provisioning Profiles/"' + quote(remoteBuild.profile)
      // a host that never built the phone app compiles every native dependency, which outlasts the job deadline.
      // prefer a Mac with a free simulator, but fall back to one whose simulators are busy: boot smoke runs at the end and wait-claims one.
      const preflight = [
        'PATH="$HOME/.local/bin:/opt/homebrew/bin:$PATH"',
        'policy=$(tm machine policy --json)',
        'data=$(printf "%s" "$policy" | jq -r ".heavy_data_dir // empty")',
        'root="${data:-$HOME/builders}/' + phoneBuildDirectory + '/' + workspace + '"',
        'test -x "$root/native/ios/PeachReactHost.app/PeachCoreHost"',
        'sims=$(printf "%s" "$policy" | jq -r ".simulators // empty")',
        'if [ -n "$sims" ] && [ "$sims" -gt 0 ] 2>/dev/null; then held=$("$HOME/team-machine/scripts/sim-claim.sh" list 2>/dev/null | awk \'tolower($1)=="[live]" && $2 ~ /^[0-9a-fA-F-]{36}$/ { seen[toupper($2)]=1 } END { print length(seen) + 0 }\'); if [ "$held" -ge "$sims" ]; then printf "%s/%s" "$held" "$sims"; exit 21; fi; fi',
      ].map((step) => ' && ' + step).join('')
      const probe = spawnSync('ssh', [...sshOptions, host.label, profile + preflight], {
        encoding: 'utf8', timeout: 6_000,
      })
      if (probe.status === 21) {
        busySims.push({ host, busySims: probe.stdout.trim() })
        continue
      }
      if (probe.status !== 0) {
        writeSync(log, 'Phone placement skipped ' + host.label + ': requires a provisioning profile and a previous phone build\n')
        continue
      }
      ordered.push({ host })
    }
    ordered.push(...busySims)
  } else {
    for (const host of candidates) ordered.push({ host })
  }
  for (const { host, busySims } of ordered) {
    const cores = build
      ? build.coldSkia
        ? Math.min(12, Math.max(8, Math.floor(host.score ?? 8)))
        : Math.min(6, Math.floor(host.score ?? 2))
      : 2
    if (busySims) {
      writeSync(log, `Phone placement falling back to ${host.label} with ${busySims} iOS simulators claimed (boot smoke will wait-claim after build)\n`)
    }
    const delivery = build && randomUUID()
    const job: Job = { ...sources, workspace, build: remoteBuild, delivery }
    const started = performance.now()
    writeSync(log, `Phone placement selected ${host.label} for ${build ? 'native build and sign' : 'generate and typecheck'} (${cores} cores${build?.coldSkia ? ', cold Skia' : ''})\n`)
    const child = Bun.spawn([
      'tm', 'run', '--machine', host.label, '--cwd', '/', '--window', build ? 'heavy' : 'narrow', '--cores', String(cores),
      // a cold build on two cores compiles every Swift file for the phone and again for the boot smoke: about 55 minutes.
      // new Skia sources whose archive is not published yet add about 20 more for each.
      '--wait', '--wait-timeout', build ? '5m' : '1m', '--max', build ? '100m' : '10m',
      ...(build ? ['--param', 'profile=phone-build'] : []), '--stdin', '--',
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
    if (status === 75 || status === 69) {
      writeSync(log, `Phone placement deferred on ${host.label} (exit ${status}): ${seconds(started)}s\n`)
      continue
    }
    if (status !== 0) throw new Error(`Phone job on ${host.label} exited with ${status}`)
    writeSync(log, `Phone ${build ? 'Mac' : 'Linux'} job on ${host.label}, including admission: ${seconds(started)}s\n`)
    if (!build) return true

    if (!remote || !isAbsolute(remote) || !remote.endsWith(`/delivery-${delivery}`)) throw new Error(`Missing phone artifacts on ${host.label}`)
    const copiedAt = performance.now()
    const staged = mkdtempSync(join(stateDir, '.phone-build-'))
    const prepared = join(stateDir, 'prepared', build.number)
    try {
      // a revoked disk can spin the sender without closing ssh. bound it independently of the receiver.
      const copy = Bun.spawn([
        '/usr/bin/timeout', '-k', '5', '315', 'rsync', '-az', '--compress-level=1',
        '--rsync-path=/usr/bin/timeout -k 5 300 rsync', '-e', `ssh ${sshOptions.join(' ')}`,
        '--', `${host.label}:${quote(remote + '/')}`, `${staged}/`,
      ], { stdout: log, stderr: log })
      const code = await copy.exited
      if (code !== 0) throw new Error(`Could not copy the phone build from ${host.label} (rsync exit ${code}, ${seconds(copiedAt)}s)`)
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
