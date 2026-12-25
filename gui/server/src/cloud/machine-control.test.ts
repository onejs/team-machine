import { expect, test } from 'bun:test'
import { readFileSync } from 'node:fs'
import { appendFile, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

import type { CloudCommandAcknowledgementV1 } from '../../../features/tm/cloud/controlProtocol'
import {
  decryptCloudCommandResult,
  encryptCloudCommandResult,
  encryptCloudCommand,
  type CloudCommandJSON,
} from '../../../features/tm/encryption/commandEnvelope'
import {
  createCloudCommandProcessor,
  createDaemonMachineClient,
  daemonRefusal,
  createFileAppliedCommandStore,
  type AppliedCommandStore,
} from './machine-control'

const contentKey = new Uint8Array(32).fill(9)
const envelope = encryptCloudCommand({
  networkID: 'network-1',
  epoch: 1,
  contentKey,
  issuedAtMs: Date.now(),
  lifetimeMs: 15 * 60 * 1000,
  commandID: 'command-1',
  requestingDeviceID: 'device-1',
  machineID: 'machine-1',
  sessionID: 'session-live',
  kind: 'send',
  payload: { text: 'private command' },
  randomBytes: (length) => new Uint8Array(length).fill(5),
})
const processorEnvelope = encryptCloudCommand({
  networkID: 'network-1',
  epoch: 1,
  contentKey,
  issuedAtMs: Date.now(),
  lifetimeMs: 15 * 60 * 1000,
  commandID: 'command-1',
  requestingDeviceID: 'device-1',
  machineID: 'machine-1',
  sessionID: 'session-live',
  kind: 'command',
  payload: { text: 'private command' },
  randomBytes: (length) => new Uint8Array(length).fill(5),
})
const capabilityEnvelope = encryptCloudCommand({
  networkID: 'network-1',
  epoch: 1,
  contentKey,
  issuedAtMs: Date.now(),
  lifetimeMs: 15 * 60 * 1000,
  commandID: 'capability-1',
  requestingDeviceID: 'device-1',
  machineID: 'machine-1',
  sessionID: 'session-live',
  kind: 'capability-request',
  payload: { device_key_fingerprint: 'device-key-1' },
  randomBytes: (length) => new Uint8Array(length).fill(6),
})

function commandEnvelope(
  kind: Parameters<typeof encryptCloudCommand>[0]['kind'],
  sessionID: string | null,
  payload: CloudCommandJSON = {},
) {
  return encryptCloudCommand({
    networkID: 'network-1',
    epoch: 1,
    contentKey,
    issuedAtMs: Date.now(),
    lifetimeMs: 15 * 60 * 1000,
    commandID: `command-${kind}`,
    requestingDeviceID: 'device-1',
    machineID: 'machine-1',
    sessionID,
    kind,
    payload,
    randomBytes: (length) => new Uint8Array(length).fill(7),
  })
}

test('daemon client maps decrypted sends to loopback REST', async () => {
  const requests: { url: string; init?: RequestInit }[] = []
  const fakeFetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input)
    requests.push({ url, init })
    return Response.json({ ok: true })
  }) as typeof fetch
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777',
    headers: { authorization: 'Bearer local' },
    capabilityAuthority: {
      async mint() {
        throw new Error('unexpected capability request')
      },
    },
    fetch: fakeFetch,
  })

  const hold = { until: 'next_wake' }
  await daemon.applyCommand(envelope, { text: 'private command', hold }, 'device-1')
  expect(requests[0]?.url).toBe('http://127.0.0.1:7777/api/sessions/session-live/send')
  expect(JSON.parse(String(requests[0]?.init?.body))).toEqual({
    text: 'private command',
    hold,
    client_message_id: 'command-1',
  })
  expect(new Headers(requests[0]?.init?.headers).get('x-team-machine-cloud-device')).toBe('device-1')
})

test('daemon client forwards urgent sends and their cold-wake override', async () => {
  const bodies: unknown[] = []
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777',
    headers: {},
    capabilityAuthority: { async mint() { throw new Error('unexpected mint') } },
    fetch: (async (_input: RequestInfo | URL, init?: RequestInit) => {
      bodies.push(JSON.parse(String(init?.body)))
      return Response.json({ status: 'delivered' })
    }) as unknown as typeof fetch,
  })
  const payload = { text: 'prod down', priority: 'urgent' }
  await daemon.applyCommand(envelope, payload, 'device-1')
  expect(bodies).toEqual([{ ...payload, client_message_id: 'command-1' }])
})

test('cloud sends preserve the registered service proof for daemon verification', async () => {
  const requests: { body: unknown; principal: string | null }[] = []
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777',
    headers: { 'x-team-machine-cloud-writer': 'local-writer' },
    capabilityAuthority: { async mint() { throw new Error('unexpected mint') } },
    fetch: (async (_input: unknown, init?: RequestInit) => {
      requests.push({ body: JSON.parse(String(init?.body)),
        principal: new Headers(init?.headers).get('x-team-machine-cloud-device') })
      return Response.json({ status: 'pending_busy', reason: 'durable fixture mail' })
    }) as typeof fetch,
  })
  const proof = {
    actor: { claim_version: 1, kind: 'service', id: 'service:ops@machine-source',
      machine_id: 'machine-source', grants: [{ action: 'session.send', scope: 'network' }],
      issued_at_ms: 1000, expires_at_ms: 2000 },
    target_machine: 'machine-1', target_session: 'session-live',
    body_digest: 'bound-message-digest', proof: 'opaque-machine-proof',
  }
  const payload = { text: 'actual monitor notice', source_session: proof.actor.id,
    cloud_service_sender: proof }
  await expect(daemon.applyCommand(envelope, payload, 'machine-source')).resolves.toMatchObject({
    status: 'pending_busy',
  })
  expect(requests).toEqual([{ body: { ...payload, client_message_id: 'command-1' },
    principal: 'machine-source' }])
  requests.length = 0
  for (const invalid of [null, {}, { ...proof, actor: { ...proof.actor, kind: 'human_device' } },
    { ...proof, extra_authority: true }]) {
    await expect(daemon.applyCommand(envelope,
      { ...payload, cloud_service_sender: invalid }, 'machine-source')).rejects.toThrow()
  }
  expect(requests).toEqual([])
})

test('daemon client preserves structured owner refusals with bounded error reads', async () => {
  const guidance = 'cannot continue session `p99998`; if it has exited, use `tm session resume p99998`'
  const replies = [
    Response.json({ error: guidance }, { status: 404 }),
    new Response('private invalid error body', { status: 400 }),
    Response.json({ error: { secret: 'unstructured error' } }, { status: 400 }),
    new Response('private oversized error', { status: 400, headers: { 'content-length': '262145' } }),
    new Response('x'.repeat(262145), { status: 400 }),
  ]
  let requests = 0
  const daemon = createDaemonMachineClient({
    origin: 'http://fixture.invalid', headers: {},
    capabilityAuthority: { async mint() { throw new Error('unexpected mint') } },
    fetch: (async () => replies[requests++]) as unknown as typeof fetch,
  })
  await expect(daemon.applyCommand(commandEnvelope('continue', 'p99998'), {}, 'device-1'))
    .rejects.toThrow(`local daemon rejected cloud command: 404: ${guidance}`)
  for (let index = 1; index < replies.length; index++) {
    await expect(daemon.applyCommand(commandEnvelope('continue', 'p99998'), {}, 'device-1'))
      .rejects.toThrow(/^local daemon rejected cloud command: 400$/)
  }
  expect(requests).toBe(5)
  const nativeRefusal = await daemonRefusal(Response.json({
    error: 'invalid fleet membership: fleet key replacement is not authorized',
    authorization: 'private-canary',
  }, { status: 400 }), 'daemon fleet membership install failed')
  expect(nativeRefusal.message).toBe('daemon fleet membership install failed: 400: invalid fleet membership: fleet key replacement is not authorized')
  expect(nativeRefusal.message).not.toContain('private-canary')
  const malformed = await daemonRefusal(new Response('private-canary', { status: 400 }), 'daemon fleet membership install failed')
  expect(malformed.message).toBe('daemon fleet membership install failed: 400')
})

