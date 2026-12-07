import { requireLiveTransport } from '../frozenDemo'
import type { AssembledCloudTarget } from './cloudTargetAssembly'
import type { CloudControlPlane, CloudMachinePinRegistry } from './cloudControlPlane'
import { setCloudZeroRequired } from './cloudZeroTarget'
import type { SignedFleetMembershipV1 } from './fleetRegistry'
import type { FleetRouteTransport } from './fleetRouteResolver'

export type CloudConnectionMode = 'daemon' | 'blocked' | 'edge' | 'browser'
export type CloudSyncState =
  | 'inactive'
  | 'connecting'
  | 'connected'
  | 'disconnected'
  | 'error'
  | 'unavailable'
export type CloudTransportRoute = {
  readonly machineID: string
  readonly kind: FleetRouteTransport
  readonly origin: string
}
export type CloudTransportStatus = {
  readonly mode: CloudConnectionMode
  readonly syncState: CloudSyncState
  readonly syncOrigin: string | null
  readonly directRoutes: readonly CloudTransportRoute[]
}

export type CloudConnectionStateStore = {
  active: AssembledCloudTarget | undefined
  activeControlPlane: CloudControlPlane | undefined
  activeRegistry: CloudMachinePinRegistry | undefined
  registryGeneration: number
  unregister: (() => void) | undefined
  runtimeRequired: boolean
  browserCloudEdgeActive: boolean
  activeFleetEnvelope: SignedFleetMembershipV1 | undefined
  cloudSyncState: CloudSyncState
  readonly directRoutes: Map<string, CloudTransportRoute>
  onResetNetwork?: () => void
  onResetRegistry?: () => void
}

export const cloudState: CloudConnectionStateStore = {
  active: undefined,
  activeControlPlane: undefined,
  activeRegistry: undefined,
  registryGeneration: 0,
  unregister: undefined,
  runtimeRequired: false,
  browserCloudEdgeActive: false,
  activeFleetEnvelope: undefined,
  cloudSyncState: 'inactive',
  directRoutes: new Map<string, CloudTransportRoute>(),
}

const modeListeners = new Set<() => void>()
const transportListeners = new Set<() => void>()

function cloudRequiredByRuntimeOrEnvironment(): boolean {
  if (cloudState.runtimeRequired) return true
  const env = typeof process === 'undefined' ? undefined : process.env
  return !!(
    import.meta.env?.VITE_TM_CLOUD_ORIGIN ||
    env?.TM_CLOUD_ORIGIN ||
    env?.EXPO_PUBLIC_TM_CLOUD_ORIGIN
  )
}

export function cloudConnectionMode(): CloudConnectionMode {
  if (cloudState.active) return 'edge'
  if (cloudState.browserCloudEdgeActive) return 'browser'
  return cloudRequiredByRuntimeOrEnvironment() ? 'blocked' : 'daemon'
}

let transportSnapshot: CloudTransportStatus = Object.freeze({
  mode: cloudConnectionMode(),
  syncState: cloudState.cloudSyncState,
  syncOrigin: null,
  directRoutes: Object.freeze([]),
})

export function publishTransportStatus(): void {
  const next: CloudTransportStatus = Object.freeze({
    mode: cloudConnectionMode(),
    syncState: cloudState.cloudSyncState,
    syncOrigin: cloudState.active?.target.networkOrigin ?? null,
    directRoutes: Object.freeze(
      [...cloudState.directRoutes.values()].sort((a, b) =>
        a.machineID.localeCompare(b.machineID),
      ),
    ),
  })
  if (JSON.stringify(next) === JSON.stringify(transportSnapshot)) return
  const modeChanged = next.mode !== transportSnapshot.mode
  transportSnapshot = next
  if (modeChanged) {
    for (const listener of modeListeners) listener()
  }
  for (const listener of transportListeners) listener()
}

export function subscribeCloudConnectionMode(listener: () => void): () => void {
  modeListeners.add(listener)
  return () => modeListeners.delete(listener)
}

export function subscribeCloudTransportStatus(listener: () => void): () => void {
  transportListeners.add(listener)
  return () => transportListeners.delete(listener)
}

