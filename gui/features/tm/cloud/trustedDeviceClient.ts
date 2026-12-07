import type { FetchRequest } from '../types'
// Machine-local trusted-device registration client — the caller (client) side of
// the pairing Contract A (plans/cloud-pairing-registry.md, reviewed + landed at
// origin/main 2fc125ac). These are the standalone HTTP primitives: submit the
// trust request and poll its status against the DIRECT tailnet daemon endpoint.
//
// Fail-closed by construction: every non-success status becomes a typed
// TrustedDeviceError so the caller never proceeds to register the pinned resolver
// or enable command-send on a pending/denied/expired/unauthorized result. The
// stateful poll loop (1s->5s backoff, 5-min foreground window) + resume rules +
// the QR/connect wiring live in the connect/enrollment layer that drives these.
//
// The caller MUST pass the QR's dedicated tailnet pairing URL + the literal daemon
// bearer; this client sends only `Authorization: Bearer` (no PIN, no tunnel
// marker) and validates that the returned record matches the request it made — a
// daemon that echoes a different device/key is a trust failure.

import { decodeBase64URL } from '../encryption/encoding'
import { fingerprintPublicKey } from '../encryption/enrollmentCrypto'

export type TrustedDeviceRecipient = {
  readonly public_key: string
  readonly key_fingerprint: string
}

export type TrustedDevicePending = {
  readonly version: 1
  readonly state: 'pending'
  readonly request_id: string
  readonly network_id: string
  readonly device_id: string
  readonly public_key: string
  readonly key_fingerprint: string
  readonly requested_at_ms: number
  readonly expires_at_ms: number
}

export type TrustedDeviceActive = {
  readonly version: 1
  readonly state: 'active'
  readonly request_id: string
  readonly network_id: string
  readonly device_id: string
  readonly public_key: string
  readonly key_fingerprint: string
  readonly requested_at_ms: number
  readonly paired_at_ms: number
}

export type TrustedDeviceRecord = TrustedDevicePending | TrustedDeviceActive

export function displayTrustedDeviceFingerprint(value: string): string {
  return value.replace(/(.{4})(?=.)/g, '$1 ')
}

// terminal reasons the caller must branch on: 'denied' stops the flow (owner must
// rotate the connect bearer); 'expired'/'gone-unknown' permit a re-POST of the
// retained recipient; 'conflict' stops pairing until the conflict is resolved;
// 'unauthorized' means the bearer/transport was refused.
export type TrustedDeviceErrorKind =
  | 'unauthorized'
  | 'denied'
  | 'expired'
  | 'unknown'
  | 'conflict'
  | 'malformed'
  | 'too-large'
  | 'storage'
  | 'record-mismatch'
  | 'unexpected'

export class TrustedDeviceError extends Error {
  readonly kind: TrustedDeviceErrorKind
  constructor(kind: TrustedDeviceErrorKind, message: string) {
    super(message)
    this.name = 'TrustedDeviceError'
    this.kind = kind
  }
}

function endpoint(pairingUrl: string, path: string): string {
  return `${pairingUrl.replace(/\/+$/, '')}${path}`
}

function bearerHeader(daemonBearer: string): { readonly authorization: string } {
  if (!daemonBearer) throw new TrustedDeviceError('unauthorized', 'daemon bearer is required')
  return { authorization: `Bearer ${daemonBearer}` }
}

function authHeaders(daemonBearer: string): Record<string, string> {
  return { ...bearerHeader(daemonBearer), 'content-type': 'application/json' }
}

// map a non-2xx status to its typed fail-closed error. The 410 "gone" body is
// exact-parsed and (for poll) bound to the request id — an invalid/missing reason
// or a body for a different request is a trust failure, not a retryable expiry.
async function failFor(response: Response, expectedRequestID?: string): Promise<never> {
  const status = response.status
  if (status === 401) throw new TrustedDeviceError('unauthorized', 'daemon refused the trust request (401)')
  if (status === 404) throw new TrustedDeviceError('unknown', 'trust request id is unknown (404)')
  if (status === 409) {
    const body = await response.json().catch(() => null)
    const reason = typeof body?.error === 'string' ? body.error : 'the daemon could not accept the pairing request'
    throw new TrustedDeviceError('conflict', `${reason} (409)`)
  }
  if (status === 413) throw new TrustedDeviceError('too-large', 'trust request body too large (413)')
  if (status === 400) throw new TrustedDeviceError('malformed', 'trust request rejected as malformed (400)')
  if (status === 500) throw new TrustedDeviceError('storage', 'daemon trust registry storage error (500)')
  if (status === 410) {
    const body = await response.json().catch(() => null)
    if (typeof body !== 'object' || body === null || Array.isArray(body)) {
      throw new TrustedDeviceError('malformed', 'trust gone body is not an object')
    }
    const gone = body as Record<string, unknown>
    if (Object.keys(gone).sort().join(',') !== 'reason,request_id,state,version') {
      throw new TrustedDeviceError('malformed', 'trust gone body has unknown or missing fields')
    }
    if (
      gone.version !== 1 ||
      gone.state !== 'gone' ||
      !decodesToBytes(gone.request_id, 16) ||
      (gone.reason !== 'denied' && gone.reason !== 'expired')
    ) {
      throw new TrustedDeviceError('malformed', 'trust gone body is invalid')
    }
    // a gone body for a different request must not be accepted as this request's
    // expiry/denial (only expiry permits an automatic re-POST).
    if (expectedRequestID !== undefined && gone.request_id !== expectedRequestID) {
      throw new TrustedDeviceError('record-mismatch', 'trust gone body is for a different request id')
    }
    throw new TrustedDeviceError(gone.reason === 'denied' ? 'denied' : 'expired', `trust request gone: ${gone.reason}`)
  }
  throw new TrustedDeviceError('unexpected', `unexpected trust registry status ${status}`)
}

