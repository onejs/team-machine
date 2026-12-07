import type { ConformanceBoardScrollSample } from './conformanceBoardDriver'
import type { ConformanceFeedDriverDebug, ConformanceFeedScrollSample } from './conformanceFeedDriver'

export const CONFORMANCE_FRAME_WORKLOADS = ['idle', 'navigation', 'gesture', 'list'] as const

export type ConformanceFrameWorkload = (typeof CONFORMANCE_FRAME_WORKLOADS)[number]

export type ConformanceFrameSample = {
  readonly sequence: number
  readonly timestampMs: number
  readonly timeSincePreviousFrameMs: number | null
}

export type ConformanceFrameIdentity = {
  readonly appSourceCommit: string
  readonly buildSha256: string
  readonly expectedDurationMs: number
  readonly flowHash: string
  readonly planSha256: string
  readonly purpose: 'idle-calibration' | 'workload'
  readonly runId: string
  readonly runIndex: number
  readonly workloadId: string
  readonly workloadKind: 'gesture' | 'idle-control' | 'list-scroll' | 'navigation'
}

export type ConformanceFrameExport = ConformanceFrameIdentity & {
  readonly schema: 'sootsim-app-conformance-native-ui-thread-frames-v1'
  readonly clockCalibration: {
    readonly monotonicTimestampMs: number
    readonly unixTimestampMs: number
  }
  readonly clockDomain: 'reanimated-ui-monotonic-ms'
  readonly sampleCount: number
  readonly samplingStartedTimestampMs: number
  readonly samplingStoppedTimestampMs: number
  readonly frames: readonly ConformanceFrameSample[]
  // feed onScroll offsets drained at export time; only present for list runs.
  readonly feedScroll?: readonly ConformanceFeedScrollSample[]
  readonly feedDriver?: ConformanceFeedDriverDebug
  // overview-board onScroll offsets drained at export time; only present for list runs.
  readonly boardScroll?: readonly ConformanceBoardScrollSample[]
}

export type ConformanceFrameReceiver = {
  readonly url: string
  readonly token: string
  readonly identity: ConformanceFrameIdentity
}

export type ConformanceFrameRequest = (
  url: string,
  init: RequestInit,
) => Promise<{ readonly status: number }>

type StoppedRun = {
  readonly workload: ConformanceFrameWorkload
  readonly runId: string
  readonly samples: readonly ConformanceFrameSample[]
  readonly samplingStartedTimestampMs: number
  readonly samplingStoppedTimestampMs: number
  readonly clockCalibration: ConformanceFrameExport['clockCalibration']
}

export type ConformanceFrameRunState =
  | { readonly phase: 'idle' }
  | { readonly phase: 'starting'; readonly workload: ConformanceFrameWorkload; readonly runId: string }
  | {
      readonly phase: 'running'
      readonly workload: ConformanceFrameWorkload
      readonly runId: string
      readonly sampleTargetReached: boolean
    }
  | { readonly phase: 'stopping'; readonly workload: ConformanceFrameWorkload; readonly runId: string }
  | ({ readonly phase: 'stopped' } & StoppedRun)
  | {
      readonly phase: 'exporting'
      readonly workload: ConformanceFrameWorkload
      readonly runId: string
      readonly payload: ConformanceFrameExport
    }
  | {
      readonly phase: 'export-failed'
      readonly workload: ConformanceFrameWorkload
      readonly runId: string
      readonly payload: ConformanceFrameExport
      readonly error: string
    }
  | {
      readonly phase: 'exported'
      readonly workload: ConformanceFrameWorkload
      readonly runId: string
    }

export type ConformanceFrameRunEvent =
  | { readonly kind: 'start-requested'; readonly workload: ConformanceFrameWorkload; readonly runId: string }
  | { readonly kind: 'start-acknowledged'; readonly workload: ConformanceFrameWorkload; readonly runId: string }
  | { readonly kind: 'sample-target-reached'; readonly workload: ConformanceFrameWorkload; readonly runId: string }
  | { readonly kind: 'stop-requested'; readonly runId: string }
  | ({ readonly kind: 'stop-acknowledged' } & StoppedRun)
  | {
      readonly kind: 'export-requested'
      readonly runId: string
      readonly identity: ConformanceFrameIdentity
      readonly feedScrollSamples?: readonly ConformanceFeedScrollSample[]
      readonly feedDriver?: ConformanceFeedDriverDebug
      readonly boardScrollSamples?: readonly ConformanceBoardScrollSample[]
    }
  | { readonly kind: 'export-succeeded'; readonly runId: string }
  | { readonly kind: 'export-failed'; readonly runId: string; readonly error: string }

export const MIN_CONFORMANCE_FRAME_SAMPLES = 120
export const MAX_CONFORMANCE_FRAME_SAMPLES = 36_000
export const CONFORMANCE_FRAME_RECEIVER_COMMAND_PREFIX = 'frame/receiver/'
export const CONFORMANCE_FRAME_RECEIVER_CONFIGURED_ID = 'conformance-frame-receiver-configured'

