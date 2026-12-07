// The native surface an OTA bundle depends on, and the gate that stops JS from
// shipping to binaries that cannot run it.
//
// An OTA replaces JS only. The installed binary's native side is frozen at the
// TestFlight build. So any JS that reaches for a native symbol the binary does
// not contain is a crash, not a degraded feature: `requireNativeViewManager`
// looks up a view manager that is not registered and takes the app down from
// native code, where no JS try/catch can see it.
//
// nativeUpdates.runtimeVersion is the existing gate — a bundle only loads on a binary
// with the same value — and it worked for years as a convention. It failed on
// 2026-08-02: renaming expo-swiftterm to expo-ghostty renamed the native module
// AND the native view, nothing bumped the runtime version, and the OTA shipped
// post-rename JS to pre-rename binaries. Opening the terminal crashed the app.
// The convention was right and nothing enforced it.
//
// This fingerprints native dependencies, app-owned native sources and named
// native lookups so the OTA runtime changes with the binary boundary.
import { createHash } from 'node:crypto'
import { readFileSync, readdirSync, existsSync, writeFileSync } from 'node:fs'
import { join, relative, resolve, sep } from 'node:path'

import { oneOptions } from '../one.config'

const GUI_ROOT = join(import.meta.dirname, '..')
export const LOCK_PATH = join(GUI_ROOT, 'ota-native-surface.json')

// every JS source root that could name a native symbol
const SOURCE_DIRS = ['app', 'interface', 'features', 'modules', 'native']
const SOURCE_EXT = /\.(tsx?|jsx?|mjs)$/

function walk(dir: string, out: string[] = [], extensions = SOURCE_EXT): string[] {
  if (!existsSync(dir)) return out
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (entry.name === 'node_modules' || entry.name === 'Frameworks' || entry.name.startsWith('.')) continue
    const full = join(dir, entry.name)
    if (entry.isDirectory()) walk(full, out, extensions)
    else if (extensions.test(entry.name)) out.push(full)
  }
  return out
}

