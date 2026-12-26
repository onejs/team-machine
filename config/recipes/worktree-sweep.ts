import type { StandingScript } from 'team-machine'
import { lstatSync, readdirSync, readFileSync, statfsSync } from 'node:fs'
import { isAbsolute, join } from 'node:path'

// pressure gives one serial pass more time.
// args: seconds between discovery passes (default 1800), retired backlog alert
// age in hours (0 disables), hours between reminders (0 sends once). a drive with
// room to spare never alerts.

const second = 1_000
const hour = 3_600_000
const cadence = 30 * second
const checkTreePrefix = '.tm-retired-check-tree-'
const bins = ['.trash', '.archive']
// dry-run custody checks per bin and pass; later overdue entries count as backlog.
const custodyChecks = 10
// a drive with more room than this lets deletes wait for measurements and builds, so an old entry is no fault.
// external drives start draining at speed below this (external_used_percent.start in ops/disk.yaml).
const roomyFraction = 0.15

type Policy = { maintenance_free_disk_gib: number | null; worktree_root: string | null; storage_fallback_root: string | null }
type Entry = { name: string; path: string; retired_at: number; v2: boolean }
type Breach = { key: string; over: number; total: number; oldest: string; oldestAgeMs: number }
type Episode = { active: boolean; last_sent_ms: number }

async function tm(args: string[], timeout: number): Promise<{ code: number; stdout: string; stderr: string }> {
  const child = Bun.spawn(['tm', ...args], { stdout: 'pipe', stderr: 'pipe', timeout, killSignal: 'SIGKILL' })
  const [code, stdout, stderr] = await Promise.all([child.exited, child.stdout.text(), child.stderr.text()])
  return { code, stdout, stderr }
}

function isDir(path: string) {
  try {
    return lstatSync(path).isDirectory()
  } catch {
    return false
  }
}

function retiredEntries(bin: string): Entry[] {
  let names: string[]
  try {
    names = readdirSync(bin)
  } catch {
    return []
  }
  return names.flatMap((name) => {
    const path = join(bin, name)
    if (name === '.held' || name === '.drain.lock' || !isDir(path)) return []
    try {
      const marker = JSON.parse(readFileSync(join(path, '.tm-trash'), 'utf8')) as { version?: number; trashed_at_ms?: number }
      if ((marker.version !== 1 && marker.version !== 2) || !Number.isSafeInteger(marker.trashed_at_ms)) return []
      return [{ name, path, retired_at: marker.trashed_at_ms!, v2: marker.version === 2 }]
    } catch {
      return []
    }
  })
}

function checkTrees(root: string): Entry[] {
  let names: string[]
  try {
    names = readdirSync(root)
  } catch {
    return []
  }
  return names.flatMap((name) => {
    const path = join(root, name)
    if (!name.startsWith(checkTreePrefix)) return []
    try {
      const stat = lstatSync(path)
      return stat.isDirectory() ? [{ name, path, retired_at: stat.mtimeMs, v2: false }] : []
    } catch {
      return []
    }
  })
}

export function roomy(root: string) {
  try {
    const fs = statfsSync(root)
    return fs.bavail > fs.blocks * roomyFraction
  } catch {
    return false
  }
}

const salvageFailed = (entry: Entry) => {
  try {
    return lstatSync(join(entry.path, '.tm-salvage-failed')).isFile()
  } catch {
    return false
  }
}

// an overdue entry the drain would keep (attached, unconfirmed or held) is
// custody, not a lagging drain.
async function drainable(entry: Entry): Promise<boolean> {
  const plan = await tm(['git', 'worktree', 'prune', '--entry', entry.path, '--json'], 60 * second)
  if (plan.code !== 0) return false
  const report = JSON.parse(plan.stdout) as { rows: { action: string }[] }
  return report.rows.some((row) => row.action === 'removed')
}

export async function breach(key: string, entries: Entry[], thresholdMs: number, now: number, custody: boolean): Promise<Breach | undefined> {
  let checks = 0
  const counted: Entry[] = []
  for (const entry of entries.sort((a, b) => a.retired_at - b.retired_at)) {
    if (custody && salvageFailed(entry)) continue
    if (custody && entry.v2 && now - entry.retired_at >= thresholdMs && checks++ < custodyChecks && !(await drainable(entry))) continue
    counted.push(entry)
  }
  const over = counted.filter((entry) => now - entry.retired_at >= thresholdMs).length
  const oldest = counted[0]
  if (!over || !oldest) return
  return { key, over, total: counted.length, oldest: oldest.name, oldestAgeMs: now - oldest.retired_at }
}

