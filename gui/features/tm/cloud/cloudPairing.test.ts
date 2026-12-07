import assert from 'node:assert/strict'

import type {
  DeviceKeyMaterialV1,
  DeviceKeyStore,
  StoredContentKeyV1,
} from '../encryption/deviceKeyStoreContract'
import { encodeBase64URL } from '../encryption/encoding'
import { fingerprintPublicKey, wrapEnrollmentContentKey } from '../encryption/enrollmentCrypto'
import type {
  CreateEncryptionEnrollmentRequestV1,
  EncryptionEnrollmentStatusV1,
  WrappedContentKeyV1,
} from '../encryption/protocol'
import { clearCloudConnection, cloudConnectionMode } from './cloudConnectionRuntime'
import {
  activatePreferredConnectionProfile,
  pairAndActivateCloudConnection,
  restoreCloudConnection,
} from './cloudPairing'

class MemoryDeviceKeyStore implements DeviceKeyStore {
  deviceKeys: DeviceKeyMaterialV1[] = []
  contentKeys: StoredContentKeyV1[] = []

  async availability() {
    return { available: true as const, provider: 'one-secure-store' as const }
  }
  async listDeviceKeys(deviceID: string) {
    return this.deviceKeys.filter((key) => key.deviceID === deviceID)
  }
  async saveDeviceKey(key: DeviceKeyMaterialV1) {
    this.deviceKeys.push({
      ...key,
      publicKey: key.publicKey.slice(),
      privateKey: key.privateKey.slice(),
    })
  }
  async removeDeviceKey(deviceID: string, keyFingerprint: string) {
    this.deviceKeys = this.deviceKeys.filter(
      (key) => key.deviceID !== deviceID || key.keyFingerprint !== keyFingerprint,
    )
  }
  async listContentKeys(networkID: string) {
    return this.contentKeys.filter((key) => key.networkID === networkID)
  }
  async saveContentKey(key: StoredContentKeyV1) {
    this.contentKeys = this.contentKeys.filter(
      (current) => current.networkID !== key.networkID || current.epoch !== key.epoch,
    )
    this.contentKeys.push({ ...key, key: key.key.slice() })
  }
  async removeContentKey(networkID: string, epoch: number) {
    this.contentKeys = this.contentKeys.filter(
      (key) => key.networkID !== networkID || key.epoch !== epoch,
    )
  }
}

const networkID = 'pairing-net'
const deviceID = 'phone-pairing'
const requestID = encodeBase64URL(new Uint8Array(16).fill(5))
const contentKey = new Uint8Array(32).fill(41)
const machinePublicKey = new Uint8Array(32).fill(47)
const calls: string[] = []
let status: EncryptionEnrollmentStatusV1 | undefined
let wrap: WrappedContentKeyV1 | undefined

const request = (async (input: RequestInfo | URL, init?: RequestInit) => {
  const url = String(input)
  calls.push(`${init?.method ?? 'GET'} ${new URL(url).pathname}`)
  if (url.startsWith('http://100.64.0.1:7777/api/cloud/trusted-devices')) {
    const body = JSON.parse(String(init?.body)) as {
      recipient: CreateEncryptionEnrollmentRequestV1['recipient']
    }
    return Response.json(
      {
        version: 1,
        state: 'active',
        request_id: requestID,
        network_id: networkID,
        device_id: deviceID,
        public_key: body.recipient.public_key,
        key_fingerprint: body.recipient.key_fingerprint,
        requested_at_ms: 1,
        paired_at_ms: 2,
      },
      { status: 200 },
    )
  }
  if (url.endsWith('/encryption/enrollments') && init?.method === 'POST') {
    const enrollment = JSON.parse(String(init.body)) as CreateEncryptionEnrollmentRequestV1
    const sealed = wrapEnrollmentContentKey({
      networkID,
      epoch: 1,
      enrollmentRequestID: 'edge-enrollment-1',
      recipientDeviceID: enrollment.device_id,
      recipient: enrollment.recipient,
      contentKey,
      randomBytes: (length) => new Uint8Array(length).fill(9),
    })
    wrap = sealed.wrap
    status = {
      version: 1,
      network_id: networkID,
      enrollment_request_id: 'edge-enrollment-1',
      recipient_device_id: enrollment.device_id,
      recipient: enrollment.recipient,
      current_epoch: 1,
      wrapped_epochs: [1],
      acknowledged_epochs: [],
      state: 'pending',
    }
    return Response.json(status)
  }
  if (url.endsWith('/edge-enrollment-1/wraps/1')) return Response.json(wrap)
  if (url.endsWith('/edge-enrollment-1') && init?.method === undefined) {
    return Response.json(status)
  }
  if (url.endsWith('/edge-enrollment-1/ack') && init?.method === 'POST') {
    status = {
      ...status!,
      state: 'active',
      current_epoch: 1,
      acknowledged_epochs: [1],
      activated_at_ms: 3,
    }
    return Response.json(status)
  }
  throw new Error(`unexpected pairing request ${url}`)
})