test('failed command acknowledgements retain the refusal and final startup diagnostic', async () => {
  const start =
    'local daemon rejected cloud command: 400: spawned agent exited before announcing its session id'
  const tail =
    'Team Machine: configuration could not be loaded: external directory read made no progress'
  for (const message of [
    'short refusal',
    'x'.repeat(512),
    '😀\u0000'.repeat(1000),
    `${start}\n${'phase config_directory\n'.repeat(500)}${tail}`,
  ]) {
    const acknowledgements: CloudCommandAcknowledgementV1[] = []
    const processor = createCloudCommandProcessor({
      networkID: 'network-1',
      machineID: 'machine-1',
      epoch: 1,
      contentKey,
      daemon: {
        async applyCommand() {
          throw new Error(message)
        },
      },
      applied: {
        get() {
          return undefined
        },
        async ensureCapacity() {},
        async mark() {
          throw new Error('failure must not be marked applied')
        },
      },
      randomBytes: (length) => new Uint8Array(length).fill(7),
      async acknowledge(ack) {
        acknowledgements.push(ack)
      },
    })
    await processor.apply({
      requesting_device_id: 'device-1',
      envelope: commandEnvelope('continue', 'session-live'),
    })
    expect(acknowledgements).toHaveLength(1)
    const ack = acknowledgements[0]
    expect(ack.status).toBe('failed')
    expect(ack.error!.length).toBeLessThanOrEqual(512)
    if (message.length <= 512) {
      expect(ack.error).toBe(message)
    } else {
      expect(new TextEncoder().encode(JSON.stringify(ack)).byteLength).toBeLessThan(4096)
      if (message.startsWith(start)) {
        expect(ack.error!.startsWith(start)).toBe(true)
        expect(ack.error!.endsWith(tail)).toBe(true)
      }
      expect(ack.error).toContain('[truncated]')
    }
  }
})

test('encrypted continue refusal retains owner guidance and transient errors remain retryable', async () => {
  const guidance = 'cannot continue session `p99998`; if it has exited, use `tm session resume p99998`'
  const replies = [Response.json({ error: guidance }, { status: 404 }), new Response('', { status: 503 })]
  const acknowledgements: CloudCommandAcknowledgementV1[] = []
  let requests = 0
  let persisted = 0
  const processor = createCloudCommandProcessor({
    networkID: 'network-1', machineID: 'machine-1', epoch: 1, contentKey,
    daemon: createDaemonMachineClient({
      origin: 'http://fixture.invalid', headers: {},
      capabilityAuthority: { async mint() { throw new Error('unexpected mint') } },
      fetch: (async () => replies[requests++]) as unknown as typeof fetch,
    }),
    applied: { get() { return undefined }, async ensureCapacity() {}, async mark() { persisted++ } },
    randomBytes: (length) => new Uint8Array(length).fill(7),
    async acknowledge(ack) { acknowledgements.push(ack) },
  })
  const item = { requesting_device_id: 'device-1', envelope: commandEnvelope('continue', 'p99998') }
  await processor.apply(item)
  expect(acknowledgements).toEqual([{
    version: 1, command_id: 'command-continue', status: 'failed',
    error: `local daemon rejected cloud command: 404: ${guidance}`,
  }])
  await expect(processor.apply(item)).rejects.toThrow('local daemon command failed: 503')
  expect(acknowledgements).toHaveLength(1)
  expect(persisted).toBe(0)
  expect(requests).toBe(2)
})

test('successful encrypted continue applies with an encrypted owner receipt and one ledger write', async () => {
  const receipt = { status: 'continued', session_id: 'session-live' }
  const acknowledgements: CloudCommandAcknowledgementV1[] = []
  let persisted = 0
  let requests = 0
  const processor = createCloudCommandProcessor({
    networkID: 'network-1', machineID: 'machine-1', epoch: 1, contentKey,
    daemon: createDaemonMachineClient({
      origin: 'http://fixture.invalid', headers: {},
      capabilityAuthority: { async mint() { throw new Error('unexpected mint') } },
      fetch: (async (url: string) => {
        requests++
        expect(new URL(String(url)).pathname).toBe('/api/sessions/session-live/continue')
        return Response.json(receipt)
      }) as unknown as typeof fetch,
    }),
    applied: { get() { return undefined }, async ensureCapacity() {}, async mark() { persisted++ } },
    randomBytes: (length) => new Uint8Array(length).fill(7),
    async acknowledge(ack) { acknowledgements.push(ack) },
  })
  const envelope = encryptCloudCommand({
    networkID: 'network-1', machineID: 'machine-1', epoch: 1, contentKey,
    requestingDeviceID: 'device-1', sessionID: 'session-live', commandID: 'command-continue-applied',
    kind: 'continue', issuedAtMs: Date.now(), lifetimeMs: 60_000,
    payload: { text: 'continue from the latest prompt' },
    randomBytes: (length) => new Uint8Array(length).fill(5),
  })
  await processor.apply({ requesting_device_id: 'device-1', envelope })
  expect(requests).toBe(1)
  expect(persisted).toBe(1)
  expect(acknowledgements).toHaveLength(1)
  expect(acknowledgements[0]?.status).toBe('applied')
  expect(decryptCloudCommandResult({ envelope: acknowledgements[0]?.result!, contentKey })).toEqual(receipt)
})

test('daemon client maps every semantic result command to one fixed loopback route', async () => {
  const requests: { url: string; init?: RequestInit }[] = []
  const fakeFetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    requests.push({ url: String(input), init })
    return Response.json({ ok: true })
  }) as typeof fetch
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777',
    headers: { authorization: 'Bearer local' },
    capabilityAuthority: {
      async mint() {
        throw new Error('unexpected capability request')
      },
    },
    fetch: fakeFetch,
  })
  const cases: Array<{
    kind: Parameters<typeof encryptCloudCommand>[0]['kind']
    sessionID: string | null
    payload: CloudCommandJSON
    path: string
    method: 'GET' | 'POST' | 'PUT'
    result: boolean
    device?: string | null
  }> = [
    {
      kind: 'messenger-post',
      sessionID: null,
      payload: { account: 'fixture', origin: 'proof', body: { channel: 'CTEST', text: 'report' } },
      path: '/api/messenger/accounts/fixture/post',
      method: 'POST',
      result: true,
    },
    {
      kind: 'command' as const,
      sessionID: 'session-live',
      payload: { text: '/compact' },
      path: '/api/sessions/session-live/command',
      method: 'POST',
      result: false,
    },
    {
      kind: 'handoff' as const,
      sessionID: 'session-live',
      payload: { fidelity: 'summary' },
      path: '/api/sessions/session-live/handoff',
      method: 'POST',
      result: true,
    },
    {
      kind: 'respawn' as const,
      sessionID: 'session-live',
      payload: {
        resume: true,
        agent: 'project:reviewer',
        runner: 'codex-sol',
        options: { model: 'gpt-5.6-sol', effort: 'high', fast: false, note: '' },
        account: 'work',
      },
      path: '/api/sessions/session-live/respawn',
      method: 'POST',
      result: true,
    },
    {
      kind: 'compact-at' as const,
      sessionID: 'session-live',
      payload: { tokens: 600000 },
      path: '/api/sessions/session-live/compact-at',
      method: 'POST',
      result: true,
    },
    ...[
      { interval_ms: null, off: false, flush: false },
      { interval_ms: 300_000, off: false, flush: true },
      { interval_ms: null, off: true, flush: false },
    ].map((payload) => ({
      kind: 'throttle' as const,
      sessionID: 'session-live',
      payload,
      path: '/api/sessions/session-live/throttle',
      method: 'POST' as const,
      result: true,
    })),
    {
      kind: 'session-settings' as const,
      sessionID: 'session-live',
      payload: {
        runner: 'codex-sol-high',
        options: { model: 'gpt-5.6-sol', effort: 'high', 'service-tier': 'fast' },
        interrupt: true,
      },
      path: '/api/sessions/session-live/settings',
      method: 'POST',
      result: true,
    },
    {
      kind: 'summarize' as const,
      sessionID: 'session-live',
      payload: { timeout_secs: 30 },
      path: '/api/sessions/session-live/summarize',
      method: 'POST',
      result: true,
    },
    {
      kind: 'session-view' as const,
      sessionID: 'session-live',
      payload: {},
      path: '/api/sessions/session-live',
      method: 'GET',
      result: true,
    },
    {
      kind: 'interrupt' as const,
      sessionID: 'session-live',
      payload: {},
      path: '/api/sessions/session-live/interrupt',
      method: 'POST',
      result: false,
    },
    {
      kind: 'continue' as const,
      sessionID: 'session-live',
      payload: { text: 'continue from the latest prompt' },
      path: '/api/sessions/session-live/continue',
      method: 'POST',
      result: true,
    },
    {
      kind: 'spawn' as const,
      sessionID: null,
      payload: { cwd: '/tmp/repo', command: ['bash'] },
      path: '/api/spawn',
      method: 'POST',
      result: true,
    },
    {
      kind: 'worktree-create' as const,
      sessionID: null,
      payload: { project_id: 'project/1', body: { branch: 'cloud' } },
      path: '/api/projects/project%2F1/worktrees',
      method: 'POST',
      result: true,
    },
    {
      kind: 'worktree-spawn' as const,
      sessionID: null,
      payload: {
        worktree_id: 'tree/1',
        options: {
          command: [],
          agent: 'project:reviewer',
          runner: 'codex-sol',
          options: { effort: 'high', fast: false, note: '' },
          slug: 'source-handoff',
        },
      },
      path: '/api/worktrees/tree%2F1/spawn',
      method: 'POST',
      result: true,
    },
    {
      kind: 'speech-config-save' as const,
      sessionID: null,
      payload: {
        config: {
          stt_engine: 'system-speech',
          custom_dictionary: [],
        },
      },
      path: '/api/config/speech',
      method: 'PUT',
      result: true,
    },
    {
      kind: 'accounts' as const,
      sessionID: null,
      payload: {},
      path: '/api/accounts',
      method: 'GET',
      result: true,
    },
    {
      kind: 'local-servers-scan' as const,
      sessionID: null,
      payload: {},
      path: '/api/local-servers/scan',
      method: 'POST',
      result: true,
    },
    {
      kind: 'fleet-membership' as const,
      sessionID: null,
      payload: {},
      path: '/api/cloud/fleet-membership',
      method: 'GET',
      result: true,
    },
    {
      kind: 'fleet-membership-install' as const,
      sessionID: null,
      payload: {
        version: 1,
        admin_identity_public_key: 'admin-key',
        snapshot: {
          version: 1,
          enabled: false,
          label: '',
          members: [],
        },
        signature: 'signature',
      },
      path: '/api/cloud/fleet-membership',
      method: 'POST',
      result: false,
    },
  ]

  for (const item of cases) {
    const value = await daemon.applyCommand(
      commandEnvelope(item.kind, item.sessionID),
      item.payload,
      'device-1',
    )
    if (item.result) expect(value).toEqual({ ok: true })
    else expect(value).toBeUndefined()
  }

  expect(requests.map(({ url, init }) => ({
    path: new URL(url).pathname + new URL(url).search,
    method: init?.method,
    device: new Headers(init?.headers).get('x-team-machine-cloud-device'),
  }))).toEqual(cases.map((item) => ({
    path: item.path,
    method: item.method,
    device: item.device === undefined ? 'device-1' : item.device,
  })))
  const post = requests.find(({url}) => url.endsWith('/fixture/post'))!.init!
  expect(new Headers(post.headers).get('x-team-machine-messenger-origin')).toBe('proof')
  expect(JSON.parse(String(post.body))).toEqual({ channel: 'CTEST', text: 'report' })
  const compactRequest = requests.find(({url}) => new URL(url).pathname.endsWith('/compact-at'))
  expect(JSON.parse(String(compactRequest?.init?.body))).toEqual({tokens: 600000})
  expect(requests.filter(({url}) => new URL(url).pathname.endsWith('/throttle')).map(({init}) => JSON.parse(String(init?.body))))
    .toEqual(cases.filter(({kind}) => kind === 'throttle').map(({payload}) => payload))
  for (const payload of [
    { interval_ms: 0, off: false, flush: false },
    { interval_ms: -1, off: false, flush: false },
    { interval_ms: 1.5, off: false, flush: false },
    { interval_ms: 500, off: true, flush: false },
    { interval_ms: null, off: 'false', flush: false },
    { interval_ms: null, off: false, flush: 1 },
  ]) {
    await expect(daemon.applyCommand(commandEnvelope('throttle', 'session-live'), payload, 'device-1')).rejects.toThrow('invalid throttle payload')
  }
  await expect(daemon.applyCommand(commandEnvelope('compact-at', 'session-live'), {tokens: -5}, 'device-1')).rejects.toThrow('invalid compact-at payload')
  await expect(daemon.applyCommand(commandEnvelope('compact-at', 'session-live'), {tokens: 600000, extra: 1}, 'device-1')).rejects.toThrow('forbidden fields')
  expect(requests).toHaveLength(cases.length)
  const installRequest = requests.find(({ url, init }) => (
    new URL(url).pathname === '/api/cloud/fleet-membership' && init?.method === 'POST'
  ))
  const installPayload = cases.find((item) => item.kind === 'fleet-membership-install')?.payload
  expect(JSON.parse(String(installRequest?.init?.body))).toEqual(installPayload)
})

