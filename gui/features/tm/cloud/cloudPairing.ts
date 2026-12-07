import type { FetchRequest } from '../types'
import type { DeviceKeyStore } from '../encryption/deviceKeyStoreContract'
import { EncryptionEnrollmentController } from '../encryption/enrollment'
import { createEdgeEncryptionEnrollmentTransport } from '../encryption/edgeTransport'
import type { EncryptionEnrollmentStatusV1 } from '../encryption/protocol'
import {
  cloudTransportIsActive,
  hasCompletedCloudEnrollment,
  resolveConnectionEndpoint,
  saveConnectionProfile,
  type ConnectionProfile,
  type ResolvedEndpoint,
} from '../connectionProfile'
import { activateCloudConnection } from './cloudConnectionEngine'
import {
  clearCloudConnection,
  cloudTransportStatus,
  refreshActiveFleetRegistry,
} from './cloudConnectionRuntime'
import type { FleetRegistryPersistence } from './fleetRegistry'
import { createFleetRegistryPersistence } from './fleetRegistryPersistence'
import type { PinnedMachineEncryptionKeyV1 } from './machineTrust'
import { runTrustedDevicePairing, type PairingResumeState } from './pairingDriver'
import type { QRCloudFieldsV2 } from './qrCloudFields'
import type { TrustedDevicePending } from './trustedDeviceClient'

const EDGE_FIRST_DELAY_MS = 2_000
const EDGE_MAX_DELAY_MS = 10_000
const FOREGROUND_WINDOW_MS = 5 * 60 * 1_000
const CLOUD_RESTORE_TIMEOUT_MS = 8_000
type FleetRefresh = (
  persistence: FleetRegistryPersistence,
  options: { readonly requireFresh: boolean; readonly signal?: AbortSignal },
) => Promise<unknown>

type PairAndActivateCloudConnectionOptions = {
  readonly cloud: QRCloudFieldsV2
  readonly machineEncryptionKey: PinnedMachineEncryptionKeyV1
  readonly daemonBearer: string
  readonly store: DeviceKeyStore
  readonly randomBytes: (length: number) => Uint8Array
  readonly isForeground: () => boolean
  readonly waitForForeground: () => Promise<void>
  readonly subscribeBackground?: (listener: () => void) => () => void
  readonly onTrustedDevicePending?: (record: TrustedDevicePending) => void
  readonly isCancelled?: () => boolean
  readonly now?: () => number
  readonly sleep?: (ms: number) => Promise<void>
  readonly fetch?: FetchRequest
  readonly fleetPersistence?: FleetRegistryPersistence
  readonly refreshFleet?: FleetRefresh
}

type RestoreCloudConnectionOptions = {
  readonly cloud: QRCloudFieldsV2
  readonly machineEncryptionKey: PinnedMachineEncryptionKeyV1
  readonly persistedStatus: EncryptionEnrollmentStatusV1
  readonly store: DeviceKeyStore
  readonly randomBytes: (length: number) => Uint8Array
  readonly fetch?: FetchRequest
  readonly fleetPersistence?: FleetRegistryPersistence
  readonly refreshFleet?: FleetRefresh
  readonly signal?: AbortSignal
}

export function pairAndActivateCloudConnection(options: PairAndActivateCloudConnectionOptions) {
  return pairAndActivateCloudConnectionInner(options)
}

