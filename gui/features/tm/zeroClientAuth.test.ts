import {
  isNativeReplicaResetResponse,
  requestZeroReconnect,
  zeroAuthTokenForConnection,
  zeroConsoleMethodForLog,
  zeroDaemonStorageKey,
} from './zeroClient'
import { registerZeroReconnectHandler } from './zeroClientHelpers'
import { subscribeTeamMachineConfig } from './api'
import { saveConnectionProfile } from './connectionProfile'

function assert(condition: unknown, message: string) {
  if (!condition) {
    console.error(`FAIL: ${message}`)
    process.exit(1)
  }
}

assert(
  zeroAuthTokenForConnection({
    baseUrl: 'http://100.64.0.11:7777',
    token: 'bearer',
    pin: '027164',
  }) === 'bearer',
  'direct tailnet endpoint uses bearer token for Zero auth'
)

assert(
  zeroAuthTokenForConnection({
    baseUrl: 'https://strip-spent-terminals-hello.trycloudflare.com',
    token: 'bearer',
    pin: '027164',
  }) === '027164',
  'trycloudflare endpoint uses PIN for Zero auth even if a stale bearer is present'
)

assert(
  zeroAuthTokenForConnection({
    baseUrl: 'https://strip-spent-terminals-hello.trycloudflare.com',
    pin: '027164',
  }) === '027164',
  'PIN-only tunnel endpoint uses PIN for Zero auth'
)

// test tunnel detection with the enrolled host.
assert(
  zeroAuthTokenForConnection({
    baseUrl: 'https://tunnel-epsilon.example.invalid',
    token: 'bearer',
    pin: '027164',
  }) === '027164',
  'named tunnel endpoint uses PIN for Zero auth even if a bearer is present'
)

assert(
  zeroAuthTokenForConnection({
    baseUrl: 'https://tunnel-epsilon.example.invalid',
    pin: '027164',
  }) === '027164',
  'PIN-only named tunnel endpoint uses PIN for Zero auth'
)

assert(
  zeroAuthTokenForConnection({
    baseUrl: 'https://tunnel.example.org/',
    token: 'bearer',
    pin: '027164',
  }) === '027164',
  'any https tunnel hostname uses PIN for Zero auth'
)

assert(
  zeroAuthTokenForConnection({
    baseUrl: 'http://192.168.1.139:7777',
    token: 'bearer',
  }) === 'bearer',
  'LAN endpoint without PIN uses bearer token'
)

assert(
  zeroAuthTokenForConnection({
    baseUrl: 'http://192.168.1.139:7777',
    token: 'bearer',
    pin: '027164',
  }) === 'bearer',
  'direct LAN endpoint still uses bearer token even when a PIN is stored'
)

assert(
  zeroConsoleMethodForLog('error', [
    'Got unexpected socket close event',
    { code: 1005, reason: '', wasClean: false },
  ]) === 'info',
  'expected Zero socket close is informational'
)

assert(
  zeroConsoleMethodForLog('error', [
    'Got unexpected socket close event',
    { code: 1006, reason: '', wasClean: false },
  ]) === 'error',
  'unexpected Zero socket close remains an error'
)

assert(
  zeroConsoleMethodForLog('error', ['ClientNotFound']) === 'error',
  'non-socket Zero errors remain errors'
)

assert(
  zeroConsoleMethodForLog('error', [
    'Mutator "message|send" error on server',
    new Error('Zero was explicitly closed by calling zero.close()'),
  ]) === 'info',
  'explicit zero.close mutation logs are informational'
)

const fleetProfile = {
  urls: ['http://alder-lan:7777'],
  fleetEndpoints: {
    version: 1 as const,
    refreshed_at: 1,
    machines: [
      {
        machine_id: 'mc-air',
        label: 'alpha-32',
        role: 'participant' as const,
        online: true,
        urls: ['http://alder-lan:7777'],
        tunnel_url: 'https://tunnel-charlie.example.invalid',
        refreshed_at: 1,
      },
      {
        machine_id: 'mc-pro',
        label: 'primary-128',
        role: 'coordinator' as const,
        online: true,
        urls: ['http://porter-lan:7777'],
        tunnel_url: 'https://tunnel-alpha.example.invalid',
        refreshed_at: 1,
      },
    ],
  },
}

assert(
  zeroDaemonStorageKey('http://alder-lan:7777', fleetProfile) ===
    zeroDaemonStorageKey('https://tunnel-charlie.example.invalid', fleetProfile),
  'the same daemon reuses its Zero store across direct and tunnel routes'
)

assert(
  zeroDaemonStorageKey('https://tunnel-charlie.example.invalid', fleetProfile) !==
    zeroDaemonStorageKey('https://tunnel-alpha.example.invalid', fleetProfile),
  'different daemons never reuse a Zero cookie or local store'
)

let profileNotifications = 0
const unsubscribeProfile = subscribeTeamMachineConfig(() => {
  profileNotifications += 1
})
saveConnectionProfile(fleetProfile)
unsubscribeProfile()
saveConnectionProfile(null)
assert(
  profileNotifications === 1,
  'saving a refreshed fleet profile re-derives the Zero storage identity'
)

assert(
  isNativeReplicaResetResponse(409, { error: 'future cookie 299 is ahead of watermark 66' }),
  '409 ahead-of-watermark triggers native replica reset'
)
assert(
  isNativeReplicaResetResponse(409, { error: 'future cookie 299 is ahead of server cookie 66' }),
  '409 ahead-of-server-cookie triggers native replica reset'
)
assert(
  isNativeReplicaResetResponse(409, { errorBody: { kind: 'ClientNotFound', message: 'client state not found' } }),
  '409 ClientNotFound errorBody triggers native replica reset'
)
assert(
  isNativeReplicaResetResponse(410, { error: 'unknown client' }),
  '410 unknown client triggers native replica reset'
)
assert(
  !isNativeReplicaResetResponse(409, { error: 'conflict on row version' }),
  'unrelated 409 does not trigger native replica reset'
)
assert(
  !isNativeReplicaResetResponse(500, { error: 'future cookie 299 is ahead of watermark 66' }),
  'non-409/410 status does not trigger native replica reset'
)

let reconnectCalls = 0
assert(!requestZeroReconnect(), 'requestZeroReconnect returns false with no registered host')
const unregisterReconnect = registerZeroReconnectHandler(() => {
  reconnectCalls += 1
})
assert(requestZeroReconnect() && reconnectCalls === 1, 'requestZeroReconnect invokes mounted host handler')
unregisterReconnect()
assert(!requestZeroReconnect(), 'unregistering removes the reconnect handler')

console.log('zeroClientAuth.test passed')
