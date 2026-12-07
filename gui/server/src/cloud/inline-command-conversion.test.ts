import { expect, test } from 'bun:test'
import { Database, type SQLQueryBindings } from 'bun:sqlite'

import {
  commandBodyDigest,
  commandBodyReference,
  createCloudCommandBodies,
  decodeCommandBody,
} from '../../../features/tm/cloud/commandBodies'
import type { CloudCommandAcknowledgementV1 } from '../../../features/tm/cloud/controlProtocol'
import { decryptCloudCommand, decryptCloudCommandResult, encryptCloudCommand, encryptCloudCommandResult } from '../../../features/tm/encryption/commandEnvelope'
import { decodeBase64URL, encodeBase64URL } from '../../../features/tm/encryption/encoding'
import type { CloudCommandRow } from '../../../features/tm/zeroSchema'
import { startCloudCommandSubscription } from './command-subscription'
import { serveCommandBody, storeCommandBody, loadStoredCommandBody } from './command-bodies'
import { createTeamMachineCloudEdgeMutators } from './edge-mutators'
import { initializeCloudSpendGuard } from './spend-guard'
import { createInlineCommandConversion } from './inline-command-conversion'
import { createCloudCommandProcessor } from './machine-control'

const key = new Uint8Array(32).fill(7)
const claims = { networkID: 'net', deviceID: 'machine-a', sourceID: 'machine-a', role: 'machine-writer' }

function seal(id: string, expired = false, requester = 'machine-a') {
  return encryptCloudCommand({
    networkID: 'net', epoch: 1, contentKey: key,
    issuedAtMs: expired ? 1 : Date.now(), lifetimeMs: 60_000, commandID: id,
    requestingDeviceID: requester, machineID: 'machine-a', sessionID: 'session-a',
    kind: 'stop', payload: { reason: id },
    randomBytes: (n) => new Uint8Array(n).fill(id === 'old' ? 1 : 2),
  })
}

