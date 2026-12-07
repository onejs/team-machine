import { afterEach, expect, test } from 'bun:test'
import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { parseFleetLoopDefinition, type FleetLoopDefinitionV1, type FleetLoopFinishedV1 } from '../../../features/tm/cloud/fleetLoopProtocol'
import { decryptFleetLoopSecret, encryptFleetLoopSecret } from '../../../features/tm/encryption/fleetLoopEnvelope'
import type { FleetLoopRow } from '../../../features/tm/zeroSchema'
import { createFleetLoopRunner, loadFleetLoopRegistrations } from './fleet-loop-runner'

const cleanup: Array<() => Promise<void> | void> = []
afterEach(async () => {
  while (cleanup.length) await cleanup.pop()?.()
})

async function fixture(options: {
  delivery?: Record<string, unknown>
  httpStatus?: number
  recovery?: boolean
  recoverSuccessfully?: boolean
} = {}) {
  const cwd = await mkdtemp(join(tmpdir(), 'tm-loop-notifications-'))
  cleanup.push(() => rm(cwd, { recursive: true, force: true }))
  const key = new Uint8Array(32).fill(7)
  const marker = join(cwd, 'healthy')
  const definition: FleetLoopDefinitionV1 = {
    version: 1,
    cwd,
    eligibility_command: [process.execPath, '-e', 'process.exit(0)'],
    probe_command: [process.execPath, '-e', `process.exit(await Bun.file(${JSON.stringify(marker)}).exists()?0:2)`],
    recovery_enabled: options.recovery ?? false,
    recovery_prompt: 'Consume pending reports using the durable incident task.',
    agent: 'codex',
    notification_session: 'service-ops',
  }
  const requests: Array<{ path: string; method: string; body?: Record<string, unknown> }> = []
  let task: Record<string, unknown> | undefined
  const daemon = Bun.serve({
    hostname: '127.0.0.1',
    port: 0,
    async fetch(request) {
      const path = new URL(request.url).pathname
      const body = request.method === 'POST' ? await request.json() as Record<string, unknown> : undefined
      requests.push({ path, method: request.method, body })
      if (path === '/api/tasks' && body) {
        task = { ...body, id: 'incident-1' }
        return Response.json(task)
      }
      if (path === '/api/tasks') return Response.json(task ? [task] : [])
      if (path === '/api/sessions/service-ops/send') {
        expect(task).toBeDefined()
        return Response.json(options.delivery ?? { status: 'delivered' }, { status: options.httpStatus ?? 200 })
      }
      if (path === '/api/spawn') {
        if (!options.recoverSuccessfully) return new Response('launch refused', { status: 403 })
        await writeFile(marker, 'healthy')
        task = { ...task, status: 'done' }
        return Response.json({ session_id: 'recovery-1' })
      }
      if (path === '/api/sessions/recovery-1') return Response.json({ live: true })
      return new Response('unexpected request', { status: 500 })
    },
  })
  cleanup.push(() => daemon.stop(true))
  const row: FleetLoopRow = {
    loop_id: 'owner-feedback',
    revision: 'unused',
    title: 'Pending owner feedback',
    definition: encryptFleetLoopSecret({
      networkID: 'network-1', epoch: 1, contentKey: key, loopID: 'owner-feedback',
      purpose: 'definition', sequence: 0, value: definition,
      randomBytes: (length) => new Uint8Array(length).fill(3),
    }),
    enabled: true, interval_ms: 60_000, retry_delay_ms: 60_000, timeout_ms: 60_000,
    lease_ms: 45_000, alert_after_failures: 1, state: 'leased', next_run_at_ms: 0,
    lease_owner_machine_id: 'machine-1', lease_token: 'lease-1',
    lease_expires_at_ms: Date.now() + 45_000, run_number: 1,
    consecutive_failures: 0, updated_at_ms: Date.now(),
    last_started_at_ms: null,
    last_finished_at_ms: null,
    last_machine_id: null,
    last_session_id: null,
    last_task_id: null,
    last_error: null,
  }
  async function run(changes: Partial<FleetLoopRow> = {}) {
    if (changes.last_task_id && !task) task = { id: changes.last_task_id, status: 'open' }
    let resolveFinish!: (value: FleetLoopFinishedV1) => void
    const finished = new Promise<FleetLoopFinishedV1>((resolve) => { resolveFinish = resolve })
    const runner = createFleetLoopRunner({
      networkID: 'network-1', machineID: 'machine-1',
      keyring: { current: async () => ({ epoch: 1, key }), get: async () => key },
      currentKey: { epoch: 1, key },
      daemon: { origin: `http://127.0.0.1:${daemon.port}`, headers: {} },
      mutate: {
        register: async () => ({ type: 'success' }),
        claim: async () => ({ type: 'success' }),
        heartbeat: async () => ({ type: 'success' }),
        started: async () => ({ type: 'success' }),
        finish: async (input) => { resolveFinish(input); return { type: 'success' } },
      },
    })
    cleanup.push(() => runner.stop())
    runner.tick([{ ...row, ...changes }])
    return finished
  }
  return { cwd, key, marker, definition, row, requests, run }
}

