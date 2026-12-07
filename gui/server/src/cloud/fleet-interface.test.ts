import { afterEach, describe, expect, test } from 'bun:test'

import type { CloudMachineRouteRow, CloudSourceCursorRow } from '../../../features/tm/zeroSchema'
import type { HydratedCloudCommandRow as CloudCommandRow } from '../../../features/tm/cloud/commandBodies'
import {
  decryptCloudCommand,
  encryptCloudCommand,
  encryptCloudCommandResult,
} from '../../../features/tm/encryption/commandEnvelope'
import type { CapabilitySessionSocket, PinnedCapabilityClient } from '../../../features/tm/cloud/capabilityClient'
import type { FleetCapabilityRuntime } from './fleet-capability-runtime'
import { readCloudCommandView } from './command-subscription'
import {
  cloudLeaseLiveness,
  projectionCompleteness,
  startFleetInterface,
  type FleetInterface,
  type FleetInterfaceState,
  type FleetProjectionRows,
  type FleetCommandTransport,
} from './fleet-interface'

const token = 'a'.repeat(64)
const now = 1_000_000
const instances: FleetInterface[] = []
const servers: Array<ReturnType<typeof Bun.serve>> = []
const contentKey = new Uint8Array(32).fill(3)

afterEach(() => {
  for (const instance of instances.splice(0)) instance.stop()
  for (const server of servers.splice(0)) server.stop(true)
})

function route(machineID: string, updatedAtMs = now): CloudMachineRouteRow {
  return {
    machine_id: machineID,
    tunnel_origin: 'sealed',
    tailscale_origins: [],
    machine_public_key: 'public',
    encryption_key_fingerprint: 'fingerprint',
    online_until_ms: updatedAtMs + 45_000,
    updated_at_ms: updatedAtMs,
    interval_ms: 15_000,
    source_head_seq: 7,
    source_sequence_epoch: 1,
  }
}

function cursor(machineID: string): CloudSourceCursorRow {
  return { source_id: machineID, through_seq: 7, sequence_epoch: 1 }
}

function rows(routes: readonly CloudMachineRouteRow[], cursors: readonly CloudSourceCursorRow[]): FleetProjectionRows {
  return {
    machines: [],
    sessions: [],
    messages: [],
    projects: [],
    worktrees: [],
    routes,
    cursors,
  }
}

function state(expectedMachineIDs: readonly string[], projectionRows: FleetProjectionRows): FleetInterfaceState {
  return {
    instanceID: 'instance-0123456789abcdef',
    phase: 'serving',
    enrollment: {
      state: 'enrolled',
      machineID: 'mc-self',
      currentEpoch: 4,
    },
    zero: { connected: true, lastServerContactMs: now },
    ackedSeq: 7,
    membership: { expectedMachineIDs, observedAtMs: now },
    rows: projectionRows,
  }
}

function commandTransport(overrides: Partial<FleetCommandTransport> = {}): FleetCommandTransport {
  return {
    networkID: 'network-1',
    epoch: 4,
    contentKey,
    requestingDeviceID: 'mc-self',
    randomBytes: (length) => new Uint8Array(length).fill(9),
    enqueue: () => ({ server: Promise.resolve({ type: 'success' } as never) }),
    async getCommand() {
      return undefined
    },
    async waitForCommand() {
      return undefined
    },
    ...overrides,
  }
}

function commandRow(options: {
  commandID: string
  kind?: 'send' | 'interrupt' | 'continue'
  expiresAtMs?: number
  acknowledgement?: CloudCommandRow['acknowledgement']
}): CloudCommandRow {
  const kind = options.kind ?? 'send'
  const issuedAtMs = now - 1_000
  const expiresAtMs = options.expiresAtMs ?? now + 120_000
  const envelope = encryptCloudCommand({
    networkID: 'network-1',
    epoch: 4,
    contentKey,
    issuedAtMs,
    lifetimeMs: expiresAtMs - issuedAtMs,
    commandID: options.commandID,
    requestingDeviceID: 'mc-self',
    machineID: 'mc-peer',
    sessionID: 'session-peer',
    kind,
    payload: {},
    randomBytes: (length) => new Uint8Array(length).fill(4),
  })
  return {
    command_id: options.commandID,
    machine_id: 'mc-peer',
    session_id: 'session-peer',
    kind,
    requesting_device_id: 'mc-self',
    state: options.acknowledgement?.status ?? 'pending',
    created_at_ms: issuedAtMs,
    ...(options.acknowledgement
      ? { acknowledged_at_ms: now - 10, acknowledgement: options.acknowledgement }
      : {}),
    envelope,
  }
}

async function startCommandInterface(command: FleetCommandTransport, clock = () => now) {
  const daemon = Bun.serve({
    hostname: '127.0.0.1',
    port: 0,
    fetch() {
      return Response.json({ version: 1, accepted: true })
    },
  })
  servers.push(daemon)
  const instance = startFleetInterface({
    token,
    daemon: {
      origin: `http://127.0.0.1:${daemon.port}`,
      headers: { 'x-team-machine-cloud-writer': token },
    },
    state: state(
      ['mc-self', 'mc-peer'],
      rows([route('mc-self'), route('mc-peer')], [cursor('mc-self'), cursor('mc-peer')]),
    ),
    command,
    now: clock,
  })
  instances.push(instance)
  return instance
}

function daemon() {
  const server = Bun.serve({
    hostname: '127.0.0.1',
    port: 0,
    fetch: () => Response.json({ version: 1, accepted: true }),
  })
  servers.push(server)
  return {
    origin: `http://127.0.0.1:${server.port}`,
    headers: { 'x-team-machine-cloud-writer': token },
  }
}

test('fleet task reads distinguish a Zero failure from an invalid request', async () => {
  const instance = startFleetInterface({
    token,
    daemon: daemon(),
    state: state(['mc-self'], rows([], [])),
    now: () => now,
  })
  instances.push(instance)
  instance.setTaskTransport({
    async get() {
      throw new Error('upstream request failed')
    },
    put: async () => 'committed',
    async list() {
      throw new Error('upstream request failed')
    },
  })
  const page = (since: number) =>
    post(instance, 'task.list', { version: 1, deadline_ms: now + 1_000, since, open: false })
  const get = post(instance, 'task.get', { version: 1, deadline_ms: now + 1_000, id: 't-example-1' })
  for (const failed of await Promise.all([get, page(0)])) {
    expect(failed.status).toBe(500)
    expect(await failed.json()).toMatchObject({ error: { code: 'internal', message: 'upstream request failed' } })
  }
  expect((await page(0.5)).status).toBe(400)
})

