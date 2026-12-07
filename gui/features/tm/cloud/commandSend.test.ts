import assert from 'node:assert/strict'

import type { MutatorResultDetails } from 'limesync/zero'

import type { CloudCommandEnvelopeV1 } from './controlProtocol'
import { encryptCloudCommandResult } from '../encryption/commandEnvelope'
import { encodeBase64URL } from '../encryption/encoding'
import { generateDeviceKeyMaterial } from '../encryption/enrollmentCrypto'
import type {
  DeviceKeyStore,
  StoredContentKeyV1,
} from '../encryption/deviceKeyStoreContract'
import type { EncryptionEnrollmentStatusV1 } from '../encryption/protocol'
import {
  sendPinnedCloudCommand,
  sendPinnedCloudCommandWithResult,
  type CloudCommandEnqueueMutation,
  type PinnedCloudCommandTarget,
} from './commandSend'

const randomBytes = (length: number) => crypto.getRandomValues(new Uint8Array(length))
const networkID = 'cmdnet'
const origin = `http://127.0.0.1:9955/${networkID}`
const sessionID = 'session-1'
const machineID = 'machine-1'
const contentKey = new Uint8Array(32).fill(3)

const machineKey = generateDeviceKeyMaterial({
  deviceID: machineID,
  randomBytes,
  createdAtMs: 0,
})
const registryMachinePin = {
  version: 1,
  machine_id: machineID,
  public_key: encodeBase64URL(machineKey.publicKey),
  key_fingerprint: machineKey.keyFingerprint,
}

function memoryStore(
  content: StoredContentKeyV1[] = [
    { version: 1, networkID, epoch: 1, key: contentKey.slice(), installedAtMs: 0 },
  ]
): DeviceKeyStore {
  return {
    async availability() {
      return { available: true as const, provider: 'one-secure-store' as const }
    },
    async listDeviceKeys() {
      return []
    },
    async saveDeviceKey() {},
    async removeDeviceKey() {},
    async listContentKeys(net) {
      return content
        .filter((entry) => entry.networkID === net)
        .map((entry) => ({ ...entry, key: entry.key.slice() }))
    },
    async saveContentKey() {},
    async removeContentKey() {},
  }
}

function target(auth = 'phone-token'): PinnedCloudCommandTarget {
  return {
    networkOrigin: origin,
    auth,
    status: {
      version: 1,
      state: 'active',
      current_epoch: 1,
      network_id: networkID,
      enrollment_request_id: 'enrollment-1',
      recipient_device_id: 'device-1',
      recipient: {
        version: 1,
        algorithm: 'X25519',
        public_key: encodeBase64URL(machineKey.publicKey),
        key_fingerprint: machineKey.keyFingerprint,
      },
      wrapped_epochs: [1],
      acknowledged_epochs: [1],
    } satisfies EncryptionEnrollmentStatusV1,
    store: memoryStore(),
  }
}

type MutationCapture = {
  calls: number
  envelope?: CloudCommandEnvelopeV1
}

function capturingMutation(
  capture: MutationCapture,
  server: Promise<MutatorResultDetails> = Promise.resolve({ type: 'success' })
): CloudCommandEnqueueMutation {
  return (envelope) => {
    capture.calls += 1
    capture.envelope = envelope
    return {
      client: Promise.resolve({ type: 'success' }),
      server,
    }
  }
}

function sendOptions(
  capture: MutationCapture,
  overrides: Partial<Parameters<typeof sendPinnedCloudCommand>[0]> = {}
): Parameters<typeof sendPinnedCloudCommand>[0] {
  return {
    target: target(),
    machineID,
    registryMachinePin,
    sessionID,
    kind: 'send',
    payload: { text: 'PLAINTEXT_CANARY' },
    commandID: 'cmd-1',
    randomBytes,
    enqueue: capturingMutation(capture),
    ...overrides,
  }
}

// a verified synchronized machine id produces one Zero mutation whose envelope
// binds that machine and carries ciphertext only. no control HTTP route is read.
{
  const capture: MutationCapture = { calls: 0 }
  const originalFetch = globalThis.fetch
  let fetchCalls = 0
  globalThis.fetch = Object.assign(async () => {
    fetchCalls += 1
    throw new Error('command send must not use the HTTP control transport')
  }, { preconnect: originalFetch.preconnect })
  try {
    await sendPinnedCloudCommand(sendOptions(capture))
  } finally {
    globalThis.fetch = originalFetch
  }
  assert.equal(fetchCalls, 0)
  assert.equal(capture.calls, 1)
  assert.ok(capture.envelope)
  assert.equal(capture.envelope.machine_id, machineID)
  assert.equal(capture.envelope.session_id, sessionID)
  assert.equal(capture.envelope.kind, 'send')
  assert.equal(capture.envelope.network_id, networkID)
  assert.ok(!JSON.stringify(capture.envelope).includes('PLAINTEXT_CANARY'))
  assert.equal(typeof capture.envelope.ciphertext, 'string')
  assert.ok((capture.envelope.ciphertext as string).length > 0)
}

