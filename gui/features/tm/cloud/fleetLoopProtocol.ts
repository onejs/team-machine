import { decodeBase64URL } from '../encryption/encoding'

export const FLEET_LOOP_VERSION = 1 as const
export const FLEET_LOOP_SUITE = 'XChaCha20-Poly1305-HKDF-SHA256' as const
export const FLEET_LOOP_MIN_INTERVAL_MS = 15_000
export const FLEET_LOOP_MAX_INTERVAL_MS = 7 * 24 * 60 * 60_000
export const FLEET_LOOP_MIN_LEASE_MS = 45_000
export const FLEET_LOOP_MAX_LEASE_MS = 5 * 60_000
export const FLEET_LOOP_MAX_TIMEOUT_MS = 4 * 60 * 60_000

export type FleetLoopDefinitionV1 = {
  readonly version: 1
  readonly cwd: string
  readonly eligibility_command: readonly string[]
  readonly probe_command: readonly string[]
  readonly recovery_enabled: boolean
  readonly recovery_prompt: string
  readonly agent: string
  readonly model?: string
  readonly effort?: string
  readonly notification_session?: string
}

export type FleetLoopSecretEnvelopeV1 = {
  readonly version: 1
  readonly suite: typeof FLEET_LOOP_SUITE
  readonly network_id: string
  readonly epoch: number
  readonly loop_id: string
  readonly purpose: 'definition' | 'error'
  readonly sequence: number
  readonly nonce: string
  readonly ciphertext: string
}

export type FleetLoopRegistrationV1 = {
  readonly version: 1
  readonly loop_id: string
  readonly revision: string
  readonly title: string
  readonly definition: FleetLoopSecretEnvelopeV1
  readonly interval_ms: number
  readonly retry_delay_ms: number
  readonly timeout_ms: number
  readonly lease_ms: number
  readonly alert_after_failures: number
}

export type FleetLoopClaimV1 = {
  readonly version: 1
  readonly loop_id: string
  readonly lease_token: string
}

export type FleetLoopRunUpdateV1 = FleetLoopClaimV1 & {
  readonly run_number: number
}

export type FleetLoopStartedV1 = FleetLoopRunUpdateV1 & {
  readonly task_id: string
  readonly session_id: string
}

export type FleetLoopFinishedV1 = FleetLoopRunUpdateV1 & {
  readonly outcome: 'succeeded' | 'failed'
  readonly error?: FleetLoopSecretEnvelopeV1
  readonly task_id?: string
}

export function parseFleetLoopDefinition(value: unknown): FleetLoopDefinitionV1 {
  const body = record(value, 'fleet loop definition')
  exactKeys(body, [
    'version',
    'cwd',
    'eligibility_command',
    'probe_command',
    'recovery_enabled',
    'recovery_prompt',
    'agent',
    'model',
    'effort',
    'notification_session',
  ])
  if (
    body.version !== FLEET_LOOP_VERSION ||
    typeof body.cwd !== 'string' ||
    body.cwd.length === 0 ||
    body.cwd.length > 4_096 ||
    !validCommand(body.eligibility_command) ||
    !validCommand(body.probe_command) ||
    typeof body.recovery_enabled !== 'boolean' ||
    typeof body.recovery_prompt !== 'string' ||
    body.recovery_prompt.length === 0 ||
    body.recovery_prompt.length > 262_144 ||
    !identifier(body.agent, 128) ||
    (body.model !== undefined && (typeof body.model !== 'string' || body.model.length > 256)) ||
    (body.effort !== undefined && (typeof body.effort !== 'string' || body.effort.length > 64)) ||
    (body.notification_session !== undefined &&
      (typeof body.notification_session !== 'string' ||
        !/^[a-zA-Z0-9][a-zA-Z0-9._-]{0,127}$/.test(body.notification_session)))
  ) {
    throw new Error('invalid fleet loop definition')
  }
  return Object.freeze({
    version: 1,
    cwd: body.cwd,
    eligibility_command: Object.freeze([...body.eligibility_command]),
    probe_command: Object.freeze([...body.probe_command]),
    recovery_enabled: body.recovery_enabled,
    recovery_prompt: body.recovery_prompt,
    agent: body.agent,
    ...(body.model === undefined ? {} : { model: body.model }),
    ...(body.effort === undefined ? {} : { effort: body.effort }),
    ...(body.notification_session === undefined
      ? {}
      : { notification_session: body.notification_session }),
  })
}