function capabilityRuntime(options: {
  body?: Uint8Array
  failure?: string
  socket?: CapabilitySessionSocket
  onConnect?: (target: unknown, intent: unknown) => void
  onStream?: (path: string, query: string) => void
  onRequest?: (method: string, body: Uint8Array, contentType: string) => void
  onAuthority?: (authority: string | undefined) => void
}) {
  const client = {
    expiresAtMs: now + 60_000,
    async stream(
      method,
      path,
      query,
      requestBody,
      contentType,
      sink,
      callerAuthority,
    ) {
      options.onAuthority?.(callerAuthority)
      options.onStream?.(path, query)
      options.onRequest?.(method, requestBody, contentType)
      await sink.onPrelude({ version: 1, status: 200, headers: { 'content-type': 'text/plain' } })
      const body = options.body ?? new Uint8Array()
      if (body.byteLength) await sink.onChunk(body)
      return {
        prelude: { version: 1 as const, status: 200, headers: { 'content-type': 'text/plain' } },
        bodyLength: body.byteLength,
      }
    },
    openSessionSocketFromCarrier() {
      if (!options.socket) throw new Error('test socket is unavailable')
      queueMicrotask(() => options.socket?.onopen?.())
      return options.socket
    },
  } as unknown as PinnedCapabilityClient
  let stopped = false
  return {
    async connect(target, intent) {
      options.onConnect?.(target, intent)
      if (options.failure) throw new Error(options.failure)
      return {
        client,
        machineID: 'mc-peer',
        carrier: 'tailscale' as const,
        carrierOrigin: 'http://100.0.0.1:7777',
      }
    },
    stop() {
      stopped = true
    },
    get stopped() {
      return stopped
    },
  } satisfies FleetCapabilityRuntime & { readonly stopped: boolean }
}

function terminalSocket() {
  const sent: string[] = []
  let closed = false
  const socket: CapabilitySessionSocket = {
    readyState: WebSocket.OPEN,
    onopen: null,
    onmessage: null,
    onerror: null,
    onclose: null,
    send(value) {
      sent.push(value)
    },
    close(code = 1000, reason = '') {
      if (closed) return
      closed = true
      socket.onclose?.({ code, reason })
    },
  }
  return { socket, sent, get closed() { return closed } }
}

function startCapabilityInterface(
  capabilities: FleetCapabilityRuntime,
  bridgeIdleTimeoutMs?: number,
) {
  const next = state(['mc-self', 'mc-peer'], rows([route('mc-self'), route('mc-peer')], [cursor('mc-self'), cursor('mc-peer')]))
  next.capabilities = capabilities
  const instance = startFleetInterface({
    token,
    daemon: daemon(),
    state: next,
    now: () => now,
    bridgeIdleTimeoutMs,
  })
  instances.push(instance)
  return instance
}

function postCommand(instance: FleetInterface, path: string, body: object) {
  return fetch(`http://127.0.0.1:${instance.port}${path}`, {
    method: 'POST',
    headers: {
      'x-team-machine-cloud-writer': token,
      'content-type': 'application/json',
    },
    body: JSON.stringify(body),
  })
}

async function post(instance: FleetInterface, operation: string, body: unknown) {
  return fetch(`http://127.0.0.1:${instance.port}/v1/${operation}`, {
    method: 'POST',
    headers: {
      'x-team-machine-cloud-writer': token,
      'content-type': 'application/json',
    },
    body: JSON.stringify(body),
  })
}

