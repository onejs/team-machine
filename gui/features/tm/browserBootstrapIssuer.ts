import { activeCloudConnection, activeCloudFleetMembership } from './cloud/cloudConnectionRuntime'
import { loadConnectionProfile } from './connectionProfile'
import { encryptionRandomBytes } from './encryption/random'
import { createBrowserBootstrapLink, encodeBrowserBootstrapSecret } from './browserAuth'

/**
 * Issue a browser link from the connected phone's QR anchor. The bearer is read
 * only from the native SecureStore-backed connection profile and is used only in
 * this request; the returned fragment contains the scoped bootstrap secret plus
 * public, signed trust material, never the bearer or content key.
 */
export async function createBrowserBootstrapLinkFromConnectedDevice(
  request: typeof fetch = globalThis.fetch,
): Promise<string> {
  // The issuer is a connected native-device action. Refuse on web so a
  // localStorage-backed web profile can never be treated as a bearer vault.
  if (typeof document !== 'undefined') {
    throw new Error('browser links can only be issued from the connected mobile device')
  }
  const connection = activeCloudConnection()
  const profile = loadConnectionProfile()
  const cloud = profile?.cloud
  const signedApproval = activeCloudFleetMembership()
  if (!cloud?.deviceToken || !profile?.machineEncryptionKey || !signedApproval) {
    throw new Error('connect the phone to cloud sync and refresh its verified fleet snapshot first')
  }
  if (
    cloud.networkID !== connection.networkID ||
    cloud.origin !== connection.target.networkOrigin ||
    profile.machineEncryptionKey.machine_id !== connection.pinnedMachineKey.machine_id ||
    profile.machineEncryptionKey.key_fingerprint !== connection.pinnedMachineKey.key_fingerprint ||
    cloud.adminIdentityPublicKey !== connection.adminIdentityPublicKey ||
    signedApproval.snapshot.network_id !== connection.networkID ||
    signedApproval.snapshot.admin_machine_id !== connection.pinnedMachineKey.machine_id
  ) {
    throw new Error('the connected cloud anchor changed; refresh the QR-pinned connection')
  }

  const random = (size: number) => bytesToBase64URL(encryptionRandomBytes(size))
  const secret = encodeBrowserBootstrapSecret({
    version: 1,
    network_id: cloud.networkID,
    nonce: random(32),
    anchor: {
      cloud: {
        version: cloud.version,
        origin: cloud.origin,
        networkID: cloud.networkID,
        deviceID: cloud.deviceID,
        pairingUrl: cloud.pairingUrl,
        adminIdentityPublicKey: cloud.adminIdentityPublicKey,
      },
      machineEncryptionKey: connection.pinnedMachineKey,
    },
    signed_approval: signedApproval,
  })
  const edgeOrigin = new URL(cloud.origin).origin
  const response = await request(`${edgeOrigin}/auth/browser/bootstrap`, {
    method: 'POST',
    headers: {
      accept: 'application/json',
      authorization: `Bearer ${cloud.deviceToken}`,
      'content-type': 'application/json',
    },
    body: JSON.stringify({ network_id: cloud.networkID, bootstrap_secret: secret }),
  })
  if (!response.ok) {
    throw new Error(`browser link issuance failed (${response.status})`)
  }
  const result = await response.json().catch(() => null) as { version?: unknown; bootstrap_secret?: unknown; expires_at_ms?: unknown } | null
  if (
    !result ||
    result.version !== 1 ||
    result.bootstrap_secret !== secret ||
    typeof result.expires_at_ms !== 'number' ||
    result.expires_at_ms <= Date.now()
  ) {
    throw new Error('browser link issuer returned an invalid response')
  }
  return createBrowserBootstrapLink(secret, edgeOrigin)
}

function bytesToBase64URL(bytes: Uint8Array): string {
  return btoa(String.fromCharCode(...bytes)).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '')
}
