import assert from 'node:assert/strict'

import { flushHttpPullTransports } from 'limesync/client'

import { encodeBase64URL } from '../encryption/encoding'
import { fingerprintPublicKey } from '../encryption/enrollmentCrypto'
import type { EncryptionEnrollmentStatusV1 } from '../encryption/protocol'
import { activateCloudConnection } from './cloudConnectionEngine'
import {
  activeCloudConnection,
  clearCloudConnection,
  cloudConnectionMode,
  cloudTransportStatus,
  reportCloudSyncState,
  requireCloudConnection,
  requireDaemonConnection,
  setBrowserCloudEdgeActive,
  subscribeCloudConnectionMode,
  subscribeCloudTransportStatus,
} from './cloudConnectionRuntime'
import { prepareCloudZeroConnection } from './cloudZeroTarget'
import {
  cloudRoutePresentation,
  cloudSyncPresentation,
} from './useCloudTransportStatus'

const networkID = 'runtime-net'
const machinePublicKey = new Uint8Array(32).fill(17)
const recipientPublicKey = new Uint8Array(32).fill(23)
const pinnedMachineKey = {
  version: 1 as const,
  machine_id: 'machine-runtime',
  public_key: encodeBase64URL(machinePublicKey),
  key_fingerprint: fingerprintPublicKey(machinePublicKey),
}
const status = {
  version: 1,
  state: 'active',
  current_epoch: 1,
  network_id: networkID,
  enrollment_request_id: 'enrollment-runtime',
  recipient_device_id: 'phone-runtime',
  recipient: {
    version: 1,
    algorithm: 'X25519',
    public_key: encodeBase64URL(recipientPublicKey),
    key_fingerprint: fingerprintPublicKey(recipientPublicKey),
  },
  wrapped_epochs: [1],
  acknowledged_epochs: [1],
} as EncryptionEnrollmentStatusV1
const contentKey = new Uint8Array(32).fill(31)
const store = {
  async availability() {
    return { available: true as const, provider: 'one-secure-store' as const }
  },
  async listDeviceKeys() {
    return []
  },
  async saveDeviceKey() {},
  async removeDeviceKey() {},
  async listContentKeys(requestedNetworkID: string) {
    return requestedNetworkID === networkID
      ? [{ version: 1 as const, networkID, epoch: 1, key: contentKey.slice(), installedAtMs: 0 }]
      : []
  },
  async saveContentKey() {},
  async removeContentKey() {},
}
const inputs = {
  anchor: {
    cloud: {
      version: 2 as const,
      origin: `http://127.0.0.1:9991/${networkID}`,
      networkID,
      deviceID: 'phone-runtime',
      deviceToken: 'phone-runtime-token',
      pairingUrl: 'http://100.64.0.1:7777',
      adminIdentityPublicKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
    },
    machineEncryptionKey: pinnedMachineKey,
  },
  status,
  store,
  auth: 'phone-runtime-token',
}

const modeTransitions: string[] = []
const transportTransitions: string[] = []
const unsubscribeMode = subscribeCloudConnectionMode(() =>
  modeTransitions.push(cloudConnectionMode()),
)
const unsubscribeTransport = subscribeCloudTransportStatus(() => {
  const transport = cloudTransportStatus()
  transportTransitions.push(`${transport.mode}:${transport.syncState}`)
})
clearCloudConnection()
assert.equal(cloudConnectionMode(), 'daemon')
assert.deepEqual(cloudTransportStatus(), {
  mode: 'daemon',
  syncState: 'inactive',
  syncOrigin: null,
  directRoutes: [],
})
requireCloudConnection()
assert.equal(cloudConnectionMode(), 'blocked')
assert.throws(() => requireDaemonConnection('spawn'), /not active/)
setBrowserCloudEdgeActive(true)
assert.equal(cloudConnectionMode(), 'browser')
assert.throws(() => requireDaemonConnection('spawn'), /not active/)
setBrowserCloudEdgeActive(false)
assert.equal(cloudConnectionMode(), 'blocked')

const activated = activateCloudConnection(inputs)
assert.equal(cloudConnectionMode(), 'edge')
assert.equal(cloudTransportStatus().syncState, 'connecting')
assert.equal(cloudTransportStatus().syncOrigin, inputs.anchor.cloud.origin)
reportCloudSyncState('unavailable')
assert.deepEqual(cloudSyncPresentation(cloudTransportStatus()), {
  label: 'unavailable',
  color: 'red10',
})
reportCloudSyncState('connected')
assert.equal(cloudTransportStatus().syncState, 'connected')
assert.deepEqual(cloudSyncPresentation(cloudTransportStatus()), {
  label: 'connected',
  color: 'green10',
})
assert.deepEqual(cloudRoutePresentation('lan'), {
  label: 'LAN',
  color: 'green10',
})
assert.equal(activeCloudConnection(), activated, 'Zero and commands share one immutable target snapshot')
assert.throws(() => requireDaemonConnection('spawn'), /encrypted cloud command or capability carrier/)

const zeroConnection = await prepareCloudZeroConnection()
assert.equal(zeroConnection?.origin, inputs.anchor.cloud.origin)
assert.equal(zeroConnection?.auth, inputs.auth)

clearCloudConnection()
assert.equal(cloudConnectionMode(), 'daemon')
unsubscribeMode()
unsubscribeTransport()
assert.deepEqual(modeTransitions, ['blocked', 'browser', 'blocked', 'edge', 'daemon'])
assert.deepEqual(transportTransitions, [
  'blocked:inactive',
  'browser:inactive',
  'blocked:inactive',
  'edge:connecting',
  'edge:unavailable',
  'edge:connected',
  'daemon:inactive',
])
flushHttpPullTransports()

console.log('cloudConnectionRuntime.test.ts: one target and blocked state verified')
