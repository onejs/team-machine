import { onLinuxDesktopEvent, style } from 'one'
import { useCallback, useLayoutEffect, useState } from 'react'
import { base64ToBytes } from '~/features/tm/api'
import { column, fill } from '~/interface/layout'
import { linuxNode } from '~/interface/platform/linuxNode'
import { useTerminalTheme } from '../../mobile/terminalTheme'
import { TerminalNotice, terminalPane, useWorkspaceTerminal } from './workspaceTerminal'

declare global {
  function __peachCall(op: 'linuxTerminalConfigure', node: number, enabled: boolean, fg: string, bg: string): void
  function __peachCall(op: 'linuxTerminalFeed', node: number, bytes: Uint8Array): void
}

const terminalMount = style(column, fill, { minHeight: 0, overflow: 'hidden' })

export function TerminalPane({
  sessionId,
}: {
  sessionId?: string
  windowMaterial?: boolean
  topInset?: number
  bottomInset?: number
}) {
  const { bg, fg } = useTerminalTheme()
  const [node, setNode] = useState<number | null>(null)
  const [viewport, setViewport] = useState<{ cols: number; rows: number } | null>(null)
  const mount = useCallback((instance: HTMLDivElement | null) => setNode(linuxNode(instance)), [])
  const onFrame = useCallback((base64: string) => {
    if (node !== null) __peachCall('linuxTerminalFeed', node, base64ToBytes(base64))
  }, [node])
  const { canInput, sendInputBase64, notice } = useWorkspaceTerminal({ sessionId, mounted: node !== null, viewport, onFrame })

  useLayoutEffect(() => {
    if (node === null) return
    const resize = onLinuxDesktopEvent(node, 'terminalViewport', (size) => {
      if (size.cols > 0 && size.rows > 0) setViewport(size)
    })
    const input = onLinuxDesktopEvent(node, 'terminalInput', sendInputBase64)
    return () => {
      resize()
      input()
    }
  }, [node, sendInputBase64])

  useLayoutEffect(() => {
    if (node !== null) __peachCall('linuxTerminalConfigure', node, canInput, fg, bg)
  }, [node, canInput, fg, bg])

  return (
    <div {...terminalPane} style={{ backgroundColor: bg }} data-testid="terminal-screen">
      <TerminalNotice notice={notice} />
      <div {...terminalMount} ref={mount} />
    </div>
  )
}
