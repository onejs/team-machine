import assert from 'node:assert/strict'
import {
  normalizeEndpointUrl,
  fleetMachineForUrl,
  parseFleetEndpoints,
  type ApiFleetEndpoints,
} from './fleetEndpoints'

// normalizeEndpointUrl lowercases scheme and host, strips trailing slash, and preserves ports
assert.equal(
  normalizeEndpointUrl('http://host-alpha.example.invalid:7777/'),
  'http://host-alpha.example.invalid:7777',
  'mDNS mixed case is lowercased',
)
assert.equal(
  normalizeEndpointUrl('http://host-alpha.example.invalid:7777'),
  'http://host-alpha.example.invalid:7777',
  'lowercase unchanged',
)
assert.equal(
  normalizeEndpointUrl('https://Tunnel-Alpha.Example.Invalid/'),
  'https://tunnel-alpha.example.invalid',
  'https domain is lowercased',
)
assert.equal(
  normalizeEndpointUrl('http://192.0.2.38:7777/'),
  'http://192.0.2.38:7777',
  'IP origin trailing slash stripped',
)
assert.equal(
  normalizeEndpointUrl(''),
  '',
  'empty string handled safely',
)

// fleetMachineForUrl matches regardless of case on either side
const catalog: ApiFleetEndpoints = {
  version: 1,
  refreshed_at: 1000,
  machines: [
    {
      machine_id: 'mc-demo00000009',
      label: 'primary-128',
      role: 'coordinator',
      online: true,
      urls: [
        'http://100.64.0.11:7777',
        'http://host-alpha.example.invalid:7777',
        'http://192.0.2.38:7777',
      ],
      tunnel_url: 'https://tunnel-alpha.example.invalid',
      refreshed_at: 1000,
    },
    {
      machine_id: 'mc-demo00000010',
      label: 'alpha-32',
      role: 'participant',
      online: true,
      urls: [
        'http://100.64.0.12:7777',
        'http://host-alpha-32.example.invalid:7777',
      ],
      tunnel_url: 'https://tunnel-charlie.example.invalid',
      refreshed_at: 1000,
    },
  ],
}

assert.equal(
  fleetMachineForUrl(catalog, 'http://host-alpha.example.invalid:7777')?.machine_id,
  'mc-demo00000009',
  'fleetMachineForUrl matches mixed-case mDNS url against lowercase baseUrl',
)
assert.equal(
  fleetMachineForUrl(catalog, 'http://host-alpha.example.invalid:7777/')?.machine_id,
  'mc-demo00000009',
  'fleetMachineForUrl matches exact-cased url with trailing slash',
)
assert.equal(
  fleetMachineForUrl(catalog, 'https://tunnel-alpha.example.invalid')?.machine_id,
  'mc-demo00000009',
  'fleetMachineForUrl matches mixed-case tunnel url',
)
assert.equal(
  fleetMachineForUrl(catalog, 'http://host-alpha-32.example.invalid:7777')?.machine_id,
  'mc-demo00000010',
  'fleetMachineForUrl matches participant machine',
)
assert.equal(
  fleetMachineForUrl(catalog, 'http://unknown.local:7777'),
  undefined,
  'unmatched url returns undefined',
)

console.log('fleetEndpoints.test passed')