test('account vault save delivers only the encrypted envelope to the addressed writer', async () => {
  const requests: { path: string; body: unknown; device: string | null }[] = []
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777',
    headers: { 'x-team-machine-cloud-writer': 'fixture-writer' },
    capabilityAuthority: { async mint() { throw new Error('unexpected mint') } },
    fetch: (async (url: string, init?: RequestInit) => {
      requests.push({
        path: new URL(url).pathname,
        body: JSON.parse(String(init?.body)),
        device: new Headers(init?.headers).get('x-team-machine-cloud-device'),
      })
      return Response.json({ saved: true })
    }) as unknown as typeof fetch,
  })
  const snapshot = {
    version: 1, provider: 'muse', account: 'work',
    credential_file: 'config/muse/auth.json', source_machine_id: 'device-1',
    updated_at_ms: 1, cipher: 'xchacha20poly1305', nonce: 'fake-nonce',
    ciphertext: 'fake-ciphertext', plaintext_sha256: 'fake-hash',
  }
  expect(await daemon.applyCommand(commandEnvelope('account-credential-save', null), snapshot, 'device-1')).toEqual({ saved: true })
  expect(requests).toEqual([{
    path: '/api/machines/machine-1/account-credential', body: snapshot, device: 'device-1',
  }])
  await expect(daemon.applyCommand(commandEnvelope('account-credential-save', null), { ...snapshot, access_token: 'forbidden' }, 'device-1')).rejects.toThrow('forbidden fields')
  await expect(daemon.applyCommand(commandEnvelope('account-credential-save', null), { ...snapshot, cipher: 'plaintext' }, 'device-1')).rejects.toThrow('invalid encrypted account credential')
  expect(requests).toHaveLength(1)
})

test('agent stop reaches the addressed host as one fixed loopback route and returns only its stop result', async () => {
  const requests: { path: string; body: unknown; device: string | null }[] = []
  // the host daemon's actual response shape, pinned by a Rust test against its types.
  const hostResponse = JSON.parse(
    readFileSync(fileURLToPath(new URL('../../../../tests/fixtures/agent-stop-host-response.json', import.meta.url).href), 'utf8'),
  )
  let reply: unknown = hostResponse
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777',
    headers: { 'x-team-machine-cloud-writer': 'fixture-writer' },
    capabilityAuthority: { async mint() { throw new Error('unexpected mint') } },
    fetch: (async (url: string, init?: RequestInit) => {
      requests.push({
        path: new URL(url).pathname,
        body: JSON.parse(String(init?.body)),
        device: new Headers(init?.headers).get('x-team-machine-cloud-device'),
      })
      return Response.json(reply)
    }) as unknown as typeof fetch,
  })
  expect(await daemon.applyCommand(commandEnvelope('agent-stop', null), { agent: 'global:keeper' }, 'device-1')).toEqual({ agent: 'global:keeper', stopped: ['s1'] })
  expect(requests).toEqual([{
    path: '/api/machines/machine-1/agent-stop', body: { agent: 'global:keeper' }, device: 'device-1',
  }])
  await expect(daemon.applyCommand(commandEnvelope('agent-stop', null), { agent: 'global:keeper', machine: 'other' }, 'device-1')).rejects.toThrow()
  await expect(daemon.applyCommand(commandEnvelope('agent-stop', null), { agent: '' }, 'device-1')).rejects.toThrow('invalid agent-stop payload')
  expect(requests).toHaveLength(1)
  // a host answering with the bare result, not its route wrapper, is refused.
  reply = hostResponse.payload
  await expect(daemon.applyCommand(commandEnvelope('agent-stop', null), { agent: 'global:keeper' }, 'device-1')).rejects.toThrow('invalid agent-stop result')
})

test('worktree adoption derives the owner from the addressed envelope and rejects payload claims', async () => {
  const requests: { path: string; body: unknown; device: string | null }[] = []
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777',
    headers: { 'x-team-machine-cloud-writer': 'fixture-writer' },
    capabilityAuthority: { async mint() { throw new Error('unexpected mint') } },
    fetch: (async (url: string, init?: RequestInit) => {
      requests.push({
        path: new URL(url).pathname,
        body: JSON.parse(String(init?.body)),
        device: new Headers(init?.headers).get('x-team-machine-cloud-device'),
      })
      return Response.json({ attached_sessions: ['session-live@device-1'] })
    }) as unknown as typeof fetch,
  })
  await daemon.applyCommand(commandEnvelope('worktree-adopt', 'session-live'), { target: '/source/root' }, 'device-1')
  expect(requests).toEqual([{
    path: '/api/worktrees/adopt-remote',
    body: { target: '/source/root', owner_session: 'session-live', owner_machine: 'device-1' },
    device: 'device-1',
  }])
  const forgedPayloads: CloudCommandJSON[] = [
    { target: '/source/root', owner_session: 'forged' },
    { target: '/source/root', owner_machine: 'forged' },
    { target: '/source/root', actor: { grants: ['workspace.write'] } },
  ]
  for (const payload of forgedPayloads) {
    await expect(daemon.applyCommand(commandEnvelope('worktree-adopt', 'session-live'), payload, 'device-1')).rejects.toThrow()
  }
  await expect(daemon.applyCommand(commandEnvelope('worktree-adopt', null), { target: '/source/root' }, 'device-1')).rejects.toThrow('requires a session')
  expect(requests).toHaveLength(1)
  const resource = { worktree_id: 'wt_fixture', project_id: 'project-source', machine_id: 'machine-source' }
  await daemon.applyCommand(commandEnvelope('worktree-authority', 'session-live'), resource, 'machine-source')
  expect(requests[1]).toEqual({ path: '/api/sessions/session-live/worktree-authority', body: resource, device: 'machine-source' })
})

