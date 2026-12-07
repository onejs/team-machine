import { readFile, rm, stat } from 'node:fs/promises'
import { dirname, isAbsolute, join } from 'node:path'

import { createEncryptedColumnCodec } from 'limesync/encryption'

import type { DeviceKeyMaterialV1 } from '../../../features/tm/encryption/deviceKeyStoreContract'
import {
  createPossessionAcknowledgement,
  fingerprintPublicKey,
  publicRecipient,
  unwrapEnrollmentContentKey,
  wrapEnrollmentContentKey,
} from '../../../features/tm/encryption/enrollmentCrypto'
import { decodeBase64URL, encodeBase64URL } from '../../../features/tm/encryption/encoding'
import { TEAM_MACHINE_CLOUD_SCHEMA_ID } from '../../../features/tm/encryption/cloudManifestColumns'
import { createTeamMachineCloudManifest } from '../../../features/tm/encryption/cloudManifestRuntime'
import {
  createEdgeEncryptionEnrollmentTransport,
  normalizeTeamMachineCloudNetworkOrigin,
} from '../../../features/tm/encryption/edgeTransport'
import type { EncryptionEnrollmentStatusV1 } from '../../../features/tm/encryption/protocol'
import { parseBetaEnrollmentBundle } from './beta-bootstrap'
import type { CloudWriterConfig } from './codec'
import { assertOwnerOnly, writeOwnerOnlyJSON } from './owner-file'
import { teamMachineStateDir } from './state-paths'

type MachineRecord = {
  id: string
  encryption_keypair?: {
    version: 1
    algorithm: 'X25519'
    public_key: string
    private_key: string
  }
}