function nativeLookups() {
  const found: string[] = []
  for (const file of SOURCE_DIRS.flatMap((d) => walk(join(GUI_ROOT, d)))) {
    const src = readFileSync(file, 'utf8')
    for (const m of src.matchAll(
      /requireNativeViewManager\s*<[^>]*>\s*\(|requireNativeViewManager\s*\(/g,
    )) {
      const tail = src.slice(m.index + m[0].length, m.index + m[0].length + 200)
      const args = tail.match(/\s*['"]([^'"]+)['"]\s*(?:,\s*['"]([^'"]+)['"])?/)
      if (args) found.push(`view:${args[1]}${args[2] ? `/${args[2]}` : ''}`)
    }
    for (const m of src.matchAll(/requireNativeComponent\s*(?:<[^>]*>)?\s*\(\s*['"]([^'"]+)['"]/g)) {
      found.push(`view:${m[1]}`)
    }
    for (const m of src.matchAll(/\bNativeModules\.([A-Za-z_$][\w$]*)/g)) {
      found.push(`module:${m[1]}`)
    }
    for (const m of src.matchAll(/(?:from\s*|import\s*\(\s*)['"]one\/ios\/([^'"]+)['"]/g)) {
      found.push(`framework:${m[1]}`)
    }
    if (/\bOne\.iOS\s*\.\s*presentAlert\b/.test(src)) found.push('framework:alert')
  }
  return found
}

// native dependencies require a new binary when their installed version changes. Detect native code from package contents.
function shipsNativeCode(dir: string) {
  if (!existsSync(dir)) return false
  const files = readdirSync(dir)
  return files.some((f) => f.endsWith('.podspec')) || files.includes('expo-module.config.json') || files.includes('ios')
}

function nativeDependencies() {
  const pkg = JSON.parse(readFileSync(join(GUI_ROOT, 'package.json'), 'utf8'))
  const nitroPaths = oneOptions.nativeCompiler.iosNitroModules.map((path) => resolve(GUI_ROOT, path))
  return Object.keys(pkg.dependencies ?? {})
    .filter((name) => {
      const directory = join(GUI_ROOT, 'node_modules', name)
      return (
        shipsNativeCode(directory) ||
        nitroPaths.some((path) => path === directory || path.startsWith(directory + sep))
      )
    })
    .map((name) => {
      const installed = JSON.parse(readFileSync(join(GUI_ROOT, 'node_modules', name, 'package.json'), 'utf8'))
      return `dep:${name}@${installed.version}`
    })
}

function localNativeSources() {
  const files = walk(join(GUI_ROOT, 'modules'), [], /\.(?:swift|m|mm|h|c|cc|cpp|podspec)$/)
  files.push(...walk(join(GUI_ROOT, 'native'), [], /\.(?:swift|d\.swift\.ts)$/))
  files.push(
    join(GUI_ROOT, 'native-project.ts'),
    join(GUI_ROOT, 'plugins/with-ios-pod-swift-packages.cjs'),
    join(GUI_ROOT, 'scripts/build-ghosttykit-ios.sh'),
    join(GUI_ROOT, 'scripts/ios-v3-packages/Package.swift'),
    join(GUI_ROOT, 'scripts/ios-v3-packages/Package.resolved'),
  )
  return files.map((file) => {
    const digest = createHash('sha256').update(readFileSync(file)).digest('hex').slice(0, 16)
    return `source:${relative(GUI_ROOT, file)}@${digest}`
  })
}

export async function nativeSurface() {
  const entries = [
    ...new Set([
      ...localNativeSources(),
      ...nativeLookups(),
      ...nativeDependencies(),
      ...oneOptions.nativeCompiler.iosNitroModules.map((path) => `nitro:${path}`),
    ]),
  ].sort()
  return {
    entries,
    fingerprint: createHash('sha256').update(entries.join('\n')).digest('hex').slice(0, 16),
  }
}

export function readRuntimeVersion() {
  const cfg = readFileSync(join(GUI_ROOT, 'native-updates.ts'), 'utf8')
  const m = cfg.match(/runtimeVersion:\s*'(\d+)'/)
  if (!m) throw new Error('could not parse nativeUpdates.runtimeVersion from native-updates.ts')
  return m[1]
}

/**
 * Throws when the native surface moved without a runtime-version bump. Call
 * this before publishing an OTA.
 */
export async function assertNativeSurfaceMatchesRuntime() {
  const runtimeVersion = readRuntimeVersion()
  const current = await nativeSurface()
  if (!existsSync(LOCK_PATH)) {
    throw new Error(
      `native surface lock is missing at ${LOCK_PATH}. Run: bun scripts/native-surface.ts --write`,
    )
  }
  const lock = JSON.parse(readFileSync(LOCK_PATH, 'utf8'))
  if (lock.runtimeVersion === runtimeVersion && lock.fingerprint === current.fingerprint) return

  const before = new Set(lock.entries ?? [])
  const after = new Set(current.entries)
  const added = current.entries.filter((e) => !before.has(e))
  const removed = (lock.entries ?? []).filter((e) => !after.has(e))

  if (lock.runtimeVersion === runtimeVersion) {
    throw new Error(
      [
        `REFUSING TO PUBLISH: the native surface changed but nativeUpdates.runtimeVersion is still '${runtimeVersion}'.`,
        `An OTA replaces JS only. Every binary already on rv${runtimeVersion} has the OLD native side, so this`,
        `bundle would name native symbols it cannot resolve and crash on use.`,
        ...(added.length ? [`  added:   ${added.join(', ')}`] : []),
        ...(removed.length ? [`  removed: ${removed.join(', ')}`] : []),
        `If this needs a new binary: bump nativeUpdates.runtimeVersion in native-updates.ts, run`,
        `\`bun scripts/native-surface.ts --write\`, and ship it as a TestFlight build.`,
        `If you are certain it is JS-only, the fingerprint should not have moved — look again.`,
      ].join('\n'),
    )
  }
  throw new Error(
    `native surface lock is stale (locked rv${lock.runtimeVersion}, config rv${runtimeVersion}). ` +
      `After bumping the runtime version run: bun scripts/native-surface.ts --write`,
  )
}

if (import.meta.main) {
  const current = await nativeSurface()
  const runtimeVersion = readRuntimeVersion()
  if (process.argv.includes('--write')) {
    writeFileSync(
      LOCK_PATH,
      `${JSON.stringify({ runtimeVersion, ...current }, null, 2)}\n`,
    )
    console.log(`wrote ${LOCK_PATH} (rv${runtimeVersion}, ${current.fingerprint})`)
  } else {
    await assertNativeSurfaceMatchesRuntime()
    console.log(
      `native surface OK: rv${runtimeVersion} ${current.fingerprint} (${current.entries.length} entries)`,
    )
  }
}
