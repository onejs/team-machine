import { afterEach, expect, test } from 'bun:test'

import { FLEET_INTERFACE_MAX_JSON_BYTES, startFleetInterface, type FleetInterface } from './fleet-interface'
import type { FleetProjectionRows } from './fleet-interface'

const token = 'a'.repeat(64)
const instances: FleetInterface[] = []
const daemons: Array<ReturnType<typeof Bun.serve>> = []
afterEach(() => {
  for (const instance of instances.splice(0)) instance.stop()
  for (const daemon of daemons.splice(0)) daemon.stop(true)
})

function fixture(command = '界'.repeat(3_400)) {
  let clock = 1_000_000
  const ids = ['mc-one', 'mc-two']
  const rows: FleetProjectionRows = {
    machines: [],
    sessions: ids.flatMap((machine_id) => Array.from({ length: 300 }, (_, index) => ({
      id: `${machine_id}-${index}`, machine_id, pid: index + 1, command: [command],
      cwd: '/tmp/fixture', scope: 'fixture', harness: 'shell', kind: 'worker',
      headless: true, state: index === 0 ? 'running' : 'exited', live: index === 0,
      awaiting_answer: false, awaiting_answer_has_options: false, summarize_available: false,
      started_at_ms: clock - index, last_state_change_ms: clock - index,
    }))),
    messages: [],
    projects: ids.map((machine_id) => ({
      project_id: `${machine_id}-project`, machine_id, color_slot: 0,
      name: 'fixture', cwd: '/tmp/fixture', scope: 'fixture',
    })),
    worktrees: ids.map((machine_id) => ({
      worktree_id: `${machine_id}-tree`, machine_id, project_id: `${machine_id}-project`,
      kind: 'linked', state: 'active', path: '/tmp/fixture-tree', hidden: false,
      worktree_deleted: false, created_at_ms: clock, last_active_ms: clock,
    })),
    routes: ids.map((machine_id) => ({
      machine_id, tunnel_origin: 'sealed', tailscale_origins: [], machine_public_key: 'public',
      encryption_key_fingerprint: 'fingerprint', online_until_ms: clock + 45_000,
      updated_at_ms: clock, interval_ms: 15_000, source_head_seq: 7, source_sequence_epoch: 1,
    })),
    cursors: ids.map((source_id) => ({ source_id, through_seq: 7, sequence_epoch: 1 })),
  }
  const daemon = Bun.serve({ hostname: '127.0.0.1', port: 0, fetch: () => Response.json({ accepted: true }) })
  daemons.push(daemon)
  const instance = startFleetInterface({
    token, daemon: { origin: `http://127.0.0.1:${daemon.port}`, headers: {} },
    state: {
      instanceID: 'instance-0123456789abcdef', phase: 'serving',
      enrollment: { state: 'enrolled', machineID: 'mc-one', currentEpoch: 4 },
      zero: { connected: true, lastServerContactMs: clock }, ackedSeq: 7,
      membership: { expectedMachineIDs: ids, observedAtMs: clock }, rows,
    },
    now: () => clock,
  })
  instances.push(instance)
  const request = {
    version: 1, deadline_ms: clock + 20_000, sessions: { limit_per_machine: 1_000 },
    include_self: true, allow_truncated: false, metadata: { messages_per_session: 0 },
  }
  const post = (body: unknown, credential = token) => fetch(`http://127.0.0.1:${instance.port}/v1/fleet.snapshot`, {
    method: 'POST', headers: { 'content-type': 'application/json', 'x-team-machine-cloud-writer': credential },
    body: JSON.stringify(body),
  })
  return { rows, instance, request, post, advance: (ms: number) => { clock += ms } }
}