async function pairAndActivateCloudConnectionInner(options: PairAndActivateCloudConnectionOptions) {
  if (!options.daemonBearer) throw new Error('cloud pairing requires the QR daemon bearer')
  const now = options.now ?? Date.now
  const sleep =
    options.sleep ?? ((ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms)))
  const request = options.fetch ?? globalThis.fetch
  const cancelled = () => options.isCancelled?.() === true
  const continueForeground = () => !cancelled() && options.isForeground()

  let edgeDeadline = Number.POSITIVE_INFINITY
  const transport = createEdgeEncryptionEnrollmentTransport({
    networkOrigin: options.cloud.origin,
    authToken: options.cloud.deviceToken,
    fetch: lifecycleFetch({
      request,
      now,
      deadline: () => edgeDeadline,
      isForeground: continueForeground,
      subscribeBackground: options.subscribeBackground,
    }),
  })
  const controller = new EncryptionEnrollmentController({
    store: options.store,
    transport,
    expectedNetworkID: options.cloud.networkID,
    randomBytes: options.randomBytes,
    now,
  })
  const prepared = await controller.preparePostQREnrollment(options.cloud.deviceID)

  let localResume: PairingResumeState | undefined
  for (;;) {
    if (cancelled()) throw new Error('cloud pairing was cancelled')
    if (!options.isForeground()) await options.waitForForeground()
    const local = await runTrustedDevicePairing({
      pairingUrl: options.cloud.pairingUrl,
      daemonBearer: options.daemonBearer,
      networkID: options.cloud.networkID,
      deviceID: options.cloud.deviceID,
      recipient: prepared.request.recipient,
      now,
      sleep,
      shouldContinue: continueForeground,
      subscribeBackground: options.subscribeBackground,
      onPending: options.onTrustedDevicePending,
      resume: localResume,
      fetch: request,
    })
    if (local.status === 'active') break
    if (local.status === 'paused' && local.reason === 'backgrounded') {
      localResume = local.resume
      continue
    }
    if (local.status === 'not-started' && local.reason === 'backgrounded') continue
    if (local.status === 'failed')
      throw new Error(`trusted-device pairing failed: ${local.message}`)
    throw new Error('trusted-device pairing foreground window expired')
  }

  const status = await runEdgeEnrollment({
    controller,
    prepared,
    transport,
    isForeground: options.isForeground,
    waitForForeground: options.waitForForeground,
    isCancelled: cancelled,
    subscribeBackground: options.subscribeBackground,
    now,
    sleep,
    setDeadline: (value) => {
      edgeDeadline = value
    },
  })
  return activateWithFleet(
    {
      anchor: { cloud: options.cloud, machineEncryptionKey: options.machineEncryptionKey },
      status,
      store: options.store,
      auth: options.cloud.deviceToken,
    },
    options.fleetPersistence,
    true,
    options.refreshFleet,
  )
}

export function restoreCloudConnection(options: RestoreCloudConnectionOptions) {
  return restoreCloudConnectionInner(options)
}

export async function restoreCloudConnectionProfile(options: {
  readonly profile: ConnectionProfile
  readonly store: DeviceKeyStore
  readonly randomBytes: (length: number) => Uint8Array
  readonly fetch?: FetchRequest
  readonly fleetPersistence?: FleetRegistryPersistence
  readonly refreshFleet?: FleetRefresh
  readonly signal?: AbortSignal
}) {
  const { cloud, cloudEnrollment, machineEncryptionKey } = options.profile
  if (!cloud || !cloudEnrollment || !machineEncryptionKey) {
    throw new Error('saved cloud connection is missing its enrollment anchor')
  }
  const activated = await restoreCloudConnection({
    cloud,
    machineEncryptionKey,
    persistedStatus: cloudEnrollment,
    store: options.store,
    randomBytes: options.randomBytes,
    fetch: options.fetch,
    fleetPersistence: options.fleetPersistence,
    refreshFleet: options.refreshFleet,
    signal: options.signal,
  })
  return {
    ...options.profile,
    cloudEnrollment: activated.target.status,
  } satisfies ConnectionProfile
}

export type PreferredConnection = {
  readonly transport: 'daemon' | 'cloud'
  readonly endpoint?: ResolvedEndpoint
  readonly profile: ConnectionProfile
}