test('daemon client returns the respawn result without reshaping it', async () => {
  const result = { old_id: 'session-live', new_id: 'session-next', resumed: true }
  let requestBody: unknown
  let requestHeaders: Headers | undefined
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777',
    headers: { authorization: 'Bearer local' },
    capabilityAuthority: {
      async mint() {
        throw new Error('unexpected capability request')
      },
    },
    fetch: (async (_url: string, init?: RequestInit) => {
      requestBody = JSON.parse(String(init?.body))
      requestHeaders = new Headers(init?.headers)
      return Response.json(result)
    }) as unknown as typeof fetch,
  })

  await expect(daemon.applyCommand(
    commandEnvelope('respawn', 'session-live'),
    {
      resume: true,
      prompt_override: null,
      agent: null,
      keep_original: true,
      request_id: 'payload-not-authority',
      runner: 'codex-sol',
      options: { effort: 'high', fast: false, note: '' },
      account: 'work',
      cloud_origin: 'signed-respawn-origin',
    },
    'device-1',
  )).resolves.toEqual(result)
  expect(requestBody).toEqual({
    request_id: 'command-respawn',
    resume: true,
    prompt_override: null,
    agent: null,
    keep_original: true,
    runner: 'codex-sol',
    options: { effort: 'high', fast: false, note: '' },
    account: 'work',
  })
  expect(requestHeaders?.get('x-team-machine-respawn-origin')).toBe('signed-respawn-origin')
})

test('daemon client carries a full handoff to the owning daemon', async () => {
  const requests: { url: string; body: unknown }[] = []
  const result = { old_id: 'session-live', new_id: 'session-next', resumed: false, brief_resent: true }
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777', headers: {},
    capabilityAuthority: { async mint() { throw new Error('unexpected capability request') } },
    fetch: (async (url: string, init?: RequestInit) => {
      requests.push({ url, body: JSON.parse(String(init?.body)) })
      return Response.json(result)
    }) as unknown as typeof fetch,
  })
  const payload = {
    resume: false, handoff: 'continue the assigned fix '.repeat(200),
    tier_authority: 'plans/approved-repair.md',
    keep_original: true, options: { model: 'gpt-test', effort: 'high' }, account: 'work',
  }
  await expect(daemon.applyCommand(commandEnvelope('respawn', 'session-live'), payload, 'device-1')).resolves.toEqual(result)
  expect(requests).toEqual([{
    url: 'http://127.0.0.1:7777/api/sessions/session-live/respawn',
    body: { ...payload, request_id: 'command-respawn' },
  }])
})

test('daemon client forwards replacement launch choices', async () => {
  const fullRespawnPayload = {
    tier_authority: 'plans/approved-repair.md',
    request_id: 'payload-not-authority',
    resume: false,
    prompt_override: null,
    handoff: 'continue the assigned fix',
    agent: 'global:worker',
    runner: 'codex-sol',
    options: { effort: 'high' },
    account: 'work',
    account_strategy: 'preferred_then_fallback',
    account_pool: ['work', 'spare'],
    group: 'md',
    execution_target: 'local',
    cwd: '/target/project',
    worktree: 'new-review',
    slug: 'review',
    task: 't-review',
    keep_original: true,
    idle: false,
    reroute: true,
  }
  const result = { old_id: 'session-live', new_id: 'session-next', resumed: false, brief_resent: true }
  let requestBody: unknown
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777',
    headers: { authorization: 'Bearer [REDACTED]' },
    capabilityAuthority: {
      async mint() {
        throw new Error('unexpected capability request')
      },
    },
    fetch: (async (url: string, init?: RequestInit) => {
      expect(url).toBe('http://127.0.0.1:7777/api/sessions/session-live/respawn')
      requestBody = JSON.parse(String(init?.body))
      return Response.json(result)
    }) as unknown as typeof fetch,
  })

  await expect(daemon.applyCommand(
    commandEnvelope('respawn', 'session-live'),
    fullRespawnPayload,
    'device-1',
  )).resolves.toEqual(result)
  expect(requestBody).toEqual({ ...fullRespawnPayload, request_id: 'command-respawn' })
})

test('daemon client rejects a cloud respawn payload carrying a forbidden field', async () => {
  let requested = false
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777',
    headers: { authorization: 'Bearer [REDACTED]' },
    capabilityAuthority: {
      async mint() {
        throw new Error('unexpected capability request')
      },
    },
    fetch: (async () => {
      requested = true
      return Response.json({ new_id: 'unexpected', resumed: false })
    }) as unknown as typeof fetch,
  })

  await expect(daemon.applyCommand(
    commandEnvelope('respawn', 'session-live'),
    { resume: false, reroute: false, actor: { kind: 'agent_session' } },
    'device-1',
  )).rejects.toThrow('cloud command payload contains forbidden fields')
  expect(requested).toBeFalse()
})

test('daemon client preserves children when stopping the respawn predecessor', async () => {
  const urls: string[] = []
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777', headers: {},
    capabilityAuthority: { async mint() { throw new Error('unexpected capability request') } },
    fetch: (async (url: string) => {
      urls.push(url)
      return new Response(null, { status: 204 })
    }) as unknown as typeof fetch,
  })
  await daemon.applyCommand(commandEnvelope('stop', 'session-live'), { preserve_children: true }, 'device-1')
  await daemon.applyCommand(commandEnvelope('stop', 'session-live'), {}, 'device-1')
  await daemon.applyCommand(commandEnvelope('stop', 'session-live'), { reason: 'work moved & saved', successor: 'lead', orphan_ok: true }, 'device-1')
  expect(urls).toEqual([
    'http://127.0.0.1:7777/api/sessions/session-live/stop?preserve_children=true',
    'http://127.0.0.1:7777/api/sessions/session-live/stop',
    'http://127.0.0.1:7777/api/sessions/session-live/stop?orphan_ok=true&reason=work+moved+%26+saved&successor=lead',
  ])
  await expect(daemon.applyCommand(commandEnvelope('stop', 'session-live'), { preserve_children: 'true' }, 'device-1')).rejects.toThrow('invalid stop payload')
  await expect(daemon.applyCommand(commandEnvelope('stop', 'session-live'), { reason: false }, 'device-1')).rejects.toThrow('invalid stop payload')
  expect(urls).toHaveLength(3)
})

test('daemon client requires qualified agent ids', async () => {
  let requested = false
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777',
    headers: { authorization: 'Bearer local' },
    capabilityAuthority: {
      async mint() {
        throw new Error('unexpected capability request')
      },
    },
    fetch: (async () => {
      requested = true
      return Response.json({ new_id: 'unexpected', resumed: false })
    }) as unknown as typeof fetch,
  })

  await expect(daemon.applyCommand(
    commandEnvelope('respawn', 'session-live'),
    { resume: false, agent: 'reviewer', runner: 'codex-sol' },
    'device-1',
  )).rejects.toThrow('invalid respawn payload')
  expect(requested).toBeFalse()
})

test('daemon client preserves target-resolved agent selectors for remote launches', async () => {
  const requests: { url: string; body: unknown }[] = []
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777',
    headers: { authorization: 'Bearer local' },
    capabilityAuthority: { async mint() { throw new Error('unexpected capability request') } },
    fetch: (async (url: string, init?: RequestInit) => {
      requests.push({ url: String(url), body: JSON.parse(String(init?.body)) })
      return Response.json({ session_id: 'session-new' })
    }) as unknown as typeof fetch,
  })
  for (const agent of ['pm', 'global:pm', 'project:pm']) {
    const payload = { cwd: '/target/project', command: [], agent }
    await expect(daemon.applyCommand(
      commandEnvelope('spawn', null), payload, 'device-1',
    )).resolves.toEqual({ session_id: 'session-new' })
    expect(requests.at(-1)).toEqual({
      url: 'http://127.0.0.1:7777/api/spawn', body: payload,
    })
  }
  await expect(daemon.applyCommand(
    commandEnvelope('worktree-spawn', null),
    { worktree_id: 'tree-1', options: { command: [], agent: 'pm', sidecars_off: true } },
    'device-1',
  )).resolves.toEqual({ session_id: 'session-new' })
  expect(requests.at(-1)).toEqual({
    url: 'http://127.0.0.1:7777/api/worktrees/tree-1/spawn',
    body: { command: [], agent: 'pm', sidecars_off: true, request_id: 'command-worktree-spawn' },
  })
  const accepted = requests.length
  for (const agent of ['', ' pm', 'pm ', 'other:pm', 'global:', 'project:pm:extra', 42]) {
    await expect(daemon.applyCommand(
      commandEnvelope('spawn', null), { cwd: '/target/project', command: [], agent }, 'device-1',
    )).rejects.toThrow('invalid spawn command payload')
  }
  expect(requests).toHaveLength(accepted)
})

