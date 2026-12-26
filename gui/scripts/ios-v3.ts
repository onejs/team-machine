import { execFileSync, spawnSync } from 'node:child_process'
import { existsSync, mkdtempSync, readFileSync, renameSync, rmSync } from 'node:fs'
import { basename, dirname, join, resolve } from 'node:path'
import { parseArgs } from 'node:util'
import { ensureGuiNativeInstall } from './ensure-gui-native-install'
import { enterHeavyWindow } from './heavy-window'
import { oneFramework } from './ios-v3-build'
import { installPreparedDevice, iosDirectBundleId } from './ios-v3-device'
import { prepareGuiIOSPackages } from './ios-v3-swift-packages'
import { buildReleaseNotesEnvironment } from './ota-release-notes'

const [target, ...args] = process.argv.slice(2)
if (target !== 'ios' && target !== 'ios-simulator') throw new Error('Expected ios or ios-simulator')
const { values } = parseArgs({
  args,
  options: {
    out: { type: 'string' },
    'device-app': { type: 'string' },
    'install-device': { type: 'string' },
    'prepare-device': { type: 'boolean' },
    upload: { type: 'boolean' },
    dev: { type: 'boolean' },
    // loads JS from `bun run ios:serve:v3` instead of compiling it into the app,
    // so a JS edit needs a reload, not a rebuild
    'dev-server': { type: 'string' },
  },
  strict: false,
})
if (values.out !== undefined && typeof values.out !== 'string') throw new Error('--out requires a path')
if (values.dev && target !== 'ios-simulator') throw new Error('--dev requires ios-simulator')
const devServer = values['dev-server']
if (devServer !== undefined && (typeof devServer !== 'string' || !values.dev))
  throw new Error('--dev-server requires --dev and the URL `bun run ios:serve:v3` printed')
const installDevice = values['install-device']
if (installDevice !== undefined && typeof installDevice !== 'string')
  throw new Error('--install-device requires an iPhone or simulator UDID')
if (target === 'ios-simulator' && installDevice !== undefined && !/^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/i.test(installDevice))
  throw new Error('--install-device requires the claimed simulator UDID')
const direct = target === 'ios' && Boolean(installDevice)
if (values['prepare-device'] && !direct)
  throw new Error('--prepare-device requires an iPhone UDID in --install-device')
