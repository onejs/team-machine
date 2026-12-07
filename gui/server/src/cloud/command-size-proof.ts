import assert from 'node:assert/strict'

import { installHttpPullTransport } from 'limesync/client'
import { createEncryptedColumnCodec } from 'limesync/encryption'
import { Zero } from 'limesync/zero'

import { CLOUD_COMMAND_SUITE, parseCloudCommandEnvelope } from '../../../features/tm/cloud/controlProtocol'
import { commandBodyDigest, createCloudCommandBodies, withCloudCommandBodies } from '../../../features/tm/cloud/commandBodies'
import { decryptCloudCommand, encryptCloudCommand } from '../../../features/tm/encryption/commandEnvelope'
import { teamMachineZeroSchema } from '../../../features/tm/zeroSchema'
import { startIsolatedEdge } from './isolated-edge'
import { CLOUD_WRITER_ROLE, createCloudMutators } from './mutators'
import { createTeamMachineCloudManifest } from './schema'

// synthetic inputs and an isolated worker only; no installed writer state is read.
const networkID = `command-size-${crypto.randomUUID()}`
const deviceID = 'size-proof-device'
const token = crypto.randomUUID()
const contentKey = new Uint8Array(32).fill(7)
const codec = createEncryptedColumnCodec({
  manifest: createTeamMachineCloudManifest(networkID),
  keyring: {
    current: async () => ({ epoch: 1, key: contentKey }),
    get: async () => contentKey,
  },
})
const base = {
  version: 1 as const,
  suite: CLOUD_COMMAND_SUITE,
  network_id: networkID,
  epoch: 1,
  issued_at_ms: Date.now(),
  expires_at_ms: Date.now() + 60_000,
  command_id: 'size-proof-command',
  requesting_device_id: deviceID,
  machine_id: 'size-proof-target',
  session_id: null,
  kind: 'spawn' as const,
  nonce: 'A'.repeat(32),
}
const observedSize = parseCloudCommandEnvelope({ ...base, ciphertext: 'A'.repeat(1_276_268) })
const small = parseCloudCommandEnvelope({ ...base, ciphertext: 'A'.repeat(128) })
assert.throws(() => parseCloudCommandEnvelope({ ...observedSize, kind: 'send' }))
const push = (envelope: typeof observedSize) => ({
  clientGroupID: 'size-proof-group',
  pushVersion: 1,
  schemaVersion: 'size-proof',
  mutations: [{
    type: 'custom', clientID: 'size-proof-client', id: 1,
    name: 'cloud_command.enqueue', args: [envelope], timestamp: Date.now(),
  }],
})
const mutators = createCloudMutators({ networkID, codecID: codec.compatibilityID })
const connect = (origin: string) => new Zero({
  server: origin,
  auth: token,
  userID: deviceID,
  schema: teamMachineZeroSchema,
  kvStore: 'mem',
  mutators,
  context: { role: CLOUD_WRITER_ROLE, sourceID: deviceID, networkID },
})
const observations: Record<string, unknown>[] = []