export async function enrollTeamMachineCloudMachine(options: {
  networkOrigin: string
  deviceToken: string
  writerToken: string
  phoneDeviceID: string
  phoneToken: string
  tunnelOrigin: string
  machinePath?: string
  configPath?: string
  keyringPath?: string
  connectPath?: string
  networkPath?: string
  expectedPhonePath?: string
  fetch?: typeof fetch
  randomBytes?: (length: number) => Uint8Array
}) {
  const { origin, networkID } = normalizeTeamMachineCloudNetworkOrigin(options.networkOrigin)
  if (!options.writerToken) throw new Error('cloud writer token is required')
  if (!/^[A-Za-z0-9._:-]{1,128}$/.test(options.phoneDeviceID)) {
    throw new Error('invalid cloud phone device ID')
  }
  if (!options.phoneToken) throw new Error('cloud phone token is required')
  const tunnelOrigin = normalizeTunnelOrigin(options.tunnelOrigin)
  const stateDir = teamMachineStateDir()
  const machinePath = options.machinePath ?? join(stateDir, 'machine.json')
  const key = await loadMachineDeviceKey(machinePath)
  const transport = createEdgeEncryptionEnrollmentTransport({
    networkOrigin: origin,
    authToken: options.deviceToken,
    fetch: options.fetch,
  })
  const randomBytes = options.randomBytes ?? secureRandom
  let status = await transport.createEnrollment({
    version: 1,
    device_id: key.deviceID,
    recipient: publicRecipient(key),
  })
  assertEnrollmentIdentity(status, networkID, key)

  if (status.state === 'revoked') throw new Error('machine cloud encryption enrollment is revoked')
  if (status.state === 'pending' && status.current_epoch === null) {
    const contentKey = randomBytes(32)
    if (contentKey.byteLength !== 32)
      throw new Error('secure random source returned the wrong length')
    const sealed = wrapEnrollmentContentKey({
      networkID,
      epoch: 1,
      enrollmentRequestID: status.enrollment_request_id,
      recipientDeviceID: key.deviceID,
      recipient: status.recipient,
      contentKey,
      randomBytes,
    })
    status = await transport.storeWrappedContentKey({
      version: 1,
      wrap: sealed.wrap,
      possession_proof: sealed.possessionProof,
    })
  }
  if (status.current_epoch === null) throw new Error('cloud enrollment has no content-key epoch')
  if (!status.wrapped_epochs.includes(status.current_epoch)) {
    throw new Error(`cloud enrollment is pending approval for epoch ${status.current_epoch}`)
  }

  const wrap = await transport.fetchWrappedContentKey({
    version: 1,
    network_id: networkID,
    enrollment_request_id: status.enrollment_request_id,
    epoch: status.current_epoch,
  })
  const contentKey = unwrapEnrollmentContentKey({ key, wrap })
  if (status.state === 'pending') {
    status = await transport.acknowledgePossession(
      createPossessionAcknowledgement(wrap, contentKey),
    )
  }
  if (
    status.state !== 'active' ||
    status.current_epoch !== wrap.epoch ||
    !status.acknowledged_epochs.includes(wrap.epoch)
  ) {
    throw new Error('cloud enrollment did not activate the machine')
  }

  const keyringPath =
    options.keyringPath ?? join(stateDir, 'cloud-keyrings', `${networkID}.json`)
  const configPath =
    options.configPath ??
    process.env.TM_CLOUD_CONFIG ??
    join(stateDir, 'cloud-writer.json')
  const connectPath =
    options.connectPath ?? join(stateDir, 'cloud-connect.json')
  const networkPath = options.networkPath ?? join(dirname(machinePath), 'network.json')
  const expectedPhonePath =
    options.expectedPhonePath ??
    join(stateDir, 'cloud-control', 'expected-phone.json')
  if (
    !isAbsolute(keyringPath) ||
    !isAbsolute(configPath) ||
    !isAbsolute(connectPath) ||
    !isAbsolute(networkPath) ||
    !isAbsolute(expectedPhonePath)
  ) {
    throw new Error('cloud enrollment state paths must be absolute')
  }
  let participant = false
  try {
    await stat(networkPath)
    participant = true
  } catch (error) {
    if (!isRecord(error) || error.code !== 'ENOENT') throw error
  }
  const codec = createEncryptedColumnCodec({
    manifest: createTeamMachineCloudManifest(networkID),
    keyring: {
      current: async () => ({ epoch: wrap.epoch, key: contentKey }),
      get: async (epoch) => (epoch === wrap.epoch ? contentKey : undefined),
    },
  })
  const configBase = {
    version: 1,
    networkID,
    schemaID: TEAM_MACHINE_CLOUD_SCHEMA_ID,
    codecID: codec.compatibilityID,
    origin,
    authToken: options.writerToken,
    tunnelOrigin,
    encryptionPublicKey: status.recipient.public_key,
    encryptionKeyFingerprint: status.recipient.key_fingerprint,
    keyringPath,
  } as const
  const config: CloudWriterConfig = participant
    ? { ...configBase, approvesDeviceEnrollments: false }
    : {
        ...configBase,
        approvesDeviceEnrollments: true,
        enrollmentAuthToken: options.deviceToken,
      }
  await writeOwnerOnlyJSON(keyringPath, {
    version: 1,
    currentEpoch: wrap.epoch,
    keys: { [wrap.epoch]: encodeBase64URL(contentKey) },
  })
  await writeOwnerOnlyJSON(configPath, config)
  await writeOwnerOnlyJSON(expectedPhonePath, {
    version: 1,
    network_id: networkID,
    device_id: options.phoneDeviceID,
  })
  if (participant) {
    await rm(connectPath, { force: true })
  } else {
    await writeOwnerOnlyJSON(connectPath, {
      version: 1,
      cloud_origin: origin,
      cloud_device_id: options.phoneDeviceID,
      cloud_device_token: options.phoneToken,
    })
  }
  return { status, config, contentKey: contentKey.slice() }
}

