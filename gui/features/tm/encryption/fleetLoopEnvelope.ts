import { xchacha20poly1305 } from '@noble/ciphers/chacha.js'
import { hkdf } from '@noble/hashes/hkdf.js'
import { sha256 } from '@noble/hashes/sha2.js'

import {
  FLEET_LOOP_SUITE,
  parseFleetLoopDefinition,
  parseFleetLoopSecretEnvelope,
  type FleetLoopDefinitionV1,
  type FleetLoopSecretEnvelopeV1,
} from '../cloud/fleetLoopProtocol'
import { decodeBase64URL, encodeBase64URL, encodeProtocolContext } from './encoding'

export function encryptFleetLoopSecret(options: {
  readonly networkID: string
  readonly epoch: number
  readonly contentKey: Uint8Array
  readonly loopID: string
  readonly purpose: FleetLoopSecretEnvelopeV1['purpose']
  readonly sequence: number
  readonly value: FleetLoopDefinitionV1 | string
  readonly randomBytes: (length: number) => Uint8Array
}): FleetLoopSecretEnvelopeV1 {
  if (options.contentKey.byteLength !== 32) throw new Error('network content key must be 32 bytes')
  if (!Number.isSafeInteger(options.epoch) || options.epoch <= 0) {
    throw new Error('fleet loop epoch must be a positive integer')
  }
  if (!Number.isSafeInteger(options.sequence) || options.sequence < 0) {
    throw new Error('fleet loop sequence must be a non-negative integer')
  }
  const value =
    options.purpose === 'definition'
      ? parseFleetLoopDefinition(options.value)
      : parseFleetLoopError(options.value)
  const plaintext = new TextEncoder().encode(JSON.stringify(value))
  if (plaintext.byteLength > 262_144) throw new Error('fleet loop secret is too large')
  const nonce = options.randomBytes(24)
  if (nonce.byteLength !== 24) throw new Error('secure random source returned the wrong length')
  const context = {
    version: 1 as const,
    suite: FLEET_LOOP_SUITE,
    network_id: options.networkID,
    epoch: options.epoch,
    loop_id: options.loopID,
    purpose: options.purpose,
    sequence: options.sequence,
  }
  const ciphertext = xchacha20poly1305(
    deriveFleetLoopKey(options.contentKey, options.networkID),
    nonce,
    associatedData(context),
  ).encrypt(plaintext)
  return parseFleetLoopSecretEnvelope({
    ...context,
    nonce: encodeBase64URL(nonce),
    ciphertext: encodeBase64URL(ciphertext),
  })
}

export function decryptFleetLoopSecret(options: {
  readonly envelope: FleetLoopSecretEnvelopeV1
  readonly contentKey: Uint8Array
}): FleetLoopDefinitionV1 | string {
  const envelope = parseFleetLoopSecretEnvelope(options.envelope)
  if (options.contentKey.byteLength !== 32) throw new Error('network content key must be 32 bytes')
  const plaintext = xchacha20poly1305(
    deriveFleetLoopKey(options.contentKey, envelope.network_id),
    decodeBase64URL(envelope.nonce, 24),
    associatedData(envelope),
  ).decrypt(decodeBase64URL(envelope.ciphertext))
  let value: unknown
  try {
    value = JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(plaintext))
  } catch {
    throw new Error('fleet loop secret is not valid JSON')
  }
  return envelope.purpose === 'definition'
    ? parseFleetLoopDefinition(value)
    : parseFleetLoopError(value)
}

function parseFleetLoopError(value: unknown): string {
  if (typeof value !== 'string' || value.length === 0 || value.length > 262_144) {
    throw new Error('invalid fleet loop error')
  }
  return value
}

function deriveFleetLoopKey(contentKey: Uint8Array, networkID: string) {
  return hkdf(
    sha256,
    contentKey,
    encodeProtocolContext('agentbus-fleet-loop-key-salt-v1', [networkID]),
    encodeProtocolContext('agentbus-fleet-loop-key-info-v1', []),
    32,
  )
}

function associatedData(envelope: {
  readonly network_id: string
  readonly epoch: number
  readonly loop_id: string
  readonly purpose: FleetLoopSecretEnvelopeV1['purpose']
  readonly sequence: number
}) {
  return encodeProtocolContext('agentbus-fleet-loop-envelope-v1', [
    envelope.network_id,
    envelope.epoch,
    envelope.loop_id,
    envelope.purpose,
    envelope.sequence,
  ])
}