for (const [name, envelope, expected] of [
  ['observed-size', observedSize, 'failure'],
  ['small-control', small, 'push'],
] as const) {
  const origin = `https://${name}.command-size.invalid`
  let pushCalls = 0
  let finish!: (event: { type: string; reason?: string }) => void
  const complete = new Promise<{ type: string; reason?: string }>((resolve) => { finish = resolve })
  const transport = installHttpPullTransport({
    origin,
    payloadCodec: codec,
    lifecycle(event) { if (event.type === expected) finish(event) },
    fetch: Object.assign(async (input: Parameters<typeof fetch>[0], init?: Parameters<typeof fetch>[1]) => {
      const path = new URL(String(input)).pathname
      if (path === '/pull') return Response.json({ cookie: 0, lastMutationIDChanges: {}, rowsPatch: [{ op: 'clear' }] })
      assert.equal(path, '/push')
      pushCalls++
      const body = JSON.parse(String(init?.body))
      return Response.json({ pushResponse: { mutations: body.mutations.map((mutation: { clientID: string; id: number }) => ({
        id: { clientID: mutation.clientID, id: mutation.id }, result: {},
      })) } })
    }, { preconnect: fetch.preconnect }),
  })
  const zero = connect(origin)
  let timer: ReturnType<typeof setTimeout> | undefined
  try {
    const mutation = zero.mutate(mutators.cloud_command.enqueue(envelope))
    void mutation.server.catch(() => {})
    await mutation.client
    const event = await Promise.race([
      complete,
      new Promise<never>((_, reject) => { timer = setTimeout(() => reject(new Error('transport event absent')), 3_000) }),
    ])
    assert.equal(pushCalls, name === 'observed-size' ? 0 : 1)
    if (name === 'observed-size') {
      assert.match(event.reason ?? '', /request exceeded 1048576 bytes/)
    } else {
      assert.equal((await mutation.server).type, 'success')
    }
    observations.push({ layer: 'client', name, protocolAccepted: true, event: event.type, pushCalls, reason: event.reason })
  } finally {
    clearTimeout(timer)
    await zero.close()
    transport.uninstall()
  }
}

const devices = [{ token, networkID, deviceID, role: 'device' as const }]
const receiver = await startIsolatedEdge({ networkID, devices })
try {
  const response = await receiver.realFetch(`${receiver.origin}/push`, {
    method: 'POST',
    headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' },
    body: JSON.stringify(push(observedSize)),
  })
  assert.equal(response.status, 413)
  assert.deepEqual(await response.json(), { error: 'request body exceeded 1048576 bytes' })
  observations.push({ layer: 'receiver', requestBytes: Buffer.byteLength(JSON.stringify(push(observedSize))), status: response.status })
} finally {
  await receiver.stop()
}

