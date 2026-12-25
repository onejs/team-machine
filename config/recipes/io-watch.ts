import type { HookScript } from 'team-machine'
import { spawnSync } from 'node:child_process'
import {
  mkdirSync,
  readdirSync,
  readFileSync,
  readlinkSync,
  renameSync,
  statSync,
  writeFileSync,
} from 'node:fs'
import { hostname } from 'node:os'
import { join } from 'node:path'

interface IoWatchState {
  samples: Record<string, Array<[number, number]>>
  // the pid:start of every process above each sampled one, nearest first
  ancestors: Record<string, string[]>
  alerted: Record<string, number>
}

function readText(path: string): string | null {
  try {
    return readFileSync(path, 'utf8')
  } catch {
    return null
  }
}

function procStat(pid: string): { parent: string; start: string } | null {
  const stat = readText(`/proc/${pid}/stat`)
  const fields = stat?.slice(stat.lastIndexOf(')') + 2).split(' ')
  const parent = fields?.[1]
  const start = fields?.[19]
  return parent && start ? { parent, start } : null
}

function alive(key: string): boolean {
  const [pid, start] = key.split(':')
  return procStat(pid!)?.start === start
}

/**
 * Wake a recipient when a user process sustains a disk write rate above
 * `gibPerHour` across `hours` on Linux (at most once per day per process).
 * Args: [recipient (optional), gibPerHour = '25', hours = '6']
 */
export default (({ args, ctx }) => {
  if (ctx.platform !== 'linux') return
  const recipient = args[0]?.trim()
  const gibPerHour = Number(args[1] ?? '25')
  const hours = Number(args[2] ?? '6')
  const windowMs = hours * 3_600_000

  const stateDir = join(ctx.stateDir, 'io-watch')
  mkdirSync(stateDir, { recursive: true })
  const stateFile = join(stateDir, 'state.json')
  const now = Date.now()
  const uid = process.getuid?.() ?? -1

  let previous: IoWatchState = { samples: {}, ancestors: {}, alerted: {} }
  const existing = readText(stateFile)
  if (existing) {
    previous = { ...previous, ...(JSON.parse(existing) as IoWatchState) }
  }

  const samples: Record<string, Array<[number, number]>> = {}
  const ancestors: IoWatchState['ancestors'] = {}
  const current: Record<string, string> = {}
  for (const pid of readdirSync('/proc').filter((name) => /^\d+$/.test(name))) {
    let owner: number
    try {
      owner = statSync(`/proc/${pid}`).uid
    } catch {
      continue
    }
    if (owner !== uid) continue
    const io = readText(`/proc/${pid}/io`)
    const stat = procStat(pid)
    if (!io || !stat) continue
    const written = Number(io.match(/^write_bytes: (\d+)$/m)?.[1] ?? 0)
    if (written < 2 ** 30) continue
    // a runner listener sums every job it ran, and jobs shorter than a sample interval cannot be discounted.
    // a job that writes too much is sampled under its own pid.
    if (readText(`/proc/${pid}/cmdline`)?.includes('Runner.Listener')) continue
    const key = `${pid}:${stat.start}`
    const kept = (previous.samples[key] ?? []).filter(([at]) => now - at <= windowMs + 1_800_000)
    samples[key] = [...kept, [now, written]]
    current[key] = pid
    const chain: string[] = []
    for (let parent = stat.parent; parent !== '0'; ) {
      const above = procStat(parent)
      if (!above) break
      chain.push(`${parent}:${above.start}`)
      parent = above.parent
    }
    ancestors[key] = chain
  }

  // reaping adds a child's whole counter to its parent in one step. move what each
  // exited process had written into the earlier samples of whoever absorbed it.
  for (const [key, series] of Object.entries(previous.samples)) {
    if (alive(key)) continue
    const heir = previous.ancestors[key]?.find(alive)
    const gone = series.at(-1)
    if (!heir || !gone) continue
    for (const point of samples[heir]?.slice(0, -1) ?? []) point[1] += gone[1]
  }

  const alerted: Record<string, number> = Object.fromEntries(
    Object.entries(previous.alerted).filter(([key, at]) => current[key] && now - at < 86_400_000),
  )

  for (const [key, series] of Object.entries(samples)) {
    const first = series[0]
    const last = series[series.length - 1]
    if (!first || !last) continue
    const [firstAt, firstBytes] = first
    const [, lastBytes] = last
    if (now - firstAt < windowMs || alerted[key]) continue
    const rate = (lastBytes - firstBytes) / 2 ** 30 / ((now - firstAt) / 3_600_000)
    if (rate < gibPerHour) continue
    const pid = current[key]
    if (!pid) continue
    const command = (readText(`/proc/${pid}/cmdline`) ?? '')
      .replace(/\0/g, ' ')
      .trim()
      .slice(0, 300)
    let cwd = '?'
    try {
      cwd = readlinkSync(`/proc/${pid}/cwd`)
    } catch {
      // process exited or unreadable
    }
    const host = hostname().split('.')[0] ?? hostname()
    const message = `[io-watch on ${host}] pid ${pid} has written ${rate.toFixed(1)} GiB/hour for ${((now - firstAt) / 3_600_000).toFixed(1)} hours, its children's writes included; cwd ${cwd}, command ${command}. Find what each run rewrites and remove the cause.`
    if (!recipient) {
      console.log(message)
      alerted[key] = now
      continue
    }
    const wake = spawnSync('tm', ['session', 'wake', recipient, '-m', message], {
      encoding: 'utf8',
      timeout: 20_000,
    })
    if (wake.status === 0) {
      alerted[key] = now
    } else {
      console.error(`io-watch: cannot wake ${recipient}: ${`${wake.stdout}${wake.stderr}`.trim()}`)
    }
  }

  const staged = `${stateFile}.${process.pid}`
  writeFileSync(staged, JSON.stringify({ samples, ancestors, alerted }))
  renameSync(staged, stateFile)
}) satisfies HookScript
