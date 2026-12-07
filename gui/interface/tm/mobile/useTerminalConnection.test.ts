import assert from 'node:assert/strict'
import {
  computeTerminalRouteLabels,
  isFatalTerminalError,
} from './useTerminalConnection'
import type { ApiFleetEndpoints } from '~/features/tm/fleetEndpoints'
import type { ConnectionProfile } from '~/features/tm/connectionProfile'

// --- isFatalTerminalError ---
assert(
  !isFatalTerminalError('remote terminal for a5865 unavailable: no connected peer owns session `a5865`'),
  'an owner that is offline comes back, so it is transient',
)
assert(
  !isFatalTerminalError('proxy: connection refused'),
  'a refused peer connection is transient',
)
assert(
  isFatalTerminalError('failed to attach to wrapper terminal: failed to connect to /Users/developer/.team-machine/sessions/s282.sock: Connection refused (os error 61)'),
  'wrapper connection refused is a fatal session error',
)
assert(
  isFatalTerminalError('session not found: pending-session-123'),
  'session not found is fatal',
)
assert(
  isFatalTerminalError('could not resolve session ref `xyz`'),
  'could not resolve session ref is fatal',
)
assert(
  !isFatalTerminalError('socket closed before attach (1006)'),
  'socket closed before attach is transient, not fatal',
)
assert(
  !isFatalTerminalError('no terminal state after 10s'),
  'attach timeout is transient, not fatal',
)

// --- computeTerminalRouteLabels ---
const catalog: ApiFleetEndpoints = {
  version: 1 as const,
  refreshed_at: 1000,
  machines: [
    {
      machine_id: 'mc-demo00000009',
      label: 'primary-128',
      role: 'coordinator',
      online: true,
      urls: ['http://100.64.0.11:7777', 'http://host-alpha.example.invalid:7777'],
      tunnel_url: 'https://tunnel-alpha.example.invalid',
      refreshed_at: 1000,
    },
    {
      machine_id: 'mc-demo00000010',
      label: 'alpha-32',
      role: 'participant',
      online: true,
      urls: ['http://100.64.0.12:7777'],
      tunnel_url: 'https://tunnel-charlie.example.invalid',
      refreshed_at: 1000,
    },
    {
      machine_id: 'mc-demo00000043',
      label: 'primary-64',
      role: 'participant',
      online: true,
      urls: ['http://100.64.0.13:7777'],
      tunnel_url: 'https://tunnel-delta.example.invalid',
      refreshed_at: 1000,
    },
  ],
}

const profile: ConnectionProfile = {
  urls: ['http://100.64.0.11:7777', 'http://host-alpha.example.invalid:7777'],
  token: 'tok-128',
  tunnelUrl: 'https://tunnel-alpha.example.invalid',
  pin: '123456',
  fleetEndpoints: catalog,
  machineEncryptionKey: {
    version: 1 as const,
    machine_id: 'mc-demo00000009',
    public_key: 'pk',
    key_fingerprint: 'fp',
  },
}

// Case 1: Connected to coordinator (primary-128), session on participant (primary-64)
// The selected coordinator already has a connection to the owner.
const routes1 = computeTerminalRouteLabels({
  profile,
  baseUrl: 'http://host-alpha.example.invalid:7777',
  machineId: 'mc-demo00000043',
  connectionMode: 'daemon',
})
assert.deepEqual(
  routes1,
  ['primary-128 relay', 'primary-64 tunnel'],
  'remote terminal reuses the selected coordinator before dialing the owner tunnel',
)

// Case 2: Connected to participant (alpha-32), session on another participant (primary-64)
// MUST NOT relay via alpha-32! Should route to owner tunnel first, then via coordinator tunnel
const routes2 = computeTerminalRouteLabels({
  profile,
  baseUrl: 'http://100.64.0.12:7777',
  machineId: 'mc-demo00000043',
  connectionMode: 'daemon',
})
assert.deepEqual(
  routes2,
  ['primary-64 tunnel', 'primary-128 tunnel relay'],
  'remote session from participant NEVER relays via participant; uses owner tunnel and coordinator tunnel',
)
assert(
  !routes2.includes('alpha-32 relay'),
  'participant cannot relay remote sessions; via alpha-32 must be omitted',
)

// Case 3: Connected to participant (alpha-32), session is on paired machine (primary-128)
// Should route to owner tunnel first, then owner direct
const routes3 = computeTerminalRouteLabels({
  profile,
  baseUrl: 'http://100.64.0.12:7777',
  machineId: 'mc-demo00000009',
  connectionMode: 'daemon',
})
assert.deepEqual(
  routes3,
  ['primary-128 tunnel', 'primary-128 direct'],
  'paired coordinator tunnel is tried once when it owns the session',
)

// Case 4: Connected to primary-128, session is local to primary-128
const routes4 = computeTerminalRouteLabels({
  profile,
  baseUrl: 'http://host-alpha.example.invalid:7777',
  machineId: 'mc-demo00000009',
  connectionMode: 'daemon',
})
assert.deepEqual(
  routes4,
  ['primary-128'],
  'local session routes directly to connected label',
)

console.log('useTerminalConnection.test passed')
