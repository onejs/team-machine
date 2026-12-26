import assert from 'node:assert/strict'
import { isOnboardingReady, resolveOnboardingAction } from './onboardingModel'

const fresh = {
  started: false as const,
  completed: false,
  live: true,
  loaded: true,
  sessionIds: [] as string[],
  workspaces: 0,
}

// genuinely fresh machine shows onboarding and requests an auto latch
assert.deepEqual(resolveOnboardingAction(fresh), {
  show: true,
  shouldLatch: true,
  shouldClear: false,
})

// degraded participant scope or disconnected Zero never looks live for onboarding
assert.equal(
  isOnboardingReady({
    connectionStatus: 'live',
    syncConnected: true,
    scopeWarning: 'Connected to pro-64 only, not the fleet.',
    loaded: true,
    isEmpty: true,
  }).live,
  false,
)
assert.equal(
  isOnboardingReady({
    connectionStatus: 'live',
    syncConnected: true,
    loaded: true,
    isEmpty: true,
    hasParticipantScope: () => true,
  }).live,
  false,
)
assert.equal(
  isOnboardingReady({
    connectionStatus: 'live',
    syncConnected: false,
    loaded: true,
    isEmpty: true,
  }).live,
  false,
)
assert.deepEqual(
  isOnboardingReady({
    connectionStatus: 'live',
    syncConnected: true,
    loaded: false,
    isEmpty: true,
  }),
  { live: true, loaded: false },
)
// participant scope probe is skipped once rows exist
let probed = false
assert.equal(
  isOnboardingReady({
    connectionStatus: 'live',
    syncConnected: true,
    loaded: true,
    isEmpty: false,
    hasParticipantScope: () => {
      probed = true
      return true
    },
  }).live,
  true,
)
assert.equal(probed, false)

// legacy persisted `true` self-heals when real sessions or workspaces load
assert.deepEqual(
  resolveOnboardingAction({ ...fresh, started: true, sessionIds: ['existing-chat'] }),
  { show: false, shouldLatch: false, shouldClear: true },
)
assert.deepEqual(
  resolveOnboardingAction({ ...fresh, started: 'auto', workspaces: 1 }),
  { show: false, shouldLatch: false, shouldClear: true },
)

// explicit reopen from Settings > Welcome stays open on a populated machine
assert.deepEqual(
  resolveOnboardingAction({
    ...fresh,
    started: 'manual',
    sessionIds: ['real-chat'],
    workspaces: 3,
  }),
  { show: true, shouldLatch: false, shouldClear: false },
)

// completed onboarding never re-enters and clears any leftover started flag
assert.deepEqual(
  resolveOnboardingAction({ ...fresh, started: 'auto', completed: true }),
  { show: false, shouldLatch: false, shouldClear: true },
)

// redeploy / not-loaded state never latches a fresh flag
assert.deepEqual(
  resolveOnboardingAction({ ...fresh, live: false }),
  { show: false, shouldLatch: false, shouldClear: false },
)
assert.deepEqual(
  resolveOnboardingAction({ ...fresh, loaded: false }),
  { show: false, shouldLatch: false, shouldClear: false },
)

console.log('onboardingModel.test passed')
