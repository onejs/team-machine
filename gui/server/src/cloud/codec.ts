import { readFile } from 'node:fs/promises'
import { join } from 'node:path'

import type { EncryptionKeyring } from 'limesync/client'
import {
  createEncryptedColumnCodec,
  type EncryptedColumnCodec,
} from 'limesync/encryption'

import { createCloudCommandBodies, withCloudCommandBodies } from '../../../features/tm/cloud/commandBodies'
import { fingerprintPublicKey } from '../../../features/tm/encryption/enrollmentCrypto'
import { TEAM_MACHINE_CLOUD_SCHEMA_ID, createTeamMachineCloudManifest } from './schema'
import { assertOwnerOnly } from './owner-file'
import { teamMachineStateDir } from './state-paths'

type CloudWriterConfigBase = {
  version: 1
  networkID: string
  schemaID: string
  codecID: string
  origin: string
  authToken: string
  tunnelOrigin: string
  encryptionPublicKey: string
  encryptionKeyFingerprint: string
  keyringPath: string
}

export type CloudWriterConfig = CloudWriterConfigBase &
  (
    | {
        approvesDeviceEnrollments: true
        enrollmentAuthToken: string
      }
    | {
        approvesDeviceEnrollments: false
      }
  )

type KeyringFile = {
  version: 1
  currentEpoch: number
  keys: Record<string, string>
}

export function cloudWriterConfigPath() {
  return process.env.TM_CLOUD_CONFIG || join(teamMachineStateDir(), 'cloud-writer.json')
}

export async function loadCloudWriterConfig(path = cloudWriterConfigPath()) {
  await assertOwnerOnly(path)
  const value = JSON.parse(await readFile(path, 'utf8')) as unknown
  if (!isRecord(value) || value.version !== 1) throw new Error('unsupported cloud writer config')
  const expectedKeys = [
    'version',
    'networkID',
    'schemaID',
    'codecID',
    'origin',
    'authToken',
    'approvesDeviceEnrollments',
    'tunnelOrigin',
    'encryptionPublicKey',
    'encryptionKeyFingerprint',
    'keyringPath',
    ...(value.approvesDeviceEnrollments === true ? ['enrollmentAuthToken'] : []),
  ]
  assertExactKeys(value, expectedKeys)
  if (
    typeof value.networkID !== 'string' ||
    !/^[A-Za-z0-9_-]{1,128}$/.test(value.networkID) ||
    value.schemaID !== TEAM_MACHINE_CLOUD_SCHEMA_ID ||
    typeof value.codecID !== 'string' ||
    !value.codecID ||
    typeof value.origin !== 'string' ||
    !isSecureNetworkOrigin(value.origin, value.networkID) ||
    typeof value.authToken !== 'string' ||
    !value.authToken ||
    (value.approvesDeviceEnrollments !== true &&
      value.approvesDeviceEnrollments !== false) ||
    (value.approvesDeviceEnrollments === true &&
      (typeof value.enrollmentAuthToken !== 'string' || !value.enrollmentAuthToken)) ||
    typeof value.tunnelOrigin !== 'string' ||
    !isSecureTunnelOrigin(value.tunnelOrigin) ||
    typeof value.encryptionPublicKey !== 'string' ||
    !isBase64URLBytes(value.encryptionPublicKey, 32) ||
    typeof value.encryptionKeyFingerprint !== 'string' ||
    !isBase64URLBytes(value.encryptionKeyFingerprint, 32) ||
    !hasMatchingFingerprint(value.encryptionPublicKey, value.encryptionKeyFingerprint) ||
    typeof value.keyringPath !== 'string' ||
    !value.keyringPath.startsWith('/')
  ) {
    throw new Error('invalid cloud writer config')
  }
  return value as CloudWriterConfig
}

export async function createTeamMachineCloudCodec(
  config: CloudWriterConfig,
): Promise<EncryptedColumnCodec> {
  const keyring = await loadCloudKeyring(config.keyringPath)
  const codec = createEncryptedColumnCodec({
    manifest: createTeamMachineCloudManifest(config.networkID),
    keyring,
  })
  if (codec.compatibilityID !== config.codecID) {
    throw new Error(
      `cloud writer codec identity mismatch: expected ${config.codecID}, got ${codec.compatibilityID}`,
    )
  }
  return withCloudCommandBodies(codec, createCloudCommandBodies({
    origin: config.origin, authorization: () => ({ auth: config.authToken }),
  }))
}

