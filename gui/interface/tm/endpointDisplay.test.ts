// classification test for Settings's endpoint badges + active-row matching.
// see endpointDisplay.ts for the CGNAT + RFC1918 rules. behavioural — no source
// inspection, just exercise the API.

import { strict as assert } from 'node:assert'
import {
  classifyEndpoint,
  credentialsForEndpoint,
  endpointCandidatesFromProfile,
  endpointKindLabel,
  normalizeUrl,
} from './endpointDisplay'

// 100.64.0.0/10 — 100.64.x.x through 100.127.x.x
assert.equal(classifyEndpoint('http://100.64.0.11:7777'), 'tailnet')
assert.equal(classifyEndpoint('http://100.64.0.1'), 'tailnet')
assert.equal(classifyEndpoint('http://100.127.255.255'), 'tailnet')
// 100.128.x is OUTSIDE the CGNAT /10 — must not classify as tailnet
assert.notEqual(classifyEndpoint('http://100.128.0.1'), 'tailnet')
// 100.63.x is also outside
assert.notEqual(classifyEndpoint('http://100.63.0.1'), 'tailnet')

// RFC1918 LAN ranges
assert.equal(classifyEndpoint('http://192.168.1.10'), 'lan')
assert.equal(classifyEndpoint('http://10.0.0.1'), 'lan')
assert.equal(classifyEndpoint('http://172.16.0.1'), 'lan')
assert.equal(classifyEndpoint('http://172.31.255.255'), 'lan')
// 172.32 is outside the /12
assert.notEqual(classifyEndpoint('http://172.32.0.1'), 'lan')

// Cloudflare tunnel hostnames
assert.equal(
  classifyEndpoint('https://temporary-contracts-throughout-ended.trycloudflare.com'),
  'tunnel'
)
assert.equal(classifyEndpoint('https://my-tunnel.cfargotunnel.com'), 'tunnel')
assert.equal(classifyEndpoint('https://foo.trycloudflare.com:443'), 'tunnel')

// explicit tunnelUrl match wins over host pattern: if the profile says THIS
// specific URL is the tunnel, trust that over heuristics.
const customTunnel = 'https://custom.example.com'
assert.equal(classifyEndpoint(customTunnel, customTunnel), 'tunnel')
// a different URL still gets normal classification
assert.equal(classifyEndpoint('http://100.64.0.11:7777', customTunnel), 'tailnet')

// loopback
assert.equal(classifyEndpoint('http://127.0.0.1:7777'), 'loopback')
assert.equal(classifyEndpoint('http://localhost:7777'), 'loopback')
assert.equal(classifyEndpoint('http://[::1]:7777'), 'loopback')

// handles empty / malformed input without throwing
assert.equal(classifyEndpoint(''), 'other')
assert.equal(classifyEndpoint('not-a-url'), 'other')
assert.equal(classifyEndpoint('http://'), 'other')

// normalizeUrl — strips trailing slash + trims
assert.equal(normalizeUrl('http://x.com/'), 'http://x.com')
assert.equal(normalizeUrl('  http://x.com  '), 'http://x.com')
assert.equal(normalizeUrl('http://x.com'), 'http://x.com')
assert.equal(normalizeUrl('http://x.com///'), 'http://x.com')

// endpointCandidatesFromProfile — full mixed profile (dedup + classify each)
const fullProfile = {
  urls: [
    'http://100.64.0.11:7777',
    'http://192.168.12.176:7777',
    'http://100.64.0.11:7777', // duplicate — must be deduped
  ],
  tunnelUrl: 'https://temp.trycloudflare.com',
  pin: '027164',
}
assert.deepEqual(endpointCandidatesFromProfile(fullProfile), [
  { url: 'http://100.64.0.11:7777', kind: 'tailnet' },
  { url: 'http://192.168.12.176:7777', kind: 'lan' },
  { url: 'https://temp.trycloudflare.com', kind: 'tunnel', pin: '027164' },
])

// tunnel-only (no LAN candidates)
assert.deepEqual(
  endpointCandidatesFromProfile({
    urls: [],
    tunnelUrl: 'https://temp.trycloudflare.com',
    pin: '027164',
  }),
  [{ url: 'https://temp.trycloudflare.com', kind: 'tunnel', pin: '027164' }]
)

// LAN-only (no tunnel)
assert.deepEqual(
  endpointCandidatesFromProfile({
    urls: ['http://192.168.1.10:7777'],
  }),
  [{ url: 'http://192.168.1.10:7777', kind: 'lan' }]
)

// credentialsForEndpoint — REGRESSION: switching tunnel-active → tailnet must
// carry the profile.token. Without this the local daemon 401s because the
// active connection only stored the pin while tunnel was current.
const profile = { token: 'bearer-from-pair', pin: '027164' }
const tunnelActive = { active: { pin: '027164' }, profile } // tunnel-active: no token in active
const lanEndpoint = { url: 'http://192.168.1.10:7777', kind: 'lan' as const }
const tailnetEndpoint = { url: 'http://100.64.0.11:7777', kind: 'tailnet' as const }
const tunnelEndpoint = {
  url: 'https://temp.trycloudflare.com',
  kind: 'tunnel' as const,
  pin: '027164',
}

assert.deepEqual(credentialsForEndpoint(lanEndpoint, tunnelActive), {
  token: 'bearer-from-pair',
  pin: '027164',
})
assert.deepEqual(credentialsForEndpoint(tailnetEndpoint, tunnelActive), {
  token: 'bearer-from-pair',
  pin: '027164',
})
assert.deepEqual(credentialsForEndpoint(tunnelEndpoint, tunnelActive), {
  token: 'bearer-from-pair',
  pin: '027164',
})

// switching from LAN-active → tunnel must carry the pin (LAN-active stored only token)
const lanActive = { active: { token: 'bearer-from-pair' }, profile }
assert.deepEqual(credentialsForEndpoint(tunnelEndpoint, lanActive), {
  token: 'bearer-from-pair',
  pin: '027164',
})

// fallback path: no profile (single-URL config) — must read from active
const noProfile = { active: { token: 'manual-token' } }
assert.deepEqual(credentialsForEndpoint(lanEndpoint, noProfile), {
  token: 'manual-token',
  pin: undefined,
})

// candidate-level tunnel pin overrides everything (most specific source wins)
const tunnelEndpointOwnPin = {
  url: 'https://temp.trycloudflare.com',
  kind: 'tunnel' as const,
  pin: 'candidate-specific',
}
assert.deepEqual(
  credentialsForEndpoint(tunnelEndpointOwnPin, {
    profile: { token: 't', pin: 'profile-pin' },
    active: { pin: 'active-pin' },
  }),
  { token: 't', pin: 'candidate-specific' }
)

// display labels
assert.equal(endpointKindLabel('tailnet'), 'Tailnet')
assert.equal(endpointKindLabel('lan'), 'LAN')
assert.equal(endpointKindLabel('tunnel'), 'Tunnel')
assert.equal(endpointKindLabel('loopback'), 'Local')
assert.equal(endpointKindLabel('other'), 'Other')

console.log('endpointDisplay.test passed')