async function run(options: { old: unknown; writeFailures?: number; recover?: boolean; wrongOwner?: boolean; corruptBody?: boolean; reorderProjection?: boolean }) {
  let writeFailures = options.writeFailures ?? 0
  const objects = new Map<string, { bytes: Uint8Array; meta: any }>()
  const events: string[] = []
  const bucket = {
    head: async (k: string) => objects.get(k) ? { customMetadata: objects.get(k)!.meta.customMetadata } : null,
    put: async (k: string, bytes: string | Uint8Array, meta: any) => {
      events.push('write')
      if (writeFailures > 0 && k.endsWith(commandBodyReference(options.old as ReturnType<typeof seal>).body) && writeFailures-- > 0) throw new Error('temporary R2 write outage')
      objects.set(k, { bytes: typeof bytes === 'string' ? new TextEncoder().encode(bytes) : new Uint8Array(bytes), meta })
      return { customMetadata: meta.customMetadata }
    },
    get: async (k: string) => {
      events.push('read')
      const o = objects.get(k)
      return o ? { customMetadata: o.meta.customMetadata, body: new Response((options.corruptBody ? new Uint8Array([0]) : new Uint8Array(o.bytes)).buffer).body } : null
    },
  } as never
  const bodies = createCloudCommandBodies({
    origin: 'https://edge.test/net',
    authorization: () => ({ auth: 'fixture' }),
    fetch: async (url, init) => serveCommandBody(new Request(url, init), bucket, claims, 'net'),
  })
  const fresh = seal('fresh')
  const rows: { -readonly [K in keyof CloudCommandRow]: CloudCommandRow[K] }[] = [
    { command_id: 'old', machine_id: 'machine-a', session_id: 'session-a', kind: 'stop', requesting_device_id: (options.old as ReturnType<typeof seal>).requesting_device_id, state: 'pending', created_at_ms: 1, acknowledged_at_ms: null, acknowledgement: null, envelope: options.old as never },
    { command_id: 'fresh', machine_id: 'machine-a', session_id: 'session-a', kind: 'stop', requesting_device_id: 'machine-a', state: 'pending', created_at_ms: 2, acknowledged_at_ms: null, acknowledgement: null, envelope: await bodies.storeCommand(fresh) },
  ]
  const applied: string[] = []
  const acks: CloudCommandAcknowledgementV1[] = []
  const errors: string[] = []
  const converted: unknown[] = []
  const database = new Database(':memory:', { strict: true })
  const direct = {
    exec(statement: string, params: readonly unknown[] = []) { return { changes: database.run(statement, [...params] as SQLQueryBindings[]).changes } },
    query<Row extends Record<string, unknown>>(statement: string, params: readonly unknown[] = []) { return database.query(statement).all(...params as SQLQueryBindings[]) as Row[] },
  }
  initializeCloudSpendGuard(direct)
  const sql = {
    async exec(statement: string, params: readonly unknown[] = []) { return direct.exec(statement, params) },
    async query<Row extends Record<string, unknown>>(statement: string, params: readonly unknown[] = []) { return direct.query<Row>(statement, params) },
  }
  const edgeMutators = createTeamMachineCloudEdgeMutators({
    storageFormat: () => 'reference',
    storeCommandBody: envelope => storeCommandBody(bucket, 'command', envelope),
    readCommandBody: async (reference) => await loadStoredCommandBody(bucket, 'command', reference) as ReturnType<typeof seal>,
  })
  const acknowledge = async (a: CloudCommandAcknowledgementV1) => {
    acks.push(a)
    rows.find((r) => r.command_id === a.command_id)!.state = a.status
  }
  const processor = createCloudCommandProcessor({
    networkID: 'net', machineID: 'machine-a', epoch: 1, contentKey: key,
    daemon: {
      applyCommand: async (envelope, _payload) => {
        expect(decryptCloudCommand({ envelope, contentKey: key })).toEqual({ reason: envelope.command_id })
        applied.push(envelope.command_id)
      },
    },
    applied: { get: () => undefined, ensureCapacity: async () => {}, mark: async () => {} },
    randomBytes: (n) => new Uint8Array(n),
    acknowledge,
  })
  const conversion = createInlineCommandConversion({
    bodies,
    convert: async (reference) => {
      await edgeMutators['cloud_command.convert']({
        args: reference,
        ctx: { claims: { ...claims, ...(options.wrongOwner ? { sourceID: 'other-machine' } : {}), userID: claims.deviceID } },
        tx: {
          run: async () => rows.find((row) => row.command_id === reference.command_id),
          dbTransaction: { wrappedTransaction: sql },
          mutate: { cloud_command: { update: async (value: Record<string, unknown>) => {
            events.push('convert')
            converted.push(reference)
            Object.assign(rows.find(row => row.command_id === reference.command_id)!, value)
          } } },
        },
      } as never)
    },
    acknowledge,
  })
  const timers: Array<() => void> = []
  const subscription = startCloudCommandSubscription({
    view: { data: rows, addListener: () => () => {}, destroy() {} },
    processor: {
      async apply(item) {
        const projected = options.reorderProjection
          ? Object.fromEntries(Object.entries(item.envelope).reverse())
          : item.envelope
        const envelope = await conversion.load(projected)
        if (envelope) await processor.apply({ ...item, envelope })
      },
    },
    onError: (e) => errors.push(String(e)),
    setTimer: ((cb: () => void) => (timers.push(cb), 0)) as never,
    clearTimer: (() => {}) as never,
  })
  await new Promise((r) => setImmediate(r))
  const beforeRecovery = { applied: [...applied], acks: [...acks], state: rows[0]!.state, envelope: rows[0]!.envelope }
  if (options.recover) {
    expect(timers).toHaveLength(1)
    timers[0]!()
    await new Promise((r) => setImmediate(r))
  }
  subscription.stop()
  database.close()
  return { applied, acks, errors, converted, rows, events, beforeRecovery }
}

test('a retained inline row converts to its R2 reference and runs before later rows', async () => {
  const old = seal('old')
  const result = await run({ old })
  expect(result.applied).toEqual(['old', 'fresh'])
  expect(result.errors).toEqual([])
  expect(result.converted).toEqual([commandBodyReference(old)])
  expect(result.rows[0]!.envelope).toEqual(commandBodyReference(old) as never)
  expect(result.events.indexOf('read')).toBeLessThan(result.events.indexOf('convert'))
})

