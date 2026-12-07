import { hmac } from '@noble/hashes/hmac.js'
import { sha256 } from '@noble/hashes/sha2.js'
import { x25519 } from '@noble/curves/ed25519.js'
import { bytesToHex } from '@noble/hashes/utils.js'

import { encodeBase64URL, encodeProtocolContext } from './encoding'

export const DEVICE_PROOF_DOMAIN = 'agentbus-cloud-profile-refresh-v1'
export const DEVICE_REQUEST_HEADER = 'x-team-machine-device-request'

type DeviceProofOptions = {
  readonly devicePrivateKey: Uint8Array
  readonly machinePublicKey: Uint8Array
  readonly machineID: string
  readonly deviceID: string
  readonly signedAtMs: number
}

/**
 * Prove to a machine that this device still holds the private half of the
 * recipient key that machine approved.
 *
 * The shared secret is X25519 between this device's private key and the
 * machine's pinned public key, which is the same pairing the machine's
 * capability authority already uses to bind a grant to a device. The MAC is
 * `hmac(sha256, ...)`, matching the enrollment possession proof, so both proofs
 * in this system use one scheme.
 *
 * The daemon verifies this against the public key IT recorded at approval time,
 * never one carried in the request, and it looks that key up in the local
 * trusted-device registry. So the proof stops verifying the moment the owner
 * revokes the device, which is what makes an automatic credential refresh
 * strictly narrower than enrollment rather than a way around revocation.
 */
export function createDeviceProof(options: DeviceProofOptions): string {
  return proofMAC(options, deviceProofContext(options.machineID, options.deviceID, options.signedAtMs))
}

export function createDeviceRequestProof(options: DeviceProofOptions & {
  readonly method: string
  readonly path: string
  readonly body: string
}): string {
  const context = encodeProtocolContext('team-machine-device-request-v1', [
    options.machineID,
    options.deviceID,
    options.signedAtMs,
    options.method,
    options.path,
    bytesToHex(sha256(new TextEncoder().encode(options.body))),
  ])
  return encodeBase64URL(new TextEncoder().encode(JSON.stringify({
    version: 1,
    device_id: options.deviceID,
    signed_at_ms: options.signedAtMs,
    proof: proofMAC(options, context),
  })))
}

function proofMAC(options: DeviceProofOptions, context: Uint8Array): string {
  if (options.devicePrivateKey.byteLength !== 32) {
    throw new Error('device private key must be 32 bytes')
  }
  if (options.machinePublicKey.byteLength !== 32) {
    throw new Error('machine public key must be 32 bytes')
  }
  if (!Number.isSafeInteger(options.signedAtMs) || options.signedAtMs <= 0) {
    throw new Error('device proof timestamp must be a positive integer')
  }
  const shared = x25519.getSharedSecret(options.devicePrivateKey, options.machinePublicKey)
  return encodeBase64URL(
    hmac(
      sha256,
      shared,
      context,
    ),
  )
}

/**
 * The canonical bytes both sides MAC. Binding the machine id, the device id, and
 * the timestamp means a captured proof cannot be replayed against a different
 * machine, a different device, or a stale clock window.
 *
 * `cloud_devices::device_proof_context` builds the identical bytes in Rust, and
 * `deviceProof.test.ts` pins a shared vector so the two cannot drift apart
 * silently.
 */
export function deviceProofContext(
  machineID: string,
  deviceID: string,
  signedAtMs: number,
): Uint8Array {
  return encodeProtocolContext(DEVICE_PROOF_DOMAIN, [machineID, deviceID, signedAtMs])
}