describe('fleet interface projection', () => {
  test('signed membership distinguishes valid empty fleet from missing machines', () => {
    const selfOnly = projectionCompleteness(
      { expectedMachineIDs: ['mc-self'], observedAtMs: now },
      rows([route('mc-self')], [cursor('mc-self')]),
      now,
    )
    expect(selfOnly.map((row) => row.state)).toEqual(['complete'])

    const incomplete = projectionCompleteness(
      { expectedMachineIDs: ['mc-self', 'mc-missing'], observedAtMs: now },
      rows([route('mc-self')], [cursor('mc-self')]),
      now,
    )
    expect(incomplete.map((row) => [row.machine_id, row.state])).toEqual([
      ['mc-missing', 'missing'],
      ['mc-self', 'complete'],
    ])
  })

  test('projects only the latest requested git overview from a signed peer', async () => {
    const repo = 'a'.repeat(40)
    const otherRepo = 'b'.repeat(40)
    const overview = { branch: 'main', head: 'c'.repeat(40), commits: [{ landed_at_ms: now - 8_000 }], pace: [{ committed_at_ms: now - 12_000 }] }
    const instance = startFleetInterface({
      token, daemon: daemon(), state: state(['mc-self', 'mc-peer'], rows([], [])), now: () => now,
      projectGitOverviews: async () => [
        { ...overview, repo_id: repo, machine_id: 'mc-self', checked_at_ms: now },
        { ...overview, repo_id: repo, machine_id: 'mc-unlisted', checked_at_ms: now },
        { ...overview, repo_id: repo, machine_id: 'mc-peer', checked_at_ms: now - 5_000 },
        { ...overview, repo_id: repo, machine_id: 'mc-peer', checked_at_ms: now - 20_000 },
        { ...overview, repo_id: otherRepo, machine_id: 'mc-peer', checked_at_ms: now - 1_000 },
      ],
    })
    instances.push(instance)
    const response = await post(instance, 'fleet.snapshot', {
      version: 1, deadline_ms: now + 1_000, include_self: false,
      sessions: { limit_per_machine: 0 },
      metadata: { messages_per_session: 0, project_git_overview_repo_ids: [repo] },
    })
    expect(response.status).toBe(200)
    expect(await response.json()).toMatchObject({
      machines: [], project_git_overviews: { [repo]: { ...overview, checked_at_ms: now - 5_000, machine_id: 'mc-peer' } },
    })
  })

  test('an active route outside signed membership makes the snapshot incomplete without exposing its sessions', async () => {
    const projectionRows = rows(
      [route('mc-self'), route('mc-unlisted')],
      [cursor('mc-self'), cursor('mc-unlisted')],
    )
    projectionRows.sessions = [{
      id: 's-unlisted', machine_id: 'mc-unlisted', pid: 101, command: [],
      cwd: '/tmp/team-machine', scope: 'team-machine', harness: 'codex',
      kind: 'worker', headless: true, state: 'idle', live: true,
      awaiting_answer: false, awaiting_answer_has_options: false, summarize_available: false,
    }]
    const instance = startFleetInterface({
      token, daemon: daemon(), state: state(['mc-self'], projectionRows), now: () => now,
    })
    instances.push(instance)
    const snapshot = async () => {
      const response = await post(instance, 'fleet.snapshot', {
        version: 1, deadline_ms: now + 1_000, include_self: true,
        allow_truncated: false, sessions: { limit_per_machine: 10 },
      })
      expect(response.status).toBe(200)
      return response.json()
    }

    const unlisted = await snapshot()
    expect(unlisted.complete).toBe(false)
    expect(unlisted.machines.find((machine: { completeness: { machine_id: string } }) =>
      machine.completeness.machine_id === 'mc-unlisted')).toMatchObject({
      completeness: { expected: false, state: 'stale' },
      machine: null,
      sessions: [],
    })
    const statusResponse = await post(instance, 'status', { version: 1, deadline_ms: now + 1_000 })
    expect((await statusResponse.json()).projection.complete).toBe(false)

    instance.update({ membership: { expectedMachineIDs: ['mc-self', 'mc-unlisted'], observedAtMs: now } })
    const included = await snapshot()
    expect(included.complete).toBe(true)
    expect(included.machines.find((machine: { completeness: { machine_id: string } }) =>
      machine.completeness.machine_id === 'mc-unlisted')).toMatchObject({
      completeness: { expected: true, state: 'complete' },
      sessions: [{ row: { id: 's-unlisted' } }],
    })

    expect(projectionCompleteness(
      { expectedMachineIDs: ['mc-self'], observedAtMs: now },
      rows([route('mc-self'), route('mc-old', now - 60_000)], [cursor('mc-self')]),
      now,
    ).map((row) => row.machine_id)).toEqual(['mc-self'])
  })

  test('remote lease freshness is derived from the published interval', () => {
    expect(cloudLeaseLiveness(route('mc-peer', now - 30_000), now, true).state).toBe('fresh')
    expect(cloudLeaseLiveness(route('mc-peer', now - 30_001), now, true).state).toBe('stale')
    expect(cloudLeaseLiveness(route('mc-peer', now - 180_001), now, false)).toMatchObject({
      source: 'cloud_lease',
      state: 'expired',
      interval_ms: 15_000,
      projection_complete: false,
    })
  })

  test('a fresh route cannot certify cached sessions behind the source head', async () => {
    const projectionRows = rows([route('mc-peer'), route('mc-control')], [cursor('mc-peer'), cursor('mc-control')])
    projectionRows.routes = [{ ...route('mc-peer'), source_head_seq: 9 }, route('mc-control')]
    const predecessor = {
      id: 's17689', machine_id: 'mc-peer', pid: 101, command: [],
      cwd: '/tmp/team-machine', scope: 'team-machine', harness: 'codex',
      kind: 'worker', headless: true, state: 'idle', live: true,
      awaiting_answer: false, awaiting_answer_has_options: false, summarize_available: false,
    }
    const liveControl = { ...predecessor, id: 'live-control', machine_id: 'mc-control' }
    projectionRows.sessions = [predecessor, liveControl]
    const instance = startFleetInterface({
      token, daemon: daemon(), state: state(['mc-peer', 'mc-control'], projectionRows), now: () => now,
    })
    instances.push(instance)
    const snapshot = async (sessionID?: string) => {
      const response = await post(instance, 'fleet.snapshot', {
        version: 1, deadline_ms: now + 1_000, include_self: true,
        allow_truncated: false,
        machines: sessionID === undefined ? undefined : ['mc-peer'],
        sessions: sessionID === undefined
          ? { limit_per_machine: 10 }
          : { limit_per_machine: 1, session_id: sessionID },
      })
      expect(response.status).toBe(200)
      return response.json()
    }
    const cached = await snapshot()
    expect(cached.complete).toBe(false)
    const peer = cached.machines.find((machine: { completeness: { machine_id: string } }) => machine.completeness.machine_id === 'mc-peer')
    const control = cached.machines.find((machine: { completeness: { machine_id: string } }) => machine.completeness.machine_id === 'mc-control')
    expect(peer.completeness.state).toBe('stale')
    expect(peer.completeness.cursor.observed_at_ms).toBeNull()
    expect(control.completeness.state).toBe('complete')
    expect(control.sessions[0]).toMatchObject({ row: { live: true, state: 'idle' }, liveness: { state: 'fresh' } })
    expect(peer.sessions[0]).toMatchObject({
      row: { id: 's17689', state: 'idle' },
      liveness: { state: 'stale', projection_complete: false },
    })
    const exactStale = await snapshot(predecessor.id)
    expect(exactStale.complete).toBe(false)
    expect(exactStale.machines).toHaveLength(1)
    expect(exactStale.machines[0].sessions).toEqual(peer.sessions)
    instance.update({ rows: {
      ...projectionRows,
      cursors: [{ source_id: 'mc-peer', through_seq: 9, sequence_epoch: 1 }, cursor('mc-control')],
      sessions: [
        { ...predecessor, state: 'exited', live: false, exit_code: 143, exited_at_ms: now },
        { ...predecessor, id: 's18373' },
        liveControl,
      ],
    } })
    const caughtUp = await snapshot()
    expect(caughtUp.complete).toBe(true)
    expect(caughtUp.machines.find((machine: { completeness: { machine_id: string } }) => machine.completeness.machine_id === 'mc-peer').sessions).toMatchObject([
      { row: { id: 's17689', state: 'exited', live: false, exit_code: 143 } },
      { row: { id: 's18373', state: 'idle', live: true }, liveness: { state: 'fresh' } },
    ])
    const exactLive = await snapshot('s18373')
    expect(exactLive.complete).toBe(true)
    expect(exactLive.truncated).toBe(false)
    expect(exactLive.machines[0].sessions).toMatchObject([
      { row: { id: 's18373', state: 'idle', live: true }, liveness: { state: 'fresh' } },
    ])
    const prefix = await snapshot('s18')
    expect(prefix.machines[0].sessions).toEqual([])
  })

  test('source generations and absent observation cannot certify cached rows', () => {
    const projected = rows([route('mc-peer')], [cursor('mc-peer')])
    projected.cursors = [{ source_id: 'mc-peer', through_seq: 100, sequence_epoch: 2 }]
    expect(projectionCompleteness({ expectedMachineIDs: ['mc-peer'], observedAtMs: now }, projected, now)[0].state).toBe('stale')
    const { source_head_seq, source_sequence_epoch, ...unobserved } = route('mc-peer')
    projected.routes = [unobserved]
    projected.cursors = [cursor('mc-peer')]
    expect(projectionCompleteness({ expectedMachineIDs: ['mc-peer'], observedAtMs: now }, projected, now)[0].state).toBe('stale')
  })

  test('resolve accepts a unique slug prefix and gives an exact slug precedence', async () => {
    const projectionRows = rows([route('mc-self')], [cursor('mc-self')])
    projectionRows.sessions = [
      {
        id: 'p101',
        machine_id: 'mc-self',
        pid: 101,
        command: [],
        cwd: '/tmp/team-machine',
        scope: 'team-machine',
        harness: 'codex',
        kind: 'worker',
        headless: false,
        state: 'running',
        awaiting_answer: false,
        awaiting_answer_has_options: false,
        summarize_available: false,
        slug: 'attach-cert',
      },
      {
        id: 'p102',
        machine_id: 'mc-self',
        pid: 102,
        command: [],
        cwd: '/tmp/team-machine',
        scope: 'team-machine',
        harness: 'codex',
        kind: 'worker',
        headless: false,
        state: 'running',
        awaiting_answer: false,
        awaiting_answer_has_options: false,
        summarize_available: false,
        slug: 'attach-certain-session',
      },
    ]
    const instance = startFleetInterface({
      token,
      daemon: daemon(),
      state: state(['mc-self'], projectionRows),
      now: () => now,
    })
    instances.push(instance)

    const exact = await post(instance, 'fleet.resolve', {
      version: 1,
      deadline_ms: now + 1_000,
      ref: 'attach-cert',
    })
    expect(await exact.json()).toMatchObject({
      matches: [{ session_id: 'p101', slug: 'attach-cert', matched_by: 'slug' }],
    })

    const partial = await post(instance, 'fleet.resolve', {
      version: 1,
      deadline_ms: now + 1_000,
      ref: 'attach-certa',
    })
    expect(await partial.json()).toMatchObject({
      matches: [{ session_id: 'p102', slug: 'attach-certain-session', matched_by: 'prefix' }],
    })
  })

  test('registers one loopback listener and names missing machines on a resolve miss', async () => {
    let registered: unknown
    let registrationReady!: () => void
    const ready = new Promise<void>((resolve) => {
      registrationReady = resolve
    })
    const daemon = Bun.serve({
      hostname: '127.0.0.1',
      port: 0,
      async fetch(request) {
        registered = await request.json()
        registrationReady()
        return Response.json({ version: 1, accepted: true })
      },
    })
    servers.push(daemon)
    const instance = startFleetInterface({
      token,
      daemon: {
        origin: `http://127.0.0.1:${daemon.port}`,
        headers: { 'x-team-machine-cloud-writer': token },
      },
      state: state(['mc-self', 'mc-missing'], rows([route('mc-self')], [cursor('mc-self')])),
      now: () => now,
    })
    instances.push(instance)
    await ready
    expect(registered).toMatchObject({
      version: 1,
      instance_id: 'instance-0123456789abcdef',
      port: instance.port,
      phase: 'serving',
    })

    const response = await fetch(`http://127.0.0.1:${instance.port}/v1/fleet.resolve`, {
      method: 'POST',
      headers: {
        'x-team-machine-cloud-writer': token,
        'content-type': 'application/json',
      },
      body: JSON.stringify({
        version: 1,
        deadline_ms: now + 1_000,
        ref: 'fix-auth',
      }),
    })
    expect(response.status).toBe(200)
    expect(await response.json()).toMatchObject({
      matches: [],
      projection: {
        complete: false,
        missing_machine_ids: ['mc-missing'],
      },
    })

    const refused = await fetch(`http://127.0.0.1:${instance.port}/v1/status`, {
      method: 'POST',
      headers: {
        'x-team-machine-cloud-writer': 'wrong',
        'content-type': 'application/json',
      },
      body: JSON.stringify({ version: 1, deadline_ms: now + 1_000 }),
    })
    expect(refused.status).toBe(401)
  })
})

