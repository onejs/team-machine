// runtime probe for the Zero-owned outgoing chat row.
//
// fires `message.send` at a live session exactly like the composer does and
// prints every change the feed's own `message` query would render: the
// optimistic row before the push ack, the row after the ack (seeded by the
// daemon inside the push transaction), and the durable row the timeline fold
// writes at delivery. Then stops the session, resends, and shows the row
// settle to `failed`, and discards it.
//
//   TM_HOME=<state dir with serve.info> TM_SESSION_ID=<live session> \
//     bun scripts/zero-send-row-probe.ts
//
// exit 0 only when every stage was observed.
import { spawnSync } from 'node:child_process'
import { zql } from '../features/tm/data/queryBuilder'
import { connectHeadless } from '../features/tm/zero/core'
import { daemonZeroTransport } from '../features/tm/zero/daemonZeroTransport'
import { daemonBaseUrl, readServeInfo } from './lib/daemon'

const sessionId = process.env.TM_SESSION_ID
if (!sessionId) throw new Error('TM_SESSION_ID is required')
const serveInfo = readServeInfo()
const baseUrl = daemonBaseUrl(serveInfo)
const started = Date.now()
const stamp = () => `${String(Date.now() - started).padStart(6, ' ')}ms`

// the same client the app mounts: limesync mutators bound to the generated
// models and the daemon HTTP pull transport, against the daemon's /zero mount.
const headless = connectHeadless({
  server: `${baseUrl}/zero`,
  userID: 'team-machine',
  auth: serveInfo.token ?? undefined,
  transport: daemonZeroTransport,
  storageKey: `send-row-probe-${started.toString(36)}`,
} as never)
const zero = headless.zero as unknown as {
  materialize: (query: unknown) => { data: unknown; addListener: (fn: (rows: unknown) => void) => () => void }
  mutate: { message: { send: (input: unknown) => MutationResult; discard: (input: unknown) => MutationResult } }
}
type MutationResult = { client: Promise<unknown>; server: Promise<unknown> }

type Row = { id: string; seq: number; status?: string | null; body?: string | null; title: string }
const view = zero.materialize(
  zql.message.where('session_id', sessionId).orderBy('seq', 'desc').limit(50)
)
let last = ''
const observed: string[] = []
function describe(rows: readonly Row[], id: string) {
  const row = rows.find((candidate) => candidate.id === id)
  return row ? `present seq=${row.seq} status=${row.status ?? 'null'} title=${row.title}` : 'absent'
}
function watch(id: string, label: string) {
  // record transitions only; the row is expected absent when the watch starts.
  last = describe(view.data as readonly Row[], id)
  return view.addListener((rows) => {
    const state = describe(rows as readonly Row[], id)
    if (state === last) return
    last = state
    observed.push(`${label}:${state}`)
    console.log(`[probe] ${stamp()} ${label} row ${state}`)
  })
}
async function settle(ms: number) {
  await new Promise((resolve) => setTimeout(resolve, ms))
}
async function until(predicate: () => boolean, ms: number, what: string) {
  const deadline = Date.now() + ms
  while (Date.now() < deadline) {
    if (predicate()) return
    await settle(50)
  }
  throw new Error(`timed out waiting for ${what}`)
}

await until(() => view.data !== undefined, 10_000, 'initial message window')
console.log(`[probe] ${stamp()} window has ${(view.data as Row[]).length} rows`)

// stage 1: ordinary send to a live session.
const id = `local:${sessionId}:${Date.now()}:probe`
const stop1 = watch(id, 'send')
const result = zero.mutate.message.send({ id, sessionId, text: `probe ${id}`, tsMs: Date.now() })
console.log(`[probe] ${stamp()} mutate fired; row ${describe(view.data as Row[], id)}`)
await result.client
console.log(`[probe] ${stamp()} client applied; row ${describe(view.data as Row[], id)}`)
await result.server
console.log(`[probe] ${stamp()} server acked; row ${describe(view.data as Row[], id)}`)
await until(
  () => {
    const row = (view.data as Row[]).find((candidate) => candidate.id === id)
    return !!row && row.status == null
  },
  20_000,
  'the durable delivered row (status null) to replace the seeded one'
)
console.log(`[probe] ${stamp()} delivered; row ${describe(view.data as Row[], id)}`)
stop1()
if (observed.some((entry) => entry === 'send:absent')) {
  throw new Error(`the row vanished between the optimistic write and delivery: ${observed.join(' | ')}`)
}

// stage 2: send to a stopped session; the daemon acks the push and then fails
// the delivery, and the row must settle to failed instead of sending forever.
const stopped = spawnSync(process.env.TM_BIN ?? 'tm', ['stop', sessionId], {
  // the CLI reads project config from cwd; the isolated home knows no repo sets.
  cwd: home,
  env: { ...process.env, TM_HOME: home, TM_SESSION: undefined, TM_TOKEN: undefined, TM_ROLE: undefined, TM_ROLE_TOKEN: undefined },
  encoding: 'utf8',
})
console.log(`[probe] ${stamp()} tm stop exit=${stopped.status} ${stopped.stdout.trim()} ${stopped.stderr.trim()}`)
await settle(1500)
const failedId = `local:${sessionId}:${Date.now()}:probe-failed`
const stop2 = watch(failedId, 'failed-send')
const failing = zero.mutate.message.send({ id: failedId, sessionId, text: `probe ${failedId}`, tsMs: Date.now() })
await failing.client
console.log(`[probe] ${stamp()} client applied; row ${describe(view.data as Row[], failedId)}`)
await failing.server.catch((error: unknown) => {
  console.log(`[probe] ${stamp()} server rejected the push: ${String(error)}`)
})
await until(
  () => (view.data as Row[]).find((candidate) => candidate.id === failedId)?.status === 'failed',
  20_000,
  'the seeded row to settle as failed'
)
console.log(`[probe] ${stamp()} failed; row ${describe(view.data as Row[], failedId)}`)

// stage 3: discard the failed row.
const discard = zero.mutate.message.discard({ id: failedId })
await discard.client
console.log(`[probe] ${stamp()} discard applied; row ${describe(view.data as Row[], failedId)}`)
await discard.server
await settle(500)
console.log(`[probe] ${stamp()} discard acked; row ${describe(view.data as Row[], failedId)}`)
stop2()
if ((view.data as Row[]).some((candidate) => candidate.id === failedId)) {
  throw new Error('the discarded row is still in the window after the server ack')
}
console.log(`[probe] PASS ${observed.join(' | ')}`)
await headless.close()
process.exit(0)
