import type { FetchRequest } from '../types'
import type { ConnectionProfile, ResolvedEndpoint } from '../connectionProfile'
import { profileFromPayload } from '../connectionProfile'
import type { ConnectPayload } from '../../../interface/tm/mobile/connectPayload'
import { parseConnectPayload } from '../../../interface/tm/mobile/connectPayload'

const MAX_CONNECT_PROFILE_BYTES = 16 * 1024

/**
 * Read a v3 connect-profile body. Pure and non-throwing so each caller keeps its
 * own error contract: the scan below reports a failure to the user, while the
 * background refreshes are silent and must never tear down a working pairing.
 */
export function parseConnectProfileBody(text: string): ConnectPayload | null {
  if (text.length > MAX_CONNECT_PROFILE_BYTES) return null
  let value: unknown
  try {
    value = JSON.parse(text)
  } catch {
    return null
  }
  if (
    typeof value !== 'object' ||
    value === null ||
    Array.isArray(value) ||
    (value as { version?: unknown }).version !== 3 ||
    typeof (value as { connection_url?: unknown }).connection_url !== 'string'
  ) {
    return null
  }
  return parseConnectPayload((value as { connection_url: string }).connection_url)
}

/**
 * Fetch the machine's complete pairing profile: every local candidate, the
 * tunnel URL and its PIN, the machine trust anchor, and the cloud credential
 * group. `GET /api/connect-profile` authenticates on the daemon bearer alone and
 * refuses anything arriving over the tunnel (`require_direct_pairing_credential`
 * in src/serve.rs), which is why both gates are re-checked here before asking.
 */
export async function fetchConnectProfile(
  endpoint: ResolvedEndpoint,
  request: FetchRequest = globalThis.fetch,
): Promise<ConnectPayload> {
  if (endpoint.transport !== 'direct' || !endpoint.token) {
    throw new Error('the connection profile requires the QR-pinned direct connection')
  }
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), 8_000)
  let response: Response
  try {
    response = await request(`${endpoint.baseUrl.replace(/\/+$/, '')}/api/connect-profile`, {
      method: 'GET',
      headers: {
        accept: 'application/json',
        authorization: `Bearer ${endpoint.token}`,
        'x-team-machine-client': 'mobile-connect',
      },
      signal: controller.signal,
    })
  } finally {
    clearTimeout(timer)
  }
  if (!response.ok) {
    throw new Error(`Team Machine rejected its cloud connection profile (${response.status})`)
  }
  const declaredLength = response.headers.get('content-length')
  if (
    declaredLength &&
    (!/^(0|[1-9][0-9]{0,4})$/.test(declaredLength) ||
      Number(declaredLength) > MAX_CONNECT_PROFILE_BYTES)
  ) {
    throw new Error('Team Machine returned an oversized cloud connection profile')
  }
  const payload = parseConnectProfileBody(await response.text())
  if (!payload) {
    throw new Error('Team Machine returned an invalid cloud connection profile')
  }
  return payload
}

export async function resolveCloudConnectBootstrap(
  scanned: ConnectPayload,
  endpoint: ResolvedEndpoint,
  request: FetchRequest = globalThis.fetch,
): Promise<ConnectionProfile> {
  if (!scanned.cloudBootstrap || !scanned.machineEncryptionKey) {
    throw new Error('cloud bootstrap requires the QR-pinned direct connection')
  }
  const complete = await fetchConnectProfile(endpoint, request)
  const normalizedEndpoint = endpoint.baseUrl.replace(/\/+$/, '')
  const scannedUrls = new Set(scanned.baseUrls.map((url) => url.replace(/\/+$/, '')))
  const completeUrls = new Set(complete.baseUrls.map((url) => url.replace(/\/+$/, '')))
  if (
    complete.cloudBootstrap ||
    !complete.cloud ||
    !complete.machineEncryptionKey ||
    complete.token !== scanned.token ||
    complete.machineEncryptionKey.machine_id !== scanned.machineEncryptionKey.machine_id ||
    complete.machineEncryptionKey.public_key !== scanned.machineEncryptionKey.public_key ||
    complete.machineEncryptionKey.key_fingerprint !==
      scanned.machineEncryptionKey.key_fingerprint ||
    !scannedUrls.has(normalizedEndpoint) ||
    completeUrls.size !== 1 ||
    !completeUrls.has(complete.cloud.pairingUrl.replace(/\/+$/, '')) ||
    !scannedUrls.has(complete.cloud.pairingUrl.replace(/\/+$/, ''))
  ) {
    throw new Error('Team Machine cloud connection profile does not match the scanned QR')
  }
  return {
    ...profileFromPayload(complete),
    urls: scanned.baseUrls.slice(),
  }
}