describe('fleet interface durable commands', () => {
  test('an upload failure keeps the command outcome unknown', async () => {
    const instance = await startCommandInterface(commandTransport({
      enqueue: () => ({ server: Promise.reject(new Error('encrypted command body upload failed (503)')) }),
    }))
    const response = await postCommand(instance, '/v1/command.enqueue', {
      version: 1, deadline_ms: now + 10_000,
      command_id: 'upload-failed', machine_id: 'mc-peer',
      kind: 'spawn', payload: { launch_token: 'lt-probe' }, expires_at_ms: now + 30_000,
    })
    expect(response.status).toBe(500)
    expect(await response.json()).toMatchObject({
      error: {
        code: 'internal',
        message: 'cloud command enqueue outcome is unknown: encrypted command body upload failed (503)',
        data: { command_id: 'upload-failed' },
      },
    })
    const lookup = await startCommandInterface(commandTransport({
      getCommand: async () => { throw new Error('encrypted command body fetch failed (503)') },
    }))
    const lookupResponse = await postCommand(lookup, '/v1/command.enqueue', {
      version: 1, deadline_ms: now + 10_000,
      command_id: 'lookup-failed', machine_id: 'mc-peer',
      kind: 'spawn', payload: { launch_token: 'lt-probe' }, expires_at_ms: now + 30_000,
    })
    expect(lookupResponse.status).toBe(500)
    expect(await lookupResponse.json()).toMatchObject({
      error: {
        code: 'internal',
        message: 'cloud command receipt lookup outcome is unknown: encrypted command body fetch failed (503)',
        data: { command_id: 'lookup-failed' },
      },
    })
  })

  test('an unresolved or late receipt lookup cannot enqueue after the request deadline', async () => {
    let current = Date.now()
    let lookup: 'unresolved' | 'late' | 'complete' = 'unresolved'
    const enqueued: string[] = []
    let destroyed = false
    const instance = await startCommandInterface(commandTransport({
      getCommand: async (_commandID, deadlineMs) => {
        if (lookup === 'late') {
          await Promise.resolve()
          current = deadlineMs
          return undefined
        }
        return readCloudCommandView({
          view: {
            data: undefined,
            addListener(listener) {
              listener(undefined, lookup === 'complete' ? 'complete' : 'unknown')
              return () => {}
            },
            destroy() { destroyed = true },
          },
          transport: { async flush() {} },
          deadlineMs,
          waitForTerminal: false,
        })
      },
      enqueue(envelope) {
        enqueued.push(envelope.command_id)
        return { server: Promise.resolve({ type: 'success' } as never) }
      },
    }), () => current)
    const send = (commandID: string) => postCommand(instance, '/v1/command.enqueue', {
      version: 1, deadline_ms: current + 100,
      command_id: commandID, machine_id: 'mc-peer', session_id: 'session-peer',
      kind: 'send', payload: { text: 'deadline admission control' },
      expires_at_ms: current + 60_000,
    })
    for (const mode of ['unresolved', 'late'] as const) {
      lookup = mode
      const response = await send(mode)
      expect(response.status).toBe(504)
      expect(await response.json()).toMatchObject({
        error: {
          code: 'deadline_exceeded',
          data: { command_id: mode, phase: 'receipt_lookup', enqueue_attempted: false },
        },
      })
      expect(enqueued).toEqual([])
    }
    expect(destroyed).toBe(true)
    lookup = 'complete'
    expect((await send('healthy')).status).toBe(200)
    expect(enqueued).toEqual(['healthy'])
  })

  test('throttle enqueues an encrypted read for the addressed owner', async () => {
    const payload = { interval_ms: null, off: false, flush: false }
    let received: unknown
    const instance = await startCommandInterface(commandTransport({
      enqueue: (envelope) => {
        expect(envelope.machine_id).toBe('mc-peer')
        expect(envelope.session_id).toBe('session-peer')
        expect(envelope.kind).toBe('throttle')
        received = decryptCloudCommand({ envelope, contentKey })
        return { server: Promise.resolve({ type: 'success' } as never) }
      },
    }))
    const response = await postCommand(instance, '/v1/command.enqueue', {
      version: 1, deadline_ms: now + 10_000,
      command_id: 'remote-throttle', machine_id: 'mc-peer', session_id: 'session-peer',
      kind: 'throttle', payload, expires_at_ms: now + 120_000,
    })
    expect(response.status).toBe(200)
    expect(await response.json()).toMatchObject({ command_id: 'remote-throttle', state: 'pending' })
    expect(received).toEqual(payload)
  })

  test('respawn enqueues the complete request for its session owner', async () => {
    const payload = {
      resume: false, idle: true, keep_original: true,
      handoff: 'finish the assigned fix', account: 'work',
      agent: 'project:worker', runner: 'codex-sol', options: { effort: 'high' },
      request_id: 'remote-respawn',
    }
    let received: unknown
    const instance = await startCommandInterface(commandTransport({
      enqueue: (envelope) => {
        expect(envelope.machine_id).toBe('mc-peer')
        expect(envelope.session_id).toBe('session-peer')
        expect(envelope.kind).toBe('respawn')
        received = decryptCloudCommand({ envelope, contentKey })
        return { server: Promise.resolve({ type: 'success' } as never) }
      },
    }))
    const response = await postCommand(instance, '/v1/command.enqueue', {
      version: 1, deadline_ms: now + 225_000,
      command_id: 'remote-respawn', machine_id: 'mc-peer', session_id: 'session-peer',
      kind: 'respawn', payload, expires_at_ms: now + 86_400_000,
    })
    expect(response.status).toBe(200)
    expect(await response.json()).toMatchObject({ command_id: 'remote-respawn', state: 'pending' })
    expect(received).toEqual(payload)
  })

  test('enqueue is acknowledged only after the cloud server confirms it', async () => {
    let confirmed = false
    const envelopes: unknown[] = []
    let confirmServer!: (result: never) => void
    let markEnqueueStarted!: () => void
    const enqueueStarted = new Promise<void>((resolve) => {
      markEnqueueStarted = resolve
    })
    const serverConfirmation = new Promise<never>((resolve) => {
      confirmServer = resolve
    })
    const instance = await startCommandInterface(
      commandTransport({
        enqueue: (envelope) => ({
          server: (() => {
            envelopes.push(envelope)
            markEnqueueStarted()
            return serverConfirmation.then((result) => {
              confirmed = true
              return result
            })
          })(),
        }),
      }),
    )
    let responseFinished = false
    const responsePromise = postCommand(instance, '/v1/command.enqueue', {
      version: 1,
      deadline_ms: now + 5_000,
      command_id: '01JCOMMAND00000000000000001',
      machine_id: 'mc-peer',
      session_id: 'session-peer',
      kind: 'send',
      payload: { text: 'hello' },
      expires_at_ms: now + 60_000,
    }).then((response) => {
      responseFinished = true
      return response
    })
    await enqueueStarted
    await Promise.resolve()
    expect(responseFinished).toBeFalse()
    confirmServer({ type: 'success' } as never)
    const response = await responsePromise
    expect(response.status).toBe(200)
    expect(confirmed).toBeTrue()
    expect(await response.json()).toMatchObject({
      command_id: '01JCOMMAND00000000000000001',
      state: 'pending',
    })
    const retry = await postCommand(instance, '/v1/command.enqueue', {
      version: 1,
      deadline_ms: now + 5_000,
      command_id: '01JCOMMAND00000000000000001',
      machine_id: 'mc-peer',
      session_id: 'session-peer',
      kind: 'send',
      payload: { text: 'hello' },
      expires_at_ms: now + 60_000,
    })
    expect(retry.status).toBe(200)
    expect(envelopes).toHaveLength(2)
    expect(envelopes[1]).toEqual(envelopes[0])
  })

  test('wait reports a durable command that remains unacknowledged', async () => {
    const pending = commandRow({ commandID: '01JCOMMAND00000000000000002' })
    const instance = await startCommandInterface(
      commandTransport({
        async waitForCommand() {
          return pending
        },
      }),
    )
    const response = await postCommand(instance, '/v1/command.wait', {
      version: 1,
      deadline_ms: now + 10_000,
      command_id: pending.command_id,
    })
    expect(await response.json()).toMatchObject({
      command_id: pending.command_id,
      state: 'pending',
    })
  })

  test('wait returns owner failure and decrypts an applied result', async () => {
    const failed = commandRow({
      commandID: '01JCOMMAND00000000000000003',
      acknowledgement: {
        version: 1,
        command_id: '01JCOMMAND00000000000000003',
        status: 'failed',
        error: 'owner refused input',
      },
    })
    const appliedID = '01JCOMMAND00000000000000004'
    const applied = commandRow({
      commandID: appliedID,
      acknowledgement: {
        version: 1,
        command_id: appliedID,
        status: 'applied',
        result: encryptCloudCommandResult({
          networkID: 'network-1',
          epoch: 4,
          contentKey,
          commandID: appliedID,
          machineID: 'mc-peer',
          recipientDeviceID: 'mc-self',
          payload: { session_id: 'new-session' },
          randomBytes: (length) => new Uint8Array(length).fill(8),
        }),
      },
    })
    let next = failed
    const instance = await startCommandInterface(
      commandTransport({
        async waitForCommand() {
          return next
        },
      }),
    )
    const failure = await postCommand(instance, '/v1/command.wait', {
      version: 1,
      deadline_ms: now + 10_000,
      command_id: failed.command_id,
    })
    expect(await failure.json()).toMatchObject({
      state: 'failed',
      error: 'owner refused input',
    })
    next = applied
    const success = await postCommand(instance, '/v1/command.wait', {
      version: 1,
      deadline_ms: now + 10_000,
      command_id: applied.command_id,
    })
    expect(await success.json()).toMatchObject({
      state: 'acked-applied',
      result: { session_id: 'new-session' },
    })
  })

  test('expired delivery distinguishes an absent acknowledgement from owner rejection', async () => {
    const commandID = '01JCOMMAND00000000000000005'
    let next = commandRow({ commandID, expiresAtMs: now - 1 })
    const instance = await startCommandInterface(commandTransport({
      async waitForCommand() { return next },
    }))
    const wait = async () => {
      const response = await postCommand(instance, '/v1/command.wait', {
        version: 1,
        deadline_ms: now + 10_000,
        command_id: commandID,
      })
      expect(response.status).toBe(200)
      return response.json()
    }
    expect(await wait()).toEqual({
      version: 1,
      instance_id: 'instance-0123456789abcdef',
      command_id: commandID,
      state: 'expired',
    })
    next = commandRow({
      commandID,
      expiresAtMs: now - 1,
      acknowledgement: { version: 1, command_id: commandID, status: 'expired' },
    })
    expect(await wait()).toMatchObject({ state: 'expired', acknowledged_at_ms: now - 10 })
    // an applied acknowledgement remains authoritative after the envelope expires.
    next = commandRow({
      commandID,
      expiresAtMs: now - 1,
      acknowledgement: { version: 1, command_id: commandID, status: 'applied' },
    })
    expect(await wait()).toMatchObject({ state: 'acked-applied', acknowledged_at_ms: now - 10 })
  })
})