test('projection field order cannot block conversion of the stored authenticated envelope', async () => {
  const old = seal('old', false, 'phone-device')
  const result = await run({ old, reorderProjection: true })
  expect(result.errors).toEqual([])
  expect(result.applied).toEqual(['old', 'fresh'])
  expect(result.acks.map(a => a.status)).toEqual(['applied', 'applied'])
  expect(result.converted).toEqual([commandBodyReference(old)])
  expect(result.rows[0]!.envelope).toEqual(commandBodyReference(old) as never)
})

test('an expired retained inline row is acknowledged expired and does not block later rows', async () => {
  const result = await run({ old: seal('old', true) })
  expect(result.applied).toEqual(['fresh'])
  expect(result.acks.map((a) => [a.command_id, a.status])).toEqual([['old', 'expired'], ['fresh', 'applied']])
  expect(result.errors).toEqual([])
})

test('an unparseable inline row is failed terminally', async () => {
  const old = { ...seal('old'), kind: 'bogus' }
  const result = await run({ old })
  expect(result.applied).toEqual(['fresh'])
  expect(result.acks[0]).toMatchObject({ command_id: 'old', status: 'failed' })
  expect(result.rows[0]!.envelope).toEqual(old as never)
})

test('a temporary R2 write failure preserves the row and applies it after recovery', async () => {
  const old = seal('old')
  const result = await run({ old, writeFailures: 1, recover: true })
  expect(result.beforeRecovery).toEqual({ applied: [], acks: [], state: 'pending', envelope: old })
  expect(result.applied).toEqual(['old', 'fresh'])
  expect(result.acks.map(a => a.status)).toEqual(['applied', 'applied'])
  expect(result.errors).toHaveLength(1)
})

test('the actual convert mutator refuses corrupt readback and preserves the original sealed row', async () => {
  const old = seal('old')
  const result = await run({ old, corruptBody: true })
  expect(result.applied).toEqual([])
  expect(result.converted).toEqual([])
  expect(result.acks).toEqual([])
  expect(result.errors).toHaveLength(1)
  expect(result.errors[0]).toContain('digest mismatch')
  expect(result.rows[0]).toMatchObject({ state: 'pending', envelope: old })
  expect(result.events).toContain('write')
  expect(result.events).toContain('read')
  expect(result.events).not.toContain('convert')
})


test('a retained command from another requesting device is converted by its destination writer', async () => {
  const old = seal('old', false, 'phone-device')
  const result = await run({ old })
  expect(result.applied).toEqual(['old', 'fresh'])
  expect(result.acks.map(a => a.status)).toEqual(['applied', 'applied'])
  expect(result.converted).toEqual([commandBodyReference(old)])
  expect(result.errors).toEqual([])
})


test('conversion cannot store or rewrite a row owned by another machine', async () => {
  const old = seal('old', false, 'phone-device')
  const result = await run({ old, wrongOwner: true })
  expect(result.applied).toEqual([])
  expect(result.acks).toEqual([])
  expect(result.converted).toEqual([])
  expect(result.rows[0]).toMatchObject({ state: 'pending', envelope: old })
  expect(result.events.filter(e => e === 'write')).toHaveLength(1)
  expect(result.errors[0]).toContain('outside credential scope')
})

test('generic upload still requires the requesting device and temporary storage errors return 503', async () => {
  const old = seal('old', false, 'phone-device')
  const reference = commandBodyReference(old)
  const url = `https://edge.test/net/command-bodies/command/${reference.body}`
  const request = () => new Request(url, { method: 'PUT', body: JSON.stringify(old) })
  const bucket = { head: async () => null, put: async () => { throw new Error('temporary R2 write outage') } } as unknown as R2Bucket
  expect((await serveCommandBody(request(), bucket, claims, 'net')).status).toBe(403)
  expect((await serveCommandBody(request(), bucket, { networkID: 'net', deviceID: 'phone-device', role: 'device' }, 'net')).status).toBe(503)
})

function bodyFixtures() {
  return [
    { kind: 'command' as const, envelope: seal('body-order') },
    {
      kind: 'result' as const,
      envelope: encryptCloudCommandResult({
        networkID: 'net', epoch: 1, contentKey: key, commandID: 'body-order',
        machineID: 'machine-a', recipientDeviceID: 'machine-a', payload: { preserved: true },
        randomBytes: n => new Uint8Array(n).fill(3),
      }),
    },
  ]
}