let randomSample = 0
const store = new MemoryDeviceKeyStore()
const fleetPersistence = {
  load: async () => null,
  compareAndSet: async () => true,
}
const refreshFleet = async () => ({})
clearCloudConnection()
const target = await pairAndActivateCloudConnection({
  cloud: {
    version: 2,
    origin: `https://edge.example.com/${networkID}`,
    networkID,
    deviceID,
    deviceToken: 'phone-token',
    pairingUrl: 'http://100.64.0.1:7777',
    adminIdentityPublicKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
  },
  machineEncryptionKey: {
    version: 1,
    machine_id: 'machine-pairing',
    public_key: encodeBase64URL(machinePublicKey),
    key_fingerprint: fingerprintPublicKey(machinePublicKey),
  },
  daemonBearer: 'daemon-token',
  store,
  randomBytes: (length) => {
    randomSample += 1
    return Uint8Array.from({ length }, (_, index) => (index * 11 + randomSample * 17) & 0xff)
  },
  isForeground: () => true,
  waitForForeground: async () => {},
  fetch: request,
  fleetPersistence,
  refreshFleet,
})

assert.equal(cloudConnectionMode(), 'edge')
assert.equal(target.target.networkOrigin, `https://edge.example.com/${networkID}`)
assert.equal(store.deviceKeys.length, 1, 'private device key persists before enrollment')
assert.deepEqual(store.contentKeys[0]?.key, contentKey, 'wrapped content key is installed locally')
assert.deepEqual(calls, [
  'POST /api/cloud/trusted-devices',
  'POST /pairing-net/encryption/enrollments',
  'GET /pairing-net/encryption/enrollments/edge-enrollment-1/wraps/1',
  'POST /pairing-net/encryption/enrollments/edge-enrollment-1/ack',
])

clearCloudConnection()
await restoreCloudConnection({
  cloud: {
    version: 2,
    origin: `https://edge.example.com/${networkID}`,
    networkID,
    deviceID,
    deviceToken: 'phone-token',
    pairingUrl: 'http://100.64.0.1:7777',
    adminIdentityPublicKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
  },
  machineEncryptionKey: target.pinnedMachineKey,
  persistedStatus: target.target.status,
  store,
  randomBytes: (length) => new Uint8Array(length).fill(4),
  fetch: request,
  fleetPersistence,
  refreshFleet,
})
assert.equal(cloudConnectionMode(), 'edge', 'cold launch restores the pinned cloud runtime')
assert.equal(calls.at(-1), 'GET /pairing-net/encryption/enrollments/edge-enrollment-1')

clearCloudConnection()
await assert.rejects(
  restoreCloudConnection({
    cloud: {
      version: 2,
      origin: `https://edge.example.com/${networkID}`,
      networkID,
      deviceID,
      deviceToken: 'phone-token',
      pairingUrl: 'http://100.64.0.1:7777',
      adminIdentityPublicKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
    },
    machineEncryptionKey: target.pinnedMachineKey,
    persistedStatus: target.target.status,
    store,
    randomBytes: (length) => new Uint8Array(length).fill(4),
    fetch: () => Promise.reject(new Error('edge unavailable')),
    fleetPersistence,
    refreshFleet,
  }),
  /edge unavailable/,
)
assert.equal(
  cloudConnectionMode(),
  'daemon',
  'failed cold restore releases the authenticated daemon fallback',
)

