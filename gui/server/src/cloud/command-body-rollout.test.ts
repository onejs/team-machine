import { expect, test } from 'bun:test'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { commandBodyMaxBytes, commandBodyReference, createCloudCommandBodies } from '../../../features/tm/cloud/commandBodies'
import { encryptCloudCommand, encryptCloudCommandResult } from '../../../features/tm/encryption/commandEnvelope'
import { parseCloudCommandEnvelope } from '../../../features/tm/cloud/controlProtocol'
import { startIsolatedEdge } from './isolated-edge'

const networkID = `rollout-${crypto.randomUUID()}`
const deviceID = 'phone-1'
const machineID = 'machine-1'
const deviceToken = `device-${crypto.randomUUID()}-${crypto.randomUUID()}`
const machineToken = `machine-${crypto.randomUUID()}-${crypto.randomUUID()}`
const contentKey = new Uint8Array(32).fill(7)
const devices = [
  { token: deviceToken, networkID, deviceID, role: 'device' as const },
  { token: machineToken, networkID, deviceID: machineID, sourceID: machineID, codecID: `orez-e1:${networkID}:agentbus-cloud-v1`, role: 'machine-writer' as const },
]
function envelope(commandID: string, text = `accepted-${commandID}`, kind: 'send' | 'spawn' = 'send') {
  return encryptCloudCommand({ networkID, epoch: 1, contentKey, commandID,
    issuedAtMs: Date.now(), lifetimeMs: 60000, requestingDeviceID: deviceID,
    machineID, sessionID: kind === 'spawn' ? null : 's1', kind,
    payload: kind === 'spawn' ? { cwd: '/tmp', command: ['/bin/true'], carried_files: [{ relative_path: 'fixture.txt', content_base64: text }] } : { text },
    randomBytes: length => new Uint8Array(length).fill(3),
  })
}
function push(value: unknown, id: number, name = 'cloud_command.enqueue', writer = false) {
  const sender = writer ? 'machine-writer' : 'device'
  return { clientGroupID: `old-installed-${sender}-group`, pushVersion: 1, schemaVersion: 'old-installed',
    mutations: [{ type: 'custom', clientID: `old-installed-${sender}-client`, id, name, args: [value], timestamp: Date.now() }] }
}