// an enrolled automatic profile represents the whole fleet, so keep its cloud
// runtime primary. A daemon endpoint is a fallback carrier when that runtime
// cannot be restored, not a reason to collapse the phone back to one machine.
export async function activatePreferredConnectionProfile(options: {
  readonly profile: ConnectionProfile
  readonly store: DeviceKeyStore
  readonly randomBytes: (length: number) => Uint8Array
  readonly probeTimeoutMs?: number
  readonly probeAttempts?: number
  readonly cloudRestoreTimeoutMs?: number
  readonly isCancelled?: () => boolean
  readonly fetch?: FetchRequest
  readonly fleetPersistence?: FleetRegistryPersistence
  readonly refreshFleet?: FleetRefresh
}): Promise<PreferredConnection | null> {
  const preference = options.profile.transport ?? 'auto'
  if (
    (preference === 'auto' || preference === 'cloud') &&
    hasCompletedCloudEnrollment(options.profile)
  ) {
    if (options.isCancelled?.()) return null
    if (cloudTransportIsActive(options.profile, cloudTransportStatus(), preference)) {
      return { transport: 'cloud', profile: options.profile }
    }
    const restoreController = new AbortController()
    const restoreDeadline = setTimeout(
      () => restoreController.abort(),
      Math.max(1, options.cloudRestoreTimeoutMs ?? CLOUD_RESTORE_TIMEOUT_MS),
    )
    const cancellationMonitor = options.isCancelled
      ? setInterval(() => {
          if (options.isCancelled?.()) restoreController.abort()
        }, 25)
      : undefined
    try {
      const profile = await restoreCloudConnectionProfile({
        ...options,
        signal: restoreController.signal,
      })
      if (options.isCancelled?.()) {
        clearCloudConnection()
        return null
      }
      saveConnectionProfile(profile)
      return { transport: 'cloud', profile }
    } catch (error) {
      clearCloudConnection()
      if (preference === 'cloud') throw error
      if (options.isCancelled?.()) return null
    } finally {
      clearTimeout(restoreDeadline)
      if (cancellationMonitor) clearInterval(cancellationMonitor)
    }
  } else if (preference === 'cloud') {
    clearCloudConnection()
    return null
  }

  const endpoint = await resolveConnectionEndpoint(
    options.profile,
    options.probeTimeoutMs,
    options.probeAttempts,
  )
  if (options.isCancelled?.()) return null
  if (endpoint) {
    clearCloudConnection()
    return { transport: 'daemon', endpoint, profile: options.profile }
  }
  clearCloudConnection()
  return null
}

async function restoreCloudConnectionInner(options: RestoreCloudConnectionOptions) {
  if (options.signal?.aborted) throw new Error('cloud connection restoration was cancelled')
  const request = options.fetch ?? globalThis.fetch
  const signal = options.signal
  const transport = createEdgeEncryptionEnrollmentTransport({
    networkOrigin: options.cloud.origin,
    authToken: options.cloud.deviceToken,
    fetch: signal
      ? (input, init) => request(input, { ...init, signal })
      : options.fetch,
  })
  const controller = new EncryptionEnrollmentController({
    store: options.store,
    transport,
    expectedNetworkID: options.cloud.networkID,
    randomBytes: options.randomBytes,
  })
  const status = await transport.getEnrollment(options.persistedStatus.enrollment_request_id)
  if (signal?.aborted) throw new Error('cloud connection restoration was cancelled')
  if (
    status.network_id !== options.persistedStatus.network_id ||
    status.enrollment_request_id !== options.persistedStatus.enrollment_request_id ||
    status.recipient_device_id !== options.persistedStatus.recipient_device_id ||
    status.recipient.key_fingerprint !== options.persistedStatus.recipient.key_fingerprint ||
    status.recipient.public_key !== options.persistedStatus.recipient.public_key
  ) {
    throw new Error('cloud enrollment resume identity mismatch')
  }
  if (status.state !== 'active') throw new Error('cloud enrollment is not active')
  const storedKeys = await options.store.listContentKeys(status.network_id)
  const currentStored = storedKeys.some(
    (entry) => entry.networkID === status.network_id && entry.epoch === status.current_epoch,
  )
  if (currentStored) {
    await controller.hydrateKeyring(status)
    if (signal?.aborted) throw new Error('cloud connection restoration was cancelled')
    return activateWithFleet(
      {
        anchor: { cloud: options.cloud, machineEncryptionKey: options.machineEncryptionKey },
        status,
        store: options.store,
        auth: options.cloud.deviceToken,
      },
      options.fleetPersistence,
      false,
      options.refreshFleet,
      signal,
    )
  }
  const active = await controller.activatePendingEnrollment(status)
  if (signal?.aborted) throw new Error('cloud connection restoration was cancelled')
  if (active.state !== 'active') throw new Error('cloud enrollment activation did not complete')
  return activateWithFleet(
    {
      anchor: { cloud: options.cloud, machineEncryptionKey: options.machineEncryptionKey },
      status: active,
      store: options.store,
      auth: options.cloud.deviceToken,
    },
    options.fleetPersistence,
    false,
    options.refreshFleet,
    signal,
  )
}

