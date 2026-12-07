import { decodeBase64URL } from '../../../features/tm/encryption/encoding'
import { fingerprintPublicKey } from '../../../features/tm/encryption/enrollmentCrypto'

export type ActiveTrustedDevice = {
  readonly deviceID: string
  readonly publicKey: Uint8Array
  readonly publicKeyEncoded: string
  readonly keyFingerprint: string
  readonly pairedAtMs: number
}

export async function fetchActiveTrustedDevices(options: {
  readonly origin: string
  readonly headers: Readonly<Record<string, string>>
  readonly fetch?: typeof fetch
}) {
  const response = await (options.fetch ?? fetch)(`${options.origin}/api/cloud/trusted-devices`, {
    headers: options.headers,
  })
  if (!response.ok) throw new Error(`trusted device registry failed: ${response.status}`)
  return parseActiveTrustedDevices(await response.json())
}

export async function fetchActiveEncryptionRecipients(options: {
  readonly origin: string
  readonly headers: Readonly<Record<string, string>>
  readonly fetch?: typeof fetch
}) {
  const response = await (options.fetch ?? fetch)(
    `${options.origin}/api/cloud/encryption-recipients`,
    { headers: options.headers },
  )
  if (!response.ok) throw new Error(`encryption recipient registry failed: ${response.status}`)
  const body = record(await response.json(), 'encryption recipient registry')
  exactKeys(body, ['version', 'recipients'])
  if (body.version !== 1 || !Array.isArray(body.recipients)) {
    throw new Error('invalid encryption recipient registry')
  }
  return parseTrustedDeviceEntries(body.recipients)
}

export function parseActiveTrustedDevices(value: unknown): readonly ActiveTrustedDevice[] {
  const body = record(value, 'trusted device registry')
  exactKeys(body, ['version', 'devices'])
  if (body.version !== 1 || !Array.isArray(body.devices)) {
    throw new Error('invalid trusted device registry')
  }
  return parseTrustedDeviceEntries(body.devices)
}

function parseTrustedDeviceEntries(entries: readonly unknown[]): readonly ActiveTrustedDevice[] {
  const fingerprints = new Set<string>()
  const deviceIDs = new Set<string>()
  return entries.map((entry) => {
    const device = record(entry, 'trusted device')
    exactKeys(device, ['version', 'device_id', 'public_key', 'key_fingerprint', 'paired_at_ms'])
    if (
      device.version !== 1 ||
      !identifier(device.device_id) ||
      typeof device.public_key !== 'string' ||
      typeof device.key_fingerprint !== 'string' ||
      !Number.isSafeInteger(device.paired_at_ms) ||
      Number(device.paired_at_ms) < 1
    ) {
      throw new Error('invalid trusted device')
    }
    const publicKey = decodeBase64URL(device.public_key, 32)
    if (fingerprintPublicKey(publicKey) !== device.key_fingerprint) {
      throw new Error('trusted device key fingerprint mismatch')
    }
    if (fingerprints.has(device.key_fingerprint) || deviceIDs.has(device.device_id)) {
      throw new Error('trusted device registry contains duplicate identities')
    }
    fingerprints.add(device.key_fingerprint)
    deviceIDs.add(device.device_id)
    return {
      deviceID: device.device_id,
      publicKey: publicKey.slice(),
      publicKeyEncoded: device.public_key,
      keyFingerprint: device.key_fingerprint,
      pairedAtMs: Number(device.paired_at_ms),
    }
  })
}

function record(value: unknown, label: string): Record<string, unknown> {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    throw new Error(`${label} must be an object`)
  }
  return value as Record<string, unknown>
}

function exactKeys(value: Record<string, unknown>, allowed: readonly string[]) {
  const keys = Object.keys(value).sort()
  if (keys.join(',') !== [...allowed].sort().join(',')) {
    throw new Error('trusted device payload contains unknown or missing fields')
  }
}

function identifier(value: unknown): value is string {
  return (
    typeof value === 'string' &&
    value.length >= 1 &&
    value.length <= 128 &&
    /^[A-Za-z0-9._:-]+$/.test(value)
  )
}