const gui = resolve(import.meta.dirname, '..')
if (!(target === 'ios' && values['device-app'])) enterHeavyWindow()
const framework = await oneFramework(Boolean(values.dev))
ensureGuiNativeInstall(gui)
if (target === 'ios' && ((direct && !values['prepare-device']) || values.upload)) {
  if (values['device-app']) throw new Error('Build from the selected source checkouts to pass the phone chat guard')
  execFileSync(process.execPath, ['--no-env-file', join(gui, 'scripts/test-phone-chat.ts')], {
    cwd: gui,
    env: { ...process.env, ONE_V3_ROOT: framework },
    stdio: 'inherit',
  })
}
const output = resolve(values.out ?? 'dist/ios')
const git = (args: string[]) => execFileSync('git', args, { cwd: gui, encoding: 'utf8' }).trim()
const hasGit = spawnSync('git', ['rev-parse', '--is-inside-work-tree'], { cwd: gui }).status === 0
const environment = {
  ...process.env,
  ...(hasGit && buildReleaseNotesEnvironment(git, git(['rev-parse', 'HEAD']), direct || values.dev ? undefined : readFileSync(join(gui, 'whats-new.txt'), 'utf8'))),
  ONE_V3_ROOT: framework,
  PEACH_CLOSURE_OUT: output,
  PEACH_HOST_PROJECT_ROOT: gui,
  TM_IOS_DEV_SIMULATOR: values.dev ? '1' : '0',
  ...(devServer && { PEACH_HOST_DEV_SERVER: devServer }),
  TM_IOS_DIRECT_INSTALL: direct ? '1' : '0',
  ...((direct || target === 'ios-simulator') && { TM_ONE_STANDALONE_IOS: '1' }),
}
const release = join(framework, 'packages/one-v3/src/build/ios/iosRelease.ts')
const releaseArgs = ['--root', gui, ...args]
if (direct) {
  releaseArgs.push('--expected-bundle-id', iosDirectBundleId)
  if (!values['prepare-device']) releaseArgs.push('--prepare-device')
}
if (target === 'ios' && values['device-app']) {
  execFileSync(process.execPath, ['--no-env-file', release, ...releaseArgs], {
    stdio: 'inherit',
    env: environment,
  })
} else {
  const simulator = target === 'ios-simulator'
  const started = performance.now()
  const packages = await Bun.file(await prepareGuiIOSPackages(framework, gui, target)).json() as { linkFlags: string[] }
  const royalVNC = packages.linkFlags.find((path) => basename(path) === 'RoyalVNCKit')
  const teamMachine = packages.linkFlags.find((path) => basename(path) === 'TeamMachineIOSPackages')
  if (!royalVNC || !teamMachine) throw new Error('Missing Team Machine iOS framework link inputs')
  const manifest = join(output, 'host-packages.json')
  const manifestFile = Bun.file(manifest)
  const manifestText = JSON.stringify({
    ...packages,
    deferredSwiftPackages: {
      TerminalHost: [teamMachine],
      FluidSpeechHost: [teamMachine],
      ScreenShareHost: [royalVNC],
    },
  })
  if (!(await manifestFile.exists()) || (await manifestFile.text()) !== manifestText)
    await Bun.write(manifestFile, manifestText)
  if (!simulator)
    console.log(`iOS iphoneos: prepare Swift packages in ${((performance.now() - started) / 1000).toFixed(2)}s`)
  const command = simulator
    ? [join(framework, 'packages/peach-engine/core-abi/closure/build.ts'), target, 'react', ...(devServer ? [] : ['compiled'])]
    : [release, ...releaseArgs]
  execFileSync(process.execPath, ['--no-env-file', ...command], {
    stdio: 'inherit',
    env: { ...environment, PEACH_HOST_PACKAGES: manifest },
  })
}
if (target === 'ios-simulator' && installDevice) {
  const started = performance.now()
  const app = join(output, target, 'PeachReactHost.app')
  const bundleId = execFileSync('plutil', [
    '-extract', 'CFBundleIdentifier', 'raw', '-o', '-', join(app, 'Info.plist'),
  ], { encoding: 'utf8' }).trim()
  const installation = spawnSync('xcrun', ['simctl', 'get_app_container', installDevice, bundleId, 'app'], {
    encoding: 'utf8',
  })
  const installed = installation.status === 0 ? installation.stdout.trim() : ''
  const registration = (path: string) => {
    const info = JSON.parse(execFileSync('plutil', [
      '-convert', 'json', '-o', '-', join(path, 'Info.plist'),
    ], { encoding: 'utf8' }))
    delete info.OneUpdatesEmbeddedId
    delete info.OneUpdatesEmbeddedCreatedAt
    delete info.OneUpdatesModuleContract
    return JSON.stringify(Object.entries(info).sort(([a], [b]) => a.localeCompare(b)))
  }
  const launch = () => execFileSync('xcrun', ['simctl', 'launch', '--terminate-running-process', installDevice, bundleId], { stdio: 'inherit' })
  if (installed && registration(app) === registration(installed)) {
    const stage = mkdtempSync(join(dirname(installed), '.one-update-'))
    const next = join(stage, 'next.app')
    const previous = join(stage, 'previous.app')
    try {
      execFileSync('/bin/cp', ['-cRp', app, next])
      spawnSync('xcrun', ['simctl', 'terminate', installDevice, bundleId])
      renameSync(installed, previous)
      try {
        renameSync(next, installed)
        launch()
      } catch (error) {
        rmSync(installed, { recursive: true, force: true })
        renameSync(previous, installed)
        throw error
      }
    } finally {
      if (existsSync(installed)) rmSync(stage, { recursive: true, force: true })
    }
    console.log(`Replaced simulator app in ${((performance.now() - started) / 1000).toFixed(2)}s`)
  } else {
    execFileSync('xcrun', ['simctl', 'install', installDevice, app], { stdio: 'inherit' })
    launch()
  }
} else if (installDevice && !values['prepare-device']) {
  const deployed = await installPreparedDevice(framework, join(output, `${iosDirectBundleId}.app`), installDevice, {
    launch: true,
  })
  if (deployed !== true) process.exitCode = 75
}
