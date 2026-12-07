import { GhosttyTerminalView, type GhosttyTerminalViewRef } from 'tm-native'
import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type RefObject,
} from 'react'
import { terminalInputBase64 } from '~/features/tm/api'
import { dismissMobileKeyboard } from '~/interface/tm/mobile/keyboardControl'
import { TERMINAL_MONO_METRICS } from './terminalMetrics'
import { useTerminalTheme } from './terminalTheme'
import { useTerminalByteStream } from './useTerminalConnection'
import { useConformanceScenario } from '~/features/tm/conformanceScenarioContext'
import { style } from 'one'
import * as UI from 'one/ui'
import { column, cover, fill, lines, textSize } from '~/interface/layout'

const terminalOverlay = style(column, cover, {
  alignItems: 'center',
  justifyContent: 'center',
  gap: 'var(--c-space-2)',
  pointerEvents: 'none',
})
const terminalStatus = style(textSize[3])

const terminalStreamError = style(textSize[2], lines[3], {
  opacity: 0.8,
  textAlign: 'center',
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
})

const terminalScreen = style(column, fill, { position: 'relative' })

const terminalLiveSurface = style(column, fill)

const NATIVE_TERMINAL_MARGIN_X = 12
const NATIVE_TERMINAL_MARGIN_TOP = 8
const NATIVE_TERMINAL_MARGIN_BOTTOM = 0