// the rejected streaming request and the SQL cell probe have independent fixtures.
const edge = await startIsolatedEdge({ networkID, devices })
try {
  const payload = {
    cwd: '/tmp/size-proof-fixture', command: ['/bin/true'],
    carried_files: Array.from({ length: 8 }, (_, index) => ({
      relative_path: `briefs/${index}.md`,
      content_base64: Buffer.alloc(256 * 1024, index).toString('base64'),
    })),
  }
  const fullSpawn = encryptCloudCommand({
    networkID, epoch: 1, contentKey, issuedAtMs: Date.now(), lifetimeMs: 60_000,
    commandID: 'size-proof-full-spawn', requestingDeviceID: deviceID,
    machineID: base.machine_id, sessionID: null, kind: 'spawn', payload,
    randomBytes: (length) => new Uint8Array(length).fill(9),
  })
  assert.throws(() => encryptCloudCommand({
    networkID, epoch: 1, contentKey, issuedAtMs: Date.now(), lifetimeMs: 60_000,
    commandID: 'size-proof-send', requestingDeviceID: deviceID,
    machineID: base.machine_id, sessionID: null, kind: 'send', payload,
    randomBytes: (length) => new Uint8Array(length).fill(9),
  }), /payload is too large/)

  // bypass HTTP admission to isolate the storage bound a larger HTTP budget cannot fix.
  // construct the values inside SQLite so its cell bound is independent of HTTP body admission.
  const [control] = await edge.adminSQL('SELECT length(hex(zeroblob(?))) AS bytes', [observedSize.ciphertext.length / 2])
  assert.equal(control?.bytes, observedSize.ciphertext.length)
  await assert.rejects(
    edge.adminSQL('SELECT length(hex(zeroblob(?))) AS bytes', [Math.ceil(Buffer.byteLength(JSON.stringify(fullSpawn)) / 2)]),
    /SQLITE_TOOBIG/,
  )
  observations.push({
    layer: 'storage', supportedEightFileSpawn: true,
    payloadBytes: Buffer.byteLength(JSON.stringify(payload)),
    envelopeBytes: Buffer.byteLength(JSON.stringify(fullSpawn)),
    observedSizeControlBytes: control?.bytes, fullSpawnError: 'SQLITE_TOOBIG',
  })
  const preflight = await edge.realFetch(`${edge.origin}/command-bodies/command/${'a'.repeat(64)}`, {
    method: 'OPTIONS', headers: { origin: 'https://device.invalid', 'access-control-request-method': 'PUT', 'access-control-request-headers': 'authorization,content-type' },
  })
  assert.equal(preflight.status, 204)
  assert.equal(preflight.headers.get('access-control-allow-origin'), '*')
  assert.match(preflight.headers.get('access-control-allow-methods') ?? '', /PUT/)
  const bodies = createCloudCommandBodies({ origin: edge.origin, authorization: () => ({ auth: token }) })
  const bodyCodec = withCloudCommandBodies(codec, bodies)
  let pushBytes = 0
  const pushedIDs: number[] = []
  const failed = Promise.withResolvers<never>()
  const transport = installHttpPullTransport({
    origin: edge.origin,
    payloadCodec: bodyCodec,
    lifecycle(event) {
      if (event.type === 'failure') failed.reject(new Error(`R2 transport failure: ${event.reason}`))
    },
    fetch: Object.assign(async (input: Parameters<typeof fetch>[0], init?: Parameters<typeof fetch>[1]) => {
      const headers = new Headers(init?.headers)
      headers.set('authorization', `Bearer ${token}`)
      if (new URL(String(input)).pathname.endsWith('/push')) {
        const body = String(init?.body)
        pushBytes = Math.max(pushBytes, Buffer.byteLength(body))
        assert.ok(pushBytes < 4096)
        const { mutations } = JSON.parse(body) as { mutations: Array<{ id: number }> }
        pushedIDs.push(...mutations.map(({ id }) => id))
      }
      return edge.realFetch(input, { ...init, headers })
    }, { preconnect: fetch.preconnect }),
  })
  const zero = connect(edge.origin)
  let timer: ReturnType<typeof setTimeout> | undefined
  try {
    const first = zero.mutate(mutators.cloud_command.enqueue(observedSize))
    const second = zero.mutate(mutators.cloud_command.enqueue(fullSpawn))
    const results = await Promise.race([
      Promise.all([first.server, second.server]),
      failed.promise,
      new Promise<never>((_, reject) => { timer = setTimeout(() => reject(new Error('R2-backed push absent')), 3_000) }),
    ])
    assert.deepEqual(results.map((result) => result.type), ['success', 'success'])
    assert.deepEqual(pushedIDs, [1, 2])
    const pending = {
      ...push(fullSpawn),
      clientGroupID: await zero.clientGroupID,
    }
    const rows = await edge.adminSQL('SELECT command_id, envelope FROM cloud_command ORDER BY command_id')
    assert.equal(rows.length, 2)
    const row = rows.find((row) => row.command_id === fullSpawn.command_id)!
    const reference = JSON.parse(String(row.envelope))
    assert.ok(Buffer.byteLength(String(row.envelope)) < 4096)
    assert.equal(reference.ciphertext, undefined)
    const loaded = await bodies.loadCommand(reference)
    assert.deepEqual(decryptCloudCommand({ envelope: loaded, contentKey }), payload)
    assert.deepEqual(loaded, fullSpawn)
    let uploads = 0
    const refusing = withCloudCommandBodies(codec, createCloudCommandBodies({
      origin: edge.origin, authorization: () => ({ auth: token }),
      fetch: async () => { uploads++; throw new Error('unsupported body must not upload') },
    }))
    await assert.rejects(refusing.encodePush(push({ ...observedSize, kind: 'send' })), /invalid encrypted command/)
    assert.equal(uploads, 0)
    const unsupportedSend = { ...observedSize, kind: 'send' as const }
    // hash the invalid bytes directly so the real receiver, not the client parser, rejects them.
    const unsupportedBody = JSON.stringify(unsupportedSend)
    const unsupportedDigest = commandBodyDigest(new TextEncoder().encode(unsupportedBody))
    const denied = await edge.realFetch(`${edge.origin}/command-bodies/command/${unsupportedDigest}`, {
      method: 'PUT', headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' },
      body: unsupportedBody,
    })
    assert.equal(denied.status, 400)
    assert.deepEqual(await denied.json(), { error: 'invalid encrypted command envelope' })
    const notStored = await edge.realFetch(`${edge.origin}/command-bodies/command/${unsupportedDigest}`, {
      headers: { authorization: `Bearer ${token}` },
    })
    assert.equal(notStored.status, 404)
    await notStored.body?.cancel()
    const maximum = encryptCloudCommand({
      networkID, epoch: 1, contentKey, issuedAtMs: Date.now(), lifetimeMs: 60_000,
      commandID: 'maximum-spawn', requestingDeviceID: deviceID, machineID: base.machine_id,
      sessionID: null, kind: 'spawn', payload: { text: 'm'.repeat(4 * 1024 * 1024 - 11) },
      randomBytes: (length) => new Uint8Array(length).fill(3),
    })
    const maximumLoaded = await bodies.loadCommand(await bodies.storeCommand(maximum))
    assert.deepEqual(maximumLoaded, maximum)
    assert.deepEqual(decryptCloudCommand({ envelope: maximumLoaded, contentKey }), { text: 'm'.repeat(4 * 1024 * 1024 - 11) })
    const beforeRefusals = await edge.adminSQL('SELECT * FROM cloud_command ORDER BY command_id')
    const postReference = (value: unknown, id: number) => edge.realFetch(`${edge.origin}/push`, {
      method: 'POST', headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' },
      body: JSON.stringify({ ...pending, mutations: [{ ...pending.mutations[0], clientID: zero.clientID, id, args: [value] }] }),
    })
    const assertRefused = async (response: Response, id: number) => {
      // invalid references consume their mutation ids with an application refusal.
      assert.equal(response.status, 200)
      const receipt = await response.json()
      assert.deepEqual(receipt.pushResponse.mutations, [{
        id: { clientID: zero.clientID, id },
        result: { error: 'app', message: 'cloud command is invalid or exceeds the preparation format size limit' },
      }])
      // no pending command or execution acknowledgement can be created by the refusal.
      assert.deepEqual(await edge.adminSQL('SELECT * FROM cloud_command ORDER BY command_id'), beforeRefusals)
      const replay = await postReference(reference, id)
      assert.equal(replay.status, 200)
      const replayReceipt = await replay.json()
      assert.deepEqual(replayReceipt.pushResponse.mutations, [{
        id: { clientID: zero.clientID, id },
        result: {
          error: 'alreadyProcessed',
          details: `Ignoring mutation from ${zero.clientID} with ID ${id} as it was already processed. Expected: ${id + 1}`,
        },
      }])
      assert.deepEqual(await edge.adminSQL('SELECT * FROM cloud_command ORDER BY command_id'), beforeRefusals)
      return receipt.pushResponse.mutations[0].result
    }
    const absent = { ...reference, command_id: 'absent-body', body: 'f'.repeat(64) }
    const missing = await postReference(absent, 3)
    const missingResult = await assertRefused(missing, 3)
    const forged = await postReference({ ...reference, command_id: 'forged-header' }, 4)
    const forgedResult = await assertRefused(forged, 4)
    observations.push({ layer: 'r2-delivery', supportedSpawnDelivery: true, alreadyDurableSize: 1_276_268,
      fullSpawnEnvelopeBytes: Buffer.byteLength(JSON.stringify(fullSpawn)), zeroPushBytes: pushBytes,
      receiverRows: rows.length, decrypted: true, maximumEnvelopeBytes: Buffer.byteLength(JSON.stringify(maximum)), unsupportedSendUploads: uploads, unsupportedSendReceiverStatus: denied.status, missingBodyStatus: missing.status, missingBodyResult: missingResult, forgedHeaderStatus: forged.status, forgedHeaderResult: forgedResult, refusalRowsUnchanged: true, refusalMutationIDsConsumed: true, browserPreflightStatus: preflight.status })
  } finally {
    clearTimeout(timer)
    await zero.close()
    transport.uninstall()
  }
  console.log(JSON.stringify({ supportedSpawnDelivery: true, observations }, null, 2))
} finally {
  await edge.stop()
}
