import { execFileSync } from 'node:child_process'
import { cpSync, mkdtempSync, realpathSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'

const [target, runtimePath, device, ...extra] = process.argv.slice(2)
if (
  !runtimePath ||
  extra.length ||
  (target !== 'headless' && target !== 'ios') ||
  (target === 'headless' && device)
) {
  throw new Error(
    'Run test-composer.ts headless <Stage runtime> or test-composer.ts ios <simulator runtime> <claimed UDID>',
  )
}
if (!process.env.ONE_V3_ROOT) throw new Error('Set ONE_V3_ROOT to the One checkout')
const runtime = realpathSync(runtimePath)
const one = realpathSync(process.env.ONE_V3_ROOT)
const gui = resolve(import.meta.dirname, '..')
if (target === 'ios') {
  // the dev server bundles in this process, and One's resolver runs only under the pinned bun
  const hostBun = join(one, 'scripts/ops/one-v3-release/host-bun.ts')
  const { enterOneBun } = await import(pathToFileURL(hostBun).href)
  await enterOneBun()
}
Object.assign(process.env, {
  ONE_V3_ROOT: one,
  TM_FIXTURE_ONLY: '1',
  VITE_TM_FIXTURE_ONLY: '1',
  ...(target === 'ios' ? { VITE_TM_PERF_SESSION_COUNT: '22' } : {}),
  TM_ONE_STANDALONE_IOS: '1',
  TM_IOS_DEV_SIMULATOR: '1',
  TM_IOS_DIRECT_INSTALL: '0',
})
const command = (args: string[]) =>
  execFileSync(process.execPath, ['--no-env-file', ...args], {
    cwd: gui,
    stdio: 'inherit',
  })
const runner = [
  join(one, 'packages/one-v3/bin/one.js'),
  'test',
  'tests/composer.one.test.ts',
]
command([join(gui, 'scripts/typecheck-one-ui.ts'), one, '--one-tests'])
if (target === 'headless') {
  command([...runner, '--platform', 'ios', '--runtime', runtime])
} else {
  if (!device || !/^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/i.test(device)) {
    throw new Error('Pass the UDID of the claimed simulator')
  }
  const { createCoreDevServer } = await import(
    pathToFileURL(join(one, 'packages/peach-engine/core-abi/ios/dev-server.ts')).href
  )
  const server = await createCoreDevServer({
    root: gui,
    platform: 'ios',
    port: 0,
    host: '127.0.0.1',
    cacheDir: join(gui, 'node_modules/.cache/ios-dev-server'),
  })
  let output: string | undefined
  try {
    output = mkdtempSync(join(tmpdir(), 'tm-composer-ios-'))
    const bundle = join(output, 'PeachReactHost.app')
    cpSync(join(runtime, 'PeachReactHost.app'), bundle, {
      recursive: true,
      verbatimSymlinks: true,
    })
    const bundleId = execFileSync(
      '/usr/libexec/PlistBuddy',
      ['-c', 'Print :CFBundleIdentifier', join(bundle, 'Info.plist')],
      { encoding: 'utf8' },
    ).trim()
    if (bundleId !== 'dev.tamagui.agentbus.dev')
      throw new Error(`Expected the Team Machine simulator fixture, found ${bundleId}`)
    const installed = Bun.spawnSync([
      'xcrun',
      'simctl',
      'get_app_container',
      device,
      bundleId,
      'app',
    ])
    if (installed.exitCode === 0) {
      execFileSync('xcrun', ['simctl', 'uninstall', device, bundleId], {
        stdio: 'inherit',
      })
    }
    execFileSync('/usr/libexec/PlistBuddy', [
      '-c',
      `Set :PeachBundleURL ${server.bundleURL}`,
      join(bundle, 'Info.plist'),
    ])
    execFileSync(
      'codesign',
      [
        '--force',
        '--sign',
        '-',
        '--preserve-metadata=entitlements',
        '--timestamp=none',
        bundle,
      ],
      { stdio: 'inherit' },
    )
    const axe = execFileSync(
      'bash',
      [join(one, 'scripts/lib/axe-input.sh'), '--prepare'],
      {
        cwd: one,
        encoding: 'utf8',
      },
    ).trim()
    const child = Bun.spawn(
      [
        process.execPath,
        '--no-env-file',
        ...runner,
        '--target',
        'ios',
        '--device',
        device,
        '--app',
        bundle,
        '--scheme',
        'team-machine-dev',
      ],
      {
        cwd: gui,
        env: { ...process.env, PATH: `${dirname(axe)}:${process.env.PATH ?? ''}` },
        stdout: 'inherit',
        stderr: 'inherit',
      },
    )
    process.exitCode = await child.exited
  } finally {
    try {
      await server.close()
    } finally {
      if (output) rmSync(output, { recursive: true, force: true })
    }
  }
}
