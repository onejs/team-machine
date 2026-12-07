import type { FetchRequest } from '../types'
// keep an ENROLLED phone's cloud credentials true, instead of frozen at scan time.
//
// `endpointRefresh.ts` already does exactly this for reachability, and its own
// comment says it exists to abolish "the re-pairing this whole mechanism exists
// to abolish". It refreshes urls, tunnel, and pin. It does not refresh the cloud
// credential group, so rotating a device token, a device id, or the network on
// our side still cost the owner a QR scan. This closes the same loop for those.
//
// The daemon endpoint is narrower than the scan-time one on purpose. See
// `connect_profile_refresh_handler` in src/serve.rs: it additionally demands
// proof that this device's key is approved in that machine's trusted-device
// registry right now, so a revoked phone gets nothing.

import { createDeviceProof } from '../encryption/deviceProof'
import { decodeBase64URL } from '../encryption/encoding'
import type { DeviceKeyStore } from '../encryption/deviceKeyStoreContract'
import type { ConnectionProfile, ResolvedEndpoint } from '../connectionProfile'
import { parseConnectPayload } from '../../../interface/tm/mobile/connectPayload'

const MAX_PROFILE_BYTES = 16 * 1024
const REQUEST_TIMEOUT_MS = 8_000

/**
 * Ask the connected machine for this device's current cloud credentials and
 * merge them into the saved profile. Returns null when there is nothing to do or
 * nothing changed, so the caller writes only on a real change.
 *
 * Refuses unless the phone is on a direct carrier holding the daemon bearer. The
 * cloud carrier is deliberately excluded: refreshing a broken cloud credential
 * over the cloud is circular, and the owner's case is a phone on a LAN whose
 * cloud credential has already stopped working.
 */
export async function refreshCloudProfile(options: {
  readonly profile: ConnectionProfile
  readonly endpoint: ResolvedEndpoint
  readonly store: DeviceKeyStore
  readonly now?: () => number
  readonly fetch?: FetchRequest
}): Promise<ConnectionProfile | null> {
  const { profile, endpoint } = options
  const pinned = profile.machineEncryptionKey
  if (!profile.cloud || !pinned) return null
  if (endpoint.transport !== 'direct' || !endpoint.token) return null

  const deviceKeys = await options.store.listDeviceKeys(profile.cloud.deviceID)
  const key = deviceKeys.at(-1)
  if (!key) return null

  const signedAtMs = (options.now ?? Date.now)()
  const proof = createDeviceProof({
    devicePrivateKey: key.privateKey,
    machinePublicKey: decodeBase64URL(pinned.public_key, 32),
    machineID: pinned.machine_id,
    deviceID: profile.cloud.deviceID,
    signedAtMs,
  })

  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), REQUEST_TIMEOUT_MS)
  let response: Response
  try {
    response = await (options.fetch ?? globalThis.fetch)(
      `${endpoint.baseUrl.replace(/\/+$/, '')}/api/cloud/connect-profile`,
      {
        method: 'POST',
        headers: {
          accept: 'application/json',
          'content-type': 'application/json',
          authorization: `Bearer ${endpoint.token}`,
          'x-team-machine-client': 'mobile-connect',
        },
        body: JSON.stringify({
          version: 1,
          device_id: profile.cloud.deviceID,
          signed_at_ms: signedAtMs,
          proof,
        }),
        signal: controller.signal,
      },
    )
  } finally {
    clearTimeout(timer)
  }
  // A 401 is the honest answer for a revoked device, and it is also what an
  // older daemon returns for an unknown route. Either way the saved profile is
  // left exactly as it was: this path never tears down a working pairing, it
  // only ever installs a newer one.
  if (!response.ok) return null

  const text = await response.text()
  if (text.length > MAX_PROFILE_BYTES) return null
  let value: unknown
  try {
    value = JSON.parse(text)
  } catch {
    return null
  }
  if (
    typeof value !== 'object' ||
    value === null ||
    (value as { version?: unknown }).version !== 3 ||
    typeof (value as { connection_url?: unknown }).connection_url !== 'string'
  ) {
    return null
  }
  const complete = parseConnectPayload((value as { connection_url: string }).connection_url)
  if (!complete?.cloud || !complete.machineEncryptionKey) return null

  // The anti-substitution rule, and the reason a stolen daemon bearer cannot
  // re-point this phone at an attacker's network: the machine key was pinned by
  // the physical QR, and a refresh may never move it. `begin_encryption_enrollment`
  // is idempotent, so a machine that has not been re-keyed always returns the
  // same anchor here.
  if (
    complete.machineEncryptionKey.machine_id !== pinned.machine_id ||
    complete.machineEncryptionKey.public_key !== pinned.public_key ||
    complete.machineEncryptionKey.key_fingerprint !== pinned.key_fingerprint
  ) {
    return null
  }
  if (sameCloudCredentials(profile.cloud, complete.cloud)) return null

  // Only the cloud credential group moves. The network id is not carried on the
  // wire at all: `parseQRCloudWireFields` derives it as sha256 of the machine id,
  // the same way `provision-beta.ts` does, so pinning the machine key above also
  // pins the network. A refresh can therefore deliver a rotated device token or a
  // moved origin host, and cannot move this phone to a different network however
  // the response is crafted. The enrollment cursor, the daemon bearer, the
  // reachability candidates, and the pinned machine key all ride through
  // untouched.
  return { ...profile, cloud: complete.cloud }
}

function sameCloudCredentials(
  current: ConnectionProfile['cloud'],
  next: NonNullable<ConnectionProfile['cloud']>,
): boolean {
  if (!current) return false
  return (
    current.origin === next.origin &&
    current.networkID === next.networkID &&
    current.deviceID === next.deviceID &&
    current.deviceToken === next.deviceToken &&
    current.pairingUrl === next.pairingUrl &&
    current.adminIdentityPublicKey === next.adminIdentityPublicKey
  )
}