// a synchronized route naming a different machine than the registry pin fails
// before the mutation sees an envelope.
{
  const capture: MutationCapture = { calls: 0 }
  await assert.rejects(
    sendPinnedCloudCommand(
      sendOptions(capture, {
        machineID: 'hostile-machine',
        commandID: 'cmd-machine-mismatch',
      })
    ),
    /does not match the synchronized machine/
  )
  assert.equal(capture.calls, 0)
}

// a pin whose public key does not match its claimed fingerprint is rejected
// before mutation even when it claims the synchronized machine id.
{
  const capture: MutationCapture = { calls: 0 }
  const attacker = generateDeviceKeyMaterial({
    deviceID: machineID,
    randomBytes,
    createdAtMs: 0,
  })
  await assert.rejects(
    sendPinnedCloudCommand(
      sendOptions(capture, {
        registryMachinePin: {
          ...registryMachinePin,
          public_key: encodeBase64URL(attacker.publicKey),
        },
        commandID: 'cmd-hostile-pin',
      })
    ),
    /fingerprint mismatch/
  )
  assert.equal(capture.calls, 0)
}

// Zero reports application errors as resolved server results. the send must
// surface the server message instead of reporting success.
{
  const capture: MutationCapture = { calls: 0 }
  const enqueue = capturingMutation(
    capture,
    Promise.resolve({
      type: 'error',
      error: {
        type: 'app',
        message: 'session belongs to another machine',
        details: undefined,
      },
    })
  )
  await assert.rejects(
    sendPinnedCloudCommand(
      sendOptions(capture, {
        enqueue,
        commandID: 'cmd-server-error',
      })
    ),
    /session belongs to another machine/
  )
  assert.equal(capture.calls, 1)
}

// transport-level mutation rejection also surfaces unchanged, with no retry or
// second mutation execution.
{
  const capture: MutationCapture = { calls: 0 }
  const failure = new Error('Zero mutation transport unavailable')
  await assert.rejects(
    sendPinnedCloudCommand(
      sendOptions(capture, {
        enqueue: capturingMutation(capture, Promise.reject(failure)),
        commandID: 'cmd-server-rejection',
      })
    ),
    failure
  )
  assert.equal(capture.calls, 1)
}

// an inactive enrollment and an unusable content key both fail before mutation.
{
  const inactiveCapture: MutationCapture = { calls: 0 }
  await assert.rejects(
    sendPinnedCloudCommand(
      sendOptions(inactiveCapture, {
        target: {
          ...target(),
          status: {
            state: 'pending',
            current_epoch: null,
            network_id: networkID,
          } as unknown as EncryptionEnrollmentStatusV1,
        },
        commandID: 'cmd-inactive',
      })
    ),
    /active encryption enrollment/
  )
  assert.equal(inactiveCapture.calls, 0)

  const shortKeyCapture: MutationCapture = { calls: 0 }
  await assert.rejects(
    sendPinnedCloudCommand(
      sendOptions(shortKeyCapture, {
        target: {
          ...target(),
          store: memoryStore([
            {
              version: 1,
              networkID,
              epoch: 1,
              key: new Uint8Array(31),
              installedAtMs: 0,
            },
          ]),
        },
        commandID: 'cmd-short-key',
      })
    ),
    /content key epoch .* is unavailable/
  )
  assert.equal(shortKeyCapture.calls, 0)
}

console.log(
  'commandSend.test.ts: Zero enqueue, pin checks, ciphertext, and server failures verified'
)

// maintenance and interactive callers use the same authenticated result route.
{
  const capture: MutationCapture = { calls: 0 }
  let wrongRecipient = false
  const options = {
    ...sendOptions(capture),
    deadlineMs: 1000,
    waitForCommand: async () => {
      const envelope = capture.envelope!
      return {
        command_id: envelope.command_id, machine_id: envelope.machine_id,
        session_id: envelope.session_id, kind: envelope.kind,
        requesting_device_id: envelope.requesting_device_id,
        acknowledgement: {
          version: 1 as const, command_id: envelope.command_id, status: 'applied' as const,
          result: encryptCloudCommandResult({
            networkID, epoch: 1, contentKey, commandID: envelope.command_id,
            machineID, recipientDeviceID: wrongRecipient ? 'another-source' : envelope.requesting_device_id,
            payload: { revision: 13 }, randomBytes,
          }),
        },
      } as Awaited<ReturnType<Parameters<typeof sendPinnedCloudCommandWithResult>[0]['waitForCommand']>>
    },
  }
  assert.deepEqual(await sendPinnedCloudCommandWithResult(options), { revision: 13 })
  wrongRecipient = true
  await assert.rejects(sendPinnedCloudCommandWithResult(options), /encrypted result route mismatch/)
}
