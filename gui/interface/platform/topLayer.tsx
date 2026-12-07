import { IS_MOBILE } from '~/features/tm/platform'
import type { ReactNode } from 'react'
import { overlayAbsoluteFill } from './overlayAbsoluteFill'
import { Portal, PortalHost } from './overlayPortals'

const TOP_LAYER_HOST = 'team-machine-top'
const usesTopPortal = IS_MOBILE

export function TopLayerHost() {
  if (!usesTopPortal) return null
  return <PortalHost name={TOP_LAYER_HOST} style={{ ...overlayAbsoluteFill, zIndex: 1 }} />
}

export function TopLayer({ children }: { children: ReactNode }) {
  if (!usesTopPortal) return <>{children}</>
  return <Portal hostName={TOP_LAYER_HOST} style={overlayAbsoluteFill}>{children}</Portal>
}
