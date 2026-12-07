import assert from 'node:assert/strict'

import { parseQRCloudFields, parseQRCloudWireFields } from './qrCloudFields'

const adminIdentityPublicKey = btoa(String.fromCharCode(...new Uint8Array(32).fill(19)))
const valid = {
  cloud_version: '2',
  cloud_origin: 'https://edge.example.com/netA',
  cloud_device_id: 'phone-1',
  cloud_device_token: 'phone-bearer',
  cloud_pairing_url: 'http://100.64.0.1:7777',
  cloud_admin_identity_public_key: adminIdentityPublicKey,
}

assert.equal(
  parseQRCloudFields({
    cloud_version: undefined,
    cloud_origin: undefined,
    cloud_device_id: undefined,
    cloud_device_token: undefined,
    cloud_pairing_url: undefined,
    cloud_admin_identity_public_key: undefined,
  }),
  undefined,
)
assert.deepEqual(parseQRCloudFields(valid), {
  version: 2,
  origin: 'https://edge.example.com/netA',
  networkID: 'netA',
  deviceID: 'phone-1',
  deviceToken: 'phone-bearer',
  pairingUrl: 'http://100.64.0.1:7777',
  adminIdentityPublicKey,
})

for (const name of Object.keys(valid)) {
  assert.equal(
    parseQRCloudFields({ ...valid, [name]: undefined }),
    null,
    `${name} cannot be omitted from the all-or-none group`,
  )
}

for (const origin of [
  'http://127.0.0.1:9500/netA',
  'http://edge.example.com/netA',
  'https://edge.example.com',
  'https://edge.example.com/netA/',
  'https://edge.example.com/netA/extra',
  'https://edge.example.com/netA?x=1',
  'https://edge.example.com/netA#frag',
  'https://edge.example.com/net%20A',
  'https://edge.example.com:443@evil.example/netA',
  'https://edge.example.com/netA/../netB',
  'https://EDGE.EXAMPLE.COM/netA',
  'https://edge.example.com:443/netA',
  'not a url',
]) {
  assert.equal(parseQRCloudFields({ ...valid, cloud_origin: origin }), null, origin)
}

for (const pairingUrl of [
  'http://192.168.1.2:7777',
  'http://100.63.255.255:7777',
  'http://100.128.0.1:7777',
  'https://100.64.0.1:7777',
  'http://100.64.0.1',
  'http://100.64.0.1:7777/path',
  'http://100.64.0.1:7777?token=no',
  'http://user@100.64.0.1:7777',
]) {
  assert.equal(parseQRCloudFields({ ...valid, cloud_pairing_url: pairingUrl }), null, pairingUrl)
}

assert.equal(parseQRCloudFields({ ...valid, cloud_version: '1' }), null)
assert.equal(parseQRCloudFields({ ...valid, cloud_device_id: '' }), null)
assert.equal(parseQRCloudFields({ ...valid, cloud_device_id: 'bad id' }), null)
assert.equal(parseQRCloudFields({ ...valid, cloud_device_token: '' }), null)
assert.equal(parseQRCloudFields({ ...valid, cloud_device_token: 'bad token\n' }), null)
assert.equal(
  parseQRCloudFields({ ...valid, cloud_admin_identity_public_key: adminIdentityPublicKey.slice(1) }),
  null,
)

const wire = {
  v: '2',
  o: 'edge.example.com',
  d: 'phone-1',
  b: 'phone-bearer',
  a: adminIdentityPublicKey,
}
assert.deepEqual(parseQRCloudWireFields(wire, 'mc-test', 'http://100.64.0.1:7777'), {
  version: 2,
  origin: 'https://edge.example.com/net-ab49bc7d32266cd2',
  networkID: 'net-ab49bc7d32266cd2',
  deviceID: 'phone-1',
  deviceToken: 'phone-bearer',
  pairingUrl: 'http://100.64.0.1:7777',
  adminIdentityPublicKey,
})
for (const name of Object.keys(wire)) {
  assert.equal(
    parseQRCloudWireFields({ ...wire, [name]: undefined }, 'mc-test', 'http://100.64.0.1:7777'),
    null,
    `${name} cannot be omitted from the compact cloud group`,
  )
}
assert.equal(parseQRCloudWireFields(wire, 'mc-test', undefined), null)
assert.equal(parseQRCloudWireFields({ ...wire, o: 'https://edge.example.com' }, 'mc-test', 'http://100.64.0.1:7777'), null)

console.log('qrCloudFields.test.ts: complete cloud QR credential group verified')
