import { expect, test } from 'bun:test'
import { x25519 } from '@noble/curves/ed25519.js'

import { refreshCloudProfile } from './cloudProfileRefresh'
import { encodeBase64URL } from '../encryption/encoding'
import { fingerprintPublicKey } from '../encryption/enrollmentCrypto'
import { parseConnectPayload } from '../../../interface/tm/mobile/connectPayload'
import type { ConnectionProfile, ResolvedEndpoint } from '../connectionProfile'
import type { DeviceKeyStore } from '../encryption/deviceKeyStoreContract'

const MACHINE_ID = 'mc-1'
const MACHINE_PRIVATE = new Uint8Array(32).fill(4)
const MACHINE_PUBLIC = x25519.getPublicKey(MACHINE_PRIVATE)
const DEVICE_PRIVATE = new Uint8Array(32).fill(9)
const OTHER_MACHINE_PUBLIC = x25519.getPublicKey(new Uint8Array(32).fill(5))
// canonical padded base64 of 32 bytes, which is what the QR's `a=` field must be
const ADMIN_IDENTITY_KEY = Buffer.from(new Uint8Array(32).fill(11)).toString('base64')

const ENDPOINT: ResolvedEndpoint = {
  baseUrl: 'http://100.64.0.1:7777',
  token: 'daemon-bearer',
  transport: 'direct',
}

test('a rotated device token is adopted from the machine the phone is already talking to', async () => {
  const calls: { url: string; body: unknown }[] = []
  const next = await refreshCloudProfile({
    profile: savedProfile(),
    endpoint: ENDPOINT,
    store: store(),
    fetch: respondWith(connectUrl({ deviceToken: 'phone-rotated' }), calls),
  })

  expect(next?.cloud?.deviceToken).toBe('phone-rotated')
  // unchanged pairing state rides through untouched
  expect(next?.token).toBe('daemon-bearer')
  expect(next?.machineEncryptionKey).toEqual(savedProfile().machineEncryptionKey)
  expect(next?.cloudEnrollment).toEqual(savedProfile().cloudEnrollment)
  expect(calls[0]!.url).toBe('http://100.64.0.1:7777/api/cloud/connect-profile')
  expect(calls[0]!.body).toMatchObject({ version: 1, device_id: 'phone-1' })
})

// The network id is not on the wire: it is derived as sha256 of the machine id,
// so pinning the machine key also pins the network. A response cannot move this
// phone to another network however it is crafted, and the refresh never has to
// decide whether to discard an enrollment.
test('the network follows the pinned machine id and cannot be moved by a response', async () => {
  const next = await refreshCloudProfile({
    profile: savedProfile(),
    endpoint: ENDPOINT,
    store: store(),
    fetch: respondWith(connectUrl({ deviceToken: 'phone-rotated' })),
  })

  expect(next?.cloud?.networkID).toBe(savedProfile().cloud!.networkID)
  expect(next?.cloudEnrollment).toEqual(savedProfile().cloudEnrollment)
})

// This is the anti-substitution rule. Without it, anyone who got hold of the
// daemon bearer could re-point the phone at a network they control, which would
// make the refresh WIDER than the QR it is meant to replace.
test('a profile that moves the pinned machine key is refused', async () => {
  for (const moved of [
    { machinePublicKey: OTHER_MACHINE_PUBLIC },
    { machineID: 'mc-imposter' },
  ]) {
    const next = await refreshCloudProfile({
      profile: savedProfile(),
      endpoint: ENDPOINT,
      store: store(),
      fetch: respondWith(connectUrl({ deviceToken: 'phone-rotated', ...moved })),
    })
    expect(next).toBeNull()
  }
})

test('a revoked device is told no and keeps its saved profile', async () => {
  const next = await refreshCloudProfile({
    profile: savedProfile(),
    endpoint: ENDPOINT,
    store: store(),
    fetch: async () => new Response('unauthorized', { status: 401 }),
  })

  expect(next).toBeNull()
})

test('unchanged credentials produce no write', async () => {
  const next = await refreshCloudProfile({
    profile: savedProfile(),
    endpoint: ENDPOINT,
    store: store(),
    fetch: respondWith(connectUrl({})),
  })

  expect(next).toBeNull()
})

// Refreshing a broken cloud credential over the cloud is circular, and the
// owner's case is a phone on a LAN whose cloud credential already stopped
// working.
test('only a direct carrier may refresh', async () => {
  for (const endpoint of [
    { ...ENDPOINT, transport: 'cloud' as const },
    { ...ENDPOINT, transport: 'tunnel' as const },
    { ...ENDPOINT, token: undefined },
  ]) {
    const next = await refreshCloudProfile({
      profile: savedProfile(),
      endpoint,
      store: store(),
      fetch: () => {
        throw new Error('must not reach the network')
      },
    })
    expect(next).toBeNull()
  }
})

function respondWith(url: string, calls?: { url: string; body: unknown }[]) {
  return (async (input: RequestInfo | URL, init?: RequestInit) => {
    calls?.push({ url: String(input), body: JSON.parse(String(init?.body ?? 'null')) })
    return new Response(JSON.stringify({ version: 3, connection_url: url }), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    })
  })
}

// the same shape `tm app connect` emits, so these tests exercise the real parser
// rather than a hand-rolled stand-in
function connectUrl(options: {
  deviceToken?: string
  machinePublicKey?: Uint8Array
  machineID?: string
}) {
  const parts = [
    'v=2',
    't=daemon-bearer',
    'u=http%3A%2F%2F100.64.0.1%3A7777',
    `i=${options.machineID ?? MACHINE_ID}`,
    `k=${encodeBase64URL(options.machinePublicKey ?? MACHINE_PUBLIC)}`,
    `x=${encodeURIComponent('https://tunnel.example.com/')}`,
    `p=${encodeURIComponent('123456')}`,
    `o=${encodeURIComponent('cloud.example.com')}`,
    `d=${encodeURIComponent('phone-1')}`,
    `b=${encodeURIComponent(options.deviceToken ?? 'phone-first')}`,
    `a=${encodeURIComponent(ADMIN_IDENTITY_KEY)}`,
  ]
  return `agentbus://connect?${parts.join('&')}`
}

function savedProfile(): ConnectionProfile {
  const scanned = parseConnectPayload(connectUrl({}))
  if (!scanned?.cloud || !scanned.machineEncryptionKey) {
    throw new Error('test fixture does not parse as a real connect payload')
  }
  return {
    urls: ['http://100.64.0.1:7777', 'http://192.168.1.4:7777'],
    token: 'daemon-bearer',
    machineEncryptionKey: scanned.machineEncryptionKey,
    cloud: scanned.cloud,
    cloudEnrollment: { enrollment_request_id: 'enrollment-1' } as never,
  }
}

function store(): DeviceKeyStore {
  return {
    listDeviceKeys: async () => [
      {
        version: 1,
        algorithm: 'X25519',
        deviceID: 'phone-1',
        keyFingerprint: fingerprintPublicKey(x25519.getPublicKey(DEVICE_PRIVATE)),
        publicKey: x25519.getPublicKey(DEVICE_PRIVATE),
        privateKey: DEVICE_PRIVATE,
        createdAtMs: 1,
      },
    ],
  } as unknown as DeviceKeyStore
}

