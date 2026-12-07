import { afterEach, expect, test } from 'bun:test'
import { mkdtemp, readFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import {
  decryptFleetLoopSecret,
  encryptFleetLoopSecret,
} from '../../../features/tm/encryption/fleetLoopEnvelope'
import { encodeBase64URL } from '../../../features/tm/encryption/encoding'
import type { FleetLoopRow } from '../../../features/tm/zeroSchema'
import { createFleetLoopRunner, fleetLoopFailureSignature } from './fleet-loop-runner'

const cleanup: Array<() => Promise<void> | void> = []

afterEach(async () => {
  while (cleanup.length > 0) await cleanup.pop()?.()
})

test('a machine that fails its eligibility command never claims or runs the probe', async () => {
  const cwd = await mkdtemp(join(tmpdir(), 'team-machine-fleet-loop-ineligible-'))
  cleanup.push(() => rm(cwd, { recursive: true, force: true }))
  const probeMarker = join(cwd, 'probe-ran')
  const contentKey = crypto.getRandomValues(new Uint8Array(32))
  let eligibilityObserved: (() => void) | undefined
  const eligibility = new Promise<void>((resolve) => {
    eligibilityObserved = resolve
  })
  const daemon = Bun.serve({
    hostname: '127.0.0.1',
    port: 0,
    fetch: () => {
      eligibilityObserved?.()
      return new Response('checked')
    },
  })
  cleanup.push(() => daemon.stop(true))

  const row: FleetLoopRow = {
    loop_id: 'ineligible-production',
    revision: encodeBase64URL(crypto.getRandomValues(new Uint8Array(32))),
    title: 'Ineligible production',
    definition: encryptFleetLoopSecret({
      networkID: 'network-1',
      epoch: 1,
      contentKey,
      loopID: 'ineligible-production',
      purpose: 'definition',
      sequence: 0,
      value: {
        version: 1,
        cwd,
        eligibility_command: [
          process.execPath,
          '-e',
          `await fetch(${JSON.stringify(`http://127.0.0.1:${daemon.port}/eligibility`)});process.exit(23)`,
        ],
        probe_command: [
          process.execPath,
          '-e',
          `await Bun.write(${JSON.stringify(probeMarker)},'ran')`,
        ],
        recovery_enabled: false,
        recovery_prompt: 'unused',
        agent: 'codex',
      },
      randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
    }),
    enabled: true,
    interval_ms: 60_000,
    retry_delay_ms: 60_000,
    timeout_ms: 60_000,
    lease_ms: 45_000,
    alert_after_failures: 1,
    state: 'idle',
    next_run_at_ms: 0,
    run_number: 0,
    consecutive_failures: 0,
    updated_at_ms: Date.now(),
  }
  let claimCalls = 0
  const runner = createFleetLoopRunner({
    networkID: 'network-1',
    machineID: 'machine-1',
    keyring: {
      current: async () => ({ epoch: 1, key: contentKey }),
      get: async (epoch) => (epoch === 1 ? contentKey : undefined),
    },
    currentKey: { epoch: 1, key: contentKey },
    daemon: { origin: `http://127.0.0.1:${daemon.port}`, headers: {} },
    mutate: {
      register: async () => ({ type: 'success' }),
      claim: async () => {
        claimCalls++
        return { type: 'success' }
      },
      heartbeat: async () => ({ type: 'success' }),
      started: async () => ({ type: 'success' }),
      finish: async () => ({ type: 'success' }),
    },
  })
  cleanup.push(() => runner.stop())

  runner.tick([row])
  await Promise.race([
    eligibility,
    Bun.sleep(5_000).then(() => {
      throw new Error('fleet loop eligibility command did not run')
    }),
  ])
  await Bun.sleep(100)
  expect(claimCalls).toBe(0)
  expect(await Bun.file(probeMarker).exists()).toBe(false)
})

test('fleet recovery survives alert failure and reuses its task after machine failover', async () => {
  const cwd = await mkdtemp(join(tmpdir(), 'team-machine-fleet-loop-runner-'))
  cleanup.push(() => rm(cwd, { recursive: true, force: true }))
  const probeCounter = join(cwd, 'probe-count')
  const contentKey = crypto.getRandomValues(new Uint8Array(32))
  const requests: Array<{ path: string; body?: Record<string, unknown> }> = []
  let taskStatus: 'open' | 'done' | undefined
  const daemon = Bun.serve({
    hostname: '127.0.0.1',
    port: 0,
    fetch: async (request) => {
      const path = new URL(request.url).pathname
      const body =
        request.method === 'POST'
          ? ((await request.json()) as Record<string, unknown>)
          : undefined
      requests.push({ path, ...(body ? { body } : {}) })
      if (path === '/api/alerts') return new Response('alert delivery unavailable', { status: 503 })
      if (path === '/api/tasks' && request.method === 'POST') {
        taskStatus = 'open'
        return Response.json({ id: 'task-1', status: 'open' })
      }
      if (path === '/api/tasks') {
        return Response.json(taskStatus ? [{ id: 'task-1', status: taskStatus }] : [])
      }
      if (path === '/api/spawn') {
        taskStatus = 'done'
        return Response.json({ session_id: 'session-1' })
      }
      if (path === '/api/sessions/session-1') return Response.json({ live: true })
      return new Response('not found', { status: 404 })
    },
  })
  cleanup.push(() => daemon.stop(true))

  const leaseToken = encodeBase64URL(crypto.getRandomValues(new Uint8Array(32)))
  const row: FleetLoopRow = {
    loop_id: 'production',
    revision: encodeBase64URL(crypto.getRandomValues(new Uint8Array(32))),
    title: 'Production',
    definition: encryptFleetLoopSecret({
      networkID: 'network-1',
      epoch: 1,
      contentKey,
      loopID: 'production',
      purpose: 'definition',
      sequence: 0,
      value: {
        version: 1,
        cwd,
        eligibility_command: [process.execPath, '-e', 'process.exit(0)'],
        probe_command: [
          process.execPath,
          '-e',
          `const path=${JSON.stringify(probeCounter)};const file=Bun.file(path);const count=await file.exists()?Number(await file.text()):0;await Bun.write(path,String(count+1));process.exit(count%2===0?23:0)`,
        ],
        recovery_enabled: true,
        recovery_prompt: 'Recover the failed production runtime.',
        agent: 'codex',
      },
      randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
    }),
    enabled: true,
    interval_ms: 60_000,
    retry_delay_ms: 60_000,
    timeout_ms: 60_000,
    lease_ms: 45_000,
    alert_after_failures: 1,
    state: 'leased',
    next_run_at_ms: 0,
    lease_owner_machine_id: 'machine-1',
    lease_token: leaseToken,
    lease_expires_at_ms: Date.now() + 45_000,
    run_number: 1,
    consecutive_failures: 0,
    last_started_at_ms: Date.now(),
    last_machine_id: 'machine-1',
    updated_at_ms: Date.now(),
  }

  let started: Record<string, unknown> | undefined
  let finishRun: ((value: Record<string, unknown>) => void) | undefined
  const finished = new Promise<Record<string, unknown>>((resolve) => {
    finishRun = resolve
  })
  const runner = createFleetLoopRunner({
    networkID: 'network-1',
    machineID: 'machine-1',
    keyring: {
      current: async () => ({ epoch: 1, key: contentKey }),
      get: async (epoch) => (epoch === 1 ? contentKey : undefined),
    },
    currentKey: { epoch: 1, key: contentKey },
    daemon: {
      origin: `http://127.0.0.1:${daemon.port}`,
      headers: {},
    },
    mutate: {
      register: async () => ({ type: 'success' }),
      claim: async () => ({ type: 'success' }),
      heartbeat: async () => ({ type: 'success' }),
      started: async (input) => {
        started = input
        return { type: 'success' }
      },
      finish: async (input) => {
        finishRun?.(input)
        return { type: 'success' }
      },
    },
  })
  cleanup.push(() => runner.stop())

  runner.tick([row])
  expect(await Promise.race([
    finished,
    Bun.sleep(5_000).then(() => {
      throw new Error('fleet loop runner did not finish')
    }),
  ])).toMatchObject({ outcome: 'succeeded', run_number: 1 })
  expect(started).toMatchObject({
    task_id: 'task-1',
    session_id: 'session-1',
    run_number: 1,
  })
  expect(requests.filter((request) => request.path === '/api/alerts')).toHaveLength(1)
  expect(requests.find((request) => request.path === '/api/tasks')?.body).toMatchObject({
    priority: 4,
    cwd,
  })
  expect(requests.find((request) => request.path === '/api/spawn')?.body).toMatchObject({
    agent: 'codex',
    task: 'task-1',
    cwd,
  })

  taskStatus = 'open'
  const secondLeaseToken = encodeBase64URL(crypto.getRandomValues(new Uint8Array(32)))
  let finishSecondRun: ((value: Record<string, unknown>) => void) | undefined
  const secondFinished = new Promise<Record<string, unknown>>((resolve) => {
    finishSecondRun = resolve
  })
  finishRun = finishSecondRun
  runner.tick([
    {
      ...row,
      lease_token: secondLeaseToken,
      run_number: 2,
      last_task_id: 'task-1',
      last_session_id: 'session-1',
    },
  ])
  expect(
    await Promise.race([
      secondFinished,
      Bun.sleep(5_000).then(() => {
        throw new Error('failed-over fleet loop runner did not finish')
      }),
    ]),
  ).toMatchObject({ outcome: 'succeeded', run_number: 2 })
  expect(
    requests.filter(
      (request) => request.path === '/api/tasks' && request.body !== undefined,
    ),
  ).toHaveLength(1)
  expect(requests.filter((request) => request.path === '/api/spawn')).toHaveLength(2)
  expect(await readFile(probeCounter, 'utf8')).toBe('4')
})

test('disabled fleet recovery alerts and records a task without spawning an agent', async () => {
  const cwd = await mkdtemp(join(tmpdir(), 'team-machine-fleet-loop-alert-only-'))
  cleanup.push(() => rm(cwd, { recursive: true, force: true }))
  // a failed run must leave a line: retrying at the recovery delay looked
  // identical to a loop that had stopped scheduling when it was silent.
  const errors: string[] = []
  const originalError = console.error
  console.error = (...args: unknown[]) => {
    errors.push(args.map(String).join(' '))
  }
  cleanup.push(() => {
    console.error = originalError
  })
  const contentKey = crypto.getRandomValues(new Uint8Array(32))
  const requests: Array<{ path: string; body?: Record<string, unknown> }> = []
  let taskStatus: 'open' | undefined
  let listedTask: Record<string, unknown> | undefined
  const daemon = Bun.serve({
    hostname: '127.0.0.1',
    port: 0,
    fetch: async (request) => {
      const path = new URL(request.url).pathname
      const body =
        request.method === 'POST' ? ((await request.json()) as Record<string, unknown>) : undefined
      requests.push({ path, ...(body ? { body } : {}) })
      if (path === '/api/alerts') return Response.json({ delivered: true })
      if (path === '/api/tasks' && request.method === 'POST') {
        taskStatus = 'open'
        return Response.json({ id: 'task-alert-only', status: 'open' })
      }
      if (path === '/api/tasks') {
        return Response.json(
          listedTask
            ? [listedTask]
            : taskStatus
              ? [{ id: 'task-alert-only', status: taskStatus }]
              : [],
        )
      }
      if (path === '/api/spawn') {
        return Response.json({ session_id: 'session-that-must-not-start' })
      }
      return new Response('not found', { status: 404 })
    },
  })
  cleanup.push(() => daemon.stop(true))

  const leaseToken = encodeBase64URL(crypto.getRandomValues(new Uint8Array(32)))
  const row: FleetLoopRow = {
    loop_id: 'production-alert-only',
    revision: encodeBase64URL(crypto.getRandomValues(new Uint8Array(32))),
    title: 'Production alert only',
    definition: encryptFleetLoopSecret({
      networkID: 'network-1',
      epoch: 1,
      contentKey,
      loopID: 'production-alert-only',
      purpose: 'definition',
      sequence: 0,
      value: {
        version: 1,
        cwd,
        eligibility_command: [process.execPath, '-e', 'process.exit(0)'],
        probe_command: [
          process.execPath,
          '-e',
          `console.log('passing stage: compile seam refused the invalid probe name');console.error('error: failing stage: zero pull refused: TimeoutError');console.error('      at /probe:1:1');console.error('Bun v1.4.4 (macOS arm64)');process.exit(23)`,
        ],
        recovery_enabled: false,
        recovery_prompt: 'Recover only after a human enables recovery.',
        agent: 'codex',
      },
      randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
    }),
    enabled: true,
    interval_ms: 60_000,
    retry_delay_ms: 60_000,
    timeout_ms: 60_000,
    lease_ms: 45_000,
    alert_after_failures: 1,
    state: 'leased',
    next_run_at_ms: 0,
    lease_owner_machine_id: 'machine-1',
    lease_token: leaseToken,
    lease_expires_at_ms: Date.now() + 45_000,
    run_number: 1,
    consecutive_failures: 0,
    last_started_at_ms: Date.now(),
    last_machine_id: 'machine-1',
    updated_at_ms: Date.now(),
  }

  let finishRun: ((value: Record<string, unknown>) => void) | undefined
  const finished = new Promise<Record<string, unknown>>((resolve) => {
    finishRun = resolve
  })
  const runner = createFleetLoopRunner({
    networkID: 'network-1',
    machineID: 'machine-1',
    keyring: {
      current: async () => ({ epoch: 1, key: contentKey }),
      get: async (epoch) => (epoch === 1 ? contentKey : undefined),
    },
    currentKey: { epoch: 1, key: contentKey },
    daemon: {
      origin: `http://127.0.0.1:${daemon.port}`,
      headers: {},
    },
    mutate: {
      register: async () => ({ type: 'success' }),
      claim: async () => ({ type: 'success' }),
      heartbeat: async () => ({ type: 'success' }),
      started: async () => ({ type: 'success' }),
      finish: async (input) => {
        finishRun?.(input)
        return { type: 'success' }
      },
    },
  })
  cleanup.push(() => runner.stop())

  runner.tick([row])
  const firstOutcome = await Promise.race([
    finished,
    Bun.sleep(5_000).then(() => {
      throw new Error('alert-only fleet loop runner did not finish')
    }),
  ])
  const failureDetail =
    firstOutcome.task_id === undefined && firstOutcome.error
      ? decryptFleetLoopSecret({
          envelope: firstOutcome.error as Parameters<typeof decryptFleetLoopSecret>[0]['envelope'],
          contentKey,
        })
      : undefined
  expect(
    firstOutcome,
    `fleet loop failure: ${String(failureDetail)}; logs: ${errors.join('\n')}`,
  ).toMatchObject({
    outcome: 'failed',
    run_number: 1,
    task_id: 'task-alert-only',
  })
  expect(requests.filter((request) => request.path === '/api/alerts')).toHaveLength(1)
  expect(
    requests.find(
      (request) => request.path === '/api/tasks' && request.body !== undefined,
    )?.body,
  ).toMatchObject({ title: 'Investigate Production alert only' })
  expect(requests.filter((request) => request.path === '/api/spawn')).toHaveLength(0)
  expect(
    errors.some(
      (line) =>
        line.includes('fleet loop production-alert-only run 1 failed on machine-1') &&
        line.includes('failing stage: zero pull refused') &&
        !line.includes('Bun v1.4.4'),
    ),
  ).toBe(true)

  let finishSecondRun: ((value: Record<string, unknown>) => void) | undefined
  const secondFinished = new Promise<Record<string, unknown>>((resolve) => {
    finishSecondRun = resolve
  })
  finishRun = finishSecondRun
  taskStatus = undefined
  await Bun.sleep(0)
  runner.tick([
    {
      ...row,
      lease_token: encodeBase64URL(crypto.getRandomValues(new Uint8Array(32))),
      run_number: 2,
      consecutive_failures: 1,
      last_task_id: 'task-alert-only',
    },
  ])
  expect(
    await Promise.race([
      secondFinished,
      Bun.sleep(5_000).then(() => {
        throw new Error('second alert-only fleet loop run did not finish')
      }),
    ]),
  ).toMatchObject({
    outcome: 'failed',
    run_number: 2,
    task_id: 'task-alert-only',
  })
  expect(requests.filter((request) => request.path === '/api/alerts')).toHaveLength(1)
  expect(
    requests.filter(
      (request) => request.path === '/api/tasks' && request.body !== undefined,
    ),
  ).toHaveLength(1)
  expect(requests.filter((request) => request.path === '/api/spawn')).toHaveLength(0)

  let finishThirdRun: ((value: Record<string, unknown>) => void) | undefined
  const thirdFinished = new Promise<Record<string, unknown>>((resolve) => {
    finishThirdRun = resolve
  })
  finishRun = finishThirdRun
  listedTask = {
    id: 'task-alert-only',
    status: 'open',
    title: 'Investigate Production alert only',
    labels: ['fleet-loop', 'production-alert-only'],
  }
  await Bun.sleep(0)
  runner.tick([
    {
      ...row,
      lease_token: encodeBase64URL(crypto.getRandomValues(new Uint8Array(32))),
      run_number: 3,
      consecutive_failures: 0,
      last_task_id: 'task-created-on-another-machine',
    },
  ])
  expect(
    await Promise.race([
      thirdFinished,
      Bun.sleep(5_000).then(() => {
        throw new Error('third alert-only fleet loop run did not finish')
      }),
    ]),
  ).toMatchObject({
    outcome: 'failed',
    run_number: 3,
    task_id: 'task-alert-only',
  })
  expect(
    requests.filter(
      (request) => request.path === '/api/tasks' && request.body !== undefined,
    ),
  ).toHaveLength(1)
})

test.each([false, true])('a stale lease is fenced and an expired lease is reclaimed (expired=%s)', async (expired) => {
  const cwd = await mkdtemp(join(tmpdir(), 'team-machine-fleet-loop-stale-lease-'))
  cleanup.push(() => rm(cwd, { recursive: true, force: true }))
  const probeMarker = join(cwd, 'probe-ran')
  const contentKey = crypto.getRandomValues(new Uint8Array(32))
  const leaseToken = encodeBase64URL(crypto.getRandomValues(new Uint8Array(32)))
  const row: FleetLoopRow = {
    loop_id: 'stale-production',
    revision: encodeBase64URL(crypto.getRandomValues(new Uint8Array(32))),
    title: 'Stale production',
    definition: encryptFleetLoopSecret({
      networkID: 'network-1',
      epoch: 1,
      contentKey,
      loopID: 'stale-production',
      purpose: 'definition',
      sequence: 0,
      value: {
        version: 1,
        cwd,
        eligibility_command: [process.execPath, '-e', 'process.exit(0)'],
        probe_command: [
          process.execPath,
          '-e',
          `await Bun.write(${JSON.stringify(probeMarker)}, "ran")`,
        ],
        recovery_enabled: false,
        recovery_prompt: 'unused',
        agent: 'codex',
      },
      randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
    }),
    enabled: true,
    interval_ms: 60_000,
    retry_delay_ms: 60_000,
    timeout_ms: 60_000,
    lease_ms: 45_000,
    alert_after_failures: 1,
    state: 'leased',
    next_run_at_ms: 0,
    lease_owner_machine_id: 'machine-1',
    lease_token: leaseToken,
    lease_expires_at_ms: Date.now() + (expired ? -1 : 45_000),
    run_number: 1,
    consecutive_failures: 0,
    last_started_at_ms: Date.now(),
    last_machine_id: 'machine-1',
    updated_at_ms: Date.now(),
  }
  let claimObserved: (() => void) | undefined
  const claim = new Promise<'claim'>((resolve) => {
    claimObserved = () => resolve('claim')
  })
  let claimedToken: string | undefined
  let heartbeatObserved: (() => void) | undefined
  const heartbeat = new Promise<'heartbeat'>((resolve) => {
    heartbeatObserved = () => resolve('heartbeat')
  })
  let finishObserved: (() => void) | undefined
  const finish = new Promise<'finish'>((resolve) => {
    finishObserved = () => resolve('finish')
  })
  const requests: string[] = []
  const daemon = Bun.serve({
    hostname: '127.0.0.1',
    port: 0,
    fetch: (request) => {
      requests.push(new URL(request.url).pathname)
      return Response.json({})
    },
  })
  cleanup.push(() => daemon.stop(true))
  const runner = createFleetLoopRunner({
    networkID: 'network-1',
    machineID: 'machine-1',
    keyring: {
      current: async () => ({ epoch: 1, key: contentKey }),
      get: async (epoch) => (epoch === 1 ? contentKey : undefined),
    },
    currentKey: { epoch: 1, key: contentKey },
    daemon: { origin: `http://127.0.0.1:${daemon.port}`, headers: {} },
    mutate: {
      register: async () => ({ type: 'success' }),
      claim: async (input) => {
        claimedToken = input.lease_token
        claimObserved?.()
        return { type: 'success' }
      },
      heartbeat: async () => {
        heartbeatObserved?.()
        return {
          type: 'error',
          error: { type: 'app', message: 'fleet loop lease is stale' },
        }
      },
      started: async () => ({ type: 'success' }),
      finish: async () => {
        finishObserved?.()
        return { type: 'success' }
      },
    },
  })
  cleanup.push(() => runner.stop())

  runner.tick([row])
  expect(
    await Promise.race([
      claim,
      heartbeat,
      finish,
      Bun.sleep(5_000).then(() => {
        throw new Error('stale lease runner made no terminal call')
      }),
    ]),
  ).toBe(expired ? 'claim' : 'heartbeat')
  if (expired) expect(claimedToken).not.toBe(leaseToken)
  else expect(claimedToken).toBeUndefined()
  await Bun.sleep(0)
  expect(await Bun.file(probeMarker).exists()).toBe(false)
  expect(requests).toEqual([])
})

// A failure alert is deduped by content in the daemon, so the thing that ends
// the silence is recovery. A loop that goes quiet on the way back up leaves the
// reader believing it is still broken.
test('a recovered fleet loop alerts once, and a loop that was never failing stays quiet', async () => {
  const cwd = await mkdtemp(join(tmpdir(), 'team-machine-fleet-loop-recovery-'))
  cleanup.push(() => rm(cwd, { recursive: true, force: true }))
  const contentKey = crypto.getRandomValues(new Uint8Array(32))
  const requests: Array<{ path: string; body?: Record<string, unknown> }> = []
  const daemon = Bun.serve({
    hostname: '127.0.0.1',
    port: 0,
    fetch: async (request) => {
      const path = new URL(request.url).pathname
      const body =
        request.method === 'POST' ? ((await request.json()) as Record<string, unknown>) : undefined
      requests.push({ path, ...(body ? { body } : {}) })
      if (path === '/api/alerts') return Response.json({ delivered: true })
      return new Response('not found', { status: 404 })
    },
  })
  cleanup.push(() => daemon.stop(true))

  const buildRow = (loopID: string, consecutiveFailures: number): FleetLoopRow => ({
    loop_id: loopID,
    revision: encodeBase64URL(crypto.getRandomValues(new Uint8Array(32))),
    title: 'Production probe',
    definition: encryptFleetLoopSecret({
      networkID: 'network-1',
      epoch: 1,
      contentKey,
      loopID,
      purpose: 'definition',
      sequence: 0,
      value: {
        version: 1,
        cwd,
        eligibility_command: [process.execPath, '-e', 'process.exit(0)'],
        // exit 0: the probe is green again
        probe_command: [process.execPath, '-e', 'process.exit(0)'],
        recovery_enabled: false,
        recovery_prompt: 'unused',
        agent: 'codex',
      },
      randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
    }),
    enabled: true,
    interval_ms: 60_000,
    retry_delay_ms: 60_000,
    timeout_ms: 60_000,
    lease_ms: 45_000,
    alert_after_failures: 1,
    state: 'leased',
    next_run_at_ms: 0,
    lease_owner_machine_id: 'machine-1',
    lease_token: encodeBase64URL(crypto.getRandomValues(new Uint8Array(32))),
    lease_expires_at_ms: Date.now() + 45_000,
    run_number: 1,
    consecutive_failures: consecutiveFailures,
    last_started_at_ms: Date.now(),
    last_machine_id: 'machine-1',
    updated_at_ms: Date.now(),
  })

  const runOnce = async (row: FleetLoopRow) => {
    let finishRun: ((value: Record<string, unknown>) => void) | undefined
    const finished = new Promise<Record<string, unknown>>((resolve) => {
      finishRun = resolve
    })
    const runner = createFleetLoopRunner({
      networkID: 'network-1',
      machineID: 'machine-1',
      keyring: {
        current: async () => ({ epoch: 1, key: contentKey }),
        get: async (epoch) => (epoch === 1 ? contentKey : undefined),
      },
      currentKey: { epoch: 1, key: contentKey },
      daemon: { origin: `http://127.0.0.1:${daemon.port}`, headers: {} },
      mutate: {
        register: async () => ({ type: 'success' }),
        claim: async () => ({ type: 'success' }),
        heartbeat: async () => ({ type: 'success' }),
        started: async () => ({ type: 'success' }),
        finish: async (input) => {
          finishRun?.(input)
          return { type: 'success' }
        },
      },
    })
    cleanup.push(() => runner.stop())
    runner.tick([row])
    return Promise.race([
      finished,
      Bun.sleep(5_000).then(() => {
        throw new Error(`fleet loop ${row.loop_id} did not finish`)
      }),
    ])
  }

  // positive: it was failing, now it passes — say so exactly once
  expect(await runOnce(buildRow('production-recovered', 3))).toMatchObject({
    outcome: 'succeeded',
  })
  const recoveryAlerts = requests.filter((request) => request.path === '/api/alerts')
  expect(recoveryAlerts).toHaveLength(1)
  expect(recoveryAlerts[0]?.body).toMatchObject({ title: 'Production probe recovered' })
  expect(String(recoveryAlerts[0]?.body?.message)).toContain('3 consecutive failures')

  // negative control: a loop that was already green must not announce anything,
  // or every passing run becomes another notification
  requests.length = 0
  expect(await runOnce(buildRow('production-already-green', 0))).toMatchObject({
    outcome: 'succeeded',
  })
  expect(requests.filter((request) => request.path === '/api/alerts')).toHaveLength(0)
})

test('a skipped loop is re-evaluated at its next interval and names its skip reason', async () => {
  const cwd = await mkdtemp(join(tmpdir(), 'team-machine-fleet-loop-skip-reason-'))
  cleanup.push(() => rm(cwd, { recursive: true, force: true }))
  const contentKey = crypto.getRandomValues(new Uint8Array(32))
  const rotatedKey = crypto.getRandomValues(new Uint8Array(32))
  const missingCwd = join(tmpdir(), `team-machine-fleet-loop-missing-${crypto.randomUUID()}`)
  const errors: string[] = []
  const originalError = console.error
  console.error = (...args: unknown[]) => {
    errors.push(args.map(String).join(' '))
  }
  cleanup.push(() => {
    console.error = originalError
  })
  const buildRow = (
    loopID: string,
    definition: { epoch: number; key: Uint8Array; cwd: string; exitCode: number },
  ): FleetLoopRow => ({
    loop_id: loopID,
    revision: encodeBase64URL(crypto.getRandomValues(new Uint8Array(32))),
    title: loopID,
    definition: encryptFleetLoopSecret({
      networkID: 'network-1',
      epoch: definition.epoch,
      contentKey: definition.key,
      loopID,
      purpose: 'definition',
      sequence: 0,
      value: {
        version: 1,
        cwd: definition.cwd,
        eligibility_command: [process.execPath, '-e', `process.exit(${definition.exitCode})`],
        probe_command: [process.execPath, '-e', 'process.exit(0)'],
        recovery_enabled: false,
        recovery_prompt: 'unused',
        agent: 'codex',
      },
      randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
    }),
    enabled: true,
    interval_ms: 60_000,
    retry_delay_ms: 60_000,
    timeout_ms: 60_000,
    lease_ms: 45_000,
    alert_after_failures: 1,
    state: 'idle',
    next_run_at_ms: 0,
    run_number: 0,
    consecutive_failures: 0,
    updated_at_ms: Date.now(),
  })
  const rows: FleetLoopRow[] = [
    buildRow('skip-retry', { epoch: 1, key: contentKey, cwd, exitCode: 23 }),
    buildRow('skip-missing-key', { epoch: 2, key: rotatedKey, cwd, exitCode: 0 }),
    buildRow('skip-missing-cwd', { epoch: 1, key: contentKey, cwd: missingCwd, exitCode: 0 }),
  ]
  let claimCalls = 0
  let schedulerNow = Date.now()
  const runner = createFleetLoopRunner({
    networkID: 'network-1',
    machineID: 'machine-1',
    keyring: {
      current: async () => ({ epoch: 1, key: contentKey }),
      get: async (epoch) => (epoch === 1 ? contentKey : undefined),
    },
    currentKey: { epoch: 1, key: contentKey },
    daemon: { origin: 'http://127.0.0.1:1', headers: {} },
    mutate: {
      register: async () => ({ type: 'success' }),
      claim: async () => {
        claimCalls++
        return { type: 'success' }
      },
      heartbeat: async () => ({ type: 'success' }),
      started: async () => ({ type: 'success' }),
      finish: async () => ({ type: 'success' }),
    },
    now: () => schedulerNow,
  })
  cleanup.push(() => runner.stop())

  // three evaluation windows, one past the 60s skip cooldown apart
  for (let window = 0; window < 3; window++) {
    runner.tick(rows)
    await runner.settled()
    schedulerNow += 61_000
  }

  // nothing was ever eligible, so nothing may claim
  expect(claimCalls).toBe(0)
  // an eligibility failure is re-evaluated every window, not just once
  expect(errors.filter((line) => line.includes('fleet loop skip-retry skipped'))).toHaveLength(3)
  // a rotated epoch or a missing directory must say so too, or the writer log
  // shows one skip and then silence while the runner keeps evaluating
  expect(errors.filter((line) => line.includes('fleet loop skip-missing-key skipped'))).toHaveLength(
    3,
  )
  expect(errors.filter((line) => line.includes('fleet loop skip-missing-cwd skipped'))).toHaveLength(
    3,
  )
}, 15_000)

test('runner genuinely refuses missing cwd while claiming an eligible loop with valid directory', async () => {
  const validCwd = await mkdtemp(join(tmpdir(), 'team-machine-fleet-loop-valid-cwd-'))
  cleanup.push(() => rm(validCwd, { recursive: true, force: true }))
  const missingCwd = join(tmpdir(), `team-machine-fleet-loop-missing-${crypto.randomUUID()}`)
  const contentKey = crypto.getRandomValues(new Uint8Array(32))
  const errors: string[] = []
  const originalError = console.error
  console.error = (...args: unknown[]) => {
    errors.push(args.map(String).join(' '))
  }
  cleanup.push(() => {
    console.error = originalError
  })

  const buildRow = (
    loopID: string,
    definition: { cwd: string; exitCode: number },
  ): FleetLoopRow => ({
    loop_id: loopID,
    revision: encodeBase64URL(crypto.getRandomValues(new Uint8Array(32))),
    title: loopID,
    definition: encryptFleetLoopSecret({
      networkID: 'network-1',
      epoch: 1,
      contentKey,
      loopID,
      purpose: 'definition',
      sequence: 0,
      value: {
        version: 1,
        cwd: definition.cwd,
        eligibility_command: [process.execPath, '-e', `process.exit(${definition.exitCode})`],
        probe_command: [process.execPath, '-e', 'process.exit(0)'],
        recovery_enabled: false,
        recovery_prompt: 'unused',
        agent: 'codex',
      },
      randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
    }),
    enabled: true,
    interval_ms: 60_000,
    retry_delay_ms: 60_000,
    timeout_ms: 60_000,
    lease_ms: 45_000,
    alert_after_failures: 1,
    state: 'idle',
    next_run_at_ms: 0,
    run_number: 0,
    consecutive_failures: 0,
    updated_at_ms: Date.now(),
  })

  const claimed: string[] = []
  const runner = createFleetLoopRunner({
    networkID: 'network-1',
    machineID: 'machine-1',
    keyring: {
      current: async () => ({ epoch: 1, key: contentKey }),
      get: async (epoch) => (epoch === 1 ? contentKey : undefined),
    },
    currentKey: { epoch: 1, key: contentKey },
    daemon: { origin: 'http://127.0.0.1:1', headers: {} },
    mutate: {
      register: async () => ({ type: 'success' }),
      claim: async (input) => {
        claimed.push(input.loop_id)
        return { type: 'success' }
      },
      heartbeat: async () => ({ type: 'success' }),
      started: async () => ({ type: 'success' }),
      finish: async () => ({ type: 'success' }),
    },
    now: () => Date.now(),
  })
  cleanup.push(() => runner.stop())

  const rows: FleetLoopRow[] = [
    buildRow('loop-missing-cwd', { cwd: missingCwd, exitCode: 0 }),
    buildRow('loop-valid-cwd', { cwd: validCwd, exitCode: 0 }),
  ]

  runner.tick(rows)
  await runner.settled()

  expect(claimed).toContain('loop-valid-cwd')
  expect(claimed).not.toContain('loop-missing-cwd')
  expect(
    errors.some(
      (line) =>
        line.includes('fleet loop loop-missing-cwd skipped') &&
        line.includes('eligibility directory is unavailable'),
    ),
  ).toBe(true)
})

test('a probe whose descendant holds its output pipe still records its run', async () => {
  const cwd = await mkdtemp(join(tmpdir(), 'team-machine-fleet-loop-descendant-pipe-'))
  cleanup.push(() => rm(cwd, { recursive: true, force: true }))
  const contentKey = crypto.getRandomValues(new Uint8Array(32))
  const leaseToken = encodeBase64URL(crypto.getRandomValues(new Uint8Array(32)))
  const row: FleetLoopRow = {
    loop_id: 'descendant-pipe',
    revision: encodeBase64URL(crypto.getRandomValues(new Uint8Array(32))),
    title: 'Descendant pipe',
    definition: encryptFleetLoopSecret({
      networkID: 'network-1',
      epoch: 1,
      contentKey,
      loopID: 'descendant-pipe',
      purpose: 'definition',
      sequence: 0,
      value: {
        version: 1,
        cwd,
        eligibility_command: [process.execPath, '-e', 'process.exit(0)'],
        probe_command: [
          process.execPath,
          '-e',
          `Bun.spawn(['sleep','5'],{stdout:'inherit',stderr:'inherit'});process.exit(0)`,
        ],
        recovery_enabled: false,
        recovery_prompt: 'unused',
        agent: 'codex',
      },
      randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
    }),
    enabled: true,
    interval_ms: 60_000,
    retry_delay_ms: 60_000,
    timeout_ms: 60_000,
    lease_ms: 45_000,
    alert_after_failures: 1,
    state: 'leased',
    next_run_at_ms: 0,
    lease_owner_machine_id: 'machine-1',
    lease_token: leaseToken,
    lease_expires_at_ms: Date.now() + 45_000,
    run_number: 1,
    consecutive_failures: 0,
    last_started_at_ms: Date.now(),
    last_machine_id: 'machine-1',
    updated_at_ms: Date.now(),
  }
  let finishRun: ((value: Record<string, unknown>) => void) | undefined
  const finished = new Promise<Record<string, unknown>>((resolve) => {
    finishRun = resolve
  })
  const runner = createFleetLoopRunner({
    networkID: 'network-1',
    machineID: 'machine-1',
    keyring: {
      current: async () => ({ epoch: 1, key: contentKey }),
      get: async (epoch) => (epoch === 1 ? contentKey : undefined),
    },
    currentKey: { epoch: 1, key: contentKey },
    daemon: { origin: 'http://127.0.0.1:1', headers: {} },
    mutate: {
      register: async () => ({ type: 'success' }),
      claim: async () => ({ type: 'success' }),
      heartbeat: async () => ({ type: 'success' }),
      started: async () => ({ type: 'success' }),
      finish: async (input) => {
        finishRun?.(input)
        return { type: 'success' }
      },
    },
  })
  cleanup.push(() => runner.stop())

  runner.tick([row])
  expect(
    await Promise.race([
      finished,
      Bun.sleep(5_000).then(() => {
        throw new Error('a descendant holding the probe pipe pinned the run open')
      }),
    ]),
  ).toMatchObject({ outcome: 'succeeded', run_number: 1 })
})

test('recovery exits dedupe across replacement sessions but not across changed work', () => {
  const first = 'recovery session session-1 exited before completing task task-probe'
  const replacement = 'recovery session session-2 exited before completing task task-probe'
  expect(fleetLoopFailureSignature(first)).toBe(fleetLoopFailureSignature(replacement))
  expect(fleetLoopFailureSignature('Error: same failure\n    at old (/old.ts:1:2)')).toBe(
    fleetLoopFailureSignature('Error: same failure\n    at new (/new.ts:4:5)'),
  )
  expect(fleetLoopFailureSignature('Error: same failure')).not.toBe(
    fleetLoopFailureSignature('Error: changed failure'),
  )
  expect(fleetLoopFailureSignature(first)).not.toBe(
    fleetLoopFailureSignature('recovery session session-2 exited before completing task task-other'),
  )
})

test('a failed probe receipt keeps timed stages without the bearer token', async () => {
  const cwd = await mkdtemp(join(tmpdir(), 'team-machine-fleet-loop-timed-stages-'))
  cleanup.push(() => rm(cwd, { recursive: true, force: true }))
  const fakeToken = 'synthetic-bearer-token-xyz9'
  // two passing stages separated by real sleeps, then a failing endpoint that
  // echoes a bearer token the way a verbose child can. the receipt must keep
  // both stages with their arrival times and never the raw token.
  const probeSource = [
    `console.log('green stage one: ok')`,
    `await Bun.sleep(150)`,
    `console.log('green stage two: ok')`,
    `await Bun.sleep(250)`,
    `console.log('request headers: { authorization: "Bearer ${fakeToken}" }')`,
    `console.error('      at get (/probe:1:1)')`,
    `console.error('Bun v9.9.9 (macOS arm64)')`,
    `console.error('error: red endpoint received less than its budget')`,
    `process.exit(1)`,
  ].join(';')
  const errors: string[] = []
  const originalError = console.error
  console.error = (...args: unknown[]) => {
    errors.push(args.map(String).join(' '))
  }
  cleanup.push(() => {
    console.error = originalError
  })
  const contentKey = crypto.getRandomValues(new Uint8Array(32))
  const requests: Array<{ path: string; body?: Record<string, unknown> }> = []
  const daemon = Bun.serve({
    hostname: '127.0.0.1',
    port: 0,
    fetch: async (request) => {
      const path = new URL(request.url).pathname
      const body =
        request.method === 'POST' ? ((await request.json()) as Record<string, unknown>) : undefined
      requests.push({ path, ...(body ? { body } : {}) })
      if (path === '/api/alerts') return Response.json({ delivered: true })
      if (path === '/api/tasks' && request.method === 'POST')
        return Response.json({ id: 'task-timed-stages', status: 'open' })
      if (path === '/api/tasks') return Response.json([])
      return new Response('not found', { status: 404 })
    },
  })
  cleanup.push(() => daemon.stop(true))

  const row: FleetLoopRow = {
    loop_id: 'timed-stages-production',
    revision: encodeBase64URL(crypto.getRandomValues(new Uint8Array(32))),
    title: 'Timed stages production',
    definition: encryptFleetLoopSecret({
      networkID: 'network-1',
      epoch: 1,
      contentKey,
      loopID: 'timed-stages-production',
      purpose: 'definition',
      sequence: 0,
      value: {
        version: 1,
        cwd,
        eligibility_command: [process.execPath, '-e', 'process.exit(0)'],
        probe_command: [process.execPath, '-e', probeSource],
        recovery_enabled: false,
        recovery_prompt: 'unused',
        agent: 'codex',
      },
      randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
    }),
    enabled: true,
    interval_ms: 60_000,
    retry_delay_ms: 60_000,
    timeout_ms: 60_000,
    lease_ms: 45_000,
    alert_after_failures: 1,
    state: 'leased',
    next_run_at_ms: 0,
    lease_owner_machine_id: 'machine-1',
    lease_token: encodeBase64URL(crypto.getRandomValues(new Uint8Array(32))),
    lease_expires_at_ms: Date.now() + 45_000,
    run_number: 1,
    consecutive_failures: 0,
    last_started_at_ms: Date.now(),
    last_machine_id: 'machine-1',
    updated_at_ms: Date.now(),
  }

  let finishRun: ((value: Record<string, unknown>) => void) | undefined
  const finished = new Promise<Record<string, unknown>>((resolve) => {
    finishRun = resolve
  })
  const runner = createFleetLoopRunner({
    networkID: 'network-1',
    machineID: 'machine-1',
    keyring: {
      current: async () => ({ epoch: 1, key: contentKey }),
      get: async (epoch) => (epoch === 1 ? contentKey : undefined),
    },
    currentKey: { epoch: 1, key: contentKey },
    daemon: {
      origin: `http://127.0.0.1:${daemon.port}`,
      headers: {},
    },
    mutate: {
      register: async () => ({ type: 'success' }),
      claim: async () => ({ type: 'success' }),
      heartbeat: async () => ({ type: 'success' }),
      started: async () => ({ type: 'success' }),
      finish: async (input) => {
        finishRun?.(input as Record<string, unknown>)
        return { type: 'success' }
      },
    },
  })
  cleanup.push(() => runner.stop())

  runner.tick([row])
  const outcome = await Promise.race([
    finished,
    Bun.sleep(5_000).then(() => {
      throw new Error('timed-stages fleet loop runner did not finish')
    }),
  ])
  expect(outcome).toMatchObject({ outcome: 'failed', run_number: 1 })

  const failedLine =
    errors.find((line) => line.includes('run 1 failed on machine-1')) ?? '(no failed-run line)'
  // the single log line names both stages with elapsed times, keeps the
  // failing stage, and drops runtime framing.
  expect(failedLine).toMatch(/\+\d+\.\ds green stage one/)
  expect(failedLine).toMatch(/\+\d+\.\ds green stage two/)
  expect(failedLine).toContain('red endpoint received less than its budget')
  expect(failedLine).not.toContain('Bun v9.9.9')
  expect(failedLine).not.toContain(fakeToken)

  const alertMessage = String(
    (requests.find((request) => request.path === '/api/alerts')?.body as { message?: unknown })
      ?.message ?? '',
  )
  const taskBody = String(
    (
      requests.find((request) => request.path === '/api/tasks' && request.body !== undefined)
        ?.body as { body?: unknown }
    )?.body ?? '',
  )
  for (const surface of [alertMessage, taskBody]) {
    expect(surface).toContain('green stage one')
    expect(surface).toContain('green stage two')
    expect(surface).not.toContain(fakeToken)
    expect(surface).toContain('Bearer [REDACTED]')
  }

  const errorEnvelope = outcome.error as Parameters<typeof decryptFleetLoopSecret>[0]['envelope']
  const stored = decryptFleetLoopSecret({ envelope: errorEnvelope, contentKey })
  expect(typeof stored).toBe('string')
  expect(String(stored)).not.toContain(fakeToken)
  expect(String(stored)).toContain('Bearer [REDACTED]')
  const timeline = String(stored).split('\n').filter((line) => line.startsWith('+'))
  expect(timeline.length).toBeGreaterThanOrEqual(2)
  const firstStage = timeline.findIndex((line) => line.includes('green stage one'))
  const secondStage = timeline.findIndex((line) => line.includes('green stage two'))
  expect(firstStage).toBeGreaterThanOrEqual(0)
  expect(secondStage).toBeGreaterThan(firstStage)
  const elapsed = timeline.map((line) => Number(line.match(/^\+(\d+\.\d+)s/)?.[1] ?? NaN))
  expect(elapsed.every((value) => Number.isFinite(value))).toBe(true)
  expect(elapsed[elapsed.length - 1]).toBeGreaterThanOrEqual(elapsed[0])

  // timings move every run, so the dedupe signature must ignore them or every
  // repeat failure alerts again.
  const withFastTimings = `Production probe exited 1 (x)\nprobe stages (arrival order, elapsed):\n+0.1s green stage one: ok\n+0.2s green stage two: ok`
  const withSlowTimings = `Production probe exited 1 (x)\nprobe stages (arrival order, elapsed):\n+3.4s green stage one: ok\n+9.8s green stage two: ok`
  expect(fleetLoopFailureSignature(withFastTimings)).toBe(
    fleetLoopFailureSignature(withSlowTimings),
  )
})