const originalFetch = globalThis.fetch
globalThis.fetch = Object.assign(
  async () => Response.json({ version: 'test' }),
  { preconnect: originalFetch.preconnect },
)
try {
  const preferred = await activatePreferredConnectionProfile({
    profile: {
      urls: ['http://192.168.1.20:7777'],
      token: 'daemon-token',
      transport: 'auto',
    },
    store,
    randomBytes: (length) => new Uint8Array(length).fill(7),
    probeTimeoutMs: 50,
    probeAttempts: 1,
  })
  assert.equal(preferred?.transport, 'daemon', 'automatic chooses a reachable daemon')
  assert.equal(
    preferred?.endpoint?.baseUrl,
    'http://192.168.1.20:7777',
    'automatic returns the direct socket origin',
  )
  assert.equal(cloudConnectionMode(), 'daemon', 'a reachable daemon does not activate cloud')
} finally {
  globalThis.fetch = originalFetch
}

clearCloudConnection()
const unnecessaryDaemonProbes: string[] = []
globalThis.fetch = Object.assign((input: RequestInfo | URL) => {
  unnecessaryDaemonProbes.push(String(input))
  return Promise.resolve(Response.json({ version: 'test' }))
}, { preconnect: originalFetch.preconnect })
try {
  const preferred = await activatePreferredConnectionProfile({
    profile: {
      urls: ['http://192.168.1.20:7777'],
      token: 'daemon-token',
      tunnelUrl: 'https://machine.example.com',
      pin: '123456',
      transport: 'auto',
      cloud: {
        version: 2,
        origin: `https://edge.example.com/${networkID}`,
        networkID,
        deviceID,
        deviceToken: 'phone-token',
        pairingUrl: 'http://100.64.0.1:7777',
        adminIdentityPublicKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      },
      cloudEnrollment: target.target.status,
      machineEncryptionKey: target.pinnedMachineKey,
    },
    store,
    randomBytes: (length) => new Uint8Array(length).fill(7),
    probeTimeoutMs: 50,
    probeAttempts: 1,
    fetch: request,
    fleetPersistence,
    refreshFleet,
  })
  assert.equal(preferred?.transport, 'cloud', 'an enrolled automatic profile activates the fleet')
  assert.equal(cloudConnectionMode(), 'edge')
  assert.deepEqual(
    unnecessaryDaemonProbes,
    [],
    'an enrolled fleet does not pin automatic routing to the first reachable daemon',
  )
} finally {
  globalThis.fetch = originalFetch
  clearCloudConnection()
}

clearCloudConnection()
const fallbackDaemonProbes: string[] = []
globalThis.fetch = Object.assign((input: RequestInfo | URL) => {
  fallbackDaemonProbes.push(String(input))
  return Promise.resolve(Response.json({ version: 'test' }))
}, { preconnect: originalFetch.preconnect })
let failedCloudRestores = 0
try {
  const preferred = await activatePreferredConnectionProfile({
    profile: {
      urls: ['http://192.168.1.20:7777'],
      token: 'daemon-token',
      transport: 'auto',
      cloud: {
        version: 2,
        origin: `https://edge.example.com/${networkID}`,
        networkID,
        deviceID,
        deviceToken: 'phone-token',
        pairingUrl: 'http://100.64.0.1:7777',
        adminIdentityPublicKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      },
      cloudEnrollment: target.target.status,
      machineEncryptionKey: target.pinnedMachineKey,
    },
    store,
    randomBytes: (length) => new Uint8Array(length).fill(7),
    probeTimeoutMs: 50,
    probeAttempts: 1,
    fetch: (() => {
      failedCloudRestores += 1
      return Promise.reject(new Error('edge unavailable'))
    }),
    fleetPersistence,
    refreshFleet,
  })
  assert.equal(failedCloudRestores, 1, 'automatic attempts its enrolled fleet first')
  assert.equal(preferred?.transport, 'daemon', 'automatic falls back when fleet restore fails')
  assert(
    fallbackDaemonProbes.some((url) => url.startsWith('http://192.168.1.20:7777')),
    'the daemon fallback is probed after cloud restoration fails',
  )
} finally {
  globalThis.fetch = originalFetch
  clearCloudConnection()
}

