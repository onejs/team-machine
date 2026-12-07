import {
  decodeBase64URL,
  encodeBase64URL,
} from '../../../features/tm/encryption/encoding'

const WAKE_TOKEN_VERSION = 1
const WAKE_TOKEN_LIFETIME_MS = 60_000
const WAKE_TOKEN_CLOCK_SKEW_MS = 5_000

type WakeTokenPayloadV1 = {
  readonly version: 1
  readonly network_id: string
  readonly device_id: string
  readonly issued_at_ms: number
  readonly expires_at_ms: number
}

export async function mintCloudWakeToken(options: {
  readonly secret: string
  readonly networkID: string
  readonly deviceID: string
  readonly now?: () => number
}): Promise<string> {
  validateSecret(options.secret)
  validateIdentifier(options.networkID, 'wake network')
  validateIdentifier(options.deviceID, 'wake device')
  const issuedAt = (options.now ?? Date.now)()
  if (!Number.isSafeInteger(issuedAt) || issuedAt < 1) {
    throw new Error('wake token clock is invalid')
  }
  const payload: WakeTokenPayloadV1 = {
    version: WAKE_TOKEN_VERSION,
    network_id: options.networkID,
    device_id: options.deviceID,
    issued_at_ms: issuedAt,
    expires_at_ms: issuedAt + WAKE_TOKEN_LIFETIME_MS,
  }
  const encodedPayload = encodeBase64URL(
    new TextEncoder().encode(JSON.stringify(payload))
  )
  const signature = await sign(encodedPayload, options.secret)
  return `${encodedPayload}.${encodeBase64URL(signature)}`
}

export async function verifyCloudWakeToken(options: {
  readonly token: string | null
  readonly secret: string | undefined
  readonly networkID: string
  readonly now?: () => number
}): Promise<boolean> {
  if (!options.secret) return false
  try {
    validateSecret(options.secret)
    validateIdentifier(options.networkID, 'wake network')
    if (!options.token) return false
    const parts = options.token.split('.')
    if (parts.length !== 2) return false
    const [encodedPayload, encodedSignature] = parts
    const signature = decodeBase64URL(encodedSignature, 32)
    const expected = await sign(encodedPayload, options.secret)
    if (!constantTimeEqual(signature, expected)) return false

    const payload = parsePayload(
      JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(decodeBase64URL(encodedPayload)))
    )
    const now = (options.now ?? Date.now)()
    return (
      payload.network_id === options.networkID &&
      payload.issued_at_ms <= now + WAKE_TOKEN_CLOCK_SKEW_MS &&
      payload.expires_at_ms >= now &&
      payload.expires_at_ms - payload.issued_at_ms === WAKE_TOKEN_LIFETIME_MS
    )
  } catch {
    return false
  }
}

function parsePayload(value: unknown): WakeTokenPayloadV1 {
  if (!isRecord(value)) throw new Error('wake token payload must be an object')
  const keys = Object.keys(value).sort()
  const expected = [
    'device_id',
    'expires_at_ms',
    'issued_at_ms',
    'network_id',
    'version',
  ]
  if (keys.length !== expected.length || keys.some((key, index) => key !== expected[index])) {
    throw new Error('wake token payload contains forbidden fields')
  }
  if (
    value.version !== WAKE_TOKEN_VERSION ||
    !Number.isSafeInteger(value.issued_at_ms) ||
    !Number.isSafeInteger(value.expires_at_ms)
  ) {
    throw new Error('wake token payload is invalid')
  }
  validateIdentifier(value.network_id, 'wake network')
  validateIdentifier(value.device_id, 'wake device')
  return value as WakeTokenPayloadV1
}

async function sign(payload: string, secret: string) {
  const key = await crypto.subtle.importKey(
    'raw',
    new TextEncoder().encode(secret),
    { name: 'HMAC', hash: 'SHA-256' },
    false,
    ['sign']
  )
  return new Uint8Array(
    await crypto.subtle.sign('HMAC', key, new TextEncoder().encode(payload))
  )
}

function validateSecret(secret: string) {
  if (new TextEncoder().encode(secret).byteLength < 32) {
    throw new Error('wake token secret must be at least 32 bytes')
  }
}

function validateIdentifier(value: unknown, label: string): asserts value is string {
  if (
    typeof value !== 'string' ||
    value.length < 1 ||
    value.length > 128 ||
    !/^[A-Za-z0-9._:-]+$/.test(value)
  ) {
    throw new Error(`${label} is invalid`)
  }
}

function constantTimeEqual(left: Uint8Array, right: Uint8Array) {
  if (left.byteLength !== right.byteLength) return false
  let difference = 0
  for (let index = 0; index < left.byteLength; index++) {
    difference |= left[index] ^ right[index]
  }
  return difference === 0
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}
