import { createHash } from 'node:crypto'
import { mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs'
import { basename, dirname, join } from 'node:path'
import type { ProcessAttribution, ProcessSample, StandingScript, StandingScriptInput } from 'team-machine'
import { AgentTabs, openedUrls } from '../lib/agent-tabs'
import { ClaimedResources, endedBefore } from './resource-sweep'

const sender = 'process-hygiene'
const hotCores = 0.9
const sustainMs = 15 * 60_000
const repeatMs = 2 * 60 * 60_000
const quietSeconds = 30 * 60

type Cpu = ProcessSample['cpu'][number]
type SeenCpu = { since: number; reported?: number }
type History = { at: number; cpu: Record<string, SeenCpu>; suspended: Record<string, number> }

function readOptional(path: string) {
  try {
    return readFileSync(path, 'utf8')
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== 'ENOENT') throw error
  }
}

function loadRoute(stateDir: string, title: string, body: string) {
  const yaml = readOptional(join(stateDir, 'config', 'machine-alerts.yaml'))
  if (!yaml) return
  const { YAML } = (globalThis as typeof globalThis & { Bun: { YAML: { parse(text: string): unknown } } }).Bun
  const config = YAML.parse(yaml) as { routes?: { pattern: string; session: string }[] } | null
  for (const rule of config?.routes ?? []) {
    const flags = /^\(\?([ims]+)\)/.exec(rule.pattern)
    const pattern = flags ? rule.pattern.slice(flags[0].length) : rule.pattern
    if (new RegExp(pattern, flags?.[1]).test(`${title}\n${body}`)) return rule.session
  }
}

// other load monitors use these receipts to recognize the same process episode.
function cpuEpisode(stateDir: string, unit: Cpu, startedMs: number, nowMs: number) {
  const start = Math.floor(startedMs / 1000)
  const now = Math.floor(nowMs / 1000)
  const file = join(stateDir, 'alert-episodes', String(unit.pid))
  const [header = '', ...lines] = readOptional(file)?.trim().split('\n') ?? []
  const [started = NaN, lastSeen = NaN] = header.split(/\s+/).map(Number)
  const live = Math.abs(started - start) <= 5 && now - lastSeen <= quietSeconds
  const sources = new Map<string, string[]>()
  if (live) {
    for (const line of lines) {
      const [name, ...reading] = line.trim().split(/\s+/)
      if (name && reading.length === 2) sources.set(name, reading)
    }
  }
  const previous = Number(sources.get(sender)?.[0] ?? 0)
  const escalated = live && previous > 0 && unit.cores >= 2 * previous
  function record(reported: boolean) {
    if (reported || !sources.has(sender)) sources.set(sender, [unit.cores.toFixed(2), '0'])
    mkdirSync(dirname(file), { recursive: true })
    const temporary = `${file}.${process.pid}`
    const rows = [...sources].map(([source, reading]) => `${source} ${reading.join(' ')}`)
    writeFileSync(temporary, [`${live ? started : start} ${now}`, ...rows, ''].join('\n'))
    renameSync(temporary, file)
  }
  return { live, escalated, record }
}

function describe(owner: ProcessAttribution): string {
  switch (owner.kind) {
    case 'session': return owner.live ? `session ${owner.id}` : `session ${owner.id} (ended)`
    case 'foreign': return `session ${owner.id}${owner.machine ? ` of machine ${owner.machine}` : ' (other machine)'}`
    case 'browser': return `${owner.app} (a browser)`
    case 'ssh': return `launched over SSH from ${owner.from}`
    case 'system': return 'system'
    case 'unprovable': return 'process environment unavailable'
    case 'unmanaged': return 'started outside Team Machine'
  }
}

async function showSession(tm: StandingScriptInput['tm'], id: string) {
  try {
    return await tm.sessions.show(id)
  } catch (error) {
    if (typeof error !== 'object' || error === null || !('status' in error) || error.status !== 404) throw error
  }
}

function describeCpu(unit: Cpu, durationMs: number) {
  const busiest = unit.busiest
  return `\`${basename(unit.exe)}\` pid ${unit.pid} at ${unit.cores.toFixed(1)} cores for ${Math.floor(durationMs / 60_000)} min`
    + (unit.members > 1 ? ` across ${unit.members} processes` : '')
    + (busiest ? `, busiest ${basename(busiest.exe)} pid ${busiest.pid} at ${busiest.cores.toFixed(1)}` : '')
}