test('daemon client accepts a fully-populated cloud spawn payload (the LocalSpawnBody contract)', async () => {
  // Mirrors every field Rust's `cloud_spawn_body` (src/serve.rs) can put in
  // a cloud-routed spawn command payload. If a field gets added on the Rust
  // side without a matching key here, this test is where that should show
  // up as a rejection.
  const fullSpawnPayload = {
    who: ['codex-sol-xhigh', 'group:md'],
    cloud_origin: 'signed-origin',
    tier_authority: 'Nate: use extra high for this repair',
    explicit_machine: true,
    exec_explicit_cwd: true,
    cwd: '/Volumes/External/team-machine',
    source_home: '/Users/source',
    project: { root_commit: 'a'.repeat(40), relpath: 'nested', from_worktree: false },
    cwd_implicit: true,
    command: ['claude'],
    permissions: 'plan',
    inline_mode: 'control',
    inline_capture_provider_raw: true,
    agent: 'global:reviewer',
    runner: 'claude',
    group: 'md',
    options: { effort: 'high' },
    account: 'work',
    account_strategy: 'round_robin',
    account_pool: ['work'],
    artifact_overrides: {},
    sidecars_off: true,
    finish_notice_muted: true,
    env: { FOO: 'bar' },
    parent_id: 'parent-1',
    spawner_id: 'spawner-1',
    adopt_session_id: 'adopt-1',
    launch_token: 'lt-cloud-receipt',
    prompt_override: 'start here',
    stdin_b64: 'aGk=',
    pty_raw_output: true,
    carried_files: [{ relative_path: 'brief.md', content_base64: 'YnJpZWY=' }],
    slug: 'worker',
    task: 't-1',
    task_record: '---\nid: t-1\ntitle: Carried task\n---\nTask context',
    worktree: 'feature',
    early_receipt: true,
    no_hydrate: true,
    in_place: false,
  }
  let requestBody: unknown
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777',
    headers: { authorization: 'Bearer local' },
    capabilityAuthority: {
      async mint() {
        throw new Error('unexpected capability request')
      },
    },
    fetch: (async (_url: string, init?: RequestInit) => {
      requestBody = JSON.parse(String(init?.body))
      return Response.json({ session_id: 'session-new' })
    }) as unknown as typeof fetch,
  })

  await expect(daemon.applyCommand(
    commandEnvelope('spawn', null),
    fullSpawnPayload,
    'device-1',
  )).resolves.toEqual({ session_id: 'session-new' })
  expect(requestBody).toEqual(fullSpawnPayload)
  const { sidecars_off, ...rest } = fullSpawnPayload
  const legacyPayload = { ...rest, summarizer_disabled: sidecars_off }
  await expect(daemon.applyCommand(
    commandEnvelope('spawn', null),
    legacyPayload,
    'device-1',
  )).resolves.toEqual({ session_id: 'session-new' })
  expect(requestBody).toEqual(legacyPayload)
  const invalidFlags: Record<string, CloudCommandJSON>[] = [
    { sidecars_off: 'true' },
    { summarizer_disabled: true },
  ]
  for (const invalid of invalidFlags) {
    requestBody = undefined
    await expect(daemon.applyCommand(
      commandEnvelope('spawn', null),
      { ...fullSpawnPayload, ...invalid },
      'device-1',
    )).rejects.toThrow('invalid spawn command payload')
    expect(requestBody).toBeUndefined()
  }
  for (const task_record of [null, 17, {}, []]) {
    requestBody = undefined
    await expect(daemon.applyCommand(
      commandEnvelope('spawn', null),
      { ...fullSpawnPayload, task_record },
      'device-1',
    )).rejects.toThrow('invalid spawn command payload')
    expect(requestBody).toBeUndefined()
  }
  await expect(daemon.applyCommand(
    commandEnvelope('spawn', null),
    { ...fullSpawnPayload, no_hydrate: 'true' },
    'device-1',
  )).rejects.toThrow('invalid spawn command payload')
})

test('daemon client refuses a nonboolean explicit machine flag before dispatch', async () => {
  let requested = false
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777',
    headers: { authorization: 'Bearer local' },
    capabilityAuthority: { async mint() { throw new Error('unexpected capability request') } },
    fetch: (async () => {
      requested = true
      return Response.json({ session_id: 'unexpected' })
    }) as unknown as typeof fetch,
  })
  await expect(daemon.applyCommand(
    commandEnvelope('spawn', null),
    { cwd: '/tmp/repo', command: ['bash'], explicit_machine: 'true' },
    'device-1',
  )).rejects.toThrow('invalid spawn command payload')
  expect(requested).toBeFalse()
})

test('daemon client refuses a nonboolean explicit exec directory flag before dispatch', async () => {
  let requested = false
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777',
    headers: { authorization: 'Bearer local' },
    capabilityAuthority: { async mint() { throw new Error('unexpected capability request') } },
    fetch: (async () => {
      requested = true
      return Response.json({ session_id: 'unexpected' })
    }) as unknown as typeof fetch,
  })
  await expect(daemon.applyCommand(
    commandEnvelope('spawn', null),
    { cwd: '/tmp/repo', command: ['bash'], exec_explicit_cwd: 'true' },
    'device-1',
  )).rejects.toThrow('invalid spawn command payload')
  expect(requested).toBeFalse()
})

test('daemon client rejects malformed checkout mapping context before dispatch', async () => {
  let requests = 0
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777',
    headers: { authorization: 'Bearer local' },
    capabilityAuthority: { async mint() { throw new Error('unexpected capability request') } },
    fetch: (async () => {
      requests++
      return Response.json({ session_id: 'unexpected' })
    }) as unknown as typeof fetch,
  })
  const project = { root_commit: 'a'.repeat(40), relpath: '', from_worktree: false }
  const contexts: Record<string, CloudCommandJSON>[] = [
    { source_home: 4 },
    { cwd_implicit: 'true' },
    { project: null },
    { project: { ...project, root_commit: 4 } },
    { project: { ...project, relpath: [] } },
    { project: { ...project, from_worktree: 'false' } },
    { project: { ...project, actor: 'untrusted' } },
  ]
  for (const context of contexts) {
    await expect(daemon.applyCommand(
      commandEnvelope('spawn', null),
      { cwd: '/tmp/repo', command: ['bash'], ...context },
      'device-1',
    )).rejects.toThrow('invalid spawn command payload')
  }
  expect(requests).toBe(0)
})

test('daemon client refuses a non-string launch token before dispatch', async () => {
  let requests = 0
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777',
    headers: { authorization: 'Bearer local' },
    capabilityAuthority: { async mint() { throw new Error('unexpected capability request') } },
    fetch: (async () => {
      requests++
      return Response.json({ session_id: 'unexpected' })
    }) as unknown as typeof fetch,
  })
  for (const launch_token of [null, 17, {}]) {
    await expect(daemon.applyCommand(
      commandEnvelope('spawn', null),
      { cwd: '/tmp/repo', command: ['bash'], launch_token },
      'device-1',
    )).rejects.toThrow('invalid spawn command payload')
  }
  expect(requests).toBe(0)
})

test('daemon client rejects a cloud spawn payload carrying a forbidden field', async () => {
  let requested = false
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777',
    headers: { authorization: 'Bearer local' },
    capabilityAuthority: {
      async mint() {
        throw new Error('unexpected capability request')
      },
    },
    fetch: (async () => {
      requested = true
      return Response.json({ session_id: 'unexpected' })
    }) as unknown as typeof fetch,
  })

  await expect(daemon.applyCommand(
    commandEnvelope('spawn', null),
    // a request body must not override the authenticated actor.
    { cwd: '/tmp/repo', command: ['bash'], actor: { kind: 'agent_session' } },
    'device-1',
  )).rejects.toThrow('cloud command payload contains forbidden fields')
  expect(requested).toBeFalse()
})

test('daemon client refuses an oversized command result before parsing it', async () => {
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777',
    headers: { authorization: 'Bearer local' },
    capabilityAuthority: {
      async mint() {
        throw new Error('unexpected capability request')
      },
    },
    fetch: (async () => new Response('{}', {
      headers: { 'content-length': '262145', 'content-type': 'application/json' },
    })) as unknown as typeof fetch,
  })

  await expect(daemon.applyCommand(
    commandEnvelope('session-view', 'session-live'),
    {},
    'device-1',
  )).rejects.toThrow('result is unreadable')
})

