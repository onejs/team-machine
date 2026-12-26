import { execFileSync, spawnSync } from 'node:child_process'
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { parseArgs } from 'node:util'
import { pathToFileURL } from 'node:url'
import { iosUrlSchemes } from '../native-project'
import { prepareNativeDependencies } from './nativeDependencies'

const { values } = parseArgs({
  options: {
    contrast: { type: 'string' },
    out: { type: 'string' },
    'native-dependencies': { type: 'string' },
    'daemon-binary': { type: 'string' },
    'dev-server': { type: 'string' },
    fixture: { type: 'boolean' },
    benchmark: { type: 'boolean' },
    'signing-identity': { type: 'string' },
    'provisioning-profile': { type: 'string' },
    version: { type: 'string' },
    'build-number': { type: 'string' },
    'update-feed': { type: 'string' },
    'package-only': { type: 'boolean' },
    distribution: { type: 'string' },
  },
})

if (!values.contrast || !values.out) {
  console.error('Usage: bun run build:v3 --contrast <Contrast checkout> --out <output directory>')
  process.exit(2)
}

if (values.distribution !== undefined && values.distribution !== 'mas')
  throw new Error('--distribution accepts only mas')
// the Mac App Store build shares the iPhone app's record (Universal Purchase) and runs sandboxed.
const mas = values.distribution === 'mas'
if (mas && (values['dev-server'] || values['update-feed']))
  throw new Error('a Mac App Store build has no dev server or Sparkle feed')

const contrast = resolve(values.contrast)
// run the bundler with One's compiler, keeping the stock, signed Bun for the daemon
const { releaseBun, hostStandaloneTarget } = await import(pathToFileURL(join(contrast, 'scripts/ops/one-v3-release/host-bun.ts')).href)
const builder = await releaseBun(hostStandaloneTarget())
const output = resolve(values.out)
const fixture = values.fixture
const devServer = values['dev-server']
const benchmark = values.benchmark
if (benchmark && (mas || devServer || values['signing-identity'] || values['update-feed'] || values['package-only']))
  throw new Error('benchmark builds are for local profiling')
const daemonBinary = values['daemon-binary'] && resolve(values['daemon-binary'])
const name = benchmark ? 'Team Machine Benchmark' : devServer ? 'Team Machine Dev' : fixture ? 'Team Machine QA' : mas || daemonBinary ? 'Team Machine' : 'Team Machine v3'
const bundleId = benchmark ? 'dev.teammachine.one-v3.benchmark' : mas
  ? 'dev.tamagui.agentbus'
  : devServer
    ? 'dev.teammachine.one-v3.dev'
    : fixture
      ? 'dev.teammachine.one-v3.fixture'
      : 'dev.teammachine.one-v3'
const app = join(output, name + '.app')
const archive = join(output, name + '.zip')
const signingIdentity = values['signing-identity']
const profilePath = values['provisioning-profile']
const signing: string[] = []
const release: string[] = []
for (const option of ['version', 'build-number', 'update-feed'] as const) {
  const value = values[option]
  if (value !== undefined) release.push('--' + option, value)
}
if (values['package-only']) release.push('--package-only')
// a signed store release is archived and uploaded to App Store Connect
if (mas && release.length) release.push('--distribution', 'mas')
if (release.length && !signingIdentity) throw new Error('a release requires --signing-identity')
if (fixture && (signingIdentity || profilePath || release.length))
  throw new Error('fixture builds are for local use')
if (daemonBinary && (mas || fixture || devServer || benchmark))
  throw new Error('--daemon-binary is only for direct-download builds')
if (release.length && !mas && !daemonBinary)
  throw new Error('a direct-download release requires --daemon-binary with its tm-macos-arm64 release artifact')

const entitlements = join(output, 'TeamMachineV3.entitlements')
const granted: Record<string, string | boolean> = mas
  ? {
      'com.apple.security.app-sandbox': true,
      'com.apple.security.network.client': true,
      'com.apple.security.files.user-selected.read-write': true,
      'com.apple.security.device.audio-input': true,
    }
  : {}

if (profilePath && (!signingIdentity || signingIdentity === '-'))
  throw new Error('a provisioning profile requires --signing-identity')
