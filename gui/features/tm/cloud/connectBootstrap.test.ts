import assert from 'node:assert/strict'

import { encodeBase64URL } from '../encryption/encoding'
import { parseConnectPayload } from '../../../interface/tm/mobile/connectPayload'
import { resolveCloudConnectBootstrap } from './connectBootstrap'

const machineKey = encodeBase64URL(new Uint8Array(32).fill(11))
const identityKey = btoa(String.fromCharCode(...new Uint8Array(32).fill(19)))
const scanned = parseConnectPayload(
  `agentbus://connect?v=3&t=daemon-token&u=http://100.64.0.1:7777&u=http://192.168.1.5:7777&i=mc-test&k=${machineKey}`,
)
assert(scanned)
const complete =
  `agentbus://connect?v=2&t=daemon-token&u=http://100.64.0.1:7777` +
  `&x=https%3A%2F%2Ftunnel-epsilon.example.invalid&p=123456&i=mc-test&k=${machineKey}` +
  `&o=edge.example.com&d=phone-1&b=phone-token&a=${encodeURIComponent(identityKey)}`

let observedAuthorization = ''
const profile = await resolveCloudConnectBootstrap(
  scanned,
  {
    baseUrl: 'http://100.64.0.1:7777',
    token: 'daemon-token',
    transport: 'direct',
  },
  async (_input, init) => {
    observedAuthorization = new Headers(init?.headers).get('authorization') ?? ''
    return new Response(JSON.stringify({ version: 3, connection_url: complete }), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    })
  },
)
assert.equal(observedAuthorization, 'Bearer daemon-token')
assert.equal(profile.cloud?.deviceID, 'phone-1')
assert.equal(profile.cloud?.pairingUrl, 'http://100.64.0.1:7777')
assert.deepEqual(profile.urls, ['http://100.64.0.1:7777', 'http://192.168.1.5:7777'])
assert.equal(profile.tunnelUrl, 'https://tunnel-epsilon.example.invalid')
assert.equal(profile.pin, '123456')

await assert.rejects(
  resolveCloudConnectBootstrap(
    scanned,
    {
      baseUrl: 'http://100.64.0.1:7777',
      token: 'daemon-token',
      transport: 'direct',
    },
    async () =>
      new Response(
        JSON.stringify({
          version: 3,
          connection_url: complete.replace('i=mc-test', 'i=mc-other'),
        }),
        { status: 200 },
      ),
  ),
  /does not match the scanned QR/,
)

console.log('connectBootstrap.test.ts: short QR expands only to its pinned direct profile')
