import type { DeviceKeyMaterialV1 } from '../../../features/tm/encryption/deviceKeyStoreContract'
import type { EncryptionEnrollmentTransport } from '../../../features/tm/encryption/enrollment'
import { publicRecipient, wrapEnrollmentContentKey } from '../../../features/tm/encryption/enrollmentCrypto'
import type { EncryptionEnrollmentStatusV1 } from '../../../features/tm/encryption/protocol'
import { fetchActiveEncryptionRecipients } from './trusted-devices'

const HEALTHY_APPROVAL_INTERVAL_MS = 2_000
const MAX_APPROVAL_BACKOFF_MS = 10_000

export function createEnrollmentApprovalScheduler(options: {
  readonly reconcile: () => Promise<{ approved: number; cancelled: number }>
  readonly now?: () => number
}) {
  const now = options.now ?? Date.now
  let nextAttemptAtMs = 0
  let retryDelayMs = HEALTHY_APPROVAL_INTERVAL_MS
  return {
    async tick(): Promise<
      | { attempted: false }
      | { attempted: true; result: { approved: number; cancelled: number } }
      | { attempted: true; error: unknown }
    > {
      const startedAtMs = now()
      if (startedAtMs < nextAttemptAtMs) return { attempted: false }
      try {
        const result = await options.reconcile()
        retryDelayMs = HEALTHY_APPROVAL_INTERVAL_MS
        nextAttemptAtMs = now() + HEALTHY_APPROVAL_INTERVAL_MS
        return { attempted: true, result }
      } catch (error) {
        nextAttemptAtMs = now() + retryDelayMs
        retryDelayMs = Math.min(retryDelayMs * 2, MAX_APPROVAL_BACKOFF_MS)
        return { attempted: true, error }
      }
    },
  }
}

export async function reconcileTeamMachineEnrollmentApprovals(options: {
  readonly networkID: string
  readonly epoch: number
  readonly contentKey: Uint8Array
  readonly machineKey: DeviceKeyMaterialV1
  readonly transport: EncryptionEnrollmentTransport
  readonly local: { origin: string; headers: Readonly<Record<string, string>> }
  readonly randomBytes: (length: number) => Uint8Array
  readonly fetch?: typeof fetch
}) {
  if (options.contentKey.byteLength !== 32) throw new Error('cloud content key must be 32 bytes')
  const active = await options.transport.createEnrollment({
    version: 1,
    device_id: options.machineKey.deviceID,
    recipient: publicRecipient(options.machineKey),
  })
  assertMachineEnrollment(active, options)

  // Neither cancellation nor wrapping starts until both snapshots have been
  // fetched and validated. A partial local read therefore cannot remove edge
  // state.
  const trusted = await fetchActiveEncryptionRecipients({
    ...options.local,
    fetch: options.fetch,
  })
  const pendingResponse = await options.transport.listPendingEnrollments()
  if (pendingResponse.version !== 1 || !Array.isArray(pendingResponse.enrollments)) {
    throw new Error('invalid pending encryption enrollment list')
  }
  const requestIDs = new Set<string>()
  const deviceIDs = new Set<string>()
  const pending = pendingResponse.enrollments.map((status) => {
    assertPendingEnrollment(status, options.networkID, options.epoch)
    if (
      status.enrollment_request_id === active.enrollment_request_id ||
      requestIDs.has(status.enrollment_request_id) ||
      deviceIDs.has(status.recipient_device_id)
    ) {
      throw new Error('pending encryption enrollment list contains duplicate identities')
    }
    requestIDs.add(status.enrollment_request_id)
    deviceIDs.add(status.recipient_device_id)
    return status
  })
  const trustedByDevice = new Map(trusted.map((device) => [device.deviceID, device]))
  let approved = 0
  let cancelled = 0

  for (const enrollment of pending) {
    const local = trustedByDevice.get(enrollment.recipient_device_id)
    const matches =
      local !== undefined &&
      local.publicKeyEncoded === enrollment.recipient.public_key &&
      local.keyFingerprint === enrollment.recipient.key_fingerprint
    if (!matches) {
      if (enrollment.wrapped_epochs.length === 0 && enrollment.acknowledged_epochs.length === 0) {
        await options.transport.cancelEnrollment(enrollment.enrollment_request_id)
        cancelled++
      }
      continue
    }
    if (enrollment.wrapped_epochs.includes(options.epoch)) continue
    const sealed = wrapEnrollmentContentKey({
      networkID: options.networkID,
      epoch: options.epoch,
      enrollmentRequestID: enrollment.enrollment_request_id,
      recipientDeviceID: enrollment.recipient_device_id,
      recipient: enrollment.recipient,
      contentKey: options.contentKey,
      randomBytes: options.randomBytes,
    })
    const stored = await options.transport.storeWrappedContentKey({
      version: 1,
      wrap: sealed.wrap,
      possession_proof: sealed.possessionProof,
    })
    assertSamePendingEnrollment(enrollment, stored, options.networkID, options.epoch)
    if (!stored.wrapped_epochs.includes(options.epoch)) {
      throw new Error('edge did not persist approved content-key wrap')
    }
    approved++
  }
  return { approved, cancelled }
}

function assertMachineEnrollment(
  status: EncryptionEnrollmentStatusV1,
  options: {
    networkID: string
    epoch: number
    machineKey: DeviceKeyMaterialV1
  },
) {
  const recipient = publicRecipient(options.machineKey)
  if (
    status.version !== 1 ||
    status.state !== 'active' ||
    status.network_id !== options.networkID ||
    status.recipient_device_id !== options.machineKey.deviceID ||
    status.recipient.public_key !== recipient.public_key ||
    status.recipient.key_fingerprint !== recipient.key_fingerprint ||
    status.current_epoch !== options.epoch ||
    !status.acknowledged_epochs.includes(options.epoch)
  ) {
    throw new Error('machine approver enrollment is not active at the writer epoch')
  }
}

function assertPendingEnrollment(
  status: EncryptionEnrollmentStatusV1,
  networkID: string,
  epoch: number,
) {
  if (
    status.version !== 1 ||
    status.state !== 'pending' ||
    status.network_id !== networkID ||
    status.current_epoch !== epoch ||
    !status.enrollment_request_id ||
    !status.recipient_device_id ||
    status.recipient.version !== 1 ||
    status.recipient.algorithm !== 'X25519' ||
    typeof status.recipient.public_key !== 'string' ||
    typeof status.recipient.key_fingerprint !== 'string' ||
    !Array.isArray(status.wrapped_epochs) ||
    !Array.isArray(status.acknowledged_epochs)
  ) {
    throw new Error('invalid pending encryption enrollment')
  }
}

function assertSamePendingEnrollment(
  before: EncryptionEnrollmentStatusV1,
  after: EncryptionEnrollmentStatusV1,
  networkID: string,
  epoch: number,
) {
  if (
    after.version !== 1 ||
    after.state !== 'pending' ||
    after.network_id !== networkID ||
    after.current_epoch !== epoch ||
    after.enrollment_request_id !== before.enrollment_request_id ||
    after.recipient_device_id !== before.recipient_device_id ||
    after.recipient.public_key !== before.recipient.public_key ||
    after.recipient.key_fingerprint !== before.recipient.key_fingerprint
  ) {
    throw new Error('edge changed enrollment identity while storing a wrap')
  }
}
