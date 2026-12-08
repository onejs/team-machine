import { execFileSync, spawnSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'

type Candidate = {
  simulatorApp?: string
  id: string
  bundleIdentifier: string
  runtimeVersion: string
  publicKey: string
  manifest: Buffer
  signature: Buffer
  source: Buffer
  assets: { path: string; bytes: Buffer }[]
}

const gui = dirname(import.meta.dir)
const run = (command: string, args: string[], timeout = 30_000, env = process.env) =>
  execFileSync(command, args, { cwd: gui, encoding: 'utf8', timeout, env }).trim()

export async function bootPhoneSimulator(candidate?: Candidate, simulatorOut?: string, compiled = false) {
  const framework = process.env.ONE_V3_ROOT
  if (!framework) throw new Error('Set ONE_V3_ROOT to the release checkout')
  const temp = mkdtempSync(join(tmpdir(), 'team-machine-phone-boot-'))
  const out = simulatorOut ?? temp
  const claim = join(gui, '../scripts/sim-claim.sh')
  const owner = ['--pid', String(process.pid)]
  let sim: string | undefined
  let bundle: string | undefined
  let installed = false
  try {
    const app = join(out, 'ios-simulator/PeachReactHost.app')
    if (candidate?.simulatorApp) {
      mkdirSync(dirname(app), { recursive: true })
      run('ditto', [candidate.simulatorApp, app])
    } else if (!compiled) {
      const buildArgs = [
        process.execPath, '--no-env-file', 'scripts/ios-v3.ts', 'ios-simulator', '--dev', '--out', out,
      ]
      if (process.env.TM_BOOT_SMOKE_NO_WINDOW === '1') {
        execFileSync(buildArgs[0]!, buildArgs.slice(1), { cwd: gui, stdio: 'inherit' })
      } else {
        execFileSync('tm', [
          'run', '--here', '--window', 'heavy', '--cores', '4', '--wait', '--wait-timeout', '12m', '--',
          ...buildArgs,
        ], { cwd: gui, stdio: 'inherit' })
      }
    }
    const plist = join(app, 'Info.plist')
    if (candidate) {
      const keys = {
        CFBundleIdentifier: candidate.bundleIdentifier,
        OneUpdatesRuntimeVersion: candidate.runtimeVersion,
        OneUpdatesPublicKey: candidate.publicKey,
        OneUpdatesURL: 'http://127.0.0.1:9',
        OneUpdatesEmbeddedId: 'embedded',
        OneUpdatesEmbeddedCreatedAt: '1970-01-01T00:00:00.000Z',
      }
      for (const [key, value] of Object.entries(keys)) {
        run('plutil', ['-replace', key, '-string', value, plist])
      }
      run('codesign', ['-f', '-s', '-', '--deep', app])
    }
    bundle = run('plutil', ['-extract', 'CFBundleIdentifier', 'raw', '-o', '-', plist])
    const claimEnvironment = { ...process.env, SIM_CLAIM_RESULT_ONLY: '1', SIM_CLAIM_NO_ROUTE: '1' }
    const claimed = run(claim, ['wait-claim', '--type', 'iPhone 17 Pro', '--every', '5', ...owner], 300_000, claimEnvironment)
      .match(/^SIM_CLAIM_RESULT ([\da-f-]{36})$/im)?.[1]
    if (!claimed) throw new Error('Could not claim a local iPhone simulator')
    sim = claimed
    const simctl = (command: string, ...args: string[]) => run('xcrun', ['simctl', command, claimed, ...args])
    spawnSync('xcrun', ['simctl', 'boot', sim], { stdio: 'ignore', timeout: 15_000 })
    run('xcrun', ['simctl', 'bootstatus', sim, '-b'], 90_000)
    spawnSync('xcrun', ['simctl', 'uninstall', sim, bundle], { stdio: 'ignore', timeout: 15_000 })
    simctl('install', app)
    installed = true
    const data = simctl('get_app_container', bundle, 'data')
    const updates = join(data, 'Library/Application Support/one-v3-updates')
    const state = join(updates, 'state.json')
    if (candidate) {
      mkdirSync(updates, { recursive: true })
      writeFileSync(join(updates, candidate.id + '.js'), candidate.source)
      for (const asset of candidate.assets) {
        const path = join(updates, candidate.id, asset.path)
        mkdirSync(dirname(path), { recursive: true })
        writeFileSync(path, asset.bytes)
      }
      writeFileSync(state, JSON.stringify({
        records: { [candidate.id]: {
          manifest: candidate.manifest.toString('base64'),
          signature: candidate.signature.toString('base64'),
          proven: false,
        } },
        failed: {},
      }))
    }
    const launched = run('xcrun', ['simctl', 'launch', sim, bundle], 30_000, {
      ...process.env, SIMCTL_CHILD_TM_FIXTURE_ONLY: '1',
    })
    const pid = Number(launched.match(/:\s*(\d+)\s*$/)?.[1])
    const journal = Bun.file(join(data, 'Documents/team-machine-diagnostics.jsonl'))
    const axe = join(framework, 'scripts/lib/axe-input.sh')
    const axeEnv = {
      ...process.env,
      PATH: `/opt/homebrew/bin:${process.env.PATH ?? ''}`,
      AXE_DESCRIBE_SECONDS: '8',
    }
    const describe = () =>
      spawnSync(axe, ['describe-ui', '--udid', sim!], {
        encoding: 'utf8',
        env: axeEnv,
        maxBuffer: 16 * 1024 * 1024,
        timeout: 10_000,
      })
    const assertHealthy = async (stdout: string | undefined) => {
      if (Number.isInteger(pid) && pid > 0) {
        try {
          process.kill(pid, 0)
        } catch (error) {
          if ((error as NodeJS.ErrnoException).code === 'ESRCH') {
            throw new Error(`Phone boot smoke app process ${pid} exited unexpectedly`)
          }
        }
      }
      if (await journal.exists()) {
        const text = await journal.text()
        if (text.includes('"name":"react.render_error"')) {
          throw new Error('Phone boot smoke hit a React render error')
        }
        if (text.includes('PEACH_E_SCHEMA')) {
          throw new Error('Phone boot smoke hit a native PEACH_E_SCHEMA commit error')
        }
      }
      if (stdout?.includes('app-error-boundary')) {
        throw new Error('Phone boot smoke hit the app error boundary')
      }
    }
    const findTabFrame = (stdout: string, label: string) => {
      let found: { x: number; y: number; width: number; height: number } | undefined
      const visit = (node: unknown) => {
        if (!node || typeof node !== 'object' || found) return
        const rec = node as Record<string, unknown>
        if (
          (rec.role === 'AXRadioButton' || rec.role === 'AXButton') &&
          (rec.AXLabel === label || rec.title === label) &&
          rec.frame &&
          typeof rec.frame === 'object'
        ) {
          const f = rec.frame as Record<string, unknown>
          const width = typeof f.width === 'number' ? f.width : 0
          const height = typeof f.height === 'number' ? f.height : 0
          if (width > 0 && height > 0) {
            found = {
              x: typeof f.x === 'number' ? f.x : 0,
              y: typeof f.y === 'number' ? f.y : 0,
              width,
              height,
            }
            return
          }
        }
        if (Array.isArray(rec.children)) rec.children.forEach(visit)
      }
      const parsed: unknown = JSON.parse(stdout)
      if (Array.isArray(parsed)) parsed.forEach(visit)
      return found
    }

    const deadline = Date.now() + 35_000
    let tab: { x: number; y: number; width: number; height: number } | undefined
    while (Date.now() < deadline) {
      await Bun.sleep(600)
      const result = describe()
      await assertHealthy(result.stdout)
      if (result.status !== 0 || !result.stdout.includes('overview-admin-list')) continue
      tab = findTabFrame(result.stdout, 'Dashboard')
      if (tab) break
    }
    if (!tab) throw new Error('Phone boot smoke did not reach Chats with Dashboard tab')
    if (candidate && JSON.parse(readFileSync(state, 'utf8')).records[candidate.id]?.proven !== true) {
      throw new Error(`Phone boot smoke did not run OTA ${candidate.id}`)
    }

    // switch to Dashboard to exercise late stylesheet registration and tab commit paths.
    const tap = spawnSync(
      axe,
      [
        'touch',
        '-x',
        String(Math.round(tab.x + tab.width / 2)),
        '-y',
        String(Math.round(tab.y + tab.height / 2)),
        '--down',
        '--up',
        '--delay',
        '0.03',
        '--udid',
        sim,
      ],
      // axe-input bounds its own session setup and input; a first tap starts DTUHID.
      { encoding: 'utf8', env: axeEnv },
    )
    if (tap.status !== 0) {
      throw new Error(`Phone boot smoke failed to tap Dashboard tab: status ${tap.status} signal ${tap.signal} ${tap.error?.message ?? ''} ${tap.stderr}`)
    }
    const tabDeadline = Date.now() + 12_000
    while (Date.now() < tabDeadline) {
      await Bun.sleep(500)
      const result = describe()
      await assertHealthy(result.stdout)
      if (result.status === 0 && result.stdout.includes('next-dashboard-list')) {
        console.log(`Phone boot smoke opened Chats and Dashboard${candidate ? ` from OTA ${candidate.id}` : ''}`)
        return
      }
    }
    throw new Error('Phone boot smoke did not reach Dashboard after tab switch')
  } finally {
    if (sim && bundle && installed) {
      spawnSync('xcrun', ['simctl', 'terminate', sim, bundle], { stdio: 'ignore', timeout: 10_000 })
      spawnSync('xcrun', ['simctl', 'uninstall', sim, bundle], { stdio: 'ignore', timeout: 15_000 })
    }
    if (sim) spawnSync(claim, ['release', sim, ...owner], { stdio: 'inherit', timeout: 40_000 })
    rmSync(temp, { recursive: true, force: true })
  }
}

if (import.meta.main) await bootPhoneSimulator(undefined, process.argv[2])
