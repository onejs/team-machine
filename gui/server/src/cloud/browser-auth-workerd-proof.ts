import assert from 'node:assert/strict'
import { ed25519 } from '@noble/curves/ed25519.js'

import { startIsolatedEdge } from './isolated-edge'
import {
  createPossessionAcknowledgement,
  generateDeviceKeyMaterial,
  publicRecipient,
  unwrapEnrollmentContentKey,
  wrapEnrollmentContentKey,
} from '../../../features/tm/encryption/enrollmentCrypto'
import { encodeBase64URL } from '../../../features/tm/encryption/encoding'
import { encodeBrowserBootstrapMaterial } from '../../../features/tm/cloud/browserBootstrapContract'

const networkID = `browser-proof-${crypto.randomUUID().replaceAll('-', '')}`
const phoneToken = `phone-${crypto.randomUUID()}-${crypto.randomUUID()}`
const phoneID = 'phone-browser-proof'
const approverToken = `approver-${crypto.randomUUID()}-${crypto.randomUUID()}`
const machineID = 'machine-browser-proof'
const randomBytes = (size: number) => crypto.getRandomValues(new Uint8Array(size))
const machineKey = generateDeviceKeyMaterial({ deviceID: machineID, randomBytes, createdAtMs: Date.now() })
const adminSecret = ed25519.utils.randomSecretKey()
const adminIdentityPublicKey = ed25519.getPublicKey(adminSecret)

function standardBase64(bytes: Uint8Array): string {
  return btoa(String.fromCharCode(...bytes))
}

function signedApproval() {
  const snapshot = {
    version: 1 as const,
    network_id: networkID,
    revision: 1,
    issued_at_ms: Date.now(),
    admin_machine_id: machineID,
    machines: [{
      version: 1 as const,
      state: 'active' as const,
      encryption_key: {
        version: 1 as const,
        machine_id: machineID,
        public_key: encodeBase64URL(machineKey.publicKey),
        key_fingerprint: machineKey.keyFingerprint,
      },
      rotation: null,
    }],
    devices: [],
  }
  const encoded = new TextEncoder().encode(JSON.stringify(snapshot))
  const domain = new TextEncoder().encode('agentbus-fleet-membership-v1')
  const payload = new Uint8Array(domain.byteLength + 4 + encoded.byteLength)
  payload.set(domain)
  new DataView(payload.buffer).setUint32(domain.byteLength, encoded.byteLength)
  payload.set(encoded, domain.byteLength + 4)
  return {
    version: 1 as const,
    admin_identity_public_key: standardBase64(adminIdentityPublicKey),
    snapshot,
    signature: standardBase64(ed25519.sign(payload, adminSecret)),
  }
}

const approval = signedApproval()
const bootstrapMaterial = () => encodeBrowserBootstrapMaterial({
  version: 1,
  network_id: networkID,
  nonce: encodeBase64URL(randomBytes(32)),
  anchor: {
    cloud: {
      version: 2,
      origin: `https://cloud.example/${networkID}`,
      networkID,
      deviceID: phoneID,
      pairingUrl: 'https://cloud.example/pair',
      adminIdentityPublicKey: approval.admin_identity_public_key,
    },
    machineEncryptionKey: {
      version: 1,
      machine_id: machineID,
      public_key: encodeBase64URL(machineKey.publicKey),
      key_fingerprint: machineKey.keyFingerprint,
    },
  },
  signed_approval: approval,
})

const edge = await startIsolatedEdge({
  networkID,
  devices: [
    { token: phoneToken, networkID, deviceID: phoneID, role: 'device' },
    { token: approverToken, networkID, deviceID: machineID, role: 'approver' },
  ],
})

const origin = edge.baseURL
const networkOrigin = edge.networkOrigin
let cookie = ''

