import { decodeBase64URL } from '../encryption/encoding'

export const FLEET_TASK_SUITE = 'XChaCha20-Poly1305-HKDF-SHA256' as const
export const FLEET_TASK_MAX_CIPHERTEXT = 1_000_000

export type FleetTaskEnvelopeV1 = {
  readonly version: 1
  readonly suite: typeof FLEET_TASK_SUITE
  readonly network_id: string
  readonly epoch: number
  readonly task_id: string
  readonly nonce: string
  readonly ciphertext: string
}

// a compare-and-set write: the edge commits only when the stored version equals
// base_version (0 creates) and then stores base_version + 1.
export type FleetTaskPutV1 = {
  readonly version: 1
  readonly task_id: string
  readonly project: string
  readonly base_version: number
  readonly status: string
  readonly claimed_by?: string
  readonly updated_at: number
  readonly record: FleetTaskEnvelopeV1
}

export const FLEET_TASK_CONFLICT = 'fleet task version conflict'

// a project is a task lane's fleet key, such as `github.com/org/repo`.
export function isFleetTaskProject(value: unknown): value is string {
  return identifier(value, 256)
}

export function parseFleetTaskEnvelope(
  value: unknown,
  expected?: { readonly networkID?: string; readonly taskID?: string },
): FleetTaskEnvelopeV1 {
  const body = record(value, 'fleet task envelope')
  exactKeys(body, ['version', 'suite', 'network_id', 'epoch', 'task_id', 'nonce', 'ciphertext'])
  if (
    body.version !== 1 ||
    body.suite !== FLEET_TASK_SUITE ||
    !identifier(body.network_id, 256) ||
    !Number.isSafeInteger(body.epoch) ||
    (body.epoch as number) <= 0 ||
    !identifier(body.task_id, 128) ||
    !base64url(body.nonce, 24) ||
    !base64url(body.ciphertext) ||
    (body.ciphertext as string).length > FLEET_TASK_MAX_CIPHERTEXT ||
    (expected?.networkID !== undefined && body.network_id !== expected.networkID) ||
    (expected?.taskID !== undefined && body.task_id !== expected.taskID)
  ) {
    throw new Error('invalid fleet task envelope')
  }
  return body as FleetTaskEnvelopeV1
}

export function parseFleetTaskPut(value: unknown): FleetTaskPutV1 {
  const body = record(value, 'fleet task put')
  exactKeys(body, [
    'version',
    'task_id',
    'project',
    'base_version',
    'status',
    'claimed_by',
    'updated_at',
    'record',
  ])
  if (
    body.version !== 1 ||
    !identifier(body.task_id, 128) ||
    !isFleetTaskProject(body.project) ||
    !Number.isSafeInteger(body.base_version) ||
    (body.base_version as number) < 0 ||
    !identifier(body.status, 32) ||
    (body.claimed_by !== undefined && !identifier(body.claimed_by, 256)) ||
    !Number.isSafeInteger(body.updated_at) ||
    (body.updated_at as number) < 0
  ) {
    throw new Error('invalid fleet task put')
  }
  return {
    version: 1,
    task_id: body.task_id as string,
    project: body.project as string,
    base_version: body.base_version as number,
    status: body.status as string,
    ...(body.claimed_by === undefined ? {} : { claimed_by: body.claimed_by as string }),
    updated_at: body.updated_at as number,
    record: parseFleetTaskEnvelope(body.record, { taskID: body.task_id as string }),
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
    throw new Error('unexpected fleet task field')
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

function base64url(value: unknown, exactBytes?: number): value is string {
  if (typeof value !== 'string' || value.length === 0) return false
  try {
    const decoded = decodeBase64URL(value)
    return exactBytes === undefined || decoded.byteLength === exactBytes
  } catch {
    return false
  }
}
