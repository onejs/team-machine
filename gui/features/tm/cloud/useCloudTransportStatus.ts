import { useSyncExternalStore } from 'react'
import {
  cloudTransportStatus,
  subscribeCloudTransportStatus,
  type CloudTransportStatus,
} from './cloudConnectionRuntime'
import type { FleetRouteTransport } from './fleetRouteResolver'

type CloudStatusColor = 'blue10' | 'green10' | 'purple10' | 'red10' | 'yellow10'

export function cloudSyncPresentation(
  status: Pick<CloudTransportStatus, 'mode' | 'syncState'>,
): { readonly label: string; readonly color: CloudStatusColor } {
  if (status.mode === 'daemon') return { label: 'inactive', color: 'blue10' }
  if (status.mode === 'blocked') return { label: 'blocked', color: 'red10' }
  switch (status.syncState) {
    case 'connected':
      return { label: 'connected', color: 'green10' }
    case 'connecting':
      return { label: 'connecting', color: 'yellow10' }
    case 'disconnected':
      return { label: 'disconnected', color: 'red10' }
    case 'error':
      return { label: 'error', color: 'red10' }
    case 'inactive':
    case 'unavailable':
      return { label: 'unavailable', color: 'red10' }
  }
}

export function cloudRoutePresentation(
  kind: FleetRouteTransport,
): { readonly label: string; readonly color: CloudStatusColor } {
  switch (kind) {
    case 'lan':
      return { label: 'LAN', color: 'green10' }
    case 'tailscale':
      return { label: 'Tailscale', color: 'blue10' }
    case 'named-tunnel':
      return { label: 'Named tunnel', color: 'purple10' }
  }
}

export function useCloudTransportStatus() {
  return useSyncExternalStore(
    subscribeCloudTransportStatus,
    cloudTransportStatus,
    cloudTransportStatus,
  )
}
