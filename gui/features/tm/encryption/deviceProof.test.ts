import { expect, test } from 'bun:test'
import { x25519 } from '@noble/curves/ed25519.js'

import { createDeviceProof, createDeviceRequestProof, deviceProofContext } from './deviceProof'
import { decodeBase64URL, encodeBase64URL } from './encoding'

const MACHINE_ID = 'mc-1'
const DEVICE_ID = 'phone-1'
const SIGNED_AT_MS = 10_000

// The Rust daemon builds these same bytes in `cloud_devices::device_proof_context`
// and MACs them with its own HMAC-SHA256. Neither side can verify the other's
// proof in a unit test, so this vector is what keeps them from drifting apart:
// the matching Rust assertion is
// `the_proof_context_matches_the_typescript_vector` in src/cloud_devices.rs.
//
// The timestamp is the field most likely to diverge, because
// `encodeProtocolField` writes a number as 8 big-endian bytes while the obvious
// Rust spelling is a decimal string. Those produce different bytes and would
// fail closed with no diagnostic beyond "proof did not verify".
test('the device proof context is byte-identical to the Rust daemon vector', () => {
  const context = deviceProofContext(MACHINE_ID, DEVICE_ID, SIGNED_AT_MS)

  expect(encodeBase64URL(context)).toBe(
    'AAAAIWFnZW50YnVzLWNsb3VkLXByb2ZpbGUtcmVmcmVzaC12MQAAAARtYy0xAAAAB3Bob25lLTEAAAAIAAAAAAAAJxA',
  )
})

test('a device proof is reproducible from the two key halves', () => {
  const devicePrivate = new Uint8Array(32).fill(9)
  const machinePrivate = new Uint8Array(32).fill(4)
  const machinePublic = x25519.getPublicKey(machinePrivate)
  const devicePublic = x25519.getPublicKey(devicePrivate)

  const fromDevice = createDeviceProof({
    devicePrivateKey: devicePrivate,
    machinePublicKey: machinePublic,
    machineID: MACHINE_ID,
    deviceID: DEVICE_ID,
    signedAtMs: SIGNED_AT_MS,
  })
  // the daemon derives the same secret from the other two halves
  const fromMachine = createDeviceProof({
    devicePrivateKey: machinePrivate,
    machinePublicKey: devicePublic,
    machineID: MACHINE_ID,
    deviceID: DEVICE_ID,
    signedAtMs: SIGNED_AT_MS,
  })

  expect(fromDevice).toBe(fromMachine)
})

test('a proof changes with every bound field', () => {
  const devicePrivateKey = new Uint8Array(32).fill(9)
  const machinePublicKey = x25519.getPublicKey(new Uint8Array(32).fill(4))
  const base = {
    devicePrivateKey,
    machinePublicKey,
    machineID: MACHINE_ID,
    deviceID: DEVICE_ID,
    signedAtMs: SIGNED_AT_MS,
  }
  const proof = createDeviceProof(base)

  expect(createDeviceProof({ ...base, machineID: 'mc-2' })).not.toBe(proof)
  expect(createDeviceProof({ ...base, deviceID: 'phone-2' })).not.toBe(proof)
  expect(createDeviceProof({ ...base, signedAtMs: SIGNED_AT_MS + 1 })).not.toBe(proof)

  const request = { ...base, method: 'POST', path: '/api/sessions/d101/resume', body: '{"request_id":"resume-fixture","resume":true}' }
  const signed = createDeviceRequestProof(request)
  const decoded = JSON.parse(new TextDecoder().decode(decodeBase64URL(signed)))
  expect(decoded.proof).toBe('jTLDsKPT6PWYd-Uak-w_2zszb2fhyZylle4-oCgeAX4')
  expect(decoded.proof).not.toBe(proof)
  for (const changed of [
    { machineID: 'mc-2' }, { deviceID: 'phone-2' }, { signedAtMs: SIGNED_AT_MS + 1 },
    { method: 'GET' }, { path: '/api/sessions/d102/resume' }, { body: '{"resume":false}' },
  ]) {
    expect(createDeviceRequestProof({ ...request, ...changed })).not.toBe(signed)
  }
})
