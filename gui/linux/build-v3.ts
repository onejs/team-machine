import { existsSync, mkdirSync, writeFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { join, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import { parseArgs } from 'node:util'

const { values } = parseArgs({
  options: {
    contrast: { type: 'string', default: process.env.ONE_V3_ROOT ?? join(homedir(), 'contrast') },
    out: { type: 'string' },
    'bundle-only': { type: 'boolean', default: false },
    fixture: { type: 'boolean', default: false },
  },
})

if (!values.out) {
  throw new Error('usage: bun linux/build-v3.ts --out <dir> [--contrast <path>] [--bundle-only] [--fixture]')
}

const contrast = resolve(values.contrast)
const out = resolve(values.out)
const configPath = join(import.meta.dirname, 'v3.config.ts')
const linuxCore = join(contrast, 'packages/peach-engine/core-abi/linux')

if (!existsSync(linuxCore)) {
  throw new Error(`Contrast Linux host not found at ${linuxCore}`)
}

const buildEnv = {
  ...process.env,
  ONE_PLATFORM: 'linux',
  ONE_V3_ROOT: contrast,
  ...(values.fixture ? { VITE_TM_FIXTURE_ONLY: '1', ONE_PUBLIC_TM_DEMO: '1' } : {}),
}

if (values['bundle-only']) {
  Object.assign(process.env, buildEnv)
  const { nativeBundleOptions } = await import(
    pathToFileURL(join(contrast, 'packages/peach-engine/core-abi/native/bundle-options.ts')).href
  )
  const { bundleLinuxApp } = await import(
    pathToFileURL(join(linuxCore, 'bundle.ts')).href
  )
  mkdirSync(out, { recursive: true })
  const config = await nativeBundleOptions(configPath, contrast)
  const { code } = await bundleLinuxApp({
    root: config.projectRoot,
    plugins: config.plugins,
    routes: 'app',
    reactNative: config.reactNative,
    output: out,
    dependencyRoot: contrast,
  })
  writeFileSync(join(out, 'app.js'), code)
  console.log(`Bundled Linux app to ${join(out, 'app.js')} (${(code.length / 1024).toFixed(0)} KiB)`)
} else {
  const proc = Bun.spawnSync([
    process.execPath,
    join(linuxCore, 'build.ts'),
    '--config', configPath,
    '--routes', 'app',
    '--out', out,
  ], { cwd: contrast, env: buildEnv, stdio: ['inherit', 'inherit', 'inherit'] })
  process.exit(proc.exitCode ?? 1)
}
