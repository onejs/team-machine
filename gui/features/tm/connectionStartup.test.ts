// Pure-logic tests for the connection startup state machine.
// Pins the gate decisions so a future refactor can't silently re-enable polling
// when the user has explicitly disconnected, or start polling before the
// connection config has loaded from disk.
// Run: bun features/tm/connectionStartup.test.ts

import {
  connectionStartupGate,
  shouldScheduleConnectionPoll,
  statusWhileOverviewPolls,
  type ConnectionStartupOptions,
} from './connectionStartup'

let failures = 0
function check(name: string, pass: boolean, detail?: unknown) {
  if (pass) console.log(`ok   ${name}`)
  else {
    failures++
    console.error(`FAIL ${name}`, detail ?? '')
  }
}

const ready: ConnectionStartupOptions = {
  fixtureOnly: false,
  initialLoadDeferred: false,
  configReady: true,
  baseUrl: 'http://127.0.0.1:7777',
}

// gate: fixtureOnly short-circuits everything (demo mode).
check('fixture short-circuits', connectionStartupGate({ ...ready, fixtureOnly: true }) === 'fixture')

// gate: explicit disconnect wins over a valid config — Settings → Disconnect
// must stop polling, even with a baseUrl still set (the saved daemon).
check(
  'disconnected wins over a valid baseUrl',
  connectionStartupGate({ ...ready, disconnected: true }) === 'disconnected'
)

// gate: deferred load → wait. configReady=false → wait.
check('initialLoadDeferred → waiting', connectionStartupGate({ ...ready, initialLoadDeferred: true }) === 'waiting')
check('configReady=false → waiting', connectionStartupGate({ ...ready, configReady: false }) === 'waiting')

// gate: only ready + non-empty baseUrl → ready.
check('empty baseUrl → missing-url', connectionStartupGate({ ...ready, baseUrl: '' }) === 'missing-url')
check('all green → ready', connectionStartupGate(ready) === 'ready')

// poll-scheduling: only ready unlocks the polling loop.
check('poll: ready', shouldScheduleConnectionPoll(ready) === true)
check('poll: disconnected', shouldScheduleConnectionPoll({ ...ready, disconnected: true }) === false)
check('poll: fixture', shouldScheduleConnectionPoll({ ...ready, fixtureOnly: true }) === false)
check('poll: waiting', shouldScheduleConnectionPoll({ ...ready, configReady: false }) === false)
check('poll: missing-url', shouldScheduleConnectionPoll({ ...ready, baseUrl: '' }) === false)

// statusWhileOverviewPolls: 'live' and 'error' pass through; everything else
// reports 'connecting' so the chrome doesn't flash an intermediate state.
check("live → live", statusWhileOverviewPolls('live') === 'live')
check("error → error", statusWhileOverviewPolls('error') === 'error')
check("connecting → connecting", statusWhileOverviewPolls('connecting') === 'connecting')
check("offline → connecting", statusWhileOverviewPolls('offline' as 'connecting') === 'connecting')

if (failures) {
  console.error(`${failures} failure(s)`)
  process.exit(1)
}
console.log('connectionStartup.test passed')
