import type { CloudCommandJSON } from '../encryption/commandEnvelope'
import { decodeBase64URL } from '../encryption/encoding'

export type CapabilityResourceKind =
  | 'commit'
  | 'project-share'
  | 'share'
  | 'site'
  | 'worktree'

type SimpleCapabilityPurpose =
  | 'terminal'
  | 'conversation'
  | 'session-read'
  | 'session-input'
  | 'voice'
  | 'machine-probe'
  | 'fleet-read'
  | 'account-login'
  | 'machine-invite'
  | 'machine-join'
  | 'machine-rename'
  | 'machine-update'
  | 'spawn-preview'
  | 'fleet-search'
  | 'launch-settle'

type SimpleCapabilityRequest = {
  [Purpose in SimpleCapabilityPurpose]: {
    readonly purpose: Purpose
    readonly device_key_fingerprint: string
  }
}[SimpleCapabilityPurpose]

export type CapabilityRequestV1 =
  | SimpleCapabilityRequest
  | {
      readonly purpose: 'resource-read'
      readonly device_key_fingerprint: string
      readonly resource_kind: CapabilityResourceKind
      readonly resource_id: string
    }
  | {
      readonly purpose: 'workspace-file'
      readonly device_key_fingerprint: string
      // absent for a folder read under the machine's home
      readonly project_id?: string
      readonly path: string
    }
  | {
      readonly purpose: 'attachment-upload'
      readonly device_key_fingerprint: string
    }

export type CapabilityRequestIntent = CapabilityRequestV1 extends infer Request
  ? Request extends CapabilityRequestV1
    ? Omit<Request, 'device_key_fingerprint'>
    : never
  : never

const RESOURCE_KINDS = new Set<CapabilityResourceKind>([
  'commit',
  'project-share',
  'share',
  'site',
  'worktree',
])

export function parseCapabilityRequest(value: CloudCommandJSON): CapabilityRequestV1 {
  const body = record(value)
  if (typeof body.purpose !== 'string' || typeof body.device_key_fingerprint !== 'string') {
    throw new Error('invalid capability request')
  }
  decodeBase64URL(body.device_key_fingerprint, 32)

  switch (body.purpose) {
    case 'terminal':
    case 'conversation':
    case 'session-read':
    case 'session-input':
    case 'voice':
    case 'machine-probe':
    case 'fleet-read':
    case 'machine-invite':
    case 'machine-join':
    case 'machine-rename':
    case 'machine-update':
    case 'account-login':
    case 'spawn-preview':
    case 'fleet-search':
    case 'launch-settle':
    case 'attachment-upload':
      exactKeys(body, ['purpose', 'device_key_fingerprint'])
      return body as CapabilityRequestV1
    case 'resource-read':
      exactKeys(body, [
        'purpose',
        'device_key_fingerprint',
        'resource_kind',
        'resource_id',
      ])
      if (
        !RESOURCE_KINDS.has(body.resource_kind as CapabilityResourceKind) ||
        !resourceID(body.resource_id)
      ) {
        throw new Error('invalid capability resource request')
      }
      return body as CapabilityRequestV1
    case 'workspace-file':
      exactKeys(body, ['purpose', 'device_key_fingerprint', ...('project_id' in body ? ['project_id'] : []), 'path'])
      if (('project_id' in body && !resourceID(body.project_id)) || !workspacePath(body.path)) {
        throw new Error('invalid workspace file capability request')
      }
      return body as CapabilityRequestV1
    default:
      throw new Error('invalid capability request')
  }
}

export function isSessionCapabilityPurpose(
  purpose: CapabilityRequestV1['purpose'],
): purpose is 'terminal' | 'conversation' | 'session-read' | 'session-input' {
  return purpose === 'terminal' || purpose === 'conversation' ||
    purpose === 'session-read' || purpose === 'session-input'
}

export function capabilityRequestPayload(
  intent: CapabilityRequestIntent,
  deviceKeyFingerprint: string,
): CapabilityRequestV1 {
  return parseCapabilityRequest({
    ...intent,
    device_key_fingerprint: deviceKeyFingerprint,
  })
}

export function encodedWorkspacePath(path: string): string {
  if (!workspacePath(path)) throw new Error('invalid workspace file capability path')
  return path.split('/').map(encodeURIComponent).join('/')
}

function record(value: unknown): Record<string, unknown> {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    throw new Error('capability request must be an object')
  }
  return value as Record<string, unknown>
}

function exactKeys(value: Record<string, unknown>, allowed: readonly string[]) {
  const keys = Object.keys(value).sort()
  if (keys.join(',') !== [...allowed].sort().join(',')) {
    throw new Error('capability request contains unknown or missing fields')
  }
}

function resourceID(value: unknown): value is string {
  return (
    typeof value === 'string' &&
    value.length >= 1 &&
    value.length <= 256 &&
    /^[A-Za-z0-9._:-]+$/.test(value)
  )
}

function workspacePath(value: unknown): value is string {
  return (
    typeof value === 'string' &&
    value.length >= 1 &&
    value.length <= 8_192 &&
    !value.startsWith('/') &&
    !value.split('/').some((part) => part === '' || part === '.' || part === '..') &&
    !/[\u0000-\u001f\u007f]/.test(value)
  )
}