try {
  // Bootstrap a real epoch with the machine approver. The browser enrollment
  // below must receive a current key wrap; a merely pending network would not
  // prove the possession-acknowledgement transition.
  const machineCreate = await fetch(`${networkOrigin}/encryption/enrollments`, {
    method: 'POST',
    headers: { authorization: `Bearer ${approverToken}`, 'content-type': 'application/json' },
    body: JSON.stringify({ version: 1, device_id: machineID, recipient: publicRecipient(machineKey) }),
  })
  assert.equal(machineCreate.status, 201)
  const machinePending = await machineCreate.json() as { enrollment_request_id: string; state: string }
  assert.equal(machinePending.state, 'pending')
  const contentKey = randomBytes(32)
  const machineWrap = wrapEnrollmentContentKey({
    networkID,
    epoch: 1,
    enrollmentRequestID: machinePending.enrollment_request_id,
    recipientDeviceID: machineID,
    recipient: publicRecipient(machineKey),
    contentKey,
    randomBytes,
  })
  const machineStore = await fetch(`${networkOrigin}/encryption/enrollments/${encodeURIComponent(machinePending.enrollment_request_id)}/wraps/1`, {
    method: 'PUT',
    headers: { authorization: `Bearer ${approverToken}`, 'content-type': 'application/json' },
    body: JSON.stringify({ version: 1, wrap: machineWrap.wrap, possession_proof: machineWrap.possessionProof }),
  })
  assert.equal(machineStore.status, 200)
  const machineAck = await fetch(`${networkOrigin}/encryption/enrollments/${encodeURIComponent(machinePending.enrollment_request_id)}/ack`, {
    method: 'POST',
    headers: { authorization: `Bearer ${approverToken}`, 'content-type': 'application/json' },
    body: JSON.stringify(createPossessionAcknowledgement(machineWrap.wrap, contentKey)),
  })
  assert.equal(machineAck.status, 200)
  assert.equal((await machineAck.json()).state, 'active')

  const secret = bootstrapMaterial()
  const unauthorizedIssue = await fetch(`${origin}/auth/browser/bootstrap`, {
    method: 'POST',
    headers: { origin, 'content-type': 'application/json' },
    body: JSON.stringify({ network_id: networkID, bootstrap_secret: secret }),
  })
  assert.equal(unauthorizedIssue.status, 401)
  const issue = await fetch(`${origin}/auth/browser/bootstrap`, {
    method: 'POST',
    headers: {
      authorization: `Bearer ${phoneToken}`,
      origin,
      'content-type': 'application/json',
    },
    body: JSON.stringify({ network_id: networkID, bootstrap_secret: secret }),
  })
  if (issue.status !== 200) throw new Error(`bootstrap issue failed ${issue.status}: ${await issue.text()}`)
  const issued = await issue.json() as { version?: unknown; bootstrap_secret?: unknown; expires_at_ms?: unknown }
  assert.equal(issued.version, 1)
  assert.equal(issued.bootstrap_secret, secret)
  assert.equal(typeof issued.expires_at_ms, 'number')
  assert.ok((issued.expires_at_ms as number) > Date.now())

  const concurrentSecret = bootstrapMaterial()
  const concurrentIssue = await fetch(`${origin}/auth/browser/bootstrap`, {
    method: 'POST',
    headers: { authorization: `Bearer ${phoneToken}`, origin, 'content-type': 'application/json' },
    body: JSON.stringify({ network_id: networkID, bootstrap_secret: concurrentSecret }),
  })
  assert.equal(concurrentIssue.status, 200)

  const noOrigin = await fetch(`${origin}/auth/browser/exchange`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ bootstrap_secret: secret, device_id: 'browser-proof', key_fingerprint: 'fingerprint-browser-proof' }),
  })
  assert.equal(noOrigin.status, 403)

  const browserKey = generateDeviceKeyMaterial({ deviceID: 'browser-proof', randomBytes, createdAtMs: Date.now() })
  const concurrentKey = generateDeviceKeyMaterial({ deviceID: 'browser-concurrent-proof', randomBytes, createdAtMs: Date.now() })
  const concurrentResults = await Promise.all([concurrentKey, browserKey].map((key) => fetch(`${origin}/auth/browser/exchange`, {
    method: 'POST',
    headers: { origin, 'content-type': 'application/json' },
    body: JSON.stringify({ bootstrap_secret: concurrentSecret, device_id: key.deviceID, key_fingerprint: key.keyFingerprint }),
  })))
  assert.equal(concurrentResults.filter((result) => result.status === 200).length, 1)
  assert.equal(concurrentResults.filter((result) => result.status !== 200).length, 1)
  const exchange = await fetch(`${origin}/auth/browser/exchange`, {
    method: 'POST',
    headers: { origin, 'content-type': 'application/json' },
    body: JSON.stringify({ bootstrap_secret: secret, device_id: browserKey.deviceID, key_fingerprint: browserKey.keyFingerprint }),
  })
  assert.equal(exchange.status, 200)
  const setCookie = exchange.headers.get('set-cookie') ?? ''
  assert.match(setCookie, /__Host-tm_session=[^;]+/)
  assert.match(setCookie, /Secure/)
  assert.match(setCookie, /HttpOnly/)
  assert.match(setCookie, /SameSite=Strict/)
  assert.match(setCookie, /Path=\//)
  assert.doesNotMatch(setCookie, /Domain=/)
  cookie = setCookie.split(';', 1)[0]!

  const replay = await fetch(`${origin}/auth/browser/exchange`, {
    method: 'POST',
    headers: { origin, 'content-type': 'application/json' },
    body: JSON.stringify({ bootstrap_secret: secret, device_id: browserKey.deviceID, key_fingerprint: browserKey.keyFingerprint }),
  })
  assert.notEqual(replay.status, 200)

  const unboundSession = await fetch(`${origin}/auth/browser/session`, { headers: { cookie } })
  assert.equal(unboundSession.status, 200)
  assert.deepEqual(await unboundSession.json(), {
    authenticated: false,
    session_authenticated: true,
    enrollment_active: false,
    enrollment_state: 'unbound',
    network_id: networkID,
    device_id: browserKey.deviceID,
  })

  const pending = await fetch(`${networkOrigin}/encryption/enrollments`, {
    method: 'POST',
    headers: { cookie, origin, 'content-type': 'application/json' },
    body: JSON.stringify({ version: 1, device_id: browserKey.deviceID, recipient: publicRecipient(browserKey) }),
  })
  assert.equal(pending.status, 201)
  const pendingValue = await pending.json() as { enrollment_request_id: string; state: string }
  assert.equal(pendingValue.state, 'pending')

  const pendingSession = await fetch(`${origin}/auth/browser/session`, { headers: { cookie } })
  assert.equal(pendingSession.status, 200)
  const pendingSessionValue = await pendingSession.json() as Record<string, unknown>
  assert.equal(pendingSessionValue.authenticated, false)
  assert.equal(pendingSessionValue.session_authenticated, true)
  assert.equal(pendingSessionValue.enrollment_state, 'pending')
  assert.equal(pendingSessionValue.enrollment_request_id, pendingValue.enrollment_request_id)

  const resumed = await fetch(`${networkOrigin}/encryption/enrollments/${encodeURIComponent(pendingValue.enrollment_request_id)}`, { headers: { cookie } })
  assert.equal(resumed.status, 200)
  assert.equal((await resumed.json()).enrollment_request_id, pendingValue.enrollment_request_id)

  // A pending browser may poll only its bound enrollment lifecycle; private
  // sync/control remains fail-closed until possession is acknowledged.
  const pendingPrivate = await fetch(`${networkOrigin}/api/sessions`, { headers: { cookie } })
  assert.notEqual(pendingPrivate.status, 200)

  // This is the phone/machine side of the real transition: deliver the
  // current-epoch wrap, then let the bound browser fetch it and acknowledge
  // possession. The Durable Object, not a helper fake, performs every step.
  const browserWrap = wrapEnrollmentContentKey({
    networkID,
    epoch: 1,
    enrollmentRequestID: pendingValue.enrollment_request_id,
    recipientDeviceID: browserKey.deviceID,
    recipient: publicRecipient(browserKey),
    contentKey,
    randomBytes,
  })
  const delivered = await fetch(`${networkOrigin}/encryption/enrollments/${encodeURIComponent(pendingValue.enrollment_request_id)}/wraps/1`, {
    method: 'PUT',
    headers: { authorization: `Bearer ${approverToken}`, 'content-type': 'application/json' },
    body: JSON.stringify({ version: 1, wrap: browserWrap.wrap, possession_proof: browserWrap.possessionProof }),
  })
  assert.equal(delivered.status, 200)
  const deliveredValue = await delivered.json() as { state: string; wrapped_epochs: number[]; current_epoch: number }
  assert.equal(deliveredValue.state, 'pending')
  assert.deepEqual(deliveredValue.wrapped_epochs, [1])
  assert.equal(deliveredValue.current_epoch, 1)

  const browserFetchedWrap = await fetch(`${networkOrigin}/encryption/enrollments/${encodeURIComponent(pendingValue.enrollment_request_id)}/wraps/1`, {
    headers: { cookie },
  })
  assert.equal(browserFetchedWrap.status, 200)
  const fetchedWrap = await browserFetchedWrap.json()
  assert.deepEqual(unwrapEnrollmentContentKey({ key: browserKey, wrap: fetchedWrap }), contentKey)
  const browserAck = await fetch(`${networkOrigin}/encryption/enrollments/${encodeURIComponent(pendingValue.enrollment_request_id)}/ack`, {
    method: 'POST',
    headers: { cookie, origin, 'content-type': 'application/json' },
    body: JSON.stringify(createPossessionAcknowledgement(fetchedWrap, contentKey)),
  })
  assert.equal(browserAck.status, 200)
  const activeValue = await browserAck.json() as { state: string; acknowledged_epochs: number[] }
  assert.equal(activeValue.state, 'active')
  assert.deepEqual(activeValue.acknowledged_epochs, [1])
  const activeSession = await fetch(`${origin}/auth/browser/session`, { headers: { cookie } })
  assert.equal(activeSession.status, 200)
  const activeSessionValue = await activeSession.json() as Record<string, unknown>
  assert.equal(activeSessionValue.authenticated, true)
  assert.equal(activeSessionValue.session_authenticated, true)

  const crossOriginLogout = await fetch(`${origin}/auth/browser/logout`, { method: 'POST', headers: { cookie, origin: 'https://attacker.example' } })
  assert.equal(crossOriginLogout.status, 403)
  const stillValid = await fetch(`${origin}/auth/browser/session`, { headers: { cookie } })
  assert.equal(stillValid.status, 200)

  const logout = await fetch(`${origin}/auth/browser/logout`, { method: 'POST', headers: { cookie, origin } })
  assert.equal(logout.status, 204)
  const revoked = await fetch(`${origin}/auth/browser/session`, { headers: { cookie } })
  assert.equal(revoked.status, 401)

  console.log('browser auth Workerd proof: issuer, origin, cookie, replay, pending resume, wrap/fetch/ack activation, private-route denial, and logout verified')
} finally {
  await edge.stop()
}