export default (async ({ ctx, args, state, events }) => {
  const discoverMs = Number(args[0] ?? 1800) * second
  const alertMs = Number(args[1] ?? 0) * hour
  const remindMs = Number(args[2] ?? 0) * hour
  if (!(discoverMs > 0) || !(alertMs >= 0) || !(remindMs >= 0)) throw new Error(`invalid worktree-sweep args: ${args.join(' ')}`)
  const expand = (path: string) => path.replace(/^~(?=\/|$)/, ctx.loginHome)
  const defaultState = join(ctx.loginHome, '.team-machine')

  async function roots(): Promise<{ roots: string[]; floorGib: number | null }> {
    const run = await tm(['machine', 'policy', '--json'], 30 * second)
    if (run.code !== 0) throw new Error(`machine policy failed (${run.code}): ${run.stderr.trim().split('\n').at(-1)}`)
    const policy = JSON.parse(run.stdout) as Policy
    const found = [ctx.stateDir === defaultState ? join(ctx.loginHome, '.worktrees') : join(ctx.stateDir, 'worktrees')]
    if (policy.worktree_root) found.push(expand(policy.worktree_root))
    if (policy.storage_fallback_root) found.push(join(expand(policy.storage_fallback_root), 'worktrees'))
    return { roots: [...new Set(found.filter(isAbsolute))], floorGib: policy.maintenance_free_disk_gib }
  }

  function underPressure(found: string[], floorGib: number | null, now: number) {
    for (const root of found) {
      if (floorGib !== null) {
        try {
          const fs = statfsSync(root)
          if (fs.bavail * fs.bsize < floorGib * 1024 ** 3) return true
        } catch {}
      }
      if (!alertMs) continue
      const aged = (entry: Entry) => now - entry.retired_at >= alertMs / 2
      if (bins.some((bin) => retiredEntries(join(root, bin)).some((entry) => aged(entry) && !salvageFailed(entry)))) return true
      if (checkTrees(root).some(aged)) return true
    }
    return false
  }

  async function alertBacklog(found: string[], now: number) {
    const breaches: Breach[] = []
    const crowded = state.get<Record<string, number>>('crowded_since') ?? {}
    for (const root of found) {
      if (roomy(root)) {
        delete crowded[root]
        continue
      }
      // entries may wait while the drive has room, so the drain gets the alert window from when it stops.
      if (now - (crowded[root] ??= now) < alertMs) continue
      for (const bin of bins) {
        const found = await breach(join(root, bin), retiredEntries(join(root, bin)), alertMs, now, true)
        if (found) breaches.push(found)
      }
      const trees = await breach(`${root}/${checkTreePrefix}*`, checkTrees(root), alertMs, now, false)
      if (trees) breaches.push(trees)
    }
    state.put('crowded_since', crowded)
    const episodes = state.get<Record<string, Episode>>('episodes') ?? {}
    for (const found of breaches) {
      const episode = episodes[found.key]
      const remind = episode?.active === true
      if (remind && !(remindMs > 0 && now - episode.last_sent_ms >= remindMs)) continue
      const hours = (found.oldestAgeMs / hour).toFixed(1)
      const body = `${found.over} of ${found.total} retired entries in ${found.key} are older than ${alertMs / hour}h (oldest \`${found.oldest}\` at ${hours}h)${remind ? ', still' : ''}: the retirement drain is behind`
      const sent = await tm(['app', 'alert', '--agents', '--severity', 'warn',
        '--title', `retired-entry disk drain backlog over age in ${found.key}`, '--', body], 60 * second)
      if (sent.code === 0) episodes[found.key] = { active: true, last_sent_ms: now }
      else console.error(`retired backlog alert unsent for ${found.key}: ${sent.stderr.trim()}`)
    }
    for (const [key, episode] of Object.entries(episodes)) {
      if (!breaches.some((found) => found.key === key)) episode.active = false
    }
    state.put('episodes', episodes)
  }

  let locations: Awaited<ReturnType<typeof roots>> | undefined
  async function pass() {
    const now = Date.now()
    const discover = now - (state.get<number>('discovered_at') ?? 0) >= discoverMs
    if (discover || !locations) locations = await roots()
    const { roots: found, floorGib } = locations
    const budget = underPressure(found, floorGib, now) ? '480' : '240'
    const run = await tm(['git', 'worktree', 'prune', '--apply', '--scheduled', discover ? 'discover' : 'resume',
      '--budget-secs', budget, '--json'], 10 * 60 * second)
    if (run.code !== 0) throw new Error(`worktree prune failed (${run.code}): ${run.stderr.trim().split('\n').at(-1)}`)
    if (run.stderr.trim()) console.error('worktree sweep:', run.stderr.trim())
    if (!discover) return
    state.put('discovered_at', now)
    if (alertMs) await alertBacklog(found, Date.now())
  }

  let timer: ReturnType<typeof setTimeout> | undefined
  let stopped = false
  async function tick() {
    try {
      await pass()
    } catch (error) {
      console.error('worktree sweep', error)
    }
    if (!stopped) timer = setTimeout(tick, cadence)
  }
  void tick()
  try {
    for await (const _event of events) {
      // standing hooks receive transitions even when their work is timer-driven.
    }
  } finally {
    stopped = true
    clearTimeout(timer)
  }
}) satisfies StandingScript
