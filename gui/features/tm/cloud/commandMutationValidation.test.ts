import { afterEach, expect, test } from 'bun:test'
import { parse } from 'limesync/data/validate'

import { mutate } from '../data/cloud_command/mutations'
import { mutationValidators } from 'limesync:app/server'
import { encryptCloudCommand } from '../encryption/commandEnvelope'
import { commandBodyReference } from './commandBodies'

const environment = process.env.VITE_ENVIRONMENT
afterEach(() => {
  if (environment === undefined) delete process.env.VITE_ENVIRONMENT
  else process.env.VITE_ENVIRONMENT = environment
})

function command(kind: 'stop' | 'organize' | 'task-write' = 'stop') {
  return encryptCloudCommand({
    networkID: 'validator-network', epoch: 1, contentKey: new Uint8Array(32).fill(7),
    commandID: 'validator-command', issuedAtMs: 1, lifetimeMs: 60_000,
    requestingDeviceID: 'requester', machineID: 'destination', sessionID: kind === 'task-write' ? null : 'session',
    kind, payload: { reason: 'validator proof' },
    randomBytes: length => new Uint8Array(length).fill(3),
  })
}

const validator = mutationValidators.cloud_command.enqueue
const context = {} as Parameters<typeof mutate.enqueue>[0]

test.each(['stop', 'organize', 'task-write'] as const)('the generated enqueue validator admits a %s command reference', async (kind) => {
  delete process.env.VITE_ENVIRONMENT
  const reference = commandBodyReference(command(kind))
  const parsed = parse(validator, reference)
  expect(parsed).toEqual(reference)
  await expect(mutate.enqueue(context, parsed)).resolves.toBeUndefined()
})

test('the generated enqueue validator refuses missing or forged body fields', () => {
  const reference = commandBodyReference(command())
  const { body: _, ...missingBody } = reference
  const { validate } = validator['~standard']
  expect(validate(missingBody).issues).toBeDefined()
  expect(validate({ ...reference, body: 17 }).issues).toBeDefined()
  expect(validate(command()).issues).toBeDefined()
  expect(validate({ ...reference, kind: 'unknown-command' }).issues).toBeDefined()
})

test('the owning mutation still rejects an invalid body digest after structural validation', async () => {
  delete process.env.VITE_ENVIRONMENT
  const parsed = parse(validator, { ...commandBodyReference(command()), body: 'forged-body' })
  await expect(mutate.enqueue(context, parsed)).rejects.toThrow('invalid encrypted command envelope')
})

test('the owning mutation still refuses a valid reference on the local server', async () => {
  process.env.VITE_ENVIRONMENT = 'ssr'
  const parsed = parse(validator, commandBodyReference(command()))
  await expect(mutate.enqueue(context, parsed)).rejects.toThrow('requires the fleet Zero edge')
})

test('retained inline envelopes still pass the owning mutation compatibility check', async () => {
  delete process.env.VITE_ENVIRONMENT
  const inline = command()
  await expect(mutate.enqueue(context, inline as unknown as Parameters<typeof mutate.enqueue>[1])).resolves.toBeUndefined()
})