if (signingIdentity) signing.push('--signing-identity', signingIdentity)
// the engine adds the profile's app and team identifiers to the entitlements
if (profilePath) signing.push('--provisioning-profile', resolve(profilePath))
if (Object.keys(granted).length) {
  mkdirSync(output, { recursive: true })
  execFileSync('plutil', ['-convert', 'xml1', '-o', entitlements, '-'], { input: JSON.stringify(granted) })
  signing.push('--entitlements', entitlements)
}

function run(command: string, args: string[], env = process.env) {
  const result = spawnSync(command, args, { cwd: contrast, stdio: 'inherit', env })
  if (result.error) throw result.error
  if (result.status !== 0) throw new Error(`${command} failed with ${result.signal ?? result.status}`)
}

const nativeDependencies = prepareNativeDependencies(resolve(values['native-dependencies'] ?? join(output, 'native-dependencies')))
const main = join(output, 'benchmark.mm')
if (benchmark) {
  mkdirSync(output, { recursive: true })
  const host = join(contrast, 'packages/peach-engine/core-abi/macos/host.mm')
  const probe = join(import.meta.dirname, '../scripts/mac-frame-bench.mm')
  writeFileSync(main, '#define TM_MAC_HOST ' + JSON.stringify(host) + '\n#include ' + JSON.stringify(probe) + '\n')
}
const buildArgs = [
  'packages/peach-engine/core-abi/macos/build.ts',
  '--routes', 'app',
  ...(benchmark ? ['--main', main] : []),
  '--config', join(import.meta.dirname, 'v3.config.ts'),
  '--out', output,
  '--bundle-id', bundleId,
  '--app-name', name,
  // the sandboxed app pairs through the team-machine://connect link tm setup prints.
  ...(mas ? iosUrlSchemes.prod.flatMap((scheme) => ['--url-scheme', scheme]) : []),
  ...(devServer ? ['--dev-server', devServer] : []),
  ...(mas ? ['--category', 'public.app-category.developer-tools'] : []),
  ...signing,
  ...release,
]
const buildEnv = {
  ...process.env,
  PATH: dirname(builder) + ':' + process.env.PATH,
  ONE_PLATFORM: 'macos',
  ONE_V3_ROOT: contrast,
  TM_MAC_V3_NATIVE_DEPENDENCIES: nativeDependencies,
  ...(fixture ? { VITE_TM_FIXTURE_ONLY: '1', ONE_PUBLIC_TM_DEMO: '1' } : {}),
}
if (daemonBinary) {
  mkdirSync(output, { recursive: true })
  const resources = mkdtempSync(join(output, '.daemon-resources-'))
  try {
    run('lipo', ['-verify_arch', 'arm64', daemonBinary])
    const bun = join(resources, 'bun')
    copyFileSync(process.execPath, bun)
    run('codesign', ['--verify', '--strict', bun])
    const identity = signingIdentity ?? '-'
    const keychain = process.env.SIGNING_KEYCHAIN
    for (const [name, identifier] of [['tm', 'dev.team-machine.cli'], ['tm-agent', 'dev.team-machine.agent']]) {
      const helper = join(resources, name)
      copyFileSync(daemonBinary, helper)
      chmodSync(helper, 0o755)
      run('codesign', [
        '--force', '--sign', identity, '--identifier', identifier,
        ...(keychain && identity !== '-' ? ['--keychain', keychain] : []),
        ...(name === 'tm-agent' ? [`-r=designated => identifier "${identifier}"`] : []),
        ...(identity === '-' ? [] : ['--timestamp', '--options', 'runtime']),
        helper,
      ])
      run('codesign', ['--verify', '--strict', helper])
    }
    const checkArgs = ['daemon', 'check']
    if (release.length) {
      const sha = execFileSync('git', ['rev-parse', 'HEAD'], { cwd: import.meta.dirname, encoding: 'utf8' }).trim()
      checkArgs.push('--expected-sha', sha)
    }
    run(join(resources, 'tm'), checkArgs)
    run(builder, [...buildArgs, '--resources', resources], buildEnv)
  } finally {
    rmSync(resources, { recursive: true, force: true })
  }
} else {
  run(builder, buildArgs, buildEnv)
}
run('codesign', ['--verify', '--deep', '--strict', app])
if (!release.length && !devServer) {
  run('ditto', ['-c', '-k', '--keepParent', app, archive])
  console.log(archive)
} else if (devServer) {
  console.log(app)
}
