import { type Value, useSystemScheme } from 'one'
import { useGesture } from 'one/gestures'
import { Values } from 'one/values'
import { memo, useEffect, useMemo, useState, type ReactNode } from 'react'
import '~/theme/one-ui.css'
import '../../floating-pip.css'
import { themes } from '~/theme/themes'
import {
  PIP_BAND_ROW_HEIGHT,
  PIP_COMPACT_BAND_HEIGHT,
  PipCompactBand,
  PipSessionBand,
  PipTitleChip,
} from '../../PipControlBand'
import type { PipGesture } from '../../floatingPipStack'
import type { TerminalTheme } from '../terminalTheme'

export const FLOATING_PANE_MINIMIZED_HEIGHT = 44
const FLOATING_CHAT_CONTENT_SCALE = 0.82
export const FLOATING_CHAT_HEADER_INSET = Math.ceil(FLOATING_PANE_MINIMIZED_HEIGHT / FLOATING_CHAT_CONTENT_SCALE)
const RADIUS = 22
export type SessionMainSurface = 'chat' | 'terminal'
export type FloatingTerminalFrame = {
  width: number
  height: number
  // the focused terminal's explicit frame height (accessory- or keyboard-shrunk).
  // equal to `height` when no software keyboard is up, so expanding the docked PiP
  // is a pure visual morph with zero PTY resize.
  focusedHeight: number
  scale: number
  bottomClearance: number
}

type FloatingSessionPaneProps = {
  surface: SessionMainSurface
  focused: boolean
  compact: boolean
  floatingFocused: Value<number>
  term: TerminalTheme
  onCollapse: () => void
  // close drops the card; archive stops the session for good, then drops it.
  onClose: () => void
  onArchive: () => void
  // the docked card's drag and tap: one pair over the body, one over the header,
  // so the header zone leaves the archive button tappable.
  bodyGesture: PipGesture
  headerGesture: PipGesture
  rowGesture: PipGesture
  terminalFrame?: FloatingTerminalFrame
  onStartVoice?: () => void
  children: ReactNode
}

