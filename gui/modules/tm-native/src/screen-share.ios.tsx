import { forwardRef, useId, useImperativeHandle, type CSSProperties } from 'react'
import { ScreenShare, ScreenShareCommands } from '../../../native/ScreenShareHost/ScreenShare.swift'

export const ScreenShareCredentials = ScreenShareCommands

export type ScreenShareViewRef = {
  toggleKeyboard: () => void
  toggleZoom: () => void
}

export type ScreenShareStatus = 'authenticating' | 'locked' | 'needsCredential' | 'connecting' | 'connected' | 'disconnected' | 'unreachable' | 'refused' | 'error'

export const ScreenShareView = forwardRef<ScreenShareViewRef, {
  style?: CSSProperties
  host: string
  address: string
  tunnelURL: string
  attempt: number
  pointerMode: 'trackpad' | 'touch'
  onStatus: (status: ScreenShareStatus, message: string | null) => void
  onZoom: (zoomed: boolean) => void
}>(function ScreenShareView({ style, onStatus, ...props }, ref) {
  const instanceId = useId()
  useImperativeHandle(ref, () => ({
    toggleKeyboard: () => { void ScreenShareCommands.toggleKeyboard(instanceId) },
    toggleZoom: () => { void ScreenShareCommands.toggleZoom(instanceId) },
  }), [instanceId])
  return (
    <div style={{ display: 'flex', flexDirection: 'column', ...style }}>
      <ScreenShare
        style={{ flex: 1 }}
        instanceId={instanceId}
        {...props}
        onStatus={(status, message) => onStatus(status as ScreenShareStatus, message)}
      />
    </div>
  )
})
