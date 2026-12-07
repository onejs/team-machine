import assert from 'node:assert/strict'

import {
  CONFORMANCE_SCENARIO_IDS,
  buildConformanceBuildMarker,
  conformanceCommandFromLink,
  conformanceCommandLink,
  conformanceControllerEnabled,
  conformanceScenarioForId,
  consumeConformanceRenderFailure,
  createConformanceScenarioController,
} from './conformanceScenario'
import { fixtureModelForScenario } from './storeModel'

const frameReceiverCommand = 'frame/receiver/http%3A%2F%2F127.0.0.1%3A4312%2F/token/runtime%20identity'

assert.equal(
  conformanceCommandFromLink(conformanceCommandLink('B02/B02/02')),
  'B02/B02/02',
)
assert.equal(
  conformanceCommandFromLink(conformanceCommandLink(frameReceiverCommand)),
  frameReceiverCommand,
)
assert.equal(conformanceCommandFromLink('agentbus-dev://connect'), undefined)
assert.equal(conformanceCommandFromLink('team-machine-conformance://conformance-command/'), undefined)
assert.throws(() => conformanceCommandLink(' B02/B02/02'))

const scenarios = CONFORMANCE_SCENARIO_IDS.map((id) => {
  const selected = conformanceScenarioForId(id)
  assert.ok(selected, `${id} resolves`)
  return selected
})

assert.equal(new Set(scenarios.map(({ nowMs }) => nowMs)).size, 1, 'every scenario shares one clock')

const core = conformanceScenarioForId('core')
const loading = conformanceScenarioForId('core-loading')
const empty = conformanceScenarioForId('core-empty')
const populated = conformanceScenarioForId('core-populated')
const error = conformanceScenarioForId('core-error')
assert.ok(core && loading && empty && populated && error)

const initialLoadingCheckpoint = conformanceScenarioForId('O01/O01/01')
const stalledCheckpoint = conformanceScenarioForId('O01/O01/02')
const emptyCheckpoint = conformanceScenarioForId('O02/O02/01')
const populatedCheckpoint = conformanceScenarioForId('O03/O03/01')
const taskEmptyCheckpoint = conformanceScenarioForId('T01/T01/02')
const inboxPopulatedCheckpoint = conformanceScenarioForId('I02/I02/01')
const shareEmptyCheckpoint = conformanceScenarioForId('H01/H01/02')
const loadingSessionCheckpoint = conformanceScenarioForId('C01/C01/01')
const missingSessionCheckpoint = conformanceScenarioForId('C01/C01/02')
assert.ok(
  initialLoadingCheckpoint &&
  stalledCheckpoint &&
  emptyCheckpoint &&
  populatedCheckpoint &&
  taskEmptyCheckpoint &&
  inboxPopulatedCheckpoint &&
  shareEmptyCheckpoint &&
  loadingSessionCheckpoint &&
  missingSessionCheckpoint,
)
assert.equal(initialLoadingCheckpoint.core.sessionsRead, 'loading')
assert.equal(stalledCheckpoint.core.sessionsRead, 'stalled')
assert.notDeepEqual(
  initialLoadingCheckpoint.drive?.endpointIds,
  stalledCheckpoint.drive?.endpointIds,
  'loading and stalled checkpoints require distinct visible endpoints',
)
assert.equal(emptyCheckpoint.core.rows.sessions.length, 0)
assert.ok(populatedCheckpoint.core.rows.sessions.length > 0)
assert.equal(taskEmptyCheckpoint.core.rows.tasks.length, 0)
assert.ok(inboxPopulatedCheckpoint.core.rows.inboxItems.length > 0)
assert.equal(shareEmptyCheckpoint.core.rows.shareItems.length, 0)
assert.equal(
  fixtureModelForScenario(loadingSessionCheckpoint).zeroConversationLoadedBySession[
    'conformance-missing'
  ],
  undefined,
  'the loading route does not expose a false loaded-empty conversation',
)
assert.equal(
  fixtureModelForScenario(missingSessionCheckpoint).zeroConversationLoadedBySession[
    'conformance-missing'
  ],
  true,
  'the resolved missing route can render its loaded-empty fallback',
)
assert.equal(conformanceScenarioForId('B01/B01/01'), undefined, 'launch-only splash is not selectable in process')
const scannerCheckpoint = conformanceScenarioForId('B03/B03/01')
const pairingCheckpoint = conformanceScenarioForId('B03/B03/03')
assert.equal(scannerCheckpoint?.drive?.scenarioState, 'connect-scanner')
assert.deepEqual(scannerCheckpoint?.drive?.endpointIds, ['connect-scan-sheet'])
assert.equal(pairingCheckpoint?.drive?.scenarioState, 'connect-scanner-pairing')
assert.notDeepEqual(
  scannerCheckpoint?.drive?.endpointIds,
  pairingCheckpoint?.drive?.endpointIds,
  'scanner readiness cannot satisfy pairing progress',
)
const validationCheckpoint = conformanceScenarioForId('B04/B04/03')
const serverErrorCheckpoint = conformanceScenarioForId('B04/B04/05')
assert.equal(validationCheckpoint?.drive?.scenarioState, 'connect-manual')
assert.equal(serverErrorCheckpoint?.drive?.scenarioState, 'connect-manual-server-error')
assert.notDeepEqual(
  validationCheckpoint?.drive?.endpointIds,
  serverErrorCheckpoint?.drive?.endpointIds,
  'client validation and server rejection require distinct endpoints',
)
const incomingLink = conformanceScenarioForId('B07/B07/01')
assert.equal(incomingLink?.drive?.scenarioState, 'connect-incoming-link')
assert.deepEqual(incomingLink?.drive?.endpointIds, ['connect-manual-sheet'])
const renderFailure = conformanceScenarioForId('B10/B10/01')
assert.equal(renderFailure?.drive?.catalogId, 'B10')
assert.equal(renderFailure?.drive?.endpointIds[0], 'app-error-boundary')
assert.equal(consumeConformanceRenderFailure(renderFailure ?? null), true)
assert.equal(
  consumeConformanceRenderFailure(renderFailure ?? null),
  false,
  'error recovery can render the production route after Try again',
)

