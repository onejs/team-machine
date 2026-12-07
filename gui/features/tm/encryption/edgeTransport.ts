import type { FetchRequest } from '../types'
import type {
  CreateEncryptionEnrollmentRequestV1,
  EncryptionEnrollmentStatusV1,
  FetchWrappedContentKeyRequestV1,
  PendingEncryptionEnrollmentsV1,
  PossessionAcknowledgementV1,
  StoreWrappedContentKeyRequestV1,
  WrappedContentKeyV1,
} from './protocol'
import type { EncryptionEnrollmentTransport } from './enrollment'

export function createEdgeEncryptionEnrollmentTransport(options: {
  readonly networkOrigin: string
  readonly authToken?: string
  readonly credentials?: RequestCredentials
  readonly fetch?: FetchRequest
}): EncryptionEnrollmentTransport {
  const { origin } = normalizeTeamMachineCloudNetworkOrigin(options.networkOrigin)
  if (!options.authToken && options.credentials !== 'include') throw new Error('cloud enrollment authentication is required')
  const request = options.fetch ?? globalThis.fetch
  const call = async <Result>(path: string, init?: RequestInit): Promise<Result> => {
    const response = await request(`${origin}/encryption/enrollments${path}`, {
      ...init,
      credentials: options.credentials,
      headers: {
        ...(options.authToken ? { authorization: `Bearer ${options.authToken}` } : {}),
        ...(init?.body ? { 'content-type': 'application/json' } : {}),
        ...init?.headers,
      },
    })
    const body = (await response.json().catch(() => ({}))) as { error?: unknown }
    if (!response.ok) {
      throw new Error(
        typeof body.error === 'string'
          ? `cloud enrollment failed (${response.status}): ${body.error}`
          : `cloud enrollment failed (${response.status})`
      )
    }
    return body as Result
  }

  return {
    createEnrollment(value: CreateEncryptionEnrollmentRequestV1) {
      return call<EncryptionEnrollmentStatusV1>('', {
        method: 'POST',
        body: JSON.stringify(value),
      })
    },
    getEnrollment(enrollmentRequestID: string) {
      return call<EncryptionEnrollmentStatusV1>(`/${encodeURIComponent(enrollmentRequestID)}`)
    },
    cancelEnrollment(enrollmentRequestID: string) {
      return call<void>(`/${encodeURIComponent(enrollmentRequestID)}`, { method: 'DELETE' })
    },
    listPendingEnrollments() {
      return call<PendingEncryptionEnrollmentsV1>('/pending')
    },
    storeWrappedContentKey(value: StoreWrappedContentKeyRequestV1) {
      return call<EncryptionEnrollmentStatusV1>(
        `/${encodeURIComponent(value.wrap.enrollment_request_id)}/wraps/${value.wrap.epoch}`,
        { method: 'PUT', body: JSON.stringify(value) }
      )
    },
    fetchWrappedContentKey(value: FetchWrappedContentKeyRequestV1) {
      return call<WrappedContentKeyV1>(
        `/${encodeURIComponent(value.enrollment_request_id)}/wraps/${value.epoch}`
      )
    },
    acknowledgePossession(value: PossessionAcknowledgementV1) {
      return call<EncryptionEnrollmentStatusV1>(
        `/${encodeURIComponent(value.enrollment_request_id)}/ack`,
        { method: 'POST', body: JSON.stringify(value) }
      )
    },
  }
}

export function normalizeTeamMachineCloudNetworkOrigin(value: string) {
  const url = new URL(value)
  if (url.protocol !== 'https:' && !(url.protocol === 'http:' && isLoopback(url.hostname))) {
    throw new Error('cloud enrollment origin must use HTTPS')
  }
  if (url.search || url.hash || url.pathname === '/' || url.pathname.split('/').filter(Boolean).length !== 1) {
    throw new Error('cloud enrollment origin must contain exactly one network path segment')
  }
  const networkID = url.pathname.slice(1)
  if (!/^[A-Za-z0-9_-]{1,128}$/.test(networkID)) {
    throw new Error('cloud enrollment origin contains an invalid network ID')
  }
  return { origin: url.toString().replace(/\/$/, ''), networkID }
}

function isLoopback(hostname: string) {
  return (
    hostname === 'localhost' ||
    hostname === '[::1]' ||
    /^127(?:\.\d{1,3}){3}$/.test(hostname)
  )
}
