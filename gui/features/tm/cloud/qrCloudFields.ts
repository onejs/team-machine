// Exact parser for the all-or-none cloud credential group emitted by
// `tm app connect`. The physical QR is the trust anchor, so a partial or
// normalized-away value rejects the entire scan.

import { normalizeTeamMachineCloudNetworkOrigin } from '../encryption/edgeTransport'
import { sha256 } from '@noble/hashes/sha2.js'

export type QRCloudFieldsV2 = {
  readonly version: 2
  readonly origin: string
  readonly networkID: string
  readonly deviceID: string
  readonly deviceToken: string
  readonly pairingUrl: string
  readonly adminIdentityPublicKey: string
}

type QRCloudInput = {
  readonly cloud_version: unknown
  readonly cloud_origin: unknown
  readonly cloud_device_id: unknown
  readonly cloud_device_token: unknown
  readonly cloud_pairing_url: unknown
  readonly cloud_admin_identity_public_key: unknown
}

type QRCloudWireInput = {
  readonly v: unknown
  readonly o: unknown
  readonly d: unknown
  readonly b: unknown
  readonly a: unknown
}

export function parseQRCloudFields(value: QRCloudInput): QRCloudFieldsV2 | undefined | null {
  const fields = [
    value.cloud_version,
    value.cloud_origin,
    value.cloud_device_id,
    value.cloud_device_token,
    value.cloud_pairing_url,
    value.cloud_admin_identity_public_key,
  ]
  const present = fields.filter((field) => field !== undefined).length
  if (present === 0) return undefined
  if (present !== fields.length) return null
  if (value.cloud_version !== '2' && value.cloud_version !== 2) return null
  if (
    typeof value.cloud_origin !== 'string' ||
    typeof value.cloud_device_id !== 'string' ||
    typeof value.cloud_device_token !== 'string' ||
    typeof value.cloud_pairing_url !== 'string' ||
    typeof value.cloud_admin_identity_public_key !== 'string'
  ) {
    return null
  }
  const origin = value.cloud_origin.trim()
  const deviceID = value.cloud_device_id
  const deviceToken = value.cloud_device_token
  const pairingUrl = value.cloud_pairing_url
  const adminIdentityPublicKey = value.cloud_admin_identity_public_key
  if (
    !/^[A-Za-z0-9._:-]{1,128}$/.test(deviceID) ||
    deviceToken.length < 1 ||
    deviceToken.length > 2_048 ||
    !/^[\x21-\x7e]+$/.test(deviceToken)
  ) {
    return null
  }
  if (!canonicalEd25519PublicKey(adminIdentityPublicKey)) return null

  try {
    const url = new URL(origin)
    if (
      url.protocol !== 'https:' ||
      url.username !== '' ||
      url.password !== '' ||
      url.search !== '' ||
      url.hash !== ''
    ) {
      return null
    }
    const normalized = normalizeTeamMachineCloudNetworkOrigin(origin)
    if (normalized.origin !== origin) return null
    if (!isExactTailnetPairingUrl(pairingUrl)) return null
    return Object.freeze({
      version: 2,
      origin: normalized.origin,
      networkID: normalized.networkID,
      deviceID,
      deviceToken,
      pairingUrl,
      adminIdentityPublicKey,
    })
  } catch {
    return null
  }
}

export function parseQRCloudWireFields(
  value: QRCloudWireInput,
  machineID: unknown,
  pairingUrl: unknown,
): QRCloudFieldsV2 | undefined | null {
  // `v` is the QR envelope version and doubles as this group's version, so it is
  // present on EVERY v2 link whether or not that link carries cloud fields.
  // Counting it as one of the group's own fields therefore read an ordinary
  // tunnel+LAN QR — what `tm app connect` prints on any machine with no cloud config
  // — as a half-filled cloud group, and rejected the whole pairing link. So
  // presence is decided by the cloud-only fields, and the version is required
  // alongside them once the group is there.
  const cloudFields = [value.o, value.d, value.b, value.a]
  const present = cloudFields.filter((field) => field !== undefined).length
  if (present === 0) return undefined
  if (present !== cloudFields.length || value.v === undefined) return null
  if (
    typeof machineID !== 'string' ||
    !/^[A-Za-z0-9._:-]{1,128}$/.test(machineID) ||
    typeof pairingUrl !== 'string'
  ) {
    return null
  }
  if (
    typeof value.o !== 'string' ||
    value.o.length === 0 ||
    value.o.length > 255 ||
    value.o.includes('/') ||
    value.o.includes('?') ||
    value.o.includes('#')
  ) {
    return null
  }

  const digest = sha256(new TextEncoder().encode(machineID))
  const networkID = `net-${Array.from(digest.subarray(0, 8), (byte) =>
    byte.toString(16).padStart(2, '0'),
  ).join('')}`
  let origin: string
  try {
    const url = new URL(`https://${value.o}/${networkID}`)
    if (
      url.protocol !== 'https:' ||
      url.username !== '' ||
      url.password !== '' ||
      url.search !== '' ||
      url.hash !== '' ||
      url.host !== value.o ||
      url.pathname !== `/${networkID}`
    ) {
      return null
    }
    origin = url.toString().replace(/\/$/, '')
  } catch {
    return null
  }

  return parseQRCloudFields({
    cloud_version: value.v,
    cloud_origin: origin,
    cloud_device_id: value.d,
    cloud_device_token: value.b,
    cloud_pairing_url: pairingUrl,
    cloud_admin_identity_public_key: value.a,
  })
}

function canonicalEd25519PublicKey(value: string): boolean {
  if (!/^[A-Za-z0-9+/]{43}=$/.test(value)) return false
  try {
    const decoded = atob(value)
    return decoded.length === 32 && btoa(decoded) === value
  } catch {
    return false
  }
}

function isExactTailnetPairingUrl(raw: string): boolean {
  try {
    const url = new URL(raw)
    if (
      url.protocol !== 'http:' ||
      url.username !== '' ||
      url.password !== '' ||
      url.pathname !== '/' ||
      url.search !== '' ||
      url.hash !== '' ||
      url.port === ''
    ) {
      return false
    }
    const octets = url.hostname.split('.').map(Number)
    if (
      octets.length !== 4 ||
      octets.some((octet) => !Number.isInteger(octet) || octet < 0 || octet > 255) ||
      octets[0] !== 100 ||
      octets[1]! < 64 ||
      octets[1]! > 127
    ) {
      return false
    }
    // URL serializes a bare authority with `/`; that is the only parser-added
    // byte we allow. Everything else must be literal and canonical.
    return url.href === `${raw}/`
  } catch {
    return false
  }
}