assert.equal(core.core.status, 'populated')
assert.ok(core.core.rows.sessions.length > 0, 'core keeps the existing populated fixture')
assert.deepEqual(
  populated.core.rows.sessions.map(({ id }) => id),
  core.core.rows.sessions.map(({ id }) => id),
  'the explicit populated variant uses the core fixture rows',
)
assert.equal(loading.core.sessionsRead, 'loading')
assert.equal(loading.core.rows.sessions.length, 0)
assert.equal(empty.core.sessionsRead, 'ready')
assert.equal(empty.core.rows.sessions.length, 0)
assert.ok(empty.core.rows.machines.length > 0, 'empty retains the shell machine catalog')
assert.equal(error.core.sessionsRead, 'stalled')
assert.equal(error.core.rows.sessions.length, 0)
assert.match(error.core.error ?? '', /failed to load/)

assert.ok(Object.keys(core.scripts.tasks).length === 0)
assert.ok(Object.keys(core.scripts.inbox).length === 0)
assert.ok(Object.keys(core.scripts.share).length === 0)
assert.ok(Object.keys(core.scripts.terminal).length === 0)
assert.ok(Object.keys(core.scripts.settings).length === 0)

assert.ok(
  Object.keys(fixtureModelForScenario(core).messagesBySession).length > 0,
  'core selects the existing populated store model',
)
for (const selected of [loading, empty, error]) {
  assert.equal(
    Object.keys(fixtureModelForScenario(selected).messagesBySession).length,
    0,
    `${selected.id} selects an empty store model`,
  )
}

const controller = createConformanceScenarioController('core')
let notifications = 0
const unsubscribe = controller.subscribe(() => {
  notifications += 1
})
controller.setScenario('core-empty')
assert.equal(controller.getScenario()?.id, 'core-empty')
assert.equal(notifications, 1, 'changing scenario notifies the mounted boundary once')
controller.setScenario('core-empty')
assert.equal(notifications, 1, 'selecting the active scenario is stable')
assert.throws(() => controller.setScenario('missing'), /unknown Team Machine conformance scenario/)
assert.equal(controller.getScenario()?.id, 'core-empty', 'an invalid selection preserves current state')
unsubscribe()
controller.setScenario('core-error')
assert.equal(notifications, 1, 'unsubscribe stops boundary notifications')

assert.equal(buildConformanceBuildMarker('abc123'), 'conformance-build-abc123')
assert.equal(buildConformanceBuildMarker(''), undefined)
assert.equal(conformanceControllerEnabled('abc123', 'core'), true)
assert.equal(conformanceControllerEnabled(undefined, 'core'), false, 'no build marker means no controller')
assert.equal(conformanceControllerEnabled('abc123', undefined), false, 'no initial scenario means no controller')

console.log('conformanceScenario.test passed')
