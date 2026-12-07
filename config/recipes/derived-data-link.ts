import type { HookScript } from 'team-machine'
import { spawnSync } from 'node:child_process'
import {
  appendFileSync,
  existsSync,
  lstatSync,
  mkdirSync,
  readdirSync,
  renameSync,
  rmSync,
  symlinkSync,
} from 'node:fs'
import { dirname, join } from 'node:path'

/**
 * Place Xcode DerivedData on a machine's external `heavy_data_dir` volume.
 * Idempotent: copies any existing directory with `ditto`, verifies top-level
 * entry count, swaps in a symlink, and only then removes the old copy.
 */
export default (({ args, ctx }) => {
  let heavy = args[0]?.trim()
  if (!heavy) {
    const result = spawnSync('tm', ['machine', 'policy', '--json'], {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
      timeout: 10_000,
    })
    if (result.status === 0) {
      const path = JSON.parse(result.stdout)?.heavy_data_dir
      if (typeof path === 'string') heavy = path.trim()
    }
  }
  if (!heavy) throw new Error('derived-data-link requires an argument or heavy_data_dir in machine policy')

  const logsDir = join(ctx.stateDir, 'logs')
  mkdirSync(logsDir, { recursive: true })
  const log = (line: string) =>
    appendFileSync(join(logsDir, 'derived-data-link.log'), `${line}\n`)

  if (!existsSync(heavy)) {
    log(`heavy volume ${heavy} not mounted`)
    return
  }

  const src = join(ctx.loginHome, 'Library/Developer/Xcode/DerivedData')
  const target = join(heavy, 'Library-Developer/DerivedData')
  try {
    if (lstatSync(src).isSymbolicLink()) return
  } catch {
    // src does not exist yet
  }

  mkdirSync(dirname(target), { recursive: true })
  let backup: string | null = null
  if (existsSync(src)) {
    const copy = spawnSync('ditto', [src, target], {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'pipe'],
    })
    if (copy.status !== 0) {
      throw new Error(`ditto ${src} -> ${target} failed: ${(copy.stderr || copy.stdout).trim()}`)
    }
    const srcCount = readdirSync(src).length
    const dstCount = readdirSync(target).length
    if (srcCount !== dstCount) {
      throw new Error(
        `copy of ${src} incomplete (${srcCount} vs ${dstCount} entries), keeping source`,
      )
    }
    backup = `${src}.moving-${process.pid}`
    renameSync(src, backup)
  } else {
    mkdirSync(target, { recursive: true })
    mkdirSync(dirname(src), { recursive: true })
  }

  symlinkSync(target, src)
  if (backup && existsSync(backup)) {
    rmSync(backup, { recursive: true, force: true })
  }
  log(`DerivedData -> ${target}`)
}) satisfies HookScript