function isNonEmptyString(value: unknown): value is string {
  return typeof value === 'string' && value.length > 0
}

// the daemon's network-id and device-id alphabets (mirrors the edge network
// normalizer and the control-protocol identifier). A merely-non-empty id is not
// enough — reject anything outside the exact alphabet/length.
function isNetworkID(value: unknown): value is string {
  return typeof value === 'string' && /^[A-Za-z0-9_-]{1,128}$/.test(value)
}

function isDeviceID(value: unknown): value is string {
  return typeof value === 'string' && /^[A-Za-z0-9._:-]{1,128}$/.test(value)
}

function isPositiveInteger(value: unknown): boolean {
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= 1
}

// true iff value is a base64url string decoding to exactly `bytes` bytes.
function decodesToBytes(value: unknown, bytes: number): boolean {
  if (typeof value !== 'string') return false
  try {
    decodeBase64URL(value, bytes)
    return true
  } catch {
    return false
  }
}

function parseTrustedDeviceRecord(value: unknown): TrustedDeviceRecord {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    throw new TrustedDeviceError('malformed', 'trust record is not an object')
  }
  const body = value as Record<string, unknown>
  const base =
    body.state === 'pending'
      ? ['version', 'state', 'request_id', 'network_id', 'device_id', 'public_key', 'key_fingerprint', 'requested_at_ms', 'expires_at_ms']
      : body.state === 'active'
        ? ['version', 'state', 'request_id', 'network_id', 'device_id', 'public_key', 'key_fingerprint', 'requested_at_ms', 'paired_at_ms']
        : null
  if (!base) throw new TrustedDeviceError('malformed', `unexpected trust record state ${String(body.state)}`)
  const keys = Object.keys(body).sort()
  if (keys.join(',') !== [...base].sort().join(',')) {
    throw new TrustedDeviceError('malformed', 'trust record has unknown or missing fields')
  }
  // the state-specific timestamp: pending carries expires_at_ms, active paired_at_ms.
  const stateTimestamp = body.state === 'pending' ? body.expires_at_ms : body.paired_at_ms
  if (
    body.version !== 1 ||
    !isNonEmptyString(body.request_id) ||
    !isNetworkID(body.network_id) ||
    !isDeviceID(body.device_id) ||
    !isNonEmptyString(body.public_key) ||
    !isNonEmptyString(body.key_fingerprint) ||
    !isPositiveInteger(body.requested_at_ms) ||
    !isPositiveInteger(stateTimestamp)
  ) {
    throw new TrustedDeviceError('malformed', 'trust record has invalid fields')
  }
  // the state timestamp must be ordered relative to the request time, not just a
  // positive integer on its own: a pending record must expire strictly AFTER it
  // was requested, and an active record must be paired AT OR AFTER the request.
  // A daemon echoing an inverted pair (expires/paired before requested_at_ms) is
  // nonsensical and must not be trusted.
  const requestedAt = body.requested_at_ms as number
  const timestamp = stateTimestamp as number
  const orderedInTime = body.state === 'pending' ? timestamp > requestedAt : timestamp >= requestedAt
  if (!orderedInTime) {
    throw new TrustedDeviceError('malformed', 'trust record timestamps are not ordered after the request time')
  }
  // request_id is a 128-bit (16-byte) base64url id; reject anything else.
  if (!decodesToBytes(body.request_id, 16)) {
    throw new TrustedDeviceError('malformed', 'trust record request_id is not a 128-bit base64url id')
  }
  // public_key is a 32-byte base64url X25519 key; recompute the fingerprint the
  // daemon claims, exactly like the daemon does. A non-32-byte key is malformed
  // (not a raw decode throw).
  if (!decodesToBytes(body.public_key, 32)) {
    throw new TrustedDeviceError('malformed', 'trust record public_key is not a 32-byte base64url key')
  }
  const publicKey = decodeBase64URL(body.public_key, 32)
  if (fingerprintPublicKey(publicKey) !== body.key_fingerprint) {
    throw new TrustedDeviceError('malformed', 'trust record fingerprint does not match its public key')
  }
  return body as unknown as TrustedDeviceRecord
}