clearCloudConnection()
const timedFallbackProbes: string[] = []
globalThis.fetch = Object.assign((input: RequestInfo | URL) => {
  timedFallbackProbes.push(String(input))
  return Promise.resolve(Response.json({ version: 'test' }))
}, { preconnect: originalFetch.preconnect })
let stalledCloudSignal: AbortSignal | undefined
try {
  const transport = await Promise.race([
    activatePreferredConnectionProfile({
      profile: {
        urls: ['http://192.168.1.20:7777'],
        token: 'daemon-token',
        transport: 'auto',
        cloud: {
          version: 2,
          origin: `https://edge.example.com/${networkID}`,
          networkID,
          deviceID,
          deviceToken: 'phone-token',
          pairingUrl: 'http://100.64.0.1:7777',
          adminIdentityPublicKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
        },
        cloudEnrollment: target.target.status,
        machineEncryptionKey: target.pinnedMachineKey,
      },
      store,
      randomBytes: (length) => new Uint8Array(length).fill(7),
      probeTimeoutMs: 50,
      probeAttempts: 1,
      cloudRestoreTimeoutMs: 10,
      fetch: ((_input: RequestInfo | URL, init?: RequestInit) => {
        stalledCloudSignal = init?.signal ?? undefined
        return new Promise<Response>((_resolve, reject) => {
          init?.signal?.addEventListener('abort', () => reject(new Error('cloud restore aborted')))
        })
      }),
      fleetPersistence,
      refreshFleet,
    }).then((preferred) => preferred?.transport ?? null),
    new Promise<'test-timeout'>((resolve) => setTimeout(() => resolve('test-timeout'), 100)),
  ])
  assert.equal(transport, 'daemon', 'a stalled fleet restore falls back within its deadline')
  assert.equal(stalledCloudSignal?.aborted, true, 'the stalled edge request is aborted')
  assert(
    timedFallbackProbes.some((url) => url.startsWith('http://192.168.1.20:7777')),
    'the daemon fallback runs after the fleet deadline',
  )
} finally {
  globalThis.fetch = originalFetch
  clearCloudConnection()
}

clearCloudConnection()
const stalledFleetFallbackProbes: string[] = []
globalThis.fetch = Object.assign((input: RequestInfo | URL) => {
  stalledFleetFallbackProbes.push(String(input))
  return Promise.resolve(Response.json({ version: 'test' }))
}, { preconnect: originalFetch.preconnect })
let stalledFleetSignal: AbortSignal | undefined
try {
  const transport = await Promise.race([
    activatePreferredConnectionProfile({
      profile: {
        urls: ['http://192.168.1.20:7777'],
        token: 'daemon-token',
        transport: 'auto',
        cloud: {
          version: 2,
          origin: `https://edge.example.com/${networkID}`,
          networkID,
          deviceID,
          deviceToken: 'phone-token',
          pairingUrl: 'http://100.64.0.1:7777',
          adminIdentityPublicKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
        },
        cloudEnrollment: target.target.status,
        machineEncryptionKey: target.pinnedMachineKey,
      },
      store,
      randomBytes: (length) => new Uint8Array(length).fill(7),
      probeTimeoutMs: 50,
      probeAttempts: 1,
      cloudRestoreTimeoutMs: 10,
      fetch: request,
      fleetPersistence,
      refreshFleet: (_persistence, options) => {
        stalledFleetSignal = options.signal
        return new Promise(() => {})
      },
    }).then((preferred) => preferred?.transport ?? null),
    new Promise<'test-timeout'>((resolve) => setTimeout(() => resolve('test-timeout'), 100)),
  ])
  assert.equal(transport, 'daemon', 'a stalled fleet command falls back within the deadline')
  assert.equal(stalledFleetSignal?.aborted, true, 'the stalled fleet refresh is cancelled')
  assert(
    stalledFleetFallbackProbes.some((url) => url.startsWith('http://192.168.1.20:7777')),
    'the daemon fallback runs after a stalled fleet command',
  )
} finally {
  globalThis.fetch = originalFetch
  clearCloudConnection()
}

console.log(
  'cloudPairing.test.ts: direct trust, edge enrollment, possession, and activation verified',
)