const TOKEN = /^[\x21-\x7E]{1,1024}$/
const SHA256 = /^[a-f0-9]{64}$/
const ID = /^[A-Za-z0-9._-]+$/

export function conformanceFrameControlId(
  action: 'start' | 'stop' | 'export',
  workload: ConformanceFrameWorkload,
): string {
  return `conformance-frame-${action}:${workload}`
}

export function conformanceFrameMarkerId(
  phase: 'running' | 'sampled' | 'stopped' | 'exporting' | 'exported' | 'export-failed',
  workload: ConformanceFrameWorkload,
  runId: string,
): string {
  return `conformance-frame-${phase}:${workload}:${runId}`
}

export function conformanceFrameRunId(
  workload: ConformanceFrameWorkload,
  sequence: number,
): string {
  if (!Number.isInteger(sequence) || sequence < 1 || sequence > 999) {
    throw new Error(`invalid Team Machine conformance frame sequence: ${sequence}`)
  }
  return `${workload}-${String(sequence).padStart(3, '0')}`
}

function validFrameIdentity(value: unknown): value is ConformanceFrameIdentity {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return false
  const candidate = value as Partial<ConformanceFrameIdentity>
  return (
    typeof candidate.appSourceCommit === 'string'
    && candidate.appSourceCommit.length > 0
    && typeof candidate.buildSha256 === 'string'
    && SHA256.test(candidate.buildSha256)
    && typeof candidate.expectedDurationMs === 'number'
    && Number.isInteger(candidate.expectedDurationMs)
    && candidate.expectedDurationMs >= 0
    && typeof candidate.flowHash === 'string'
    && SHA256.test(candidate.flowHash)
    && typeof candidate.planSha256 === 'string'
    && SHA256.test(candidate.planSha256)
    && (candidate.purpose === 'idle-calibration' || candidate.purpose === 'workload')
    && typeof candidate.runId === 'string'
    && ID.test(candidate.runId)
    && typeof candidate.runIndex === 'number'
    && Number.isInteger(candidate.runIndex)
    && candidate.runIndex > 0
    && typeof candidate.workloadId === 'string'
    && ID.test(candidate.workloadId)
    && (
      candidate.workloadKind === 'gesture'
      || candidate.workloadKind === 'idle-control'
      || candidate.workloadKind === 'list-scroll'
      || candidate.workloadKind === 'navigation'
    )
    && Object.keys(candidate).length === 10
  )
}

export function parseConformanceFrameReceiverCommand(
  command: string,
): ConformanceFrameReceiver | undefined {
  if (!command.startsWith('frame/')) return undefined
  if (!command.startsWith(CONFORMANCE_FRAME_RECEIVER_COMMAND_PREFIX)) {
    throw new Error(`invalid Team Machine conformance frame command: ${command}`)
  }
  const encoded = command.slice(CONFORMANCE_FRAME_RECEIVER_COMMAND_PREFIX.length)
  const firstSeparator = encoded.indexOf('/')
  const secondSeparator = encoded.indexOf('/', firstSeparator + 1)
  if (
    firstSeparator <= 0
    || secondSeparator <= firstSeparator + 1
    || secondSeparator === encoded.length - 1
    || encoded.indexOf('/', secondSeparator + 1) !== -1
  ) {
    throw new Error('invalid Team Machine conformance frame receiver command')
  }

  let rawUrl: string
  let token: string
  let identity: unknown
  try {
    rawUrl = decodeURIComponent(encoded.slice(0, firstSeparator))
    token = decodeURIComponent(encoded.slice(firstSeparator + 1, secondSeparator))
    identity = JSON.parse(decodeURIComponent(encoded.slice(secondSeparator + 1)))
  } catch {
    throw new Error('invalid Team Machine conformance frame receiver encoding')
  }
  const url = new URL(rawUrl)
  if (
    url.protocol !== 'http:'
    || url.hostname !== '127.0.0.1'
    || !url.port
    || url.username
    || url.password
    || url.hash
  ) {
    throw new Error('Team Machine conformance frame receiver must be an authenticated 127.0.0.1 HTTP URL')
  }
  if (!TOKEN.test(token)) throw new Error('invalid Team Machine conformance frame receiver token')
  if (!validFrameIdentity(identity)) {
    throw new Error('invalid Team Machine conformance frame identity')
  }
  return { url: url.toString(), token, identity }
}

export function buildConformanceFrameExport(input: {
  readonly identity: ConformanceFrameIdentity
  readonly clockCalibration: ConformanceFrameExport['clockCalibration']
  readonly samplingStartedTimestampMs: number
  readonly samplingStoppedTimestampMs: number
  readonly samples: readonly ConformanceFrameSample[]
  readonly feedScrollSamples?: readonly ConformanceFeedScrollSample[]
  readonly feedDriver?: ConformanceFeedDriverDebug
  readonly boardScrollSamples?: readonly ConformanceBoardScrollSample[]
}): ConformanceFrameExport {
  return {
    schema: 'sootsim-app-conformance-native-ui-thread-frames-v1',
    ...input.identity,
    clockCalibration: input.clockCalibration,
    clockDomain: 'reanimated-ui-monotonic-ms',
    sampleCount: input.samples.length,
    samplingStartedTimestampMs: input.samplingStartedTimestampMs,
    samplingStoppedTimestampMs: input.samplingStoppedTimestampMs,
    frames: input.samples,
    ...(input.feedScrollSamples?.length ? { feedScroll: input.feedScrollSamples } : {}),
    ...(input.feedDriver ? { feedDriver: input.feedDriver } : {}),
    ...(input.boardScrollSamples?.length ? { boardScroll: input.boardScrollSamples } : {}),
  }
}

