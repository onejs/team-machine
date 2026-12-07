import { expect, test } from 'bun:test'

import type { EncryptionEnrollmentTransport } from '../../../features/tm/encryption/enrollment'
import {
  generateDeviceKeyMaterial,
  publicRecipient,
} from '../../../features/tm/encryption/enrollmentCrypto'
import type {
  EncryptionEnrollmentStatusV1,
  StoreWrappedContentKeyRequestV1,
} from '../../../features/tm/encryption/protocol'
import {
  createEnrollmentApprovalScheduler,
  reconcileTeamMachineEnrollmentApprovals,
} from './enrollment-approver'

test('writer approves only an exact active local device and cancels only safe stale pending rows', async () => {
  const machineKey = deviceKey('machine-1', 1)
  const phoneKey = deviceKey('phone-1', 2)
  const staleKey = deviceKey('stale-1', 3)
  const wrappedKey = deviceKey('wrapped-1', 4)
  const active = status('active', 'machine-request', machineKey, [1], [1])
  const phone = status('pending', 'phone-request', phoneKey, [], [])
  const stale = status('pending', 'stale-request', staleKey, [], [])
  const wrapped = status('pending', 'wrapped-request', wrappedKey, [1], [])
  const stored: StoreWrappedContentKeyRequestV1[] = []
  const cancelled: string[] = []
  const transport = enrollmentTransport({
    active,
    pending: [phone, stale, wrapped],
    stored,
    cancelled,
  })

  const result = await reconcileTeamMachineEnrollmentApprovals({
    networkID: 'network-1',
    epoch: 1,
    contentKey: new Uint8Array(32).fill(9),
    machineKey,
    transport,
    local: { origin: 'http://127.0.0.1:7777', headers: { 'x-team-machine-cloud-writer': 'local' } },
    randomBytes: (length) => new Uint8Array(length).fill(7),
    fetch: (async () =>
      Response.json({
        version: 1,
        recipients: [
          {
            version: 1,
            device_id: phoneKey.deviceID,
            public_key: publicRecipient(phoneKey).public_key,
            key_fingerprint: phoneKey.keyFingerprint,
            paired_at_ms: 100,
          },
        ],
      })) as unknown as typeof fetch,
  })

  expect(result).toEqual({ approved: 1, cancelled: 1 })
  expect(cancelled).toEqual(['stale-request'])
  expect(stored).toHaveLength(1)
  expect(stored[0]!.wrap.enrollment_request_id).toBe('phone-request')
  expect(stored[0]!.wrap.recipient_key_fingerprint).toBe(phoneKey.keyFingerprint)
})

test('writer takes no edge action when either complete snapshot is unavailable or invalid', async () => {
  const machineKey = deviceKey('machine-1', 1)
  const phoneKey = deviceKey('phone-1', 2)
  const active = status('active', 'machine-request', machineKey, [1], [1])
  const phone = status('pending', 'phone-request', phoneKey, [], [])
  const mutations: string[] = []
  const transport = enrollmentTransport({
    active,
    pending: [phone],
    stored: [],
    cancelled: [],
    onMutation: (value) => mutations.push(value),
  })
  const common = {
    networkID: 'network-1',
    epoch: 1,
    contentKey: new Uint8Array(32).fill(9),
    machineKey,
    transport,
    local: { origin: 'http://127.0.0.1:7777', headers: {} },
    randomBytes: (length: number) => new Uint8Array(length).fill(7),
  }

  await expect(
    reconcileTeamMachineEnrollmentApprovals({
      ...common,
      fetch: (async () => new Response('unavailable', { status: 503 })) as unknown as typeof fetch,
    }),
  ).rejects.toThrow('encryption recipient registry failed: 503')
  expect(mutations).toEqual([])

  await expect(
    reconcileTeamMachineEnrollmentApprovals({
      ...common,
      fetch: (async () =>
        Response.json({
          version: 1,
          recipients: [
            {
              version: 1,
              device_id: phoneKey.deviceID,
              public_key: publicRecipient(phoneKey).public_key,
              key_fingerprint: phoneKey.keyFingerprint,
              paired_at_ms: 100,
            },
          ],
        })) as unknown as typeof fetch,
      transport: enrollmentTransport({
        active,
        pending: [{ ...phone, network_id: 'attacker-network' }],
        stored: [],
        cancelled: [],
        onMutation: (value) => mutations.push(value),
      }),
    }),
  ).rejects.toThrow('invalid pending encryption enrollment')
  expect(mutations).toEqual([])

  await expect(
    reconcileTeamMachineEnrollmentApprovals({
      ...common,
      fetch: (async () =>
        Response.json({
          version: 1,
          recipients: [
            {
              version: 1,
              device_id: phoneKey.deviceID,
              public_key: publicRecipient(phoneKey).public_key,
              key_fingerprint: phoneKey.keyFingerprint,
              paired_at_ms: 100,
            },
          ],
        })) as unknown as typeof fetch,
      transport: enrollmentTransport({
        active,
        pending: [phone, { ...phone, enrollment_request_id: 'duplicate-phone-request' }],
        stored: [],
        cancelled: [],
        onMutation: (value) => mutations.push(value),
      }),
    }),
  ).rejects.toThrow('duplicate identities')
  expect(mutations).toEqual([])
})

