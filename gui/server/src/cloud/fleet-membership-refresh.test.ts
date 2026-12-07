import { expect, test } from 'bun:test'
import { ed25519 } from '@noble/curves/ed25519.js'
import { encodeBase64URL } from '../../../features/tm/encryption/encoding'
import { fingerprintPublicKey } from '../../../features/tm/encryption/enrollmentCrypto'
import { parseFleetMembershipSnapshot, type SignedFleetMembershipV1 } from '../../../features/tm/cloud/fleetRegistry'
import { createFleetMembershipRefreshTask, refreshParticipantFleetMembership } from './fleet-membership-refresh'

const privateKey = new Uint8Array(32).fill(41)
const base64 = (value: Uint8Array) => Buffer.from(value).toString('base64')
function signed(revision: number, machines: string[], key = privateKey): SignedFleetMembershipV1 {
  const snapshot = parseFleetMembershipSnapshot({
    version: 1, network_id: 'network', revision, issued_at_ms: revision,
    admin_machine_id: 'admin',
    machines: machines.map((machineID, index) => {
      const keyBytes = new Uint8Array(32).fill(index + 1)
      const publicKey = encodeBase64URL(keyBytes)
      return { version: 1, state: 'active', rotation: null, encryption_key: {
        version: 1, machine_id: machineID, public_key: publicKey,
        key_fingerprint: fingerprintPublicKey(keyBytes),
      } }
    }),
    devices: [],
  })
  const encoded = new TextEncoder().encode(JSON.stringify(snapshot))
  const domain = new TextEncoder().encode('agentbus-fleet-membership-v1')
  const payload = new Uint8Array(domain.length + 4 + encoded.length)
  payload.set(domain)
  new DataView(payload.buffer).setUint32(domain.length, encoded.length)
  payload.set(encoded, domain.length + 4)
  return { version: 1, snapshot, admin_identity_public_key: base64(ed25519.getPublicKey(key)),
    signature: base64(ed25519.sign(payload, key)) }
}

// a participant with an old approved set must fetch from its signed coordinator,
// including when the caller runs only the route service. installation remains
// the native verifier's job; refusal must propagate rather than alter identity.
test('participant refresh obtains the new signed set and preserves native refusal', async () => {
  const local = signed(4, ['admin', 'peer'])
  const next = signed(13, ['admin', 'peer', 'new-source'])
  let installed: SignedFleetMembershipV1 | undefined
  const options = {
    machineID: 'peer', local,
    fetchCoordinator: async (pin: { machine_id: string }) => {
      expect(pin).toEqual(local.snapshot.machines[0]!.encryption_key)
      return next
    },
    install: async (value: SignedFleetMembershipV1) => { installed = value },
  }
  await refreshParticipantFleetMembership(options)
  expect(installed).toEqual(next)
  await expect(refreshParticipantFleetMembership({ ...options, install: async () => {
    throw new Error('native verifier refused transition')
  } })).rejects.toThrow('native verifier refused transition')

  for (const invalid of [
    { ...next, snapshot: { ...next.snapshot, issued_at_ms: 99 } },
    signed(13, ['admin', 'peer'], new Uint8Array(32).fill(42)),
  ]) {
    installed = undefined
    await expect(refreshParticipantFleetMembership({ ...options,
      fetchCoordinator: async () => invalid,
    })).rejects.toThrow()
    expect(installed).toBeUndefined()
  }
  let fetched = false
  await refreshParticipantFleetMembership({ ...options, machineID: 'admin',
    fetchCoordinator: async () => { fetched = true; return next },
  })
  expect(fetched).toBe(false)
})

// exercise the maintenance boundary with the real signed-candidate verifier.
// the lease owner can keep progressing while one coordinator read is pending.
test('membership maintenance isolates unavailable and refused candidates, then drains on shutdown', async () => {
  let clock = 0
  const unavailable = Promise.withResolvers<unknown>()
  let remote: Promise<unknown> = unavailable.promise
  const local = signed(4, ['admin', 'peer'])
  const next = signed(13, ['admin', 'peer', 'new-source'])
  const errors: unknown[] = []
  let fetches = 0
  let installed: SignedFleetMembershipV1 | undefined
  let installRefusal: Error | undefined
  const task = createFleetMembershipRefreshTask({
    now: () => clock,
    intervalMs: 15_000,
    onError: (error) => { errors.push(error) },
    refresh: () => refreshParticipantFleetMembership({
      machineID: 'peer', local,
      fetchCoordinator: () => { fetches++; return remote },
      install: async (candidate) => {
        if (installRefusal) throw installRefusal
        installed = candidate
      },
    }),
  })
  const first = task.tick()
  expect(first).toBeDefined()
  // awaiting a lease completion must not await the pending coordinator result.
  let leaseCompletions = 0
  await Promise.resolve().then(() => { leaseCompletions++ })
  expect(leaseCompletions).toBe(1)
  clock = 30_000
  expect(task.tick()).toBe(first)
  expect(fetches).toBe(1)
  const timeout = new Error('cloud command result timed out')
  unavailable.reject(timeout)
  await first
  expect(errors).toEqual([timeout])
  expect(installed).toBeUndefined()

  remote = Promise.resolve({ ...next, snapshot: { ...next.snapshot, issued_at_ms: 99 } })
  await task.tick()
  expect((errors[1] as Error).message).toContain('signature is invalid')
  expect(installed).toBeUndefined()
  expect(task.tick()).toBeUndefined()
  expect(fetches).toBe(2)

  clock += 15_000
  remote = Promise.resolve(next)
  installRefusal = new Error('native verifier refused transition')
  await task.tick()
  expect(errors[2]).toBe(installRefusal)
  expect(installed).toBeUndefined()

  clock += 15_000
  installRefusal = undefined
  await task.tick()
  expect(installed).toEqual(next)
  expect(errors).toHaveLength(3)

  clock += 15_000
  const finalRead = Promise.withResolvers<unknown>()
  remote = finalRead.promise
  task.tick()
  await Promise.resolve()
  let drained = false
  const stopping = task.stop().then(() => { drained = true })
  expect(task.tick()).toBeUndefined()
  expect(drained).toBe(false)
  expect(fetches).toBe(5)
  finalRead.resolve(next)
  await stopping
  expect(drained).toBe(true)
  expect(task.tick()).toBeUndefined()
  expect(fetches).toBe(5)
})