async function activateWithFleet(
  inputs: Parameters<typeof activateCloudConnection>[0],
  persistence: FleetRegistryPersistence | undefined,
  requireFresh: boolean,
  refreshFleet: FleetRefresh = refreshActiveFleetRegistry,
  signal?: AbortSignal,
) {
  if (signal?.aborted) throw new Error('cloud connection restoration was cancelled')
  const activated = activateCloudConnection(inputs)
  const refresh = refreshFleet(
    persistence ??
      createFleetRegistryPersistence(activated.networkID, activated.pinnedMachineKey.machine_id),
    { requireFresh, signal },
  )
  if (signal) {
    await new Promise<void>((resolve, reject) => {
      let settled = false
      const onAbort = () => {
        if (settled) return
        settled = true
        signal.removeEventListener('abort', onAbort)
        reject(new Error('cloud connection restoration was cancelled'))
      }
      signal.addEventListener('abort', onAbort, { once: true })
      refresh.then(
        () => {
          if (settled) return
          settled = true
          signal.removeEventListener('abort', onAbort)
          resolve()
        },
        (error) => {
          if (settled) return
          settled = true
          signal.removeEventListener('abort', onAbort)
          reject(error)
        },
      )
      if (signal.aborted) onAbort()
    })
  } else {
    await refresh
  }
  if (signal?.aborted) throw new Error('cloud connection restoration was cancelled')
  return activated
}

async function runEdgeEnrollment(options: {
  readonly controller: EncryptionEnrollmentController
  readonly prepared: Awaited<ReturnType<EncryptionEnrollmentController['preparePostQREnrollment']>>
  readonly transport: ReturnType<typeof createEdgeEncryptionEnrollmentTransport>
  readonly isForeground: () => boolean
  readonly waitForForeground: () => Promise<void>
  readonly isCancelled: () => boolean
  readonly subscribeBackground?: (listener: () => void) => () => void
  readonly now: () => number
  readonly sleep: (ms: number) => Promise<void>
  readonly setDeadline: (deadline: number) => void
}): Promise<EncryptionEnrollmentStatusV1> {
  let backgroundedAt: number | undefined
  const unsubscribe = options.subscribeBackground?.(() => {
    backgroundedAt ??= options.now()
  })
  try {
    return await runEdgeEnrollmentWithinWindow(options, {
      backgroundedAt: () => backgroundedAt,
      resumed: () => {
        backgroundedAt = undefined
      },
    })
  } finally {
    unsubscribe?.()
  }
}