export function cloudTransportStatus(): CloudTransportStatus {
  return transportSnapshot
}

export function reportCloudSyncState(state: CloudSyncState): void {
  const next = cloudState.active ? state : 'inactive'
  if (cloudState.cloudSyncState === next) return
  cloudState.cloudSyncState = next
  publishTransportStatus()
}

export function requireCloudConnection(): void {
  cloudState.unregister?.()
  cloudState.unregister = undefined
  cloudState.active = undefined
  cloudState.activeControlPlane = undefined
  cloudState.activeRegistry = undefined
  cloudState.registryGeneration += 1
  cloudState.cloudSyncState = 'inactive'
  cloudState.activeFleetEnvelope = undefined
  cloudState.browserCloudEdgeActive = false
  cloudState.runtimeRequired = true
  cloudState.onResetNetwork?.()
  setCloudZeroRequired(true)
  publishTransportStatus()
}

export function setBrowserCloudEdgeActive(activeNow: boolean): void {
  if (cloudState.browserCloudEdgeActive === activeNow) return
  cloudState.browserCloudEdgeActive = activeNow
  publishTransportStatus()
}

export function clearCloudConnection(): void {
  cloudState.unregister?.()
  cloudState.unregister = undefined
  cloudState.active = undefined
  cloudState.activeControlPlane = undefined
  cloudState.activeRegistry = undefined
  cloudState.registryGeneration += 1
  cloudState.cloudSyncState = 'inactive'
  cloudState.activeFleetEnvelope = undefined
  cloudState.browserCloudEdgeActive = false
  cloudState.runtimeRequired = false
  cloudState.onResetNetwork?.()
  setCloudZeroRequired(false)
  publishTransportStatus()
}

export function requireDaemonConnection(action: string): void {
  const mode = cloudConnectionMode()
  if (mode === 'daemon') return
  if (mode === 'blocked' || mode === 'browser')
    throw new Error('encrypted cloud connection is not active')
  throw new Error(`${action} requires an encrypted cloud command or capability carrier`)
}

export function activeCloudConnection(): AssembledCloudTarget {
  requireLiveTransport()
  if (!cloudState.active) throw new Error('encrypted cloud connection is not active')
  return cloudState.active
}

export function requireActiveControlPlane(): CloudControlPlane {
  requireLiveTransport()
  if (!cloudState.active || !cloudState.activeControlPlane) {
    throw new Error('encrypted cloud connection is not active')
  }
  return cloudState.activeControlPlane
}

export function registerActiveFleetRegistry(registry: CloudMachinePinRegistry): () => void {
  if (!cloudState.active) throw new Error('encrypted cloud connection is not active')
  cloudState.activeRegistry = registry
  cloudState.registryGeneration += 1
  const generation = cloudState.registryGeneration
  cloudState.onResetRegistry?.()
  publishTransportStatus()
  return () => {
    if (
      cloudState.registryGeneration !== generation ||
      cloudState.activeRegistry !== registry ||
      !cloudState.active
    ) {
      return
    }
    cloudState.activeRegistry = undefined
    cloudState.registryGeneration += 1
    cloudState.onResetRegistry?.()
    publishTransportStatus()
  }
}

export function activeCloudBootstrapMachineID(): string {
  return activeCloudConnection().pinnedMachineKey.machine_id
}

export function activeCloudFleetMachineIDs(): readonly string[] {
  if (!cloudState.activeFleetEnvelope) return Object.freeze([])
  return Object.freeze(
    cloudState.activeFleetEnvelope.snapshot.machines
      .filter((machine) => machine.state === 'active')
      .map((machine) => machine.encryption_key.machine_id),
  )
}

export function activeCloudFleetMembership(): SignedFleetMembershipV1 | undefined {
  return cloudState.activeFleetEnvelope
}

export function waitForActiveCloudSessionStopped(
  sessionID: string,
  deadlineAtMs: number,
): Promise<void> {
  return requireActiveControlPlane().waitForSessionStopped(sessionID, deadlineAtMs)
}