test('bounded snapshot pages preserve every UTF-8 row and metadata across projection updates', async () => {
  const { rows, instance, request, post } = fixture()
  const expected = rows.sessions.map((row) => row.id).sort()
  const seen: string[] = []
  const projects: string[] = []
  const trees: string[] = []
  let continuation: string | null = null
  let pageCount = 0
  const start = performance.now()
  do {
    const response = await post({ ...request, ...(continuation ? { continuation } : {}) })
    expect(response.status).toBe(200)
    const raw = await response.text()
    expect(Buffer.byteLength(raw)).toBeLessThanOrEqual(FLEET_INTERFACE_MAX_JSON_BYTES)
    const page = JSON.parse(raw)
    expect(page.complete).toBe(true)
    expect(page.truncated).toBe(false)
    expect(page.next_cursor).toBeNull()
    for (const machine of page.machines) {
      expect(machine.completeness.state).toBe('complete')
      for (const session of machine.sessions) {
        seen.push(session.row.id)
        expect(session.row.command).toEqual(rows.sessions[0]!.command)
      }
      projects.push(...machine.projects.map((row: { project_id: string }) => row.project_id))
      trees.push(...machine.worktrees.map((row: { worktree_id: string }) => row.worktree_id))
    }
    continuation = page.continuation
    pageCount += 1
    if (pageCount === 1) {
      expect(typeof continuation).toBe('string')
      instance.update({ rows: { ...rows, sessions: [], projects: [], worktrees: [] } })
    }
    expect(pageCount).toBeLessThanOrEqual(4)
  } while (continuation)
  expect(seen.sort()).toEqual(expected)
  expect(new Set(seen).size).toBe(expected.length)
  expect(projects.sort()).toEqual(rows.projects.map((row) => row.project_id).sort())
  expect(trees.sort()).toEqual(rows.worktrees.map((row) => row.worktree_id).sort())
  console.log(JSON.stringify({ rows: seen.length, pages: pageCount, elapsed_ms: performance.now() - start }))
})

test('snapshot continuations reject wrong credentials, changed input, replay and expired snapshots', async () => {
  const { request, post, advance } = fixture('x'.repeat(15_000))
  const first = await post(request)
  expect(first.status).toBe(200)
  const { continuation } = await first.json()
  expect(typeof continuation).toBe('string')
  expect((await post({ ...request, continuation }, 'wrong')).status).toBe(401)
  expect((await post({ ...request, continuation, include_self: false })).status).toBe(400)
  const second = await post({ ...request, continuation })
  expect(second.status).toBe(200)
  const next = (await second.json()).continuation
  expect(typeof next).toBe('string')
  expect((await post({ ...request, continuation })).status).toBe(400)
  advance(15_001)
  expect((await post({ ...request, continuation: next })).status).toBe(400)
})

test('logical row bounds and oversized single rows still refuse without an incomplete success', async () => {
  const small = fixture('small')
  expect((await small.post({ ...small.request, sessions: { limit_per_machine: 1 } })).status).toBe(413)
  const allowed = await small.post({ ...small.request, sessions: { limit_per_machine: 1 }, allow_truncated: true })
  expect(allowed.status).toBe(200)
  expect(await allowed.json()).toMatchObject({ truncated: true, next_cursor: '1', continuation: null })
  const huge = fixture('x'.repeat(FLEET_INTERFACE_MAX_JSON_BYTES))
  const refused = await huge.post(huge.request)
  expect(refused.status).toBe(413)
  expect((await refused.json()).error.code).toBe('bounds_exceeded')
})

test('continuation capacity refuses new retained reads while preserving existing reads', async () => {
  const { request, post } = fixture()
  const tokens: string[] = []
  for (let i = 0; i < 8; i++) {
    const response = await post(request)
    expect(response.status).toBe(200)
    tokens.push((await response.json()).continuation)
  }
  const full = await post(request)
  expect(full.status).toBe(413)
  expect((await full.json()).error.message).toContain('capacity')
  expect((await post({ ...request, continuation: tokens[0] })).status).toBe(200)
  expect((await post(request)).status).toBe(200)
})

test('paging retains missing projection and expired lease evidence', async () => {
  const { rows, instance, request, post } = fixture()
  instance.update({ rows: { ...rows, routes: rows.routes.slice(0, 1), cursors: rows.cursors.slice(0, 1) } })
  let continuation: string | null = null
  let expired = 0
  do {
    const response = await post({ ...request, ...(continuation ? { continuation } : {}) })
    expect(response.status).toBe(200)
    const page = await response.json()
    expect(page.complete).toBe(false)
    const missing = page.machines.find((machine: any) => machine.completeness.machine_id === 'mc-two')
    expect(missing.completeness.state).toBe('missing')
    for (const session of missing.sessions) {
      expect(session.liveness.state).toBe('expired')
      expect(session.liveness.projection_complete).toBe(false)
      expired += 1
    }
    continuation = page.continuation
  } while (continuation)
  expect(expired).toBe(300)
})