describe('fleet interface capabilities', () => {
  test.each(['terminal', 'conversation'] as const)('opens one verified %s bridge and closes it with the sidecar', async (kind) => {
    const upstream = terminalSocket()
    const capabilities = capabilityRuntime({
      socket: upstream.socket,
      onConnect: (target, intent) => {
        expect(target).toEqual({ machineID: 'mc-peer', sessionID: 'session-1' })
        expect(intent).toEqual({ purpose: kind })
      },
    })
    const instance = startCapabilityInterface(capabilities)
    const response = await post(instance, 'capability.open', {
      version: 1,
      deadline_ms: now + 1_000,
      target: { machine_id: 'mc-peer', session_id: 'session-1' },
      kind,
    })
    expect(response.status).toBe(200)
    const opened = await response.json() as {
      target: { machine_id: string; session_id?: string }
      bridge: { url: string; stream_expires_at_ms: number }
      remote: { machine_id: string; key_verified: boolean; carrier: string }
    }
    expect(opened.target).toEqual({
      machine_id: 'mc-peer',
      session_id: 'session-1',
    })
    expect(opened.bridge.stream_expires_at_ms).toBe(now + 60_000)
    expect(opened.remote).toEqual({
      machine_id: 'mc-peer',
      key_verified: true,
      carrier: 'tailscale',
    })

    const local = new WebSocket(opened.bridge.url)
    await new Promise<void>((resolve, reject) => {
      local.onopen = () => resolve()
      local.onerror = reject
    })
    local.send(JSON.stringify({ op: 'ping' }))
    await Bun.sleep(5)
    expect(upstream.sent).toEqual([JSON.stringify({ op: 'ping' })])

    const closed = new Promise<void>((resolve) => {
      local.onclose = () => resolve()
    })
    instance.stop()
    await closed
    expect(upstream.closed).toBe(true)
    expect(capabilities.stopped).toBe(true)
  })

  test('keeps a quiet attached bridge alive while its client answers heartbeats', async () => {
    const idleTimeoutMs = 300
    const upstream = terminalSocket()
    const instance = startCapabilityInterface(
      capabilityRuntime({ socket: upstream.socket }),
      idleTimeoutMs,
    )
    const response = await post(instance, 'capability.open', {
      version: 1,
      deadline_ms: now + 1_000,
      target: { machine_id: 'mc-peer', session_id: 'session-1' },
      kind: 'terminal',
    })
    const opened = await response.json() as { bridge: { url: string } }
    const local = new WebSocket(opened.bridge.url)
    await new Promise<void>((resolve, reject) => {
      local.onopen = () => resolve()
      local.onerror = reject
    })

    const closed = await new Promise<{ code: number; reason: string } | null>((resolve) => {
      const settle = setTimeout(() => resolve(null), idleTimeoutMs * 4)
      local.onclose = (event) => {
        clearTimeout(settle)
        resolve({ code: event.code, reason: event.reason })
      }
    })
    expect(closed).toBeNull()
    expect(local.readyState).toBe(WebSocket.OPEN)
    local.close()
  })

  test('fetches one verified body with explicit truncation and bounds failure', async () => {
    const instance = startCapabilityInterface(
      capabilityRuntime({ body: new TextEncoder().encode('abcdef') }),
    )
    const request = {
      version: 1,
      deadline_ms: now + 1_000,
      target: { machine_id: 'mc-peer', session_id: 'session-1' },
      kind: 'session_transcript',
      args: { since: 0 },
      max_bytes: 4,
    }
    const bounded = await post(instance, 'capability.fetch', {
      ...request,
      allow_truncated: true,
    })
    expect(bounded.status).toBe(200)
    expect(bounded.headers.get('x-team-machine-key-verified')).toBe('true')
    expect(bounded.headers.get('x-team-machine-truncated')).toBe('true')
    expect(bounded.headers.get('x-team-machine-dropped-bytes')).toBe('2')
    expect(await bounded.text()).toBe('abcd')

    const refused = await post(instance, 'capability.fetch', request)
    expect(refused.status).toBe(413)
    expect(await refused.json()).toMatchObject({
      error: { code: 'bounds_exceeded' },
    })
  })

  test.each([
    ['drift', { path_limit: 75, refresh: true }, '/api/fleet/drift', '?path_limit=75&refresh=true'],
    ['machine_usage', { cutoff_ms: now }, '/api/fleet/usage', `?cutoff_ms=${now}`],
    ['machine_usage', { cutoff_ms: now, before_ms: now + 1 }, '/api/fleet/usage', `?cutoff_ms=${now}&before_ms=${now + 1}`],
  ] as const)('maps %s to the bounded owner fleet-read endpoint', async (kind, args, path, query) => {
    const connects: unknown[] = []
    const streams: Array<[string, string]> = []
    const instance = startCapabilityInterface(
      capabilityRuntime({
        body: new TextEncoder().encode('{}'),
        onConnect: (target, intent) => connects.push({ target, intent }),
        onStream: (path, query) => streams.push([path, query]),
      }),
    )
    const response = await post(instance, 'capability.fetch', {
      version: 1,
      deadline_ms: now + 1_000,
      target: { machine_id: 'mc-peer' },
      kind,
      args,
      max_bytes: 1_024,
    })
    expect(response.status).toBe(200)
    expect(connects).toEqual([
      {
        target: { machineID: 'mc-peer', sessionID: null },
        intent: { purpose: 'fleet-read' },
      },
    ])
    expect(streams).toEqual([[path, query]])
  })

  test('resolves a launch through the owner fleet-read capability', async () => {
    const authorities: Array<string | undefined> = []
    const connects: unknown[] = []
    const streams: Array<[string, string]> = []
    const ownerBody = new TextEncoder().encode(JSON.stringify({ session_id: 's38682', record: { id: 's38682' } }))
    const instance = startCapabilityInterface(capabilityRuntime({
      body: ownerBody,
      onAuthority: (authority) => authorities.push(authority),
      onConnect: (target, intent) => connects.push({ target, intent }),
      onStream: (path, query) => streams.push([path, query]),
    }))
    const request = {
      version: 1, deadline_ms: now + 1_000, target: { machine_id: 'mc-peer' },
      kind: 'launch_lookup', args: { launch_token: 'lt-preparing' }, max_bytes: 1_024,
      caller_authority: 'opaque_launch_authority',
    }
    const response = await post(instance, 'capability.fetch', request)
    expect(response.status).toBe(200)
    expect(new Uint8Array(await response.arrayBuffer())).toEqual(ownerBody)
    expect(connects).toEqual([{ target: { machineID: 'mc-peer', sessionID: null }, intent: { purpose: 'fleet-read' } }])
    expect(streams).toEqual([['/api/fleet/launch-lookup', '?launch_token=lt-preparing']])
    expect(authorities).toEqual([request.caller_authority])
    expect((await post(instance, 'capability.fetch', { ...request, caller_authority: undefined })).status).toBe(400)
    const invalid = await post(instance, 'capability.fetch', { ...request, args: { launch_token: '../bad' } })
    expect(invalid.status).toBe(400)
    expect(connects).toHaveLength(1)
  })

  test('settles a launch through the owner launch-settle capability', async () => {
    const connects: unknown[] = []
    const streams: Array<[string, string]> = []
    const requests: Array<{ method: string; body: Uint8Array; contentType: string }> = []
    const ownerBody = new TextEncoder().encode(JSON.stringify({ found: false, settled_absent: true }))
    const instance = startCapabilityInterface(
      capabilityRuntime({
        body: ownerBody,
        onConnect: (target, intent) => connects.push({ target, intent }),
        onStream: (path, query) => streams.push([path, query]),
        onRequest: (method, body, contentType) => requests.push({ method, body, contentType }),
      }),
    )
    const request = {
      version: 1, deadline_ms: now + 1_000, target: { machine_id: 'mc-peer' },
      kind: 'launch_settle', args: { launch_token: 'lt-never-arrived' }, max_bytes: 1_024,
      caller_authority: 'opaque_launch_authority',
    }
    const response = await post(instance, 'capability.fetch', request)
    expect(response.status).toBe(200)
    expect(new Uint8Array(await response.arrayBuffer())).toEqual(ownerBody)
    expect(connects).toEqual([{ target: { machineID: 'mc-peer', sessionID: null }, intent: { purpose: 'launch-settle' } }])
    expect(streams).toEqual([['/api/fleet/launch-settle', '']])
    expect((await post(instance, 'capability.fetch', { ...request, caller_authority: undefined })).status).toBe(400)
    expect(requests).toHaveLength(1)
    expect(requests[0]!.method).toBe('POST')
    expect(requests[0]!.contentType).toBe('application/json')
    expect(JSON.parse(new TextDecoder().decode(requests[0]!.body))).toEqual({ launch_token: 'lt-never-arrived' })
    const invalid = await post(instance, 'capability.fetch', { ...request, args: { launch_token: '../bad' } })
    expect(invalid.status).toBe(400)
    expect(connects).toHaveLength(1)
  })

  test.each([
    ['machine_search', 'fleet-search', '/api/fleet/search'],
    ['spawn_preview', 'spawn-preview', '/api/fleet/spawn-preview'],
  ] as const)('posts %s beyond query bounds as owner-scoped JSON', async (kind, purpose, path) => {
    const connects: unknown[] = []
    const streams: Array<[string, string]> = []
    const requests: Array<{ method: string; body: Uint8Array; contentType: string }> = []
    const ownerBody = new TextEncoder().encode(JSON.stringify({ owner: 'mc-peer', refusal: null }))
    const instance = startCapabilityInterface(
      capabilityRuntime({
        body: ownerBody,
        onConnect: (target, intent) => connects.push({ target, intent }),
        onStream: (path, query) => streams.push([path, query]),
        onRequest: (method, body, contentType) => requests.push({ method, body, contentType }),
      }),
    )
    const plan = {
      cwd: '/tmp/tm-peer-cwd',
      source_home: '/Users/developer',
      group: 'sm',
      actor: { claim_version: 1, kind: 'agent_session', id: 'p-fixture', issued_at_ms: now, expires_at_ms: now + 60_000, grants: Array.from({ length: 24 }, (_, i) => ({ action: `fixture.action${i}`, scope: 'network' })) },
    }
    const search = { query: 'é'.repeat(512), all_machines: false }
    const args = kind === 'spawn_preview'
      ? { plan: JSON.stringify(plan), automated: true }
      : { request: JSON.stringify(search) }
    expect(new URLSearchParams(args as Record<string, string>).toString().length).toBeGreaterThan(2048)
    const response = await post(instance, 'capability.fetch', {
      version: 1,
      deadline_ms: now + 1_000,
      target: { machine_id: 'mc-peer' },
      kind,
      args,
      max_bytes: 1_024,
    })
    expect(response.status).toBe(200)
    expect(new Uint8Array(await response.arrayBuffer())).toEqual(ownerBody)
    expect(connects).toEqual([{ target: { machineID: 'mc-peer', sessionID: null }, intent: { purpose } }])
    expect(streams).toEqual([[path, '']])
    expect(requests).toHaveLength(1)
    expect(requests[0]!.method).toBe('POST')
    expect(requests[0]!.contentType).toBe('application/json')
    expect(JSON.parse(new TextDecoder().decode(requests[0]!.body))).toEqual(
      kind === 'spawn_preview' ? { plan, automated: true } : search,
    )
  })

  test('structured fetches reject invalid JSON, unknown args and nonboolean launch intent before connecting', async () => {
    const connects: unknown[] = []
    const instance = startCapabilityInterface(capabilityRuntime({ onConnect: (...args) => connects.push(args) }))
    for (const [kind, args] of [
      ['spawn_preview', { plan: '{' }],
      ['spawn_preview', { plan: '[]' }],
      ['spawn_preview', { plan: '{}', automated: 'true' }],
      ['spawn_preview', { plan: '{}', extra: true }],
      ['machine_search', { request: 'null' }],
      ['machine_search', { request: '{' }],
      ['machine_search', { request: '{}', extra: true }],
      ['machine_usage', { cutoff_ms: -1 }],
      ['machine_usage', { cutoff_ms: now, before_ms: now }],
      ['machine_usage', { cutoff_ms: now, extra: true }],
    ]) {
      const response = await post(instance, 'capability.fetch', {
        version: 1, deadline_ms: now + 1_000, target: { machine_id: 'mc-peer' }, kind, args, max_bytes: 1_024,
      })
      expect(response.status).toBe(400)
    }
    expect(connects).toEqual([])
  })

  test('workspace file fetch preserves explicit source intent and defaults to mixed text', async () => {
    const streams: Array<[string, string]> = []
    const connects: unknown[] = []
    const body = new TextEncoder().encode('afterFrameToken: frameToken + 1\npassword=[REDACTED:generic-secret-assignment]')
    const instance = startCapabilityInterface(capabilityRuntime({
      body,
      onStream: (path, query) => streams.push([path, query]),
      onConnect: (target, intent) => connects.push({ target, intent }),
    }))
    for (const [content, worktree_id, preview] of [
      [undefined, undefined, undefined],
      ['unknown', undefined, undefined],
      ['source', undefined, undefined],
      ['source', 'worktree-2', true],
    ] as const) {
      const response = await post(instance, 'capability.fetch', {
        version: 1, deadline_ms: now + 1_000, target: { machine_id: 'mc-peer' },
        kind: 'workspace_file', args: { project_id: 'project-1', path: 'src/example.ts', content, worktree_id, preview }, max_bytes: 1_024,
      })
      expect(response.status).toBe(200)
      expect(new Uint8Array(await response.arrayBuffer())).toEqual(body)
      expect(streams.at(-1)).toEqual([
        '/api/share/view/src/example.ts',
        `?project_id=project-1${content === undefined ? '' : `&content=${content}`}${worktree_id ? `&worktree_id=${worktree_id}&preview=true` : ''}`,
      ])
    }
    expect(connects).toEqual(Array.from({ length: 4 }, () => ({
      target: { machineID: 'mc-peer', sessionID: null },
      intent: { purpose: 'workspace-file', project_id: 'project-1', path: 'src/example.ts' },
    })))
  })

  test('posts an attachment upload to the owner as the multipart route expects', async () => {
    const connects: unknown[] = []
    const requests: Array<{ method: string; body: Uint8Array; contentType: string }> = []
    const targets: string[] = []
    const instance = startCapabilityInterface(
      capabilityRuntime({
        body: new TextEncoder().encode('{}'),
        onConnect: (target, intent) => connects.push({ target, intent }),
        onStream: (path, query) => targets.push(`${path}${query}`),
        onRequest: (method, body, contentType) => requests.push({ method, body, contentType }),
      }),
    )
    const bytes = new TextEncoder().encode('probe bytes')
    const response = await post(instance, 'capability.fetch', {
      version: 1,
      deadline_ms: now + 1_000,
      target: { machine_id: 'mc-peer' },
      kind: 'attachment_upload',
      args: {
        session_id: 'm18248',
        name: 'probe.txt',
        mime_type: 'text/plain',
        bytes_b64: Buffer.from(bytes).toString('base64'),
      },
      max_bytes: 1_024,
    })
    expect(response.status).toBe(200)
    expect(connects).toEqual([
      {
        target: { machineID: 'mc-peer', sessionID: null },
        intent: { purpose: 'attachment-upload' },
      },
    ])
    expect(requests).toHaveLength(1)
    expect(requests[0]!.method).toBe('POST')
    const form = await new Response(requests[0]!.body, {
      headers: { 'content-type': requests[0]!.contentType },
    }).formData()
    expect(form.get('session_id')).toBe('m18248')
    const file = form.get('file') as File
    expect(file.name).toBe('probe.txt')
    // the raw part keeps the exact type the owner checks; bun's parser re-adds a charset
    expect(new TextDecoder().decode(requests[0]!.body)).toContain('Content-Type: text/plain\r\n\r\n')
    expect(new Uint8Array(await file.arrayBuffer())).toEqual(bytes)

    for (const name of ['', null]) {
      const unnamed = await post(instance, 'capability.fetch', {
        version: 1,
        deadline_ms: now + 1_000,
        target: { machine_id: 'mc-peer' },
        kind: 'attachment_upload',
        args: { session_id: 'm18248', name, mime_type: 'text/plain', bytes_b64: 'cA==' },
        max_bytes: 1_024,
      })
      expect(unnamed.status).toBe(200)
      expect(new TextDecoder().decode(requests.at(-1)!.body)).toContain('name="file"; filename=""\r\n')
    }
    requests.length = 1

    const sessionScoped = await post(instance, 'capability.fetch', {
      version: 1,
      deadline_ms: now + 1_000,
      target: { machine_id: 'mc-peer', session_id: 'm18248' },
      kind: 'attachment_upload',
      args: { session_id: 'm18248', name: 'probe.txt', mime_type: 'text/plain', bytes_b64: 'cA==' },
      max_bytes: 1_024,
    })
    expect(sessionScoped.status).toBe(400)
    expect(requests).toHaveLength(1)

    const chunk = `${'a'.repeat(32)}:2097152:11000000`
    const partial = await post(instance, 'capability.fetch', {
      version: 1,
      deadline_ms: now + 1_000,
      target: { machine_id: 'mc-peer' },
      kind: 'attachment_upload',
      args: { session_id: 'm18248', name: 'recording.mov', mime_type: 'video/quicktime', bytes_b64: 'cA==', chunk },
      max_bytes: 1_024,
    })
    expect(partial.status).toBe(200)
    expect(targets.at(-1)).toBe(`/api/attachments?${new URLSearchParams({ chunk })}`)
    const part = requests.at(-1)!
    const partialForm = await new Response(part.body, { headers: { 'content-type': part.contentType } }).formData()
    expect(partialForm.get('file')).toBeNull()
    expect(await (partialForm.get('chunk') as File).text()).toBe('p')
  })

  test('maps a timeline window to its owning session', async () => {
    const streams: Array<[string, string]> = []
    const instance = startCapabilityInterface(
      capabilityRuntime({
        body: new TextEncoder().encode('{}'),
        onStream: (path, query) => streams.push([path, query]),
      }),
    )
    const response = await post(instance, 'capability.fetch', {
      version: 1,
      deadline_ms: now + 1_000,
      target: { machine_id: 'mc-peer', session_id: 'session-1' },
      kind: 'session_timeline',
      args: { since_seq: 40, limit: 200 },
      max_bytes: 1_024,
    })
    expect(response.status).toBe(200)
    expect(streams).toEqual([
      ['/api/sessions/session-1/timeline', '?since_seq=40&limit=200'],
    ])
  })

  test.each([
    {
      kind: 'session_turns',
      args: { last: 1, since_ms: 1234 },
      expected: ['/api/sessions/session-1/turns', '?last=1&since_ms=1234'],
    },
    {
      kind: 'session_output',
      args: {},
      expected: ['/api/sessions/session-1/output', ''],
    },
    {
      kind: 'session_changes',
      args: {},
      expected: ['/api/sessions/session-1/changes', ''],
    },
    {
      kind: 'session_transcript_detail',
      args: { source_first_seq: 40, source_last_seq: 44, max_bytes: 2048 },
      expected: [
        '/api/sessions/session-1/transcript-detail',
        '?source_first_seq=40&source_last_seq=44&max_bytes=2048',
      ],
    },
    {
      kind: 'session_conversation_export',
      args: { format: 'json' },
      expected: ['/api/sessions/session-1/export', '?format=json'],
    },
  ] as const)('maps $kind to the owning session', async ({ kind, args, expected }) => {
    const streams: Array<[string, string]> = []
    const instance = startCapabilityInterface(
      capabilityRuntime({
        body: new TextEncoder().encode('{}'),
        onStream: (path, query) => streams.push([path, query]),
      }),
    )
    const response = await post(instance, 'capability.fetch', {
      version: 1,
      deadline_ms: now + 1_000,
      target: { machine_id: 'mc-peer', session_id: 'session-1' },
      kind,
      args,
      max_bytes: 4_096,
    })
    expect(response.status).toBe(200)
    expect(streams).toEqual([expected])
  })

  test.each([
    {
      kind: 'session_git',
      target: { machine_id: 'mc-peer', session_id: 'session-1' },
      args: { limit: 50 },
      expected: ['/api/sessions/session-1/git', '?limit=50'],
    },
    {
      kind: 'worktree_diff',
      target: { machine_id: 'mc-peer' },
      args: { resource_id: 'tree-1', scope: 'target', patches: false, path: 'src/a file.ts' },
      expected: ['/api/worktrees/tree-1/diff', '?scope=target&patches=false&path=src%2Fa+file.ts'],
    },
    {
      kind: 'worktree_git',
      target: { machine_id: 'mc-peer' },
      args: { resource_id: 'tree-1', limit: 30, remote: true },
      expected: ['/api/worktrees/tree-1/git', '?limit=30&remote=true'],
    },
  ])('maps $kind to one owner-side Git read', async ({ kind, target, args, expected }) => {
    const streams: Array<[string, string]> = []
    const instance = startCapabilityInterface(
      capabilityRuntime({
        body: new TextEncoder().encode('{}'),
        onStream: (path, query) => streams.push([path, query]),
      }),
    )
    const response = await post(instance, 'capability.fetch', {
      version: 1,
      deadline_ms: now + 1_000,
      target,
      kind,
      args,
      max_bytes: 1_024,
    })
    expect(response.status).toBe(200)
    expect(streams).toEqual([expected])
  })

  test('session fetch carries opaque caller authority and rejects it on machine reads', async () => {
    const readers: Array<string | undefined> = []
    const instance = startCapabilityInterface(capabilityRuntime({
      onAuthority: (authority) => readers.push(authority),
    }))
    const input = {
      version: 1, deadline_ms: now + 1_000,
      target: { machine_id: 'mc-peer', session_id: 'session-1' },
      kind: 'session_transcript', args: { since: 0, raw: true }, max_bytes: 4_096,
      caller_authority: 'opaque_machine_proof',
    }
    const response = await post(instance, 'capability.fetch', input)
    expect(response.status).toBe(200)
    expect(readers).toEqual([input.caller_authority])
    for (const change of [
      { kind: 'drift', target: { machine_id: 'mc-peer' }, args: {} },
      { caller_authority: 'invalid proof' },
      { caller_authority: 'x'.repeat(16_385) },
    ]) {
      expect((await post(instance, 'capability.fetch', { ...input, ...change })).status).toBe(400)
    }
    expect(readers).toHaveLength(1)
  })

  test.each([
    { tail: 50 },
    { since: 128, raw: true, stderr_since: 64 },
  ])('preserves transcript owner read mode %j', async (args) => {
    const streams: Array<[string, string]> = []
    const instance = startCapabilityInterface(capabilityRuntime({
      body: new TextEncoder().encode('{}'),
      onStream: (path, query) => streams.push([path, query]),
    }))
    const response = await post(instance, 'capability.fetch', {
      version: 1,
      deadline_ms: now + 1_000,
      target: { machine_id: 'mc-peer', session_id: 'session-1' },
      kind: 'session_transcript',
      args,
      max_bytes: 4_096,
    })
    expect(response.status).toBe(200)
    expect(streams).toHaveLength(1)
    expect(streams[0][0]).toBe('/api/sessions/session-1/transcript')
    const query = new URLSearchParams(streams[0][1])
    for (const [key, value] of Object.entries(args)) {
      expect(query.get(key)).toBe(String(value))
    }
  })

  test.each([
    'cloud route machine encryption key does not match trusted pairing',
    'cloud machine route is unavailable from the synchronized fleet',
  ])('maps pin mismatch and missing route to route_unavailable: %s', async (failure) => {
    const instance = startCapabilityInterface(capabilityRuntime({ failure }))
    const response = await post(instance, 'capability.fetch', {
      version: 1,
      deadline_ms: now + 1_000,
      target: { machine_id: 'mc-peer', session_id: 'session-1' },
      kind: 'session_transcript',
      args: { since: 0 },
      max_bytes: 1_024,
    })
    expect(response.status).toBe(502)
    expect(await response.json()).toMatchObject({
      error: { code: 'route_unavailable', message: failure },
    })
  })
})