export function parseFleetLoopSecretEnvelope(
  value: unknown,
  expected?: {
    readonly networkID?: string
    readonly loopID?: string
    readonly purpose?: FleetLoopSecretEnvelopeV1['purpose']
  },
): FleetLoopSecretEnvelopeV1 {
  const body = record(value, 'fleet loop secret envelope')
  exactKeys(body, [
    'version',
    'suite',
    'network_id',
    'epoch',
    'loop_id',
    'purpose',
    'sequence',
    'nonce',
    'ciphertext',
  ])
  if (
    body.version !== FLEET_LOOP_VERSION ||
    body.suite !== FLEET_LOOP_SUITE ||
    !identifier(body.network_id, 256) ||
    !positiveInteger(body.epoch) ||
    !identifier(body.loop_id, 128) ||
    (body.purpose !== 'definition' && body.purpose !== 'error') ||
    !nonNegativeInteger(body.sequence) ||
    !base64url(body.nonce, 24) ||
    !base64url(body.ciphertext) ||
    body.ciphertext.length > 1_000_000 ||
    (expected?.networkID !== undefined && body.network_id !== expected.networkID) ||
    (expected?.loopID !== undefined && body.loop_id !== expected.loopID) ||
    (expected?.purpose !== undefined && body.purpose !== expected.purpose)
  ) {
    throw new Error('invalid fleet loop secret envelope')
  }
  return body as FleetLoopSecretEnvelopeV1
}

export function parseFleetLoopRegistration(value: unknown): FleetLoopRegistrationV1 {
  const body = record(value, 'fleet loop registration')
  exactKeys(body, [
    'version',
    'loop_id',
    'revision',
    'title',
    'definition',
    'interval_ms',
    'retry_delay_ms',
    'timeout_ms',
    'lease_ms',
    'alert_after_failures',
  ])
  if (
    body.version !== FLEET_LOOP_VERSION ||
    !identifier(body.loop_id, 128) ||
    !base64url(body.revision, 32) ||
    typeof body.title !== 'string' ||
    body.title.length === 0 ||
    body.title.length > 160 ||
    !integerInRange(body.interval_ms, FLEET_LOOP_MIN_INTERVAL_MS, FLEET_LOOP_MAX_INTERVAL_MS) ||
    !integerInRange(body.retry_delay_ms, FLEET_LOOP_MIN_INTERVAL_MS, FLEET_LOOP_MAX_INTERVAL_MS) ||
    !integerInRange(body.timeout_ms, FLEET_LOOP_MIN_INTERVAL_MS, FLEET_LOOP_MAX_TIMEOUT_MS) ||
    !integerInRange(body.lease_ms, FLEET_LOOP_MIN_LEASE_MS, FLEET_LOOP_MAX_LEASE_MS) ||
    !integerInRange(body.alert_after_failures, 1, 1_000)
  ) {
    throw new Error('invalid fleet loop registration')
  }
  return {
    version: 1,
    loop_id: body.loop_id,
    revision: body.revision,
    title: body.title,
    definition: parseFleetLoopSecretEnvelope(body.definition, {
      loopID: body.loop_id,
      purpose: 'definition',
    }),
    interval_ms: body.interval_ms,
    retry_delay_ms: body.retry_delay_ms,
    timeout_ms: body.timeout_ms,
    lease_ms: body.lease_ms,
    alert_after_failures: body.alert_after_failures,
  }
}

export function parseFleetLoopClaim(value: unknown): FleetLoopClaimV1 {
  const body = record(value, 'fleet loop claim')
  exactKeys(body, ['version', 'loop_id', 'lease_token'])
  if (
    body.version !== FLEET_LOOP_VERSION ||
    !identifier(body.loop_id, 128) ||
    !base64url(body.lease_token, 32)
  ) {
    throw new Error('invalid fleet loop claim')
  }
  return body as FleetLoopClaimV1
}