async function runEdgeEnrollmentWithinWindow(
  options: Parameters<typeof runEdgeEnrollment>[0],
  lifecycle: {
    readonly backgroundedAt: () => number | undefined
    readonly resumed: () => void
  },
): Promise<EncryptionEnrollmentStatusV1> {
  let remaining = FOREGROUND_WINDOW_MS
  let deadline = options.now() + remaining
  let delay = EDGE_FIRST_DELAY_MS
  let status: EncryptionEnrollmentStatusV1 | undefined

  const resumeForeground = async () => {
    if (options.isCancelled()) throw new Error('cloud pairing was cancelled')
    const backgroundedAt = lifecycle.backgroundedAt()
    if (backgroundedAt === undefined && options.isForeground()) return
    remaining = Math.max(0, deadline - (backgroundedAt ?? options.now()))
    await options.waitForForeground()
    if (options.isCancelled()) throw new Error('cloud pairing was cancelled')
    lifecycle.resumed()
    deadline = options.now() + remaining
    options.setDeadline(deadline)
  }

  const runForegroundOperation = async <T>(operation: () => Promise<T>): Promise<T> => {
    for (;;) {
      await resumeForeground()
      if (options.now() >= deadline)
        throw new EdgeDeadlineError('edge enrollment foreground window expired')
      options.setDeadline(deadline)
      try {
        return await operation()
      } catch (error) {
        if (error instanceof EdgeBackgroundError) {
          remaining = Math.max(0, deadline - (lifecycle.backgroundedAt() ?? options.now()))
          await options.waitForForeground()
          if (options.isCancelled()) throw new Error('cloud pairing was cancelled')
          lifecycle.resumed()
          deadline = options.now() + remaining
          options.setDeadline(deadline)
          continue
        }
        if (error instanceof EdgeDeadlineError) {
          throw new Error('edge enrollment foreground window expired')
        }
        throw error
      }
    }
  }

  await resumeForeground()
  options.setDeadline(deadline)
  status = await runForegroundOperation(() =>
    options.controller.submitPreparedEnrollment(options.prepared),
  )
  await resumeForeground()

  while (status.current_epoch === null || !status.wrapped_epochs.includes(status.current_epoch)) {
    if (options.now() >= deadline) throw new Error('edge enrollment foreground window expired')
    await options.sleep(Math.min(delay, deadline - options.now()))
    delay = Math.min(EDGE_MAX_DELAY_MS, delay * 2)
    await resumeForeground()
    if (options.now() >= deadline) throw new Error('edge enrollment foreground window expired')
    status = await runForegroundOperation(() =>
      options.transport.getEnrollment(status!.enrollment_request_id),
    )
    await resumeForeground()
  }

  // Always perform the possession proof, including when create/poll returned an
  // already-active record. Edge state alone never activates the resolver.
  return runForegroundOperation(() => options.controller.activatePendingEnrollment(status!))
}

class EdgeBackgroundError extends Error {}
class EdgeDeadlineError extends Error {}

function lifecycleFetch(options: {
  readonly request: FetchRequest
  readonly now: () => number
  readonly deadline: () => number
  readonly isForeground: () => boolean
  readonly subscribeBackground?: (listener: () => void) => () => void
}): FetchRequest {
  return async (input, init) => {
    if (!options.isForeground())
      throw new EdgeBackgroundError('edge enrollment paused in background')
    const remaining = options.deadline() - options.now()
    if (remaining <= 0) throw new EdgeDeadlineError('edge enrollment foreground window expired')
    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), remaining)
    const unsubscribe = options.subscribeBackground?.(() => controller.abort())
    try {
      return await options.request(input, { ...init, signal: controller.signal })
    } catch (error) {
      if (controller.signal.aborted && !options.isForeground()) {
        throw new EdgeBackgroundError('edge enrollment paused in background')
      }
      if (controller.signal.aborted && options.now() >= options.deadline()) {
        throw new EdgeDeadlineError('edge enrollment foreground window expired')
      }
      throw error
    } finally {
      clearTimeout(timer)
      unsubscribe?.()
    }
  }
}
