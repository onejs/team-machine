import assert from 'node:assert/strict'

import {
  buildConformanceFrameExport,
  conformanceFrameRunId,
  parseConformanceFrameReceiverCommand,
  postConformanceFrameExport,
  transitionConformanceFrameRun,
  type ConformanceFrameIdentity,
} from './conformanceFrameSampler'

const receiverUrl = 'http://127.0.0.1:43123/frame/export/navigation-001'
const receiverToken = 'run-token-123'
const digest = 'a'.repeat(64)
const identity: ConformanceFrameIdentity = {
  appSourceCommit: 'abc123',
  buildSha256: digest,
  expectedDurationMs: 0,
  flowHash: digest,
  planSha256: digest,
  purpose: 'workload',
  runId: 'navigation-001',
  runIndex: 1,
  workloadId: 'navigation',
  workloadKind: 'navigation',
}
const receiverCommand = [
  'frame/receiver',
  encodeURIComponent(receiverUrl),
  encodeURIComponent(receiverToken),
  encodeURIComponent(JSON.stringify(identity)),
].join('/')
assert.deepEqual(parseConformanceFrameReceiverCommand(receiverCommand), {
  url: receiverUrl,
  token: receiverToken,
  identity,
})
assert.equal(parseConformanceFrameReceiverCommand('O01/O01/01'), undefined)
assert.throws(
  () => parseConformanceFrameReceiverCommand('frame/start/navigation'),
  /invalid Team Machine conformance frame command/,
)
assert.throws(
  () => parseConformanceFrameReceiverCommand([
    'frame/receiver',
    encodeURIComponent('http://localhost:43123/ui-frames'),
    receiverToken,
    encodeURIComponent(JSON.stringify(identity)),
  ].join('/')),
  /127\.0\.0\.1/,
)

assert.equal(conformanceFrameRunId('idle', 1), 'idle-001')
assert.equal(conformanceFrameRunId('navigation', 12), 'navigation-012')
assert.throws(() => conformanceFrameRunId('list', 0), /invalid/)

const samples = [
  { sequence: 0, timestampMs: 1000, timeSincePreviousFrameMs: null },
  { sequence: 1, timestampMs: 1016.67, timeSincePreviousFrameMs: 16.67 },
]
const clockCalibration = { monotonicTimestampMs: 990, unixTimestampMs: 1_780_580_000_000 }
const payload = buildConformanceFrameExport({
  identity,
  clockCalibration,
  samplingStartedTimestampMs: 995,
  samplingStoppedTimestampMs: 1020,
  samples,
})
assert.deepEqual(payload, {
  schema: 'sootsim-app-conformance-native-ui-thread-frames-v1',
  ...identity,
  clockCalibration,
  clockDomain: 'reanimated-ui-monotonic-ms',
  sampleCount: 2,
  samplingStartedTimestampMs: 995,
  samplingStoppedTimestampMs: 1020,
  frames: samples,
})

const boardScrollSamples = [
  { t: 990, y: 120, contentHeight: 2400, viewport: 600, mounted: 24, total: 400 },
]
const boardPayload = buildConformanceFrameExport({
  identity,
  clockCalibration,
  samplingStartedTimestampMs: 995,
  samplingStoppedTimestampMs: 1020,
  samples,
  boardScrollSamples,
})
assert.deepEqual(boardPayload.boardScroll, boardScrollSamples)

const requests: { url: string; init: RequestInit }[] = []
const receiver = { url: receiverUrl, token: receiverToken, identity }
await postConformanceFrameExport(receiver, payload, async (url, init) => {
  requests.push({ url, init })
  return { status: 200 }
})
assert.equal(requests.length, 1)
assert.equal(requests[0]?.url, receiverUrl)
assert.equal(requests[0]?.init.method, 'POST')
assert.equal(new Headers(requests[0]?.init.headers).get('Authorization'), `Bearer ${receiverToken}`)
assert.equal(new Headers(requests[0]?.init.headers).get('Content-Type'), 'application/json')
assert.deepEqual(JSON.parse(String(requests[0]?.init.body)), payload)
await assert.rejects(
  postConformanceFrameExport(receiver, payload, async () => ({ status: 204 })),
  /HTTP 204/,
)

const starting = transitionConformanceFrameRun(
  { phase: 'idle' },
  { kind: 'start-requested', workload: 'navigation', runId: identity.runId },
)
assert.equal(starting.phase, 'starting')
const running = transitionConformanceFrameRun(starting, {
  kind: 'start-acknowledged',
  workload: 'navigation',
  runId: identity.runId,
})
assert.throws(
  () => transitionConformanceFrameRun(running, { kind: 'stop-requested', runId: identity.runId }),
  /has not reached the sample target/,
)
const sampled = transitionConformanceFrameRun(running, {
  kind: 'sample-target-reached',
  workload: 'navigation',
  runId: identity.runId,
})
const stopping = transitionConformanceFrameRun(sampled, {
  kind: 'stop-requested',
  runId: identity.runId,
})
assert.throws(
  () => transitionConformanceFrameRun(stopping, {
    kind: 'export-requested',
    runId: identity.runId,
    identity,
  }),
  /must stop before export/,
)
const stopped = transitionConformanceFrameRun(stopping, {
  kind: 'stop-acknowledged',
  workload: 'navigation',
  runId: identity.runId,
  samples,
  samplingStartedTimestampMs: 995,
  samplingStoppedTimestampMs: 1020,
  clockCalibration,
})
const exporting = transitionConformanceFrameRun(stopped, {
  kind: 'export-requested',
  runId: identity.runId,
  identity,
})
assert.equal(exporting.phase, 'exporting')
if (exporting.phase !== 'exporting') throw new Error('frame export transition failed')
assert.deepEqual(exporting.payload, payload)
const failed = transitionConformanceFrameRun(exporting, {
  kind: 'export-failed',
  runId: identity.runId,
  error: 'Team Machine conformance frame receiver returned HTTP 500',
})
assert.equal(failed.phase, 'export-failed')
const retrying = transitionConformanceFrameRun(failed, {
  kind: 'export-requested',
  runId: identity.runId,
  identity,
})
const exported = transitionConformanceFrameRun(retrying, {
  kind: 'export-succeeded',
  runId: identity.runId,
})
assert.deepEqual(exported, {
  phase: 'exported',
  workload: 'navigation',
  runId: identity.runId,
})

console.log('conformanceFrameSampler.test passed')