if (import.meta.main) {
  const bundlePath = process.env.TM_CLOUD_ENROLLMENT_BUNDLE
  if (!bundlePath || !isAbsolute(bundlePath)) {
    throw new Error('TM_CLOUD_ENROLLMENT_BUNDLE must be an absolute owner-only path')
  }
  await assertOwnerOnly(bundlePath)
  const bundle = parseBetaEnrollmentBundle(await Bun.file(bundlePath).json())
  const machine = await loadMachineDeviceKey()
  if (machine.deviceID !== bundle.machineID) {
    throw new Error('cloud enrollment bundle targets a different machine')
  }
  const enrolled = await enrollTeamMachineCloudMachine({
    networkOrigin: bundle.networkOrigin,
    deviceToken: bundle.deviceToken,
    writerToken: bundle.writerToken,
    phoneDeviceID: bundle.phoneDeviceID,
    phoneToken: bundle.phoneToken,
    tunnelOrigin: bundle.tunnelOrigin,
  })
  await rm(bundlePath)
  console.log(
    JSON.stringify({
      ok: true,
      networkID: enrolled.status.network_id,
      deviceID: enrolled.status.recipient_device_id,
      epoch: enrolled.status.current_epoch,
      codecID: enrolled.config.codecID,
      configPath:
        process.env.TM_CLOUD_CONFIG ?? join(teamMachineStateDir(), 'cloud-writer.json'),
      bundleConsumed: true,
    }),
  )
}

function normalizeTunnelOrigin(value: string) {
  const url = new URL(value)
  if (
    url.protocol !== 'https:' ||
    !url.hostname ||
    url.username ||
    url.password ||
    url.pathname !== '/' ||
    url.search ||
    url.hash
  ) {
    throw new Error('cloud machine tunnel must be an HTTPS origin')
  }
  return url.origin
}

function parseMachineRecord(value: unknown): MachineRecord {
  if (!isRecord(value) || typeof value.id !== 'string' || !value.id) {
    throw new Error('invalid Team Machine record')
  }
  const encryption = value.encryption_keypair
  if (
    !isRecord(encryption) ||
    encryption.version !== 1 ||
    encryption.algorithm !== 'X25519' ||
    typeof encryption.public_key !== 'string' ||
    typeof encryption.private_key !== 'string'
  ) {
    throw new Error('machine has not created its X25519 encryption enrollment key')
  }
  decodeBase64URL(encryption.public_key, 32)
  decodeBase64URL(encryption.private_key, 32)
  return value as MachineRecord
}

export async function loadMachineDeviceKey(
  machinePath = join(teamMachineStateDir(), 'machine.json'),
): Promise<DeviceKeyMaterialV1> {
  await assertOwnerOnly(machinePath)
  return machineDeviceKey(parseMachineRecord(JSON.parse(await readFile(machinePath, 'utf8'))))
}

function machineDeviceKey(machine: MachineRecord): DeviceKeyMaterialV1 {
  const encryption = machine.encryption_keypair!
  const publicKey = decodeBase64URL(encryption.public_key, 32)
  return {
    version: 1,
    algorithm: 'X25519',
    deviceID: machine.id,
    keyFingerprint: fingerprintPublicKey(publicKey),
    publicKey,
    privateKey: decodeBase64URL(encryption.private_key, 32),
    createdAtMs: 0,
  }
}

function assertEnrollmentIdentity(
  status: EncryptionEnrollmentStatusV1,
  networkID: string,
  key: DeviceKeyMaterialV1,
) {
  const recipient = publicRecipient(key)
  if (
    status.network_id !== networkID ||
    status.recipient_device_id !== key.deviceID ||
    status.recipient.public_key !== recipient.public_key ||
    status.recipient.key_fingerprint !== recipient.key_fingerprint
  ) {
    throw new Error('cloud enrollment identity mismatch')
  }
}

function secureRandom(length: number) {
  return crypto.getRandomValues(new Uint8Array(length))
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}
