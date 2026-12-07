import { execFileSync } from 'node:child_process'
import { existsSync, readdirSync, readFileSync, rmSync, statSync } from 'node:fs'
import { join, resolve } from 'node:path'

function walkSourceFiles(root: string, rel = ''): string[] {
  const dir = rel ? join(root, rel) : root
  const files: string[] = []
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (entry.name === 'node_modules' || entry.name === '.git') continue
    const next = rel ? `${rel}/${entry.name}` : entry.name
    if (entry.isDirectory()) files.push(...walkSourceFiles(root, next))
    else files.push(next)
  }
  return files
}

function fileTreeStale(source: string, installed: string): boolean {
  if (!existsSync(installed)) return true
  for (const rel of walkSourceFiles(source)) {
    const from = join(source, rel)
    const to = join(installed, rel)
    if (!existsSync(to)) return true
    const a = statSync(from)
    const b = statSync(to)
    if (a.size !== b.size || a.mtimeMs > b.mtimeMs) return true
  }
  return false
}

function installedVersion(dir: string): string | null {
  const path = join(dir, 'package.json')
  if (!existsSync(path)) return null
  try {
    const parsed: unknown = JSON.parse(readFileSync(path, 'utf8'))
    if (!parsed || typeof parsed !== 'object' || !('version' in parsed)) return null
    return typeof parsed.version === 'string' ? parsed.version : null
  } catch {
    return null
  }
}

function lockedVersion(lockText: string, name: string): string | null {
  const needle = `\n    "${name}": ["`
  const i = lockText.indexOf(needle)
  if (i < 0) return null
  const rest = lockText.slice(i + needle.length)
  const end = rest.indexOf('"')
  if (end < 0) return null
  const spec = rest.slice(0, end)
  const at = spec.lastIndexOf('@')
  if (at <= 0) return null
  return spec.slice(at + 1)
}

function filePackageStale(gui: string, specs: Record<string, string>): string[] {
  return Object.entries(specs).flatMap(([name, spec]) => {
    if (!spec.startsWith('file:')) return []
    const source = resolve(gui, spec.slice('file:'.length))
    return fileTreeStale(source, join(gui, 'node_modules', name)) ? [name] : []
  })
}

function lockPackageStale(gui: string, specs: Record<string, string>): string[] {
  const lockPath = join(gui, 'bun.lock')
  if (!existsSync(lockPath)) return ['bun.lock']
  const lockText = readFileSync(lockPath, 'utf8')
  const stale: string[] = []
  for (const [name, spec] of Object.entries(specs)) {
    if (spec.startsWith('file:') || spec.startsWith('link:')) continue
    const required = lockedVersion(lockText, name)
    if (!required) {
      stale.push(name)
      continue
    }
    if (!/^\d/.test(required)) continue
    if (installedVersion(join(gui, 'node_modules', name)) !== required) stale.push(name)
  }
  return stale
}

export function ensureGuiNativeInstall(gui: string) {
  const manifest = JSON.parse(readFileSync(join(gui, 'package.json'), 'utf8')) as {
    dependencies?: Record<string, string>
    devDependencies?: Record<string, string>
  }
  const specs = { ...manifest.dependencies, ...manifest.devDependencies }
  const reactNative = join(gui, 'node_modules/react-native')
  const jsi = join(reactNative, 'ReactCommon/jsi/jsi/jsi.h')
  if (existsSync(reactNative) && !existsSync(jsi)) rmSync(reactNative, { recursive: true, force: true })
  const staleFiles = filePackageStale(gui, specs)
  const staleLock = lockPackageStale(gui, specs)
  if (existsSync(jsi) && staleFiles.length === 0 && staleLock.length === 0) return
  const reason = [
    !existsSync(jsi) ? 'react-native' : '',
    ...staleFiles,
    ...staleLock,
  ].filter(Boolean)
  console.error(`gui node_modules stale vs bun.lock: ${reason.join(', ')}`)
  execFileSync(process.execPath, ['install', '--frozen-lockfile'], { cwd: gui, stdio: 'inherit' })
  const stillFiles = filePackageStale(gui, specs)
  const stillLock = lockPackageStale(gui, specs)
  if (!existsSync(jsi) || stillFiles.length > 0 || stillLock.length > 0) {
    throw new Error(
      `gui frozen install left stale lock packages: ${[!existsSync(jsi) ? 'react-native' : '', ...stillFiles, ...stillLock].filter(Boolean).join(', ')}`,
    )
  }
}