test('approval cadence stays bounded while healthy and under repeated failures', async () => {
  let now = 1_000
  let attempts = 0
  let fail = true
  const scheduler = createEnrollmentApprovalScheduler({
    now: () => now,
    reconcile: async () => {
      attempts++
      if (fail) throw new Error('offline')
      return { approved: 0, cancelled: 0 }
    },
  })

  expect(await scheduler.tick()).toMatchObject({ attempted: true, error: expect.any(Error) })
  now += 1_999
  expect(await scheduler.tick()).toEqual({ attempted: false })
  now += 1
  expect(await scheduler.tick()).toMatchObject({ attempted: true, error: expect.any(Error) })
  now += 4_000
  expect(await scheduler.tick()).toMatchObject({ attempted: true, error: expect.any(Error) })
  now += 8_000
  expect(await scheduler.tick()).toMatchObject({ attempted: true, error: expect.any(Error) })
  now += 10_000
  fail = false
  expect(await scheduler.tick()).toEqual({ attempted: true, result: { approved: 0, cancelled: 0 } })
  now += 1_999
  expect(await scheduler.tick()).toEqual({ attempted: false })
  now += 1
  expect(await scheduler.tick()).toEqual({ attempted: true, result: { approved: 0, cancelled: 0 } })
  expect(attempts).toBe(6)
})

function deviceKey(deviceID: string, byte: number) {
  return generateDeviceKeyMaterial({
    deviceID,
    randomBytes: (length) => new Uint8Array(length).fill(byte),
    createdAtMs: 1,
  })
}

function status(
  state: 'active' | 'pending',
  enrollmentRequestID: string,
  key: ReturnType<typeof deviceKey>,
  wrappedEpochs: readonly number[],
  acknowledgedEpochs: readonly number[],
): EncryptionEnrollmentStatusV1 {
  const base = {
    version: 1 as const,
    network_id: 'network-1',
    enrollment_request_id: enrollmentRequestID,
    recipient_device_id: key.deviceID,
    recipient: publicRecipient(key),
    wrapped_epochs: wrappedEpochs,
    acknowledged_epochs: acknowledgedEpochs,
    current_epoch: 1,
  }
  return state === 'active' ? { ...base, state, activated_at_ms: 100 } : { ...base, state }
}

function enrollmentTransport(options: {
  active: EncryptionEnrollmentStatusV1
  pending: readonly EncryptionEnrollmentStatusV1[]
  stored: StoreWrappedContentKeyRequestV1[]
  cancelled: string[]
  onMutation?: (value: string) => void
}): EncryptionEnrollmentTransport {
  return {
    async createEnrollment() {
      return options.active
    },
    async listPendingEnrollments() {
      return { version: 1, enrollments: options.pending }
    },
    async cancelEnrollment(requestID) {
      options.onMutation?.(`cancel:${requestID}`)
      options.cancelled.push(requestID)
    },
    async storeWrappedContentKey(request) {
      options.onMutation?.(`wrap:${request.wrap.enrollment_request_id}`)
      options.stored.push(request)
      const before = options.pending.find(
        (entry) => entry.enrollment_request_id === request.wrap.enrollment_request_id,
      )
      if (!before) throw new Error('missing pending fixture')
      return { ...before, wrapped_epochs: [request.wrap.epoch] }
    },
    async getEnrollment() {
      throw new Error('unused')
    },
    async fetchWrappedContentKey() {
      throw new Error('unused')
    },
    async acknowledgePossession() {
      throw new Error('unused')
    },
  }
}