// the returned record must match what we asked for; a daemon echoing a different
// device or key is a trust failure, not a routine record.
// the HTTP status and the record state must agree: 202 is pending, 200 is active.
// A daemon that returns 200 with a pending record (or 202 with an active one) is
// inconsistent and must not be trusted.
function assertStatusMatchesState(httpStatus: number, record: TrustedDeviceRecord): void {
  const expected = httpStatus === 202 ? 'pending' : 'active'
  if (record.state !== expected) {
    throw new TrustedDeviceError('malformed', `HTTP ${httpStatus} does not match record state ${record.state}`)
  }
}

function assertMatchesRequest(
  record: TrustedDeviceRecord,
  expected: { networkID: string; deviceID: string; recipient: TrustedDeviceRecipient }
): void {
  if (
    record.network_id !== expected.networkID ||
    record.device_id !== expected.deviceID ||
    record.public_key !== expected.recipient.public_key ||
    record.key_fingerprint !== expected.recipient.key_fingerprint
  ) {
    throw new TrustedDeviceError('record-mismatch', 'daemon returned a trust record for a different device/key')
  }
}

// POST the trust request. Returns the pending (202) or active (200) record; throws
// a typed TrustedDeviceError on every other status. The caller then polls or, on
// 200, proceeds to edge enrollment.
export async function submitTrustedDeviceRequest(options: {
  readonly pairingUrl: string
  readonly daemonBearer: string
  readonly networkID: string
  readonly deviceID: string
  readonly recipient: TrustedDeviceRecipient
  readonly pairingNonce?: string
  readonly fetch?: FetchRequest
}): Promise<TrustedDeviceRecord> {
  const request = options.fetch ?? globalThis.fetch
  const headers: Record<string, string> = authHeaders(options.daemonBearer)
  if (options.pairingNonce) headers['x-team-machine-pairing-nonce'] = options.pairingNonce
  const response = await request(endpoint(options.pairingUrl, '/api/cloud/trusted-devices'), {
    method: 'POST',
    // never let ambient cookies ride the pairing request: the endpoint accepts a
    // literal daemon Bearer ONLY and refuses cookie auth, so omit credentials.
    credentials: 'omit',
    headers,
    body: JSON.stringify({
      version: 1,
      network_id: options.networkID,
      device_id: options.deviceID,
      recipient: {
        version: 1,
        algorithm: 'X25519',
        public_key: options.recipient.public_key,
        key_fingerprint: options.recipient.key_fingerprint,
      },
    }),
  })
  if (response.status !== 202 && response.status !== 200) await failFor(response)
  const record = parseTrustedDeviceRecord(await response.json().catch(() => null))
  assertStatusMatchesState(response.status, record)
  assertMatchesRequest(record, options)
  return record
}

// Poll one trust request's status. Returns the pending (202) or active (200)
// record; throws typed errors on 410 (denied/expired), 404, 401. Requires a
// non-empty bearer, and verifies the returned record is for the SAME request id
// and the SAME device/network/key we are polling — a daemon that returns a record
// for a different request or identity is a trust failure, not a status update.
export async function pollTrustedDeviceStatus(options: {
  readonly pairingUrl: string
  readonly daemonBearer: string
  readonly requestID: string
  readonly networkID: string
  readonly deviceID: string
  readonly recipient: TrustedDeviceRecipient
  readonly fetch?: FetchRequest
}): Promise<TrustedDeviceRecord> {
  const request = options.fetch ?? globalThis.fetch
  const response = await request(
    endpoint(options.pairingUrl, `/api/cloud/trusted-devices/requests/${encodeURIComponent(options.requestID)}`),
    { credentials: 'omit', headers: bearerHeader(options.daemonBearer) }
  )
  if (response.status !== 202 && response.status !== 200) await failFor(response, options.requestID)
  const record = parseTrustedDeviceRecord(await response.json().catch(() => null))
  assertStatusMatchesState(response.status, record)
  if (record.request_id !== options.requestID) {
    throw new TrustedDeviceError('record-mismatch', 'daemon returned a status for a different request id')
  }
  assertMatchesRequest(record, options)
  return record
}