test('command and result references use the existing wire order regardless of input field order', () => {
  for (const { kind, envelope } of bodyFixtures()) {
    const reference = commandBodyReference(envelope)
    const bytes = new TextEncoder().encode(JSON.stringify(envelope))
    expect(reference.body).toBe(commandBodyDigest(bytes))
    for (const entries of [Object.entries(envelope).reverse(), Object.entries(envelope).sort(([a], [b]) => a.localeCompare(b))]) {
      const reordered = Object.fromEntries(entries) as typeof envelope
      expect(commandBodyReference(reordered)).toEqual(reference)
      expect(JSON.stringify(decodeCommandBody(kind, reference, bytes))).toBe(JSON.stringify(envelope))
    }
  }
})

test('retained body references verify original bytes and every header field before decryption', () => {
  for (const fixture of bodyFixtures()) {
    const { kind, envelope } = fixture
    const reordered = Object.fromEntries(Object.entries(envelope).reverse())
    const bytes = new TextEncoder().encode(JSON.stringify(reordered))
    const reference = { ...commandBodyReference(envelope), body: commandBodyDigest(bytes) }
    const decoded = decodeCommandBody(kind, reference, bytes)
    expect(decoded).toEqual(envelope)
    if ('requesting_device_id' in decoded) {
      expect(decryptCloudCommand({ envelope: decoded, contentKey: key })).toEqual({ reason: 'body-order' })
    } else {
      expect(decryptCloudCommandResult({ envelope: decoded, contentKey: key })).toEqual({ preserved: true })
    }
    for (const [field, value] of Object.entries(reference)) {
      if (field === 'body') continue
      const changed = typeof value === 'number' ? value + 1 : `${value}-changed`
      expect(() => decodeCommandBody(kind, { ...reference, [field]: changed }, bytes)).toThrow('context mismatch')
    }
    const corrupt = new Uint8Array(bytes)
    corrupt[0] ^= 1
    expect(() => decodeCommandBody(kind, reference, corrupt)).toThrow('digest mismatch')
    const ciphertext = decodeBase64URL(envelope.ciphertext)
    ciphertext[ciphertext.length - 1] ^= 1
    const forged = { ...envelope, ciphertext: encodeBase64URL(ciphertext) }
    const forgedBytes = new TextEncoder().encode(JSON.stringify(forged))
    const forgedDecoded = decodeCommandBody(kind, commandBodyReference(forged), forgedBytes)
    if ('requesting_device_id' in forgedDecoded) {
      expect(() => decryptCloudCommand({ envelope: forgedDecoded, contentKey: key })).toThrow()
    } else {
      expect(() => decryptCloudCommandResult({ envelope: forgedDecoded, contentKey: key })).toThrow()
    }
  }
})

test('client uploads and edge storage write the same canonical command and result bytes', async () => {
  const objects = new Map<string, { bytes: string; customMetadata: Record<string, string> }>()
  const bucket = {
    head: async (k: string) => objects.get(k) ?? null,
    put: async (k: string, bytes: string, metadata: { customMetadata: Record<string, string> }) => {
      objects.set(k, { bytes, customMetadata: metadata.customMetadata })
    },
    get: async (k: string) => {
      const object = objects.get(k)
      return object ? { customMetadata: object.customMetadata, body: new Response(object.bytes).body } : null
    },
  } as unknown as R2Bucket
  const bodies = createCloudCommandBodies({
    origin: 'https://edge.test/net', authorization: () => ({ auth: 'fixture' }),
    fetch: (url, init) => serveCommandBody(new Request(url, init), bucket, claims, 'net'),
  })
  for (const { kind, envelope } of bodyFixtures()) {
    const reordered = Object.fromEntries(Object.entries(envelope).reverse()) as typeof envelope
    const reference = 'requesting_device_id' in reordered
      ? await bodies.storeCommand(reordered)
      : (await bodies.storeAcknowledgement({ version: 1, command_id: reordered.command_id, status: 'applied', result: reordered })).result!
    expect(objects.get(`net/${kind}/${reference.body}`)!.bytes).toBe(JSON.stringify(envelope))
    expect(await loadStoredCommandBody(bucket, kind, reference)).toEqual(envelope)
    const edgeReference = await storeCommandBody(bucket, kind, reordered)
    expect(edgeReference).toEqual(reference)
    expect(objects.size).toBe(kind === 'command' ? 1 : 2)
  }
})
