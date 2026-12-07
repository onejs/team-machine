import { xchacha20poly1305 } from '@noble/ciphers/chacha.js'
import { hkdf } from '@noble/hashes/hkdf.js'
import { sha256 } from '@noble/hashes/sha2.js'

import {
  FLEET_TASK_SUITE,
  parseFleetTaskEnvelope,
  type FleetTaskEnvelopeV1,
} from '../cloud/fleetTaskProtocol'
import { decodeBase64URL, encodeBase64URL, encodeProtocolContext } from './encoding'

// the task record is the daemon's canonical task JSON; the edge only sees the clear
// scheduling columns beside it.
export function encryptFleetTaskRecord(options: {
  readonly networkID: string
  readonly epoch: number
  readonly contentKey: Uint8Array
  readonly taskID: string
  readonly record: string
  readonly randomBytes: (length: number) => Uint8Array
}): FleetTaskEnvelopeV1 {
  if (options.contentKey.byteLength !== 32) throw new Error('network content key must be 32 bytes')
  const nonce = options.randomBytes(24)
  if (nonce.byteLength !== 24) throw new Error('secure random source returned the wrong length')
  const context = {
    version: 1 as const,
    suite: FLEET_TASK_SUITE,
    network_id: options.networkID,
    epoch: options.epoch,
    task_id: options.taskID,
  }
  const ciphertext = xchacha20poly1305(
    deriveFleetTaskKey(options.contentKey, options.networkID),
    nonce,
    associatedData(context),
  ).encrypt(new TextEncoder().encode(options.record))
  return parseFleetTaskEnvelope({
    ...context,
    nonce: encodeBase64URL(nonce),
    ciphertext: encodeBase64URL(ciphertext),
  })
}

export function decryptFleetTaskRecord(options: {
  readonly envelope: FleetTaskEnvelopeV1
  readonly contentKey: Uint8Array
}): string {
  const envelope = parseFleetTaskEnvelope(options.envelope)
  if (options.contentKey.byteLength !== 32) throw new Error('network content key must be 32 bytes')
  const plaintext = xchacha20poly1305(
    deriveFleetTaskKey(options.contentKey, envelope.network_id),
    decodeBase64URL(envelope.nonce, 24),
    associatedData(envelope),
  ).decrypt(decodeBase64URL(envelope.ciphertext))
  return new TextDecoder('utf-8', { fatal: true }).decode(plaintext)
}

function deriveFleetTaskKey(contentKey: Uint8Array, networkID: string) {
  return hkdf(
    sha256,
    contentKey,
    encodeProtocolContext('agentbus-fleet-task-key-salt-v1', [networkID]),
    encodeProtocolContext('agentbus-fleet-task-key-info-v1', []),
    32,
  )
}

function associatedData(envelope: {
  readonly network_id: string
  readonly epoch: number
  readonly task_id: string
}) {
  return encodeProtocolContext('agentbus-fleet-task-envelope-v1', [
    envelope.network_id,
    envelope.epoch,
    envelope.task_id,
  ])
}
