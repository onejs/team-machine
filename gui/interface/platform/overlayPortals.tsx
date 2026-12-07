import * as UI from 'one/ui'
import type { ReactNode } from 'react'
import { overlayAbsoluteFill } from './overlayAbsoluteFill'

export const { Portal, PortalHost } = UI

export function PortalProvider({ children }: { children: ReactNode }) {
  return (
    <>
      {children}
      <PortalHost name="root" style={overlayAbsoluteFill} />
    </>
  )
}