test('applied command ledger survives restart with owner-only permissions', async () => {
  const root = await mkdtemp(join(tmpdir(), 'team-machine-cloud-applied-'))
  const path = join(root, 'applied.json')
  try {
    const first = await createFileAppliedCommandStore(path)
    await first.mark(
      { version: 1, command_id: 'command-1', status: 'applied' },
      1_800_000_900_000,
    )
    expect((await stat(path)).mode & 0o077).toBe(0)
    expect((await createFileAppliedCommandStore(path)).get('command-1')).toEqual({
      version: 1,
      command_id: 'command-1',
      status: 'applied',
    })
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})

test('machine processor admits traffic beyond 10,000 live receipts without losing replay protection', async () => {
  const root = await mkdtemp(join(tmpdir(), 'team-machine-cloud-applied-capacity-'))
  const path = join(root, 'applied.json')
  try {
    await writeFile(
      path,
      JSON.stringify({
        version: 2,
        entries: Array.from({ length: 10_000 }, (_, index) => ({
          acknowledgement: {
            version: 1,
            command_id: `command-${index}`,
            status: 'applied',
          },
          expires_at_ms: 2_000,
        })),
      }) + '\n',
      { mode: 0o600 },
    )
    const store = await createFileAppliedCommandStore(path)
    let now = 1_000
    let applications = 0
    const acknowledgements: CloudCommandAcknowledgementV1[] = []
    const processWith = (applied: AppliedCommandStore) => createCloudCommandProcessor({
      networkID: 'network-1', machineID: 'machine-1', epoch: 1, contentKey,
      applied, now: () => now,
      daemon: { async applyCommand() { applications++ } },
      randomBytes: (length) => new Uint8Array(length).fill(7),
      async acknowledge(ack) { acknowledgements.push(ack) },
    })
    const item = {
      requesting_device_id: 'device-1',
      envelope: encryptCloudCommand({
        networkID: 'network-1', machineID: 'machine-1', epoch: 1, contentKey,
        issuedAtMs: now, lifetimeMs: 89_000,
        commandID: 'command-new', requestingDeviceID: 'device-1',
        sessionID: 'session-live', kind: 'command', payload: { text: '/continue' },
        randomBytes: (length) => new Uint8Array(length).fill(8),
      }),
    }
    const before = await stat(path)
    await processWith(store).apply(item)
    const after = await stat(path)
    expect(after.ino).toBe(before.ino)
    expect(after.size - before.size).toBeLessThan(512)
    expect(applications).toBe(1)
    expect(acknowledgements).toEqual([
      { version: 1, command_id: 'command-new', status: 'applied' },
    ])
    const restarted = await createFileAppliedCommandStore(path)
    expect(restarted.get('command-0')?.status).toBe('applied')
    expect(restarted.get('command-9999')?.status).toBe('applied')
    expect(restarted.get('command-new')).toEqual({
      version: 1,
      command_id: 'command-new',
      status: 'applied',
    })
    await processWith(restarted).apply(item)
    expect(applications).toBe(1)
    expect(acknowledgements).toHaveLength(2)
    expect(acknowledgements[1]).toEqual(acknowledgements[0])

    await restarted.ensureCapacity(90_000, 62_000)
    expect(restarted.get('command-0')?.status).toBe('applied')
    await restarted.ensureCapacity(90_000, 62_001)
    expect(restarted.get('command-0')).toBeUndefined()
    expect(restarted.get('command-new')?.status).toBe('applied')
    const pruned = await createFileAppliedCommandStore(path)
    expect(pruned.get('command-9999')).toBeUndefined()
    expect(pruned.get('command-new')?.status).toBe('applied')

    now = 150_001
    await pruned.ensureCapacity(160_000, now)
    await processWith(pruned).apply(item)
    expect(applications).toBe(1)
    expect(acknowledgements[2]).toEqual({
      version: 1, command_id: 'command-new', status: 'expired',
    })
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})

test('applied ledger recovers a torn append and compacts without losing encrypted receipts', async () => {
  const root = await mkdtemp(join(tmpdir(), 'team-machine-cloud-applied-journal-'))
  const path = join(root, 'applied.json')
  try {
    const receipts: CloudCommandAcknowledgementV1[] = Array.from({ length: 12 }, (_, index) => ({
      version: 1,
      command_id: `journal-${index}`,
      status: 'applied',
      result: encryptCloudCommandResult({
        networkID: 'network-1', machineID: 'machine-1', epoch: 1, contentKey,
        commandID: `journal-${index}`, recipientDeviceID: 'device-1',
        payload: { text: 'x'.repeat(100_000) },
        randomBytes: (length) => new Uint8Array(length).fill(7),
      }),
    }))
    let store = await createFileAppliedCommandStore(path)
    await store.mark(receipts[0]!, 2_000)
    await appendFile(path, '{"acknowledgement":')
    store = await createFileAppliedCommandStore(path)
    expect(store.get('journal-0')).toEqual(receipts[0])
    for (const receipt of receipts.slice(1)) await store.mark(receipt, 90_000)
    const lines = (await readFile(path, 'utf8')).trimEnd().split('\n')
    // a populated first snapshot proves the journal crossed compaction.
    expect(JSON.parse(lines[0]!).entries.length).toBeGreaterThan(1)
    await store.ensureCapacity(100_000, 62_000)
    expect(store.get('journal-0')).toEqual(receipts[0])
    await store.ensureCapacity(100_000, 62_001)
    store = await createFileAppliedCommandStore(path)
    expect(store.get('journal-0')).toBeUndefined()
    for (const receipt of receipts.slice(1)) expect(store.get(receipt.command_id)).toEqual(receipt)
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})

test('machine command processor decrypts, applies, and acknowledges an addressed row', async () => {
  const acknowledgements: CloudCommandAcknowledgementV1[] = []
  const appliedPayloads: unknown[] = []
  const appliedAcknowledgements = new Map<string, CloudCommandAcknowledgementV1>()
  const processor = createCloudCommandProcessor({
    networkID: 'network-1',
    machineID: 'machine-1',
    epoch: 1,
    contentKey,
    daemon: {
      async applyCommand(command, payload) {
        appliedPayloads.push({ command, payload })
      },
    },
    applied: {
      get: (commandID) => appliedAcknowledgements.get(commandID),
      async ensureCapacity() {},
      async mark(acknowledgement) {
        appliedAcknowledgements.set(acknowledgement.command_id, acknowledgement)
      },
    },
    randomBytes: (length) => new Uint8Array(length).fill(8),
    async acknowledge(acknowledgement) {
      acknowledgements.push(acknowledgement)
    },
  })

  await processor.apply({ requesting_device_id: 'device-1', envelope: processorEnvelope })
  expect(appliedPayloads).toEqual([{ command: processorEnvelope, payload: { text: 'private command' } }])
  expect(acknowledgements).toEqual([{ version: 1, command_id: 'command-1', status: 'applied' }])
})

test('machine command processor rejects an edge-substituted requesting device', async () => {
  let applied = false
  const acknowledgements: CloudCommandAcknowledgementV1[] = []
  const processor = createCloudCommandProcessor({
    networkID: 'network-1',
    machineID: 'machine-1',
    epoch: 1,
    contentKey,
    daemon: {
      async applyCommand() {
        applied = true
      },
    },
    applied: {
      get: () => undefined,
      async ensureCapacity() {},
      async mark() {},
    },
    randomBytes: (length) => new Uint8Array(length).fill(8),
    async acknowledge(acknowledgement) {
      acknowledgements.push(acknowledgement)
    },
  })

  await processor.apply({ requesting_device_id: 'device-2', envelope: processorEnvelope })
  expect(applied).toBeFalse()
  expect(acknowledgements).toEqual([
    {
      version: 1,
      command_id: 'command-1',
      status: 'failed',
      error: 'cloud command route or key epoch mismatch',
    },
  ])
})

test('machine command processor rejects an authenticated command after expiry', async () => {
  const issuedAtMs = 1_800_000_000_000
  const expired = encryptCloudCommand({
    networkID: 'network-1',
    epoch: 1,
    contentKey,
    issuedAtMs,
    lifetimeMs: 1_000,
    commandID: 'command-expired',
    requestingDeviceID: 'device-1',
    machineID: 'machine-1',
    sessionID: 'session-live',
    kind: 'send',
    payload: { text: 'must never replay' },
    randomBytes: (length) => new Uint8Array(length).fill(4),
  })
  let applied = false
  const acknowledgements: CloudCommandAcknowledgementV1[] = []
  const processor = createCloudCommandProcessor({
    networkID: 'network-1',
    machineID: 'machine-1',
    epoch: 1,
    contentKey,
    now: () => issuedAtMs + 1_001,
    daemon: {
      async applyCommand() {
        applied = true
      },
    },
    applied: {
      get: () => undefined,
      async ensureCapacity() {},
      async mark() {},
    },
    randomBytes: (length) => new Uint8Array(length).fill(8),
    async acknowledge(acknowledgement) {
      acknowledgements.push(acknowledgement)
    },
  })

  await processor.apply({ requesting_device_id: 'device-1', envelope: expired })
  expect(applied).toBeFalse()
  expect(acknowledgements).toEqual([
    { version: 1, command_id: 'command-expired', status: 'expired' },
  ])
})

test('machine command processor checks expiry after awaited ledger admission', async () => {
  const issuedAtMs = 1_800_000_000_000
  let now = issuedAtMs + 1
  let release: () => void = () => { throw new Error('ledger not entered') }
  let entered: () => void = () => { throw new Error('entry not observed') }
  const ledger = new Promise<void>((resolve) => { release = resolve })
  const admitted = new Promise<void>((resolve) => { entered = resolve })
  const command = encryptCloudCommand({
    networkID: 'network-1', epoch: 1, contentKey, issuedAtMs, lifetimeMs: 1_000,
    commandID: 'command-expired-in-flight', requestingDeviceID: 'device-1',
    machineID: 'machine-1', sessionID: 'session-live', kind: 'send',
    payload: { text: 'must not dispatch after ledger IO' },
    randomBytes: (length) => new Uint8Array(length).fill(4),
  })
  let dispatched = 0
  let marked = 0
  const acknowledgements: CloudCommandAcknowledgementV1[] = []
  const processor = createCloudCommandProcessor({
    networkID: 'network-1', machineID: 'machine-1', epoch: 1, contentKey,
    now: () => now,
    daemon: { async applyCommand() { dispatched++ } },
    applied: {
      get: () => undefined,
      async ensureCapacity() { entered(); await ledger },
      async mark() { marked++ },
    },
    randomBytes: (length) => new Uint8Array(length).fill(8),
    async acknowledge(acknowledgement) { acknowledgements.push(acknowledgement) },
  })
  const applying = processor.apply({ requesting_device_id: 'device-1', envelope: command })
  await admitted
  now = issuedAtMs + 1_001
  release()
  await applying
  expect(dispatched).toBe(0)
  expect(marked).toBe(0)
  expect(acknowledgements).toEqual([
    { version: 1, command_id: 'command-expired-in-flight', status: 'expired' },
  ])
})

test('interrupt and continue are never applied after their short expiry', async () => {
  const issuedAtMs = 1_800_000_000_000
  for (const kind of ['interrupt', 'continue'] as const) {
    const expired = encryptCloudCommand({
      networkID: 'network-1',
      epoch: 1,
      contentKey,
      issuedAtMs,
      lifetimeMs: 120_000,
      commandID: `command-${kind}-expired`,
      requestingDeviceID: 'device-1',
      machineID: 'machine-1',
      sessionID: 'session-live',
      kind,
      payload: kind === 'continue' ? { text: 'too late' } : {},
      randomBytes: (length) => new Uint8Array(length).fill(4),
    })
    let applied = false
    const acknowledgements: CloudCommandAcknowledgementV1[] = []
    const processor = createCloudCommandProcessor({
      networkID: 'network-1',
      machineID: 'machine-1',
      epoch: 1,
      contentKey,
      now: () => issuedAtMs + 120_001,
      daemon: {
        async applyCommand() {
          applied = true
        },
      },
      applied: {
        get: () => undefined,
        async ensureCapacity() {},
        async mark() {},
      },
      randomBytes: (length) => new Uint8Array(length).fill(8),
      async acknowledge(acknowledgement) {
        acknowledgements.push(acknowledgement)
      },
    })
    await processor.apply({ requesting_device_id: 'device-1', envelope: expired })
    expect(applied).toBeFalse()
    expect(acknowledgements).toEqual([
      {
        version: 1,
        command_id: `command-${kind}-expired`,
        status: 'expired',
      },
    ])
  }
})

test('machine command processor replays only the acknowledgement after an edge failure', async () => {
  let appliedCount = 0
  let acknowledgementCount = 0
  const appliedAcknowledgements = new Map<string, CloudCommandAcknowledgementV1>()
  const processor = createCloudCommandProcessor({
    networkID: 'network-1',
    machineID: 'machine-1',
    epoch: 1,
    contentKey,
    daemon: {
      async applyCommand() {
        appliedCount += 1
      },
    },
    applied: {
      get: (commandID) => appliedAcknowledgements.get(commandID),
      async ensureCapacity() {},
      async mark(acknowledgement) {
        appliedAcknowledgements.set(acknowledgement.command_id, acknowledgement)
      },
    },
    randomBytes: (length) => new Uint8Array(length).fill(8),
    async acknowledge() {
      acknowledgementCount += 1
      if (acknowledgementCount === 1) throw new Error('edge unavailable')
    },
  })

  const command = { requesting_device_id: 'device-1', envelope: processorEnvelope }
  await expect(processor.apply(command)).rejects.toThrow('edge unavailable')
  await processor.apply(command)
  expect(appliedCount).toBe(1)
  expect(acknowledgementCount).toBe(2)
})

test('capability result acknowledgement survives a lost edge response without reminting', async () => {
  let applyCount = 0
  const acknowledgements: CloudCommandAcknowledgementV1[] = []
  const appliedAcknowledgements = new Map<string, CloudCommandAcknowledgementV1>()
  const processor = createCloudCommandProcessor({
    networkID: 'network-1',
    machineID: 'machine-1',
    epoch: 1,
    contentKey,
    daemon: {
      async applyCommand() {
        applyCount += 1
        return { grant: 'machine-minted-grant' }
      },
    },
    applied: {
      get: (commandID) => appliedAcknowledgements.get(commandID),
      async ensureCapacity() {},
      async mark(acknowledgement) {
        appliedAcknowledgements.set(acknowledgement.command_id, acknowledgement)
      },
    },
    randomBytes: (length) => new Uint8Array(length).fill(9),
    async acknowledge(acknowledgement) {
      acknowledgements.push(acknowledgement)
      if (acknowledgements.length === 1) throw new Error('edge response lost')
    },
  })

  const command = { requesting_device_id: 'device-1', envelope: capabilityEnvelope }
  await expect(processor.apply(command)).rejects.toThrow('edge response lost')
  await processor.apply(command)
  expect(applyCount).toBe(1)
  expect(acknowledgements).toHaveLength(2)
  expect(acknowledgements[1]).toEqual(acknowledgements[0])
  expect(decryptCloudCommandResult({ envelope: acknowledgements[1]!.result!, contentKey })).toEqual(
    { grant: 'machine-minted-grant' },
  )
})

test('respawn receipt failure replays the authenticated logical id before launch', async () => {
  const requests: Record<string, unknown>[] = []
  const successors = new Map<string, string>()
  const daemon = createDaemonMachineClient({
    origin: 'http://fixture.invalid',
    headers: {},
    capabilityAuthority: { async mint() { throw new Error('unexpected capability request') } },
    fetch: (async (_url: RequestInfo | URL, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body))
      requests.push(body)
      const identity = body.request_id ?? `uncorrelated-${requests.length}`
      if (!successors.has(identity)) successors.set(identity, `successor-${successors.size}`)
      return Response.json({ old_id: 'session-live', new_id: successors.get(identity), resumed: false })
    }) as typeof fetch,
  })
  let stored: CloudCommandAcknowledgementV1 | undefined
  let writes = 0
  const acknowledgements: CloudCommandAcknowledgementV1[] = []
  const processor = createCloudCommandProcessor({
    networkID: 'network-1', machineID: 'machine-1', epoch: 1, contentKey, daemon,
    applied: {
      get() { return stored },
      async ensureCapacity() {},
      async mark(ack) {
        if (++writes === 1) throw new Error('fixture persistence failure after launch')
        stored = ack
      },
    },
    randomBytes: (length) => new Uint8Array(length).fill(7),
    async acknowledge(ack) { acknowledgements.push(ack) },
  })
  const envelope = encryptCloudCommand({
    networkID: 'network-1', machineID: 'machine-1', epoch: 1, contentKey,
    requestingDeviceID: 'device-1', sessionID: 'session-live', commandID: 'logical-respawn',
    kind: 'respawn', issuedAtMs: Date.now(), lifetimeMs: 60_000,
    payload: { resume: false, options: {} },
    randomBytes: (length) => new Uint8Array(length).fill(5),
  })
  const item = { requesting_device_id: 'device-1', envelope }
  await expect(processor.apply(item)).rejects.toThrow('persist applied cloud command failed')
  await processor.apply(item)
  expect(requests).toHaveLength(2)
  expect(requests.map((body) => body.request_id)).toEqual(['logical-respawn', 'logical-respawn'])
  expect(successors.size).toBe(1)
  expect(acknowledgements).toHaveLength(1)
})

test('encrypted cloud spawn carries privilege proof unchanged to the authenticated daemon', async () => {
  const proof = {
    version: 1, source_machine: 'machine-source', target_machine: 'machine-1',
    source_session: 'source-lg', origin: { session: 'source-lg', model: 'gpt-6.1-sol', effort: 'high' },
    issued_at_ms: Date.now(), body_digest: 'bound-body-digest', proof: 'opaque-target-verified-mac',
  }
  const payload = { cwd: '/tmp', command: ['/bin/sh', '-c', 'true'],
    launch_token: 'lt-proof', cloud_privilege: proof }
  const observed: { received: unknown; principal: string | null } = { received: undefined, principal: null }
  const daemon = createDaemonMachineClient({
    origin: 'http://127.0.0.1:7777',
    headers: { 'x-team-machine-cloud-writer': 'local-writer' },
    capabilityAuthority: { async mint() { throw new Error('unexpected capability request') } },
    fetch: (async (_url: unknown, init?: RequestInit) => {
      observed.received = JSON.parse(String(init?.body))
      observed.principal = new Headers(init?.headers).get('x-team-machine-cloud-device')
      return Response.json({ session_id: 'shell' })
    }) as typeof fetch,
  })
  const command = encryptCloudCommand({
    networkID: 'network-1', machineID: 'machine-1', requestingDeviceID: 'machine-source',
    epoch: 1, contentKey, issuedAtMs: Date.now(), lifetimeMs: 60_000,
    commandID: 'spawn-proof', sessionID: null, kind: 'spawn', payload,
    randomBytes: (length) => new Uint8Array(length).fill(13),
  })
  const acks: CloudCommandAcknowledgementV1[] = []
  const processor = createCloudCommandProcessor({
    networkID: 'network-1', machineID: 'machine-1', epoch: 1, contentKey, daemon,
    applied: { get() { return undefined }, async ensureCapacity() {}, async mark() {} },
    randomBytes: (length) => new Uint8Array(length).fill(14),
    async acknowledge(ack) { acks.push(ack) },
  })
  await processor.apply({ requesting_device_id: 'machine-source', envelope: command })
  expect(acks[0].status).toBe('applied')
  expect(observed.received).toEqual(payload)
  expect(observed.principal).toBe('machine-source')
  observed.received = undefined
  await processor.apply({ requesting_device_id: 'human-device', envelope: command })
  expect(acks[1].status).toBe('failed')
  expect(observed.received).toBeUndefined()
  for (const cloud_privilege of [
    { ...proof, version: 2 },
    { ...proof, origin: { ...proof.origin, permissions: 'owner' } },
    { ...proof, origin: { ...proof.origin, model: 42 } },
    { ...proof, extra_authority: true },
  ]) {
    await expect(daemon.applyCommand(command, { ...payload, cloud_privilege }, 'machine-source')).rejects.toThrow()
    expect(observed.received).toBeUndefined()
  }
})

test('independent command drains serialize receipt storage without serializing daemon calls', async () => {
  const releaseAdmission = Promise.withResolvers<void>()
  const admissionStarted = Promise.withResolvers<void>()
  const bothNativeCalls = Promise.withResolvers<void>()
  const releaseNative = Promise.withResolvers<void>()
  let storageCalls = 0
  let storageActive = 0
  let maxStorageActive = 0
  let nativeCalls = 0
  const acknowledged: string[] = []
  const applied = new Map<string, CloudCommandAcknowledgementV1>()
  const storage = async () => {
    storageActive += 1
    maxStorageActive = Math.max(maxStorageActive, storageActive)
    if (++storageCalls === 1) {
      admissionStarted.resolve()
      await releaseAdmission.promise
    } else await Promise.resolve()
    storageActive -= 1
  }
  const processor = createCloudCommandProcessor({
    networkID: 'network-1', machineID: 'machine-1', epoch: 1, contentKey,
    daemon: {
      async applyCommand() {
        if (++nativeCalls === 2) bothNativeCalls.resolve()
        await releaseNative.promise
        return {}
      },
    },
    applied: {
      get: (id) => applied.get(id),
      ensureCapacity: storage,
      async mark(value) { await storage(); applied.set(value.command_id, value) },
    },
    randomBytes: (length) => new Uint8Array(length).fill(7),
    async acknowledge(value) {
      expect(applied.has(value.command_id)).toBe(true)
      acknowledged.push(value.command_id)
    },
  })
  const commands = ['concurrent-a', 'concurrent-b'].map((commandID) => ({
    requesting_device_id: 'device-1',
    envelope: encryptCloudCommand({
      networkID: 'network-1', epoch: 1, contentKey, commandID,
      requestingDeviceID: 'device-1', machineID: 'machine-1',
      sessionID: 'session-1', kind: 'send', payload: {},
      issuedAtMs: Date.now(), lifetimeMs: 60_000,
      randomBytes: (length) => new Uint8Array(length).fill(3),
    }),
  }))
  const first = processor.apply(commands[0]!)
  await admissionStarted.promise
  const second = processor.apply(commands[1]!)
  try {
    releaseAdmission.resolve()
    await bothNativeCalls.promise
    expect(maxStorageActive).toBe(1)
  } finally {
    releaseNative.resolve()
    await Promise.all([first, second])
  }
  expect(maxStorageActive).toBe(1)
  expect(acknowledged.sort()).toEqual(['concurrent-a', 'concurrent-b'])
  await processor.apply(commands[0]!)
  expect(nativeCalls).toBe(2)
})

test('encrypted landing check results preserve receiver status and request custody', async () => {
  const payload = {
    operation: 'start', check: {
      request_id: '00000000-0000-0000-0000-000000000001', project_id: 'proj-target',
      base: 'a'.repeat(40), head: 'b'.repeat(40), checker: 'c'.repeat(40),
      shard: 0, shards: 1, repair: false,
    },
  }
  for (const status of [400, 403, 409, 503]) {
    const body = { error: `landing request ${payload.check.request_id}; fixture disposition` }
    let calls = 0
    const daemon = createDaemonMachineClient({
      origin: 'http://127.0.0.1:7777', headers: { 'x-team-machine-cloud-writer': 'fixture' },
      capabilityAuthority: { async mint() { throw new Error('unexpected capability request') } },
      fetch: (async (url: unknown, init?: RequestInit) => {
        calls++
        expect(String(url)).toBe('http://127.0.0.1:7777/api/machines/machine-1/landing-check')
        expect(new Headers(init?.headers).get('x-team-machine-cloud-device')).toBe('machine-source')
        expect(JSON.parse(String(init?.body))).toEqual(payload)
        return Response.json(body, { status })
      }) as typeof fetch,
    })
    const command = encryptCloudCommand({
      networkID: 'network-1', machineID: 'machine-1', requestingDeviceID: 'machine-source',
      epoch: 1, contentKey, issuedAtMs: Date.now(), lifetimeMs: 60_000,
      commandID: `landing-${status}`, sessionID: null, kind: 'landing-check', payload,
      randomBytes: (length) => new Uint8Array(length).fill(13),
    })
    const acks: CloudCommandAcknowledgementV1[] = []
    const processor = createCloudCommandProcessor({
      networkID: 'network-1', machineID: 'machine-1', epoch: 1, contentKey, daemon,
      applied: { get() { return undefined }, async ensureCapacity() {}, async mark() {} },
      randomBytes: (length) => new Uint8Array(length).fill(14),
      async acknowledge(ack) { acks.push(ack) },
    })
    await processor.apply({ requesting_device_id: 'machine-source', envelope: command })
    expect(calls).toBe(1)
    expect(acks[0].status).toBe('applied')
    expect(decryptCloudCommandResult({ envelope: acks[0].result!, contentKey })).toEqual({
      daemon_error: { status, body },
    })
    await processor.apply({ requesting_device_id: 'wrong-source', envelope: command })
    expect(acks[1].status).toBe('failed')
    expect(calls).toBe(1)
  }
})

test('landing check unreadable and missing receipts stay unresolved', async () => {
  for (const [status, body] of [[503, '{'], [200, '{'], [200, '{}']] as const) {
    const daemon = createDaemonMachineClient({
      origin: 'http://127.0.0.1:7777', headers: {},
      capabilityAuthority: { async mint() { throw new Error('unexpected capability request') } },
      fetch: Object.assign(async () => new Response(body, { status }), {
        preconnect: fetch.preconnect,
      }),
    })
    await expect(daemon.applyCommand(commandEnvelope('landing-check', null), {
      operation: 'cancel', project_id: 'proj-target',
      request_id: '00000000-0000-0000-0000-000000000001',
    }, 'machine-source')).rejects.toMatchObject({ constructor: { name: 'RetryCloudCommandError' } })
  }
})

test('respawn keeps an unconfirmed outcome after an unreadable success and acknowledges a definite refusal', async () => {
  const run = async (reply: Response) => {
    const acknowledgements: CloudCommandAcknowledgementV1[] = []
    const processor = createCloudCommandProcessor({
      networkID: 'network-1', machineID: 'machine-1', epoch: 1, contentKey,
      daemon: createDaemonMachineClient({
        origin: 'http://fixture.invalid', headers: {},
        capabilityAuthority: { async mint() { throw new Error('unexpected mint') } },
        fetch: (async () => reply) as unknown as typeof fetch,
      }),
      applied: { get() { return undefined }, async ensureCapacity() {}, async mark() {} },
      randomBytes: (length) => new Uint8Array(length).fill(7),
      async acknowledge(ack) { acknowledgements.push(ack) },
    })
    const outcome = processor
      .apply({ requesting_device_id: 'device-1', envelope: commandEnvelope('respawn', 'session-live', { resume: false }) })
      .then(() => 'settled', (error) => error.constructor.name)
    return { acknowledgements, outcome: await outcome }
  }
  const unreadable = await run(new Response('{', { status: 200 }))
  expect(unreadable.outcome).toBe('RetryCloudCommandError')
  expect(unreadable.acknowledgements).toEqual([])
  const refused = await run(Response.json({ error: 'no such session' }, { status: 404 }))
  expect(refused.outcome).toBe('settled')
  expect(refused.acknowledgements.map((ack) => ack.status)).toEqual(['failed'])
})