// the native Ghostty renderer is the mobile terminal. The wrapper supplies one
// state baseline followed by exact live PTY output. Ghostty owns parsing,
// rendering, input, selection, and scrollback.
export const TerminalScreen = memo(function TerminalScreen({
  sessionId,
  machineId,
  baseUrl,
  token,
  active,
  compact = false,
  contentTopInset = 0,
  contentBottomInset = 0,
  focusToken = 0,
  nativeKeyboardAvoidance = true,
  showFloatingBar = false,
  windowMaterial = false,
  onFocusChange,
  scrollViewRef: _scrollViewRef,
}: {
  sessionId: string
  // the machine that runs the session; attach goes straight to it when it can.
  machineId?: string | null
  baseUrl: string
  token?: string
  // the terminal connection owns its liveness. Overview connectivity and chat
  // send permissions do not gate terminal input.
  connected: boolean
  active: boolean
  canInput: boolean
  compact?: boolean
  contentTopInset?: number
  contentBottomInset?: number
  focusToken?: number
  nativeKeyboardAvoidance?: boolean
  showFloatingBar?: boolean
  windowMaterial?: boolean
  onFocusChange?: (focused: boolean) => void
  scrollViewRef?: RefObject<unknown | null>
}) {
  void _scrollViewRef
  const termRef = useRef<GhosttyTerminalViewRef>(null)
  const conformanceScenario = useConformanceScenario()
  const conformanceState = conformanceScenario?.drive?.scenarioState
  const deterministicTerminalLive = conformanceState?.startsWith('terminal-live')
    || conformanceState?.startsWith('terminal-r02-')
    || conformanceState?.startsWith('terminal-r03-')
    || conformanceState?.startsWith('terminal-r10-')
  const t = useTerminalTheme()
  const swiftTheme = useMemo(
    () => ({ bg: t.bg, fg: t.fg, cursor: t.cursor, ansi: t.ansi, keyboard: t.keyboardAppearance }),
    [t]
  )
  const [viewport, setViewport] = useState<{ cols: number; rows: number } | null>(null)
  useEffect(() => {
    if (!active) {
      blurGhosttyTerminal(termRef.current)
      dismissMobileKeyboard()
      onFocusChange?.(false)
      return
    }
    if (compact) {
      blurGhosttyTerminal(termRef.current)
      onFocusChange?.(false)
    }
  }, [active, compact, onFocusChange])
  useEffect(() => () => {
    blurGhosttyTerminal(termRef.current)
    if (!compact) dismissMobileKeyboard()
    onFocusChange?.(false)
  }, [compact, onFocusChange])
  useEffect(() => {
    if (!active || compact || !focusToken) return
    const focus = () => {
      termRef.current?.focus()
    }
    const frame = requestAnimationFrame(focus)
    const retry = setTimeout(focus, 160)
    return () => {
      cancelAnimationFrame(frame)
      clearTimeout(retry)
    }
  }, [active, compact, focusToken])

  const feed = useCallback((base64: string) => {
    termRef.current?.feed(base64)
  }, [])
  // open the socket at once and attach when Ghostty reports its real viewport. The compact and expanded
  // layouts keep this same attachment, so expansion changes bounds and sends a
  // resize without replacing the stream.
  const { status, error: streamError, path: streamPath, sendInputBase64, sendResize } = useTerminalByteStream({
    baseUrl,
    token,
    sessionId,
    machineId,
    enabled: active,
    viewportReady: !!viewport,
    cols: viewport?.cols ?? 80,
    rows: viewport?.rows ?? 24,
    onFrame: feed,
  })
  const effectiveStatus = conformanceState === 'terminal-connecting'
    ? 'connecting'
    : conformanceState === 'terminal-error' || conformanceState === 'terminal-disabled'
      ? 'error'
      : deterministicTerminalLive
        ? 'live'
        : status
  useEffect(() => {
    if (!deterministicTerminalLive) return
    const frame = requestAnimationFrame(() => {
      termRef.current?.feed(terminalInputBase64(
        conformanceState === 'terminal-live-final'
          ? 'conformance@studio team-machine % '
          : `${conformanceScenario?.drive?.checkpointLabel ?? 'running deterministic conformance workload'}\r\nframe 001\r\n`,
      ))
    })
    return () => cancelAnimationFrame(frame)
  }, [conformanceScenario?.drive?.checkpointLabel, conformanceState, deterministicTerminalLive])

  // Ghostty re-grids on every bounds change (keyboard show/hide, rotation).
  // The first real grid must reach the daemon immediately on load so compact
  // PiP registers the same PTY size before the first expansion; later layout
  // storms are still trailed into one SIGWINCH.
  const resizeTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const lastResizeSentRef = useRef<{ cols: number; rows: number } | null>(null)
  useEffect(() => {
    lastResizeSentRef.current = null
  }, [sessionId])
  const onResize = useCallback(
    (cols: number, rows: number) => {
      if (cols <= 0 || rows <= 0) return
      setViewport((prev) => (prev?.cols === cols && prev.rows === rows ? prev : { cols, rows }))
      if (resizeTimer.current) clearTimeout(resizeTimer.current)
      const lastSent = lastResizeSentRef.current
      if (!lastSent) {
        lastResizeSentRef.current = { cols, rows }
        sendResize(cols, rows)
        return
      }
      if (lastSent.cols === cols && lastSent.rows === rows) return
      resizeTimer.current = setTimeout(() => {
        lastResizeSentRef.current = { cols, rows }
        sendResize(cols, rows)
      }, 250)
    },
    [sendResize]
  )
  useEffect(() => () => {
    if (resizeTimer.current) clearTimeout(resizeTimer.current)
  }, [])

  // a tap on the terminal (not a drag) focuses it and brings up the keyboard.
  const onTerminalTap = useCallback(() => {
    onFocusChange?.(true)
    termRef.current?.focus()
  }, [onFocusChange])

  return (
    <div
      {...terminalScreen}
      data-testid="terminal-screen"
      style={{ backgroundColor: windowMaterial ? 'transparent' : t.bg }}
      onClick={compact ? undefined : onTerminalTap}
    >
      <div {...terminalLiveSurface} data-testid="terminal-live-surface">
        <GhosttyTerminalView
          ref={termRef}
          active={active}
          avoidKeyboard={nativeKeyboardAvoidance}
          showFloatingBar={showFloatingBar && !compact}
          style={{
            flex: 1,
            backgroundColor: windowMaterial ? 'transparent' : t.bg,
            // Compact PiP is a scaled copy of the expanded terminal frame. Keep
            // these margins mode-invariant or Ghostty reports a different grid
            // when the user first expands, which causes a PTY resize/repaint.
            marginInline: NATIVE_TERMINAL_MARGIN_X,
            marginTop: NATIVE_TERMINAL_MARGIN_TOP + contentTopInset,
            marginBottom: NATIVE_TERMINAL_MARGIN_BOTTOM + contentBottomInset,
          }}
          // fit enough columns for full-screen TUIs without excessive wrapping.
          fontSize={TERMINAL_MONO_METRICS.ghosttyFontSize}
          theme={swiftTheme}
          // input stays bound to the terminal's own socket.
          onData={sendInputBase64}
          onResize={onResize}
          onFocus={onFocusChange}
        />
      </div>
      {/* the scrim follows the terminal stream, independent of overview polling. */}
      {effectiveStatus !== 'live' ? (
        <div {...terminalOverlay}
          data-testid={effectiveStatus === 'error' ? 'terminal-error-overlay' : 'terminal-connecting-overlay'}
          style={{ backgroundColor: t.overlayScrim }}>
          {effectiveStatus === 'connecting' ? (
            <UI.Spinner color={t.textDim} />
          ) : null}
          <span {...terminalStatus} style={{ color: t.textDim }}>
            {effectiveStatus === 'error'
              ? 'terminal unavailable — retrying…'
              : streamPath
                ? `connecting terminal via ${streamPath}…`
                : 'connecting terminal…'}
          </span>
          {/* every failed path shows here while the next one is tried. */}
          {streamError ? (
            <span {...terminalStreamError} style={{ color: t.textDim }}>
              {streamError}
            </span>
          ) : null}
        </div>
      ) : null}
    </div>
  )
})

function blurGhosttyTerminal(ref: GhosttyTerminalViewRef | null) {
  try {
    void Promise.resolve(ref?.blur()).catch(() => {})
  } catch {
    // native cleanup can race route detachment; keyboard dismissal still runs.
  }
}