/**
 * This keyring retains historical keys and resolves them by epoch, so it LOOKS
 * like the content key can be rotated. It cannot, and raising `currentEpoch` is
 * an outage rather than a re-scan: every device including this machine's own
 * approver loses access, and there is no recovery short of re-provisioning the
 * network.
 *
 * `agentbus_network_epoch` is written once, at bootstrap, and nothing advances
 * it (`enrollment-registry.ts:238`). The registry then refuses a wrap whose
 * epoch is not current, and refuses any enrollment that is not `pending`, so an
 * already-active device can never receive a new epoch. A writer encrypting at an
 * epoch the edge does not know makes `assertMachineEnrollment` throw and stops
 * the approval loop for every device at once.
 *
 * What it would take to make rotation real is section C of
 * `plans/enrolled-phone-stays-enrolled.md`.
 */
export async function loadCloudKeyring(path: string): Promise<EncryptionKeyring> {
  await assertOwnerOnly(path)
  const value = JSON.parse(await readFile(path, 'utf8')) as unknown
  if (!isRecord(value) || value.version !== 1 || !isRecord(value.keys)) {
    throw new Error('invalid cloud writer keyring')
  }
  const currentEpoch = value.currentEpoch
  if (!Number.isSafeInteger(currentEpoch) || (currentEpoch as number) < 1) {
    throw new Error('invalid cloud writer current key epoch')
  }
  const keys = new Map<number, Uint8Array>()
  for (const [epochText, encoded] of Object.entries(value.keys)) {
    const epoch = Number(epochText)
    if (!Number.isSafeInteger(epoch) || epoch < 1 || typeof encoded !== 'string') {
      throw new Error('invalid cloud writer key epoch')
    }
    const key = decodeBase64URL(encoded)
    if (key.byteLength !== 32) throw new Error(`cloud writer epoch ${epoch} key is not 32 bytes`)
    keys.set(epoch, key)
  }
  const currentKey = keys.get(currentEpoch as number)
  if (!currentKey) throw new Error('cloud writer current epoch key is missing')
  return {
    current: async () => ({ epoch: currentEpoch as number, key: currentKey }),
    get: async (epoch) => keys.get(epoch),
  }
}

function isSecureTunnelOrigin(value: string) {
  try {
    const url = new URL(value)
    return (
      url.protocol === 'https:' &&
      Boolean(url.hostname) &&
      !url.username &&
      !url.password &&
      url.pathname === '/' &&
      !url.search &&
      !url.hash
    )
  } catch {
    return false
  }
}

function isBase64URLBytes(value: string, bytes: number) {
  try {
    return /^[A-Za-z0-9_-]+$/.test(value) && Buffer.from(value, 'base64url').byteLength === bytes
  } catch {
    return false
  }
}

function hasMatchingFingerprint(publicKey: string, fingerprint: string) {
  return fingerprintPublicKey(new Uint8Array(Buffer.from(publicKey, 'base64url'))) === fingerprint
}

function decodeBase64URL(value: string) {
  if (!/^[A-Za-z0-9_-]+$/.test(value)) throw new Error('invalid base64url key')
  return new Uint8Array(Buffer.from(value, 'base64url'))
}

function isSecureNetworkOrigin(value: string, networkID: string) {
  try {
    const url = new URL(value)
    if (
      !url.hostname ||
      url.username ||
      url.password ||
      url.search ||
      url.hash ||
      url.pathname !== `/${networkID}`
    ) {
      return false
    }
    if (url.protocol === 'https:') return true
    if (url.protocol !== 'http:') return false
    const hostname = url.hostname.toLowerCase()
    return (
      hostname === 'localhost' || hostname === '[::1]' || /^127(?:\.\d{1,3}){3}$/.test(hostname)
    )
  } catch {
    return false
  }
}

function assertExactKeys(value: Record<string, unknown>, expected: string[]) {
  const actual = Object.keys(value).sort()
  const wanted = [...expected].sort()
  if (actual.length !== wanted.length || actual.some((key, index) => key !== wanted[index])) {
    throw new Error('cloud writer config contains unknown or missing fields')
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}
