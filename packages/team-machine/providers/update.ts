import { appendFileSync, existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { type HarnessMaintenance, type HarnessVersionResult, type HookScript, type ScriptContext } from 'team-machine'

async function loadHarness(name: string, ctx: ScriptContext): Promise<HarnessMaintenance> {
  if (!/^[a-z0-9_-]+$/.test(name)) throw new Error('invalid harness name')
  const overridePath = join(ctx.stateDir, 'config', 'scripts', 'harness', `${name}.ts`)
  const url = existsSync(overridePath)
    ? pathToFileURL(overridePath).href
    : new URL(`./${name}.ts`, import.meta.url).href
  const { default: harness } = await import(url)
  if (!['install', 'update', 'version'].every((method) => typeof harness?.[method] === 'function')) {
    throw new Error(`${name}.ts must export install, update, and version`)
  }
  return harness
}

export default (async ({ args, ctx }) => {
  const platform = process.env.TM_HARNESS_PLATFORM
  if (platform && ctx.platform !== platform) return
  const statePath = join(ctx.stateDir, 'state', 'harness-update.json')
  const logPath = join(ctx.stateDir, 'logs', 'harness-update.log')
  mkdirSync(dirname(logPath), { recursive: true })
  const log = (line: string) =>
    appendFileSync(logPath, `${new Date().toISOString()} ${line}\n`)

  const failures: string[] = []
  const versions = new Map<string, Pick<HarnessVersionResult, 'installed' | 'version'>>()
  for (const name of new Set(args)) {
    try {
      const harness = await loadHarness(name, ctx)
      const before = await harness.version({ ctx })
      versions.set(name, { installed: before.installed, version: before.version })
      let after
      try {
        const result = before.installed
          ? await harness.update({ ctx })
          : await harness.install({ ctx })
        if ('message' in result && result.message) log(`${name} ${result.message}`)
      } finally {
        after = await harness.version({ ctx })
        versions.set(name, { installed: after.installed, version: after.version })
      }
      if (!after.installed) throw new Error('binary absent after install')
      if (!after.version) throw new Error('version probe failed')
      log(`${name} ${before.version ?? 'unavailable'} -> ${after.version}`)
    } catch (error) {
      const detail = (error instanceof Error ? error.message : String(error))
        .replace(/\s+/g, ' ').slice(-300)
      log(`${name} failed: ${detail}`)
      failures.push(`${name}: ${detail}`)
    }
  }

  let previous: string[] = []
  if (existsSync(statePath)) {
    try {
      const parsed = JSON.parse(readFileSync(statePath, 'utf8'))
      if (Array.isArray(parsed?.failures)) previous = parsed.failures
    } catch {
      // a malformed receipt has no prior failure set
    }
  }
  mkdirSync(dirname(statePath), { recursive: true })
  const staged = `${statePath}.${process.pid}.new`
  writeFileSync(staged, JSON.stringify({
    at: new Date().toISOString(),
    failures,
    versions: Object.fromEntries(versions),
  }))
  renameSync(staged, statePath)

  if (failures.length > 0 && JSON.stringify(previous) !== JSON.stringify(failures)) {
    return { output: `harness-update: ${failures.join('; ')} (log ${logPath})` }
  }
}) satisfies HookScript