export const FloatingSessionPane = memo(function FloatingSessionPane({
  surface,
  focused,
  compact,
  floatingFocused,
  term,
  onCollapse,
  onClose,
  onArchive,
  bodyGesture,
  headerGesture,
  rowGesture,
  terminalFrame,
  onStartVoice,
  children,
}: FloatingSessionPaneProps) {
  const terminal = surface === 'terminal'
  const label = terminal ? 'Terminal' : 'Chat'
  const textColor = terminal ? term.text : 'color12'
  const pipBg = themes[useSystemScheme()].pipBg
  const bg = terminal ? term.bg : pipBg
  const bodyRef = useGesture(bodyGesture)
  const headerRef = useGesture(headerGesture)
  const rowRef = useGesture(rowGesture)

  const [keepFocusedChrome, setKeepFocusedChrome] = useState(focused)
  if (focused && !keepFocusedChrome) setKeepFocusedChrome(true)
  useEffect(() => {
    if (focused || !keepFocusedChrome) return
    const timer = setTimeout(() => setKeepFocusedChrome(false), 320)
    return () => clearTimeout(timer)
  }, [focused, keepFocusedChrome])
  const showFocusedChrome = focused || keepFocusedChrome

  const [keepCompactChrome, setKeepCompactChrome] = useState(!focused)
  if (!focused && !keepCompactChrome) setKeepCompactChrome(true)
  useEffect(() => {
    if (!focused || !keepCompactChrome) return
    const timer = setTimeout(() => setKeepCompactChrome(false), 320)
    return () => clearTimeout(timer)
  }, [focused, keepCompactChrome])
  const showCompactChrome = !focused || keepCompactChrome

  const motion = useMemo(() => {
    const { clamp, divide, greaterThan, multiply, subtract } = Values
    const radius = multiply(subtract(1, floatingFocused), RADIUS)
    return {
      radius: { borderRadius: radius },
      // the shadow sits out the morph and the fullscreen pane.
      shadow: { borderRadius: radius, opacity: subtract(1, greaterThan(floatingFocused, 0.02)) },
      focusedBand: { opacity: clamp(divide(subtract(floatingFocused, 0.65), 0.35), 0, 1) },
      compactChrome: { opacity: clamp(subtract(1, divide(floatingFocused, 0.35)), 0, 1) },
    }
  }, [floatingFocused])

  // the docked terminal is the full-size frame scaled down and bottom aligned, so
  // the stowed terminal morphs on the compositor without relaying out.
  const terminalMotion = useMemo(() => {
    if (!terminal || !terminalFrame) return undefined
    const { width: w, focusedHeight: h, scale } = terminalFrame
    const { add, multiply, subtract } = Values
    const s = add(scale, multiply(floatingFocused, 1 - scale))
    const bottom = add(158, multiply(floatingFocused, h - 158))
    return {
      x: multiply(subtract(1, s), -w / 2),
      y: subtract(bottom, multiply(add(1, s), h / 2)),
      scale: s,
    }
  }, [floatingFocused, terminal, terminalFrame])

  const scaledChildren =
    compact && surface === 'chat' ? (
      <div
        className="tm-session-pane-chat-scale"
        style={{
          width: `${100 / FLOATING_CHAT_CONTENT_SCALE}%`,
          height: `${100 / FLOATING_CHAT_CONTENT_SCALE}%`,
          transform: `scale(${FLOATING_CHAT_CONTENT_SCALE})`,
        }}
      >
        {children}
      </div>
    ) : terminalFrame && terminalMotion ? (
      <div className="tm-session-pane-terminal" style={{ backgroundColor: term.bg }}>
        <div
          className="tm-pip-column"
          style={{ width: terminalFrame.width, height: terminalFrame.focusedHeight, backgroundColor: term.bg }}
          motion={terminalMotion}
        >
          {children}
        </div>
      </div>
    ) : (
      children
    )

  return (
    <div className="tm-session-pane">
      <div className="tm-pip-shadow tm-session-pane-shadow" motion={motion.shadow} />
      <div
        data-testid={terminal ? 'terminal-pane-container' : undefined}
        className="tm-session-pane-card"
        style={{
          backgroundColor: bg,
          borderWidth: focused ? 0 : 0.5,
          borderColor: terminal ? term.border : 'var(--borderColor)',
        }}
        motion={motion.radius}
        aria-expanded={focused}
      >
        <div
          className="tm-pip-column tm-session-pane-content"
          style={{ pointerEvents: compact ? 'none' : 'auto', backgroundColor: terminal ? term.bg : undefined }}
          aria-hidden={compact}
        >
          {scaledChildren}
        </div>
        <div
          ref={rowRef}
          className="tm-session-pane-band"
          style={{ height: PIP_BAND_ROW_HEIGHT, pointerEvents: compact ? 'none' : 'auto' }}
          motion={motion.focusedBand}
        >
          {showFocusedChrome ? (
            <PipSessionBand
              onClose={onClose}
              closeLabel={`Close ${label.toLowerCase()}`}
              onArchive={onArchive}
              archiveLabel="Archive session"
              onMinimize={onCollapse}
              minimizeLabel={`Minimize ${label.toLowerCase()}`}
              iconColor={textColor}
              onStartVoice={onStartVoice}
              live={!compact}
            />
          ) : null}
        </div>
      </div>
      {showCompactChrome ? (
        <div className="tm-pip-chip tm-session-pane-title" motion={motion.compactChrome}>
          <PipTitleChip title={label} compact />
        </div>
      ) : null}
      <div
        ref={bodyRef}
        data-testid={terminal ? 'terminal-pip-body' : undefined}
        className="tm-session-pane-target"
        style={{ pointerEvents: compact ? 'auto' : 'none' }}
      />
      <div
        ref={headerRef}
        className="tm-session-pane-target"
        style={{ bottom: 'auto', height: FLOATING_PANE_MINIMIZED_HEIGHT, pointerEvents: compact ? 'auto' : 'none' }}
      />
      {showCompactChrome ? (
        <div
          className="tm-session-pane-mini-band"
          style={{ height: PIP_COMPACT_BAND_HEIGHT }}
          motion={motion.compactChrome}
        >
          <PipCompactBand
            onArchive={onArchive}
            archiveLabel="Archive session"
            onClose={onClose}
            closeLabel={`Close ${label.toLowerCase()}`}
            iconColor={terminal ? textColor : undefined}
            live={compact}
          />
        </div>
      ) : null}
    </div>
  )
})