export default (async ({ tm, state, events, ctx, args }) => {
  const manageResources = ctx.platform === 'darwin' && args.includes('--resources')
  const tabs = new AgentTabs()
  const resources = new ClaimedResources()
  const send = (target: string, body: string, key: string) => state.once(key, (id) =>
    tm.mail.send(target, { from: sender, body, client_message_id: id }))
  let history = state.get<History>('history') ?? { at: 0, cpu: {}, suspended: {} }
  for await (const event of events) {
    if (event.event !== 'process.sampled' || event.ts_ms <= history.at) continue
    const now = event.ts_ms
    const sample = event.payload
    const next: History = { at: now, cpu: {}, suspended: {} }
    const sessions = new Map<string, ReturnType<typeof showSession>>()
    const session = (id: string) => {
      let lookup = sessions.get(id)
      if (!lookup) sessions.set(id, lookup = showSession(tm, id))
      return lookup
    }
    const ledger = openedUrls(ctx.stateDir, sample.machine, now)
    const load: { line: string; key: string; seen: SeenCpu; episode?: ReturnType<typeof cpuEpisode> }[] = []
    for (const unit of sample.cpu) {
      const interval = sample.interval_start_ms
      if (unit.cores < hotCores || interval === null) continue
      const key = `${unit.pid}:${unit.start}`
      const prior = history.cpu[key]
      const since = interval === history.at ? prior?.since ?? interval : interval
      const seen = next.cpu[key] = { since, reported: prior?.reported }
      const duration = now - since
      if (duration < sustainMs || unit.daemon_descendant || unit.ci_live) continue
      const episode = unit.started_ms === null ? undefined : cpuEpisode(ctx.stateDir, unit, unit.started_ms, now)
      if (episode?.live && !episode.escalated) {
        episode.record(false)
        seen.reported ??= now
        continue
      }
      if (seen.reported !== undefined && (unit.owner.kind === 'system' || unit.owner.kind === 'ssh'
        || (now - seen.reported < repeatMs && !episode?.escalated))) continue
      const what = describeCpu(unit, duration)
      const receipt = `cpu:${key}:${since}:${seen.reported ?? 0}`
      try {
        const attribution = unit.owner
        const owner = attribution.kind === 'session' || attribution.kind === 'foreign'
          ? await session(attribution.id) : undefined
        if (owner?.live) {
          await send(owner.id, `[team-machine process hygiene] on ${sample.machine_label}, a process you started is using sustained CPU. ${what}.`, receipt)
          seen.reported = now
          episode?.record(true)
        } else {
          const urls = attribution.kind === 'browser'
            ? [...new Map([...ledger].sort((a, b) => a.at - b.at).map((entry) => [entry.url, entry])).values()]
              .sort((a, b) => b.at - a.at).slice(0, 6).map(({ url, session }) => `${url} (${session})`)
            : []
          load.push({ line: [`${what}: ${describe(attribution)}`, unit.vm, unit.ci,
            urls.length ? `agent-opened tabs here: ${urls.join(', ')}` : undefined].filter(Boolean).join('; '),
            key: receipt, seen, episode })
        }
      } catch (error) {
        console.error(`CPU notice for pid ${unit.pid}: ${error}`)
      }
    }

    if (load.length) {
      const title = `Sustained CPU on ${sample.machine_label}`
      const body = `[process hygiene] ${title}:\n${load.map(({ line }) => line).join('\n')}`
      try {
        const target = loadRoute(ctx.stateDir, title, body)
        if (target) {
          const key = createHash('sha256').update(load.map(({ key }) => key).sort().join(',')).digest('hex')
          const delivered = await send(target, body, `load:${key}`)
          for (const row of load) {
            row.seen.reported = now
            if (delivered) row.episode?.record(true)
          }
        }
      } catch (error) {
        console.error(`CPU load notice: ${error}`)
      }
    }

    for (const unit of sample.suspended) {
      if (basename(unit.exe) !== 'Google Chrome for Testing' || unit.owner.kind !== 'session' || !unit.owner.live) continue
      const key = `${unit.pid}:${unit.started_ms}`
      const since = next.suspended[key] = history.suspended[key] ?? now
      try {
        await send(unit.owner.id, `[team-machine process hygiene] on ${sample.machine_label}, Chrome for Testing pid ${unit.pid} was suspended by macOS. Browser automation can hang until you stop it and retry when memory is available.`,
          `suspended:${key}:${since}`)
      } catch (error) {
        console.error(`Suspended browser notice for pid ${unit.pid}: ${error}`)
      }
    }
    state.put('history', next)
    state.prune(now - 24 * 60 * 60_000)
    history = next

    if (!manageResources || sample.idle_sessions === null) continue
    const idle = new Set(sample.idle_sessions)
    try {
      await tabs.tick(ledger, now, async (id) => {
        const record = await session(id)
        return record?.local === true && (record.live ? idle.has(id)
          : endedBefore(record, now - sample.ended_grace_ms))
      })
    } catch (error) {
      console.error(`Agent tab sweep: ${error}`)
    }
    try {
      await resources.tick(sample, now, ctx, session)
    } catch (error) {
      console.error(`Claimed resource sweep: ${error}`)
    }
  }
}) satisfies StandingScript
