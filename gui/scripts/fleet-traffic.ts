// measures how much Zero update traffic the fleet sends a phone's Chats list.
//
// subscribes to the queries the iOS Chats list and its visible rows hold, against
// the local daemon, and counts view publications and changed rows per table. only
// counts leave this process, so the output is safe to keep with lab evidence.
//
//   bun scripts/fleet-traffic.ts --minutes 10 [--out traffic.json]
import { parseArgs } from 'node:util'
import { zql } from '../features/tm/data/queryBuilder'
import { connectHeadless } from '../features/tm/zero/core'
import { daemonZeroTransport } from '../features/tm/zero/daemonZeroTransport'
import { machineAccounts, machines, machineStorage } from '../features/tm/data/machine/queries'
import { mobileRecentExitedSessionRoster, mobileSessionRoster, sessions } from '../features/tm/data/session/queries'
import { hotTaskAssignments } from '../features/tm/data/task/queries'
import { allInboxItems } from '../features/tm/data/inbox_item/queries'
import { daemonBaseUrl, readServeInfo } from './lib/daemon'

const { values } = parseArgs({ options: { minutes: { type: 'string', default: '10' }, out: { type: 'string' } } })
const minutes = Number(values.minutes)
if (!(minutes > 0 && minutes <= 240)) throw new Error('--minutes must be between 0 and 240')

const serveInfo = readServeInfo()
const baseUrl = daemonBaseUrl(serveInfo)
const connectedAt = Date.now()
const headless = connectHeadless({
  server: `${baseUrl}/zero`,
  userID: 'team-machine',
  auth: serveInfo.token ?? undefined,
  transport: daemonZeroTransport,
  storageKey: `fleet-traffic-${connectedAt.toString(36)}`,
} as never)
const zero = headless.zero as unknown as {
  materialize: (query: unknown) => { data: unknown; addListener: (fn: (rows: unknown) => void) => () => void }
}

// the roster is the list itself; `sessions` carries the hot columns the visible
// rows read through their point queries, so its churn bounds that traffic.
const views = {
  session_roster: mobileSessionRoster(),
  session_roster_exited: mobileRecentExitedSessionRoster(),
  session_hot_columns: sessions(),
  machine: machines(),
  machine_account: machineAccounts(),
  machine_storage: machineStorage(),
  task_assignment_hot: hotTaskAssignments(),
  inbox_item: allInboxItems(),
  message_recent: zql.message.orderBy('ts_ms', 'desc').limit(400),
}

// hydration arrives in several publications; count traffic only after it settles.
const warmupMs = 20_000
const started = connectedAt + warmupMs
type Stat = { rows: number; publications: number; changedRows: number }
const stats: Record<string, Stat> = {}
const rowKey = (row: Record<string, unknown>) =>
  String(row.id ?? row.machine_id ?? row.item_id ?? row.share_id ?? JSON.stringify(row).slice(0, 80))

for (const [name, query] of Object.entries(views)) {
  const stat: Stat = { rows: 0, publications: 0, changedRows: 0 }
  stats[name] = stat
  const view = zero.materialize(query)
  let previous = new Map<string, string>()
  const read = (data: unknown) => {
    const rows = (Array.isArray(data) ? data : data ? [data] : []) as Record<string, unknown>[]
    const next = new Map(rows.map((row) => [rowKey(row), JSON.stringify(row)]))
    if (Date.now() >= started) {
      let changed = 0
      for (const [key, value] of next) if (previous.get(key) !== value) changed++
      for (const key of previous.keys()) if (!next.has(key)) changed++
      if (changed) {
        stat.publications++
        stat.changedRows += changed
      }
    }
    stat.rows = next.size
    previous = next
  }
  if (view.data !== undefined) read(view.data)
  view.addListener(read)
}

function report() {
  const elapsedMin = (Date.now() - started) / 60_000
  const perMinute = Object.fromEntries(Object.entries(stats).map(([name, stat]) => [name, {
    rows: stat.rows,
    publicationsPerMin: +(stat.publications / elapsedMin).toFixed(2),
    changedRowsPerMin: +(stat.changedRows / elapsedMin).toFixed(2),
  }]))
  return { startedAt: new Date(started).toISOString(), minutes: +elapsedMin.toFixed(2), views: perMinute }
}

await new Promise((resolve) => setTimeout(resolve, warmupMs))
const timer = setInterval(() => console.log(JSON.stringify(report())), 60_000)
await new Promise((resolve) => setTimeout(resolve, minutes * 60_000))
clearInterval(timer)
const result = report()
console.log(JSON.stringify(result, null, 2))
if (values.out) await Bun.write(values.out, JSON.stringify(result, null, 2))
process.exit(0)