export function parseFleetLoopRunUpdate(value: unknown): FleetLoopRunUpdateV1 {
  const body = record(value, 'fleet loop run update')
  exactKeys(body, ['version', 'loop_id', 'lease_token', 'run_number'])
  parseFleetLoopClaim({
    version: body.version,
    loop_id: body.loop_id,
    lease_token: body.lease_token,
  })
  if (!positiveInteger(body.run_number)) throw new Error('invalid fleet loop run update')
  return body as FleetLoopRunUpdateV1
}

export function parseFleetLoopStarted(value: unknown): FleetLoopStartedV1 {
  const body = record(value, 'fleet loop started update')
  exactKeys(body, ['version', 'loop_id', 'lease_token', 'run_number', 'task_id', 'session_id'])
  parseFleetLoopRunUpdate({
    version: body.version,
    loop_id: body.loop_id,
    lease_token: body.lease_token,
    run_number: body.run_number,
  })
  if (!identifier(body.task_id, 256) || !identifier(body.session_id, 256)) {
    throw new Error('invalid fleet loop started update')
  }
  return body as FleetLoopStartedV1
}

export function parseFleetLoopFinished(value: unknown): FleetLoopFinishedV1 {
  const body = record(value, 'fleet loop finished update')
  exactKeys(body, [
    'version',
    'loop_id',
    'lease_token',
    'run_number',
    'outcome',
    'error',
    'task_id',
  ])
  parseFleetLoopRunUpdate({
    version: body.version,
    loop_id: body.loop_id,
    lease_token: body.lease_token,
    run_number: body.run_number,
  })
  if (
    (body.outcome !== 'succeeded' && body.outcome !== 'failed') ||
    (body.outcome === 'succeeded' && body.error !== undefined) ||
    (body.outcome === 'succeeded' && body.task_id !== undefined) ||
    (body.outcome === 'failed' && body.error === undefined) ||
    (body.task_id !== undefined && !identifier(body.task_id, 256))
  ) {
    throw new Error('invalid fleet loop finished update')
  }
  return {
    version: 1,
    loop_id: body.loop_id as string,
    lease_token: body.lease_token as string,
    run_number: body.run_number as number,
    outcome: body.outcome,
    ...(body.task_id === undefined ? {} : { task_id: body.task_id }),
    ...(body.error === undefined
      ? {}
      : {
          error: parseFleetLoopSecretEnvelope(body.error, {
            loopID: body.loop_id as string,
            purpose: 'error',
          }),
        }),
  }
}

function record(value: unknown, label: string): Record<string, unknown> {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    throw new Error(`invalid ${label}`)
  }
  return value as Record<string, unknown>
}

function exactKeys(value: Record<string, unknown>, expected: readonly string[]) {
  const allowed = new Set(expected)
  if (Object.keys(value).some((key) => !allowed.has(key))) {
    throw new Error('unexpected fleet loop field')
  }
}

function identifier(value: unknown, maxLength: number): value is string {
  return (
    typeof value === 'string' &&
    value.length > 0 &&
    value.length <= maxLength &&
    /^[a-zA-Z0-9._:@/-]+$/.test(value)
  )
}

function validCommand(value: unknown): value is string[] {
  return (
    Array.isArray(value) &&
    value.length > 0 &&
    value.length <= 64 &&
    value.every(
      (part) => typeof part === 'string' && part.length > 0 && part.length <= 16_384,
    )
  )
}

function positiveInteger(value: unknown): value is number {
  return Number.isSafeInteger(value) && typeof value === 'number' && value > 0
}

function nonNegativeInteger(value: unknown): value is number {
  return Number.isSafeInteger(value) && typeof value === 'number' && value >= 0
}

function integerInRange(value: unknown, minimum: number, maximum: number): value is number {
  return nonNegativeInteger(value) && value >= minimum && value <= maximum
}

function base64url(value: unknown, exactBytes?: number): value is string {
  if (typeof value !== 'string' || value.length === 0) return false
  try {
    const decoded = decodeBase64URL(value)
    return exactBytes === undefined || decoded.byteLength === exactBytes
  } catch {
    return false
  }
}
