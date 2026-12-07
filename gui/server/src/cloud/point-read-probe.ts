// READ-ONLY cloud probe. Answers one question: where is a session's row in the
// cloud projection? A point read (sessionById, unfiltered) against the filtered
// fleet views discriminates "absent from the cloud" from "present but filtered",
// and those lead in opposite directions.
//
// Issues no mutations. Uses a temp KV store and its own storageKey so it cannot
// disturb the running cloud writer's local state.
import { mkdtemp } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { Zero } from 'limesync/zero'
import { installHttpPullTransport } from 'limesync/client'

import { queries } from 'limesync:app/server'
import { teamMachineZeroSchema } from '../../../features/tm/zeroSchema'
import { createTeamMachineCloudCodec, loadCloudWriterConfig } from './codec'
import { createSQLiteKVStoreProvider } from './sqlite-kv'
import { CLOUD_WRITER_ROLE, createCloudMutators, type CloudWriterContext } from './mutators'

const SESSION_ID = process.env.PROBE_SESSION ?? 'a2821'
const MACHINE_ID = process.env.PROBE_MACHINE ?? 'mc-demo00000004'
const SELF_ID = process.env.PROBE_SELF ?? 'mc-demo00000008'

const config = await loadCloudWriterConfig()
const codec = await createTeamMachineCloudCodec(config)
installHttpPullTransport({ origin: config.origin, payloadCodec: codec })
const mutators = createCloudMutators({
  networkID: config.networkID,
  codecID: codec.compatibilityID,
})
const context: CloudWriterContext = {
  role: CLOUD_WRITER_ROLE,
  sourceID: SELF_ID,
  networkID: config.networkID,
}
const storeRoot = await mkdtemp(join(tmpdir(), 'team-machine-cloud-point-read-'))
const zero = new Zero({
  server: config.origin,
  userID: SELF_ID,
  auth: config.authToken,
  schema: teamMachineZeroSchema,
  mutators,
  context,
  kvStore: createSQLiteKVStoreProvider(storeRoot),
  storageKey: `team-machine-cloud-point-read-${config.networkID}-${SELF_ID}`,
})

const withTimeout = async <T>(work: Promise<T>, ms: number, label: string): Promise<T> =>
  await Promise.race([
    work,
    new Promise<T>((_, reject) => setTimeout(() => reject(new Error(`${label} timed out`)), ms)),
  ])

const run = async (query: unknown, label: string) =>
  await withTimeout(zero.run(query as never, { type: 'complete' }), 30_000, label)

console.log(`network=${config.networkID} origin=${config.origin}`)
console.log(`probing session=${SESSION_ID} owner=${MACHINE_ID} as=${SELF_ID}\n`)

// 1. THE DISCRIMINATOR. Unfiltered point read by primary key.
const point = (await run(queries.session.sessionById({ id: SESSION_ID }), 'point read')) as
  | Record<string, unknown>
  | undefined
console.log('--- POINT READ session.sessionById ---')
if (!point) {
  console.log('ABSENT from the cloud projection entirely')
} else {
  console.log('PRESENT. row:')
  for (const key of [
    'id',
    'machine_id',
    'state',
    'scope',
    'title',
    'slug',
    'kind',
    'last_state_change_ms',
    'started_at_ms',
    'exited_at_ms',
  ]) {
    console.log(`  ${key} = ${JSON.stringify(point[key])}`)
  }
  const age = Date.now() - Number(point.last_state_change_ms ?? 0)
  console.log(`  (last_state_change is ${Math.round(age / 60_000)} min old)`)
}

// 2. What the filtered fleet views actually contain for that machine.
const live = (await run(queries.session.fleetSessions(), 'fleetSessions')) as Record<
  string,
  unknown
>[]
const exited = (await run(
  queries.session.fleetRecentExitedSessions(),
  'fleetRecentExitedSessions',
)) as Record<string, unknown>[]
const mine = (rows: Record<string, unknown>[]) => rows.filter((r) => r.machine_id === MACHINE_ID)

console.log(`\n--- fleetSessions (state != exited), total ${live.length} ---`)
for (const row of mine(live)) {
  const age = Math.round((Date.now() - Number(row.last_state_change_ms ?? 0)) / 60_000)
  console.log(`  ${row.id}  state=${row.state}  ${age}min old`)
}
console.log(`  ${mine(live).length} rows for ${MACHINE_ID}`)
console.log(`  contains ${SESSION_ID}? ${mine(live).some((r) => r.id === SESSION_ID)}`)

console.log(`\n--- fleetRecentExitedSessions, total ${exited.length} ---`)
console.log(`  ${mine(exited).length} rows for ${MACHINE_ID}`)
console.log(`  contains ${SESSION_ID}? ${mine(exited).some((r) => r.id === SESSION_ID)}`)

// 3. Does the machine row itself look fresh, and is its route present?
const machines = (await run(queries.machine.fleetMachines(), 'fleetMachines')) as Record<
  string,
  unknown
>[]
const machine = machines.find((m) => m.machine_id === MACHINE_ID)
console.log(`\n--- machine row ---`)
console.log(machine ? JSON.stringify(machine).slice(0, 400) : 'ABSENT')


// 4. THE EDGE'S OWN CURSOR for this source. planCloudBatch classifies any batch
// with throughSeq <= storedCursor as a replay, and cloud.applyBatch answers a
// replay with success while applying nothing -- so the writer acks rows the
// edge never stored.
const cursors = (await run(
  queries.cloudSourceCursor.fleetSourceCursors(),
  'fleetSourceCursors',
)) as Record<string, unknown>[]
console.log('\n--- edge cloud_source_cursor ---')
for (const row of cursors) {
  const mark = row.source_id === MACHINE_ID ? '  <== alder-24' : ''
  console.log(`  ${row.source_id} through_seq=${row.through_seq}${mark}`)
}

// 5. FLEET-WIDE: for every source, how stale is the newest row it has landed?
// A source in the replay hole is frozen at the instant its numbering fell
// behind the edge cursor, so "newest row age" per machine reads the outage
// directly instead of inferring it from cursors.
const allSessions = [...live, ...exited] as Record<string, unknown>[]
const labels = new Map(machines.map((m) => [m.machine_id as string, m.label as string]))
console.log('\n--- newest landed row per source ---')
const bySource = new Map<string, number>()
for (const row of allSessions) {
  const id = row.machine_id as string
  const ts = Number(row.last_state_change_ms ?? 0)
  if (!bySource.has(id) || ts > bySource.get(id)!) bySource.set(id, ts)
}
for (const row of machines) {
  const id = row.machine_id as string
  const newest = bySource.get(id)
  const seen = Number(row.last_seen_ms ?? 0)
  const fmt = (t?: number) =>
    t ? `${Math.round((Date.now() - t) / 60_000)}min` : 'none'
  console.log(
    `  ${(labels.get(id) ?? id).padEnd(10)} newest_session=${fmt(newest).padEnd(8)} ` +
      `machine.last_seen=${fmt(seen).padEnd(8)} online=${row.online}`,
  )
}

await zero.close()
process.exit(0)