test('pending feedback reaches only its standing consumer, dedupes retries, and routes recovery', async () => {
  const f = await fixture({ delivery: { status: 'task_note', task: 'incident-1' } })
  const result = await f.run()
  expect(result).toMatchObject({ outcome: 'failed', task_id: 'incident-1', run_number: 1 })
  expect(decryptFleetLoopSecret({ envelope: result.error!, contentKey: f.key }))
    .not.toContain('notification delivery failed')
  const receipt = f.requests.find((r) => r.path.endsWith('/send'))
  expect(receipt?.body).toMatchObject({ enter: true, source_session: 'fleet-loop:owner-feedback' })
  expect(receipt?.body?.text).toContain('incident-1')
  expect(receipt?.body?.text).toContain('Production probe exited 2')
  expect(f.requests.find((r) => r.path === '/api/tasks' && r.body)?.body?.assignees).toEqual(['service-ops'])
  expect(receipt?.body?.priority).toBeUndefined()
  expect(receipt?.body?.wake_cold).toBeUndefined()
  expect(receipt?.body?.bypass_attached_human).toBeUndefined()
  expect(await f.run({ run_number: 2, consecutive_failures: 1, last_task_id: 'incident-1' }))
    .toMatchObject({ outcome: 'failed', task_id: 'incident-1' })
  expect(f.requests.filter((r) => r.path.endsWith('/send'))).toHaveLength(1)
  expect(f.requests.filter((r) => r.path === '/api/tasks' && r.body)).toHaveLength(1)
  await writeFile(f.marker, 'healthy')
  expect(await f.run({ run_number: 3, consecutive_failures: 2, last_task_id: 'incident-1' }))
    .toMatchObject({ outcome: 'succeeded' })
  expect(f.requests.filter((r) => r.path.endsWith('/send'))).toHaveLength(2)
  expect(f.requests.filter((r) => r.path.endsWith('/send'))[1]?.body?.text).toContain('recovered')
  expect(f.requests.some((r) => r.path === '/api/alerts' || r.path === '/api/spawn')).toBe(false)
})

test.each(['offline', 'cold_target', 'rejected_self', 'unknown'])('consumer refusal %s is durable and never alerts the owner', async (status) => {
  const f = await fixture({ delivery: { status, reason: 'consumer unavailable' } })
  const result = await f.run()
  expect(result).toMatchObject({ outcome: 'failed', task_id: 'incident-1' })
  expect(decryptFleetLoopSecret({ envelope: result.error!, contentKey: f.key })).toContain(status)
  expect(f.requests.some((r) => r.path === '/api/alerts' || r.path === '/api/spawn')).toBe(false)
  expect(f.requests.filter((r) => r.path.endsWith('/send'))).toHaveLength(1)
})

test('HTTP refusal remains on the incident without a user alert or a recovery launch', async () => {
  const f = await fixture({ httpStatus: 403, recovery: true })
  const result = await f.run()
  expect(result).toMatchObject({ outcome: 'failed', task_id: 'incident-1' })
  expect(decryptFleetLoopSecret({ envelope: result.error!, contentKey: f.key })).toContain('403')
  expect(f.requests.some((r) => r.path === '/api/alerts' || r.path === '/api/spawn')).toBe(false)
})

test('durably queued consumer mail is accepted and a recovery launch refusal stays on that route', async () => {
  const f = await fixture({ delivery: { status: 'pending_question' }, recovery: true })
  const result = await f.run()
  expect(result).toMatchObject({ outcome: 'failed', task_id: 'incident-1' })
  expect(decryptFleetLoopSecret({ envelope: result.error!, contentKey: f.key })).toContain('launch refused')
  expect(f.requests.filter((r) => r.path.endsWith('/send'))).toHaveLength(2)
  expect(f.requests.some((r) => r.path === '/api/alerts')).toBe(false)
})

test('configured notifications preserve automatic recovery and its verification probe', async () => {
  const f = await fixture({ recovery: true, recoverSuccessfully: true })
  expect(await f.run()).toMatchObject({ outcome: 'succeeded', run_number: 1 })
  expect(f.requests.find((r) => r.path === '/api/spawn')?.body).toMatchObject({
    task: 'incident-1', agent: 'codex', cwd: f.cwd,
  })
  expect(f.requests.filter((r) => r.path.endsWith('/send'))).toHaveLength(1)
  expect(f.requests.some((r) => r.path === '/api/alerts')).toBe(false)
})

test('an undeliverable recovery notice does not keep a green loop failed', async () => {
  const f = await fixture({ delivery: { status: 'offline' } })
  await writeFile(f.marker, 'healthy')
  expect(await f.run({ consecutive_failures: 1, last_task_id: 'incident-1' }))
    .toMatchObject({ outcome: 'succeeded' })
  expect(f.requests.some((r) => r.path === '/api/alerts')).toBe(false)
})

test('registration encrypts the notification route and changing its consumer changes the revision', async () => {
  const f = await fixture()
  const path = join(f.cwd, 'loop.json')
  const spec = { version: 1, loop_id: f.row.loop_id, title: f.row.title, interval_ms: 60_000,
    retry_delay_ms: 60_000, timeout_ms: 60_000, lease_ms: 45_000, alert_after_failures: 1,
    definition: f.definition }
  await writeFile(path, JSON.stringify(spec), { mode: 0o600 })
  const load = () => loadFleetLoopRegistrations({ directory: f.cwd, networkID: 'network-1',
    currentKey: { epoch: 1, key: f.key }, randomBytes: (length) => new Uint8Array(length).fill(3) })
  const first = (await load())[0]!
  expect(decryptFleetLoopSecret({ envelope: first.definition, contentKey: f.key }))
    .toMatchObject({ notification_session: 'service-ops' })
  await writeFile(path, JSON.stringify({ ...spec, definition: { ...f.definition, notification_session: 'other-ops' } }))
  expect((await load())[0]?.revision).not.toBe(first.revision)
})

test.each(['', ' ops ', '../ops', 'ops/other', null, false])('invalid consumer %j is rejected', async (notification_session) => {
  const f = await fixture()
  expect(() => parseFleetLoopDefinition({ ...f.definition, notification_session })).toThrow()
})