export async function postConformanceFrameExport(
  receiver: ConformanceFrameReceiver,
  payload: ConformanceFrameExport,
  request: ConformanceFrameRequest = fetch,
): Promise<void> {
  let response: { readonly status: number }
  try {
    response = await request(receiver.url, {
      method: 'POST',
      headers: {
        Accept: 'application/json',
        Authorization: `Bearer ${receiver.token}`,
        'Content-Type': 'application/json',
      },
      body: JSON.stringify(payload),
    })
  } catch {
    throw new Error('Team Machine conformance frame receiver request failed')
  }
  if (response.status !== 200) {
    throw new Error(`Team Machine conformance frame receiver returned HTTP ${response.status}`)
  }
}

export function transitionConformanceFrameRun(
  current: ConformanceFrameRunState,
  event: ConformanceFrameRunEvent,
): ConformanceFrameRunState {
  if (event.kind === 'start-requested') {
    if (current.phase !== 'idle' && current.phase !== 'exported') {
      throw new Error('previous frame workload has not exported successfully')
    }
    return { phase: 'starting', workload: event.workload, runId: event.runId }
  }
  if (event.kind === 'start-acknowledged') {
    if (
      current.phase !== 'starting'
      || current.workload !== event.workload
      || current.runId !== event.runId
    ) {
      throw new Error(`frame workload ${event.runId} did not request start`)
    }
    return {
      phase: 'running',
      workload: event.workload,
      runId: event.runId,
      sampleTargetReached: false,
    }
  }
  if (event.kind === 'sample-target-reached') {
    if (
      current.phase !== 'running'
      || current.workload !== event.workload
      || current.runId !== event.runId
    ) {
      throw new Error(`frame workload ${event.runId} is not running`)
    }
    return { ...current, sampleTargetReached: true }
  }
  if (event.kind === 'stop-requested') {
    if (current.phase !== 'running' || current.runId !== event.runId) {
      throw new Error(`frame workload ${event.runId} is not running`)
    }
    if (!current.sampleTargetReached) {
      throw new Error(`frame workload ${event.runId} has not reached the sample target`)
    }
    return { phase: 'stopping', workload: current.workload, runId: current.runId }
  }
  if (event.kind === 'stop-acknowledged') {
    if (
      current.phase !== 'stopping'
      || current.workload !== event.workload
      || current.runId !== event.runId
    ) {
      throw new Error(`frame workload ${event.runId} did not request stop`)
    }
    return {
      phase: 'stopped',
      workload: event.workload,
      runId: event.runId,
      samples: event.samples,
      samplingStartedTimestampMs: event.samplingStartedTimestampMs,
      samplingStoppedTimestampMs: event.samplingStoppedTimestampMs,
      clockCalibration: event.clockCalibration,
    }
  }
  if (event.kind === 'export-requested') {
    if (current.phase === 'export-failed' && current.runId === event.runId) {
      return {
        phase: 'exporting',
        workload: current.workload,
        runId: current.runId,
        payload: current.payload,
      }
    }
    if (current.phase !== 'stopped' || current.runId !== event.runId) {
      throw new Error(`frame workload ${event.runId} must stop before export`)
    }
    if (event.identity.runId !== current.runId) {
      throw new Error(`frame workload ${event.runId} identity does not match`)
    }
    return {
      phase: 'exporting',
      workload: current.workload,
      runId: current.runId,
      payload: buildConformanceFrameExport({
        identity: event.identity,
        clockCalibration: current.clockCalibration,
        samplingStartedTimestampMs: current.samplingStartedTimestampMs,
        samplingStoppedTimestampMs: current.samplingStoppedTimestampMs,
        samples: current.samples,
        feedScrollSamples: event.feedScrollSamples,
        feedDriver: event.feedDriver,
        boardScrollSamples: event.boardScrollSamples,
      }),
    }
  }
  if (event.kind === 'export-succeeded') {
    if (current.phase !== 'exporting' || current.runId !== event.runId) {
      throw new Error(`frame workload ${event.runId} is not exporting`)
    }
    return { phase: 'exported', workload: current.workload, runId: current.runId }
  }
  if (current.phase !== 'exporting' || current.runId !== event.runId) {
    throw new Error(`frame workload ${event.runId} is not exporting`)
  }
  return {
    phase: 'export-failed',
    workload: current.workload,
    runId: current.runId,
    payload: current.payload,
    error: event.error,
  }
}
