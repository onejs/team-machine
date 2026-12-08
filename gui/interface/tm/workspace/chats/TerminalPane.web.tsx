import type { Terminal } from '@xterm/xterm'
import '@xterm/xterm/css/xterm.css'
import { style } from 'one'
import { useCallback, useEffect, useState } from 'react'
import { base64ToBytes, bytesToBase64, terminalInputBase64 } from '~/features/tm/api'
import { column, fill } from '~/interface/layout'
import { useTerminalTheme } from '../../mobile/terminalTheme'
import { TerminalNotice, terminalPane, useWorkspaceTerminal } from './workspaceTerminal'

const terminalMount = style(column, fill, { overflow: 'hidden', padding: 'var(--c-space-2)' })
// xterm loads with the first terminal opened, not with the app
const loadXterm = () => Promise.all([import('@xterm/xterm'), import('@xterm/addon-fit')])

export function TerminalPane({
  sessionId,
  topInset = 0,
  bottomInset = 0,
}: {
  sessionId?: string
  windowMaterial?: boolean
  topInset?: number
  bottomInset?: number
}) {
  const theme = useTerminalTheme()
  const [element, setElement] = useState<HTMLElement | null>(null)
  const [viewport, setViewport] = useState<{ cols: number; rows: number } | null>(null)
  const [emulator, setEmulator] = useState<Terminal | null>(null)
  const onFrame = useCallback((base64: string) => emulator?.write(base64ToBytes(base64)), [emulator])
  // the stream attaches once the emulator exists, so its first frame has somewhere to land
  const { canInput, sendInputBase64, notice } = useWorkspaceTerminal({ sessionId, mounted: !!emulator, viewport, onFrame })

  useEffect(() => {
    if (!element) return
    let frame = 0
    let dispose: (() => void) | undefined
    let active = true
    void loadXterm().then(([{ Terminal }, { FitAddon }]) => {
      if (!active) return
      const terminal = new Terminal({ disableStdin: true })
      const fit = new FitAddon()
      terminal.loadAddon(fit)
      terminal.open(element)
      const fitViewport = () => {
        cancelAnimationFrame(frame)
        frame = requestAnimationFrame(() => {
          fit.fit()
          const { cols, rows } = terminal
          setViewport((previous) =>
            previous?.cols === cols && previous.rows === rows ? previous : { cols, rows },
          )
        })
      }
      const observer = new ResizeObserver(fitViewport)
      observer.observe(element)
      fitViewport()
      setEmulator(terminal)
      dispose = () => {
        observer.disconnect()
        setEmulator(null)
        terminal.dispose()
      }
    })
    return () => {
      active = false
      cancelAnimationFrame(frame)
      dispose?.()
    }
  }, [element])

  useEffect(() => {
    if (!emulator) return
    emulator.options.theme = { background: theme.bg, foreground: theme.fg, cursor: theme.cursor }
  }, [emulator, theme])

  useEffect(() => {
    if (!emulator) return
    emulator.options.disableStdin = !canInput
    if (!canInput) return
    emulator.focus()
    const data = emulator.onData((text) => sendInputBase64(terminalInputBase64(text)))
    const binary = emulator.onBinary((text) => {
      sendInputBase64(bytesToBase64(Uint8Array.from(text, (char) => char.charCodeAt(0))))
    })
    return () => {
      data.dispose()
      binary.dispose()
    }
  }, [emulator, canInput, sendInputBase64])

  const mount = useCallback((node: unknown) => {
    setElement(node instanceof HTMLElement ? node : null)
  }, [])

  return (
    <div {...terminalPane} style={{ backgroundColor: theme.bg, paddingTop: topInset || undefined, paddingBottom: bottomInset || undefined }} data-testid="terminal-screen">
      <TerminalNotice notice={notice} />
      <div ref={mount} {...terminalMount} />
    </div>
  )
}