test('prepare Worker preserves old daemons; activation migrates accepted commands and results without losing identity', async () => {
  const stateDirectory = await mkdtemp(join(tmpdir(), 'tm-command-rollout-'))
  const adminKey = `admin-${crypto.randomUUID()}-${crypto.randomUUID()}`
  let edge = await startIsolatedEdge({ networkID, devices, adminKey, stateDirectory, commandStorageFormat: 'inline' })
  const send = async (value: unknown, id: number, name?: string, token = deviceToken, expectedError?: string) => {
    const response = await fetch(`${edge.origin}/push`, { method: 'POST', headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' }, body: JSON.stringify(push(value, id, name, token === machineToken)) })
    const result = await response.json() as any
    expect(response.status).toBe(200)
    if (expectedError) expect(result.pushResponse.mutations[0].result).toMatchObject({ error: expectedError })
    else expect(result.pushResponse.mutations[0].result).toEqual({})
  }
  try {
    const old = envelope('command-old')
    await send(Object.fromEntries(Object.entries(old).reverse()), 1)
    let rows = await edge.adminSQL('SELECT * FROM cloud_command ORDER BY command_id')
    expect(rows).toHaveLength(1)
    expect(parseCloudCommandEnvelope(JSON.parse(rows[0]!.envelope as string))).toEqual(old)
    const bodies = () => createCloudCommandBodies({ origin: edge.origin, authorization: () => ({ auth: deviceToken }) })
    expect(await bodies().loadCommand(JSON.parse(rows[0]!.envelope as string))).toEqual(old)
    const newer = envelope('command-new')
    const ref = await bodies().storeCommand(newer)
    await send(ref, 2)
    rows = await edge.adminSQL('SELECT * FROM cloud_command ORDER BY command_id')
    expect(rows).toHaveLength(2)
    expect(rows.map(row => parseCloudCommandEnvelope(JSON.parse(row.envelope as string)).command_id)).toEqual(['command-new', 'command-old'])
    const oversized = await bodies().storeCommand(envelope('too-wide-for-preparation', 'x'.repeat(2 * 1024 * 1024), 'spawn'))
    await send(oversized, 3, undefined, deviceToken, 'app')
    await send(null, 4, undefined, deviceToken, 'app')
    // application refusals consume mutation ids, so the queue can still drain.
    await send(old, 5)
    expect(await edge.adminSQL('SELECT * FROM cloud_command ORDER BY command_id')).toEqual(rows)
    const result = encryptCloudCommandResult({ networkID, epoch: 1, contentKey, commandID: old.command_id, machineID, recipientDeviceID: deviceID, payload: { preserved: true }, randomBytes: length => new Uint8Array(length).fill(4) })
    const acknowledgement = { version: 1, command_id: old.command_id, status: 'applied', result }
    await send(acknowledgement, 1, 'cloud_command.acknowledge', machineToken)
    const before = await edge.adminSQL('SELECT * FROM cloud_command ORDER BY command_id')
    expect(JSON.parse(before[1]!.acknowledgement as string)).toEqual(acknowledgement)
    const oldReference = commandBodyReference(old)
    await send(oldReference, 2, 'cloud_command.convert', machineToken)
    expect(await edge.adminSQL('SELECT * FROM cloud_command ORDER BY command_id')).toEqual(before)
    // replacing the Worker generation retains the same owned SQLite and R2 state.
    await edge.stop()
    edge = await startIsolatedEdge({ networkID, devices, adminKey, stateDirectory, commandStorageFormat: 'reference' })
    // fresh mutation ids exercise idempotency while stored rows remain inline.
    await send(old, 6)
    await send({ ...acknowledgement, result: Object.fromEntries(Object.entries(result).reverse()) }, 3, 'cloud_command.acknowledge', machineToken)
    expect(await edge.adminSQL('SELECT * FROM cloud_command ORDER BY command_id')).toEqual(before)
    const pull = async (cookie: number | null, subscribe = false) => {
      const response = await fetch(`${edge.origin}/pull`, { method: 'POST', headers: { authorization: `Bearer ${deviceToken}`, 'content-type': 'application/json' }, body: JSON.stringify({
        clientID: 'migration-reader', clientGroupID: 'migration-reader-group', cookie,
        ...(subscribe ? { queries: { version: 1, baseVersion: 0, patch: [{ op: 'put', hash: 'retained-command', name: 'cloudCommand.cloudCommandByDevice', args: [{ command_id: old.command_id, requesting_device_id: deviceID }] }] } } : {}),
      }) })
      expect(response.status).toBe(200)
      return await response.json() as any
    }
    const initialPull = await pull(null, true)
    expect(initialPull.rowsPatch).toContainEqual(expect.objectContaining({ op: 'put', value: expect.objectContaining({ command_id: old.command_id, envelope: old }) }))
    const ledgerBefore = await edge.adminSQL('SELECT endVersion, pending, captureMode FROM _zsync_log_segments ORDER BY startVersion DESC LIMIT 1')
    await send(Object.fromEntries(Object.entries(oldReference).reverse()), 4, 'cloud_command.convert', machineToken)
    await send(ref, 5, 'cloud_command.convert', machineToken)
    const ledgerAfter = await edge.adminSQL('SELECT endVersion, pending, captureMode FROM _zsync_log_segments ORDER BY startVersion DESC LIMIT 1')
    expect(ledgerAfter[0]!.pending).toBe('[]')
    expect(ledgerAfter[0]!.captureMode).toBe(0)
    expect(Number(ledgerAfter[0]!.endVersion)).toBeGreaterThan(Number(ledgerBefore[0]!.endVersion))
    const after = await edge.adminSQL('SELECT * FROM cloud_command ORDER BY command_id')
    expect(after).toHaveLength(before.length)
    const migratedPull = await pull(initialPull.cookie)
    expect(migratedPull.rowsPatch).toContainEqual(expect.objectContaining({ op: 'put', value: expect.objectContaining({ command_id: old.command_id, envelope: JSON.parse(after[1]!.envelope as string) }) }))
    for (let index = 0; index < before.length; index++) {
      const { envelope: previousEnvelope, acknowledgement: previousAck, ...previousMetadata } = before[index]!
      const { envelope: nextEnvelope, acknowledgement: nextAck, ...nextMetadata } = after[index]!
      expect(nextMetadata).toEqual(previousMetadata)
      expect(await bodies().loadCommand(JSON.parse(nextEnvelope as string))).toEqual(JSON.parse(previousEnvelope as string))
      if (previousAck !== null) expect(await bodies().loadAcknowledgement(JSON.parse(nextAck as string))).toEqual(JSON.parse(previousAck as string))
    }
    // old senders remain accepted after activation; receivers were updated first.
    const late = envelope('command-late')
    await send(late, 7)
    const lateRows = await edge.adminSQL('SELECT envelope FROM cloud_command WHERE command_id = ?', [late.command_id])
    expect(JSON.parse(lateRows[0]!.envelope as string)).not.toHaveProperty('ciphertext')
    expect(await bodies().loadCommand(JSON.parse(lateRows[0]!.envelope as string))).toEqual(late)
    // replaying the old mutation cannot alter the already accepted command.
    await send(old, 1, undefined, deviceToken, 'alreadyProcessed')
    expect(await edge.adminSQL('SELECT * FROM cloud_command WHERE command_id = ?', [old.command_id])).toEqual([after[1]!])
  } finally {
    await edge.stop()
    await rm(stateDirectory, { recursive: true, force: true })
  }
}, 30000)

import { CommandBodyStorageError, normalizeCommandPush } from './command-bodies'

test('an object storage outage leaves the sender mutation pending for recovery', async () => {
  const message = push(envelope('storage-outage'), 1)
  const before = structuredClone(message)
  const bucket = { head: async () => { throw new Error('storage unavailable') } } as unknown as R2Bucket
  await expect(normalizeCommandPush(message, { networkID, deviceID, role: 'device' }, bucket, 'reference')).rejects.toBeInstanceOf(CommandBodyStorageError)
  expect(message).toEqual(before)
})

for (const kind of ['command', 'result'] as const) {
  test(`an interrupted ${kind} storage stream preserves the mutation until the same body recovers`, async () => {
    const command = envelope(`stream-${kind}`)
    const sealed = kind === 'command' ? command : encryptCloudCommandResult({
      networkID, epoch: 1, contentKey, commandID: command.command_id, machineID,
      recipientDeviceID: deviceID, payload: { preserved: true },
      randomBytes: length => new Uint8Array(length).fill(4),
    })
    const reference = commandBodyReference(sealed)
    const name = kind === 'command' ? 'cloud_command.enqueue' : 'cloud_command.acknowledge'
    const value = kind === 'command' ? reference : {
      version: 1, command_id: command.command_id, status: 'applied', result: reference,
    }
    const claims = kind === 'command'
      ? { networkID, deviceID, role: 'device' }
      : { networkID, deviceID: machineID, sourceID: machineID, role: 'machine-writer' }
    const message = push(value, 17, name, kind === 'result')
    const before = structuredClone(message)
    const bytes = new TextEncoder().encode(JSON.stringify(sealed))
    let interrupted = true
    const bucket = {
      get: async () => {
        let reads = 0
        return { body: new ReadableStream<Uint8Array>({
          pull(controller) {
            if (reads++ === 0) controller.enqueue(bytes.slice(0, 16))
            else if (interrupted) controller.error(new Error('temporary R2 body stream interruption'))
            else { controller.enqueue(bytes.slice(16)); controller.close() }
          },
        }) }
      },
    } as unknown as R2Bucket
    await expect(normalizeCommandPush(message, claims, bucket, 'inline')).rejects.toBeInstanceOf(CommandBodyStorageError)
    expect(message).toEqual(before)
    interrupted = false
    await normalizeCommandPush(message, claims, bucket, 'inline')
    expect(message).toEqual({ ...before, mutations: [{ ...before.mutations[0], args: [
      kind === 'command' ? sealed : { ...value, result: sealed },
    ] }] })
  })
}

test('corrupt or oversized stored bodies remain drainable application refusals', async () => {
  const command = envelope('invalid-stored-body')
  for (const bytes of [new Uint8Array([0]), new Uint8Array(commandBodyMaxBytes('command') + 1)]) {
    const message = push(commandBodyReference(command), 23)
    const before = structuredClone(message.mutations[0])
    const bucket = { get: async () => ({ body: new Response(bytes).body }) } as unknown as R2Bucket
    await normalizeCommandPush(message, { networkID, deviceID, role: 'device' }, bucket, 'inline')
    expect(message.mutations[0]).toEqual({ ...before, name: 'cloud_command.reject', args: [] })
  }
})
