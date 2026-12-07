import { forwardRef, useEffect, useImperativeHandle, useRef } from 'react'
import type { GhosttyTerminalViewProps, GhosttyTerminalViewRef } from './types'

export type { GhosttyTerminalTheme, GhosttyTerminalViewProps, GhosttyTerminalViewRef } from './types'

// non-iOS builds resolve this module at build time. It keeps terminal layout
// driveable without pretending to implement Ghostty in JavaScript.
export const GhosttyTerminalView = forwardRef<GhosttyTerminalViewRef, GhosttyTerminalViewProps>(
  function GhosttyTerminalView({ style, onTouchStart, fontSize = 11, theme, onResize, onFocus }, ref) {
    useImperativeHandle(
      ref,
      () => ({
        feed: () => {},
        paste: () => {},
        focus: () => onFocus?.(true),
        blur: () => onFocus?.(false),
      }),
      [onFocus],
    )

    const host = useRef<HTMLDivElement>(null)
    useEffect(() => {
      const element = host.current
      if (!element || !onResize) return
      const observer = new ResizeObserver(([entry]) => {
        if (!entry) return
        const { width, height } = entry.contentRect
        onResize(
          Math.max(2, Math.floor(width / (fontSize * 0.6))),
          Math.max(2, Math.floor(height / (fontSize * 1.2))),
        )
      })
      observer.observe(element)
      return () => observer.disconnect()
    }, [fontSize, onResize])

    return (
      <div
        ref={host}
        aria-label="Native terminal preview"
        onTouchStart={onTouchStart}
        style={{ display: 'flex', alignItems: 'center', justifyContent: 'center', ...style }}
      >
        <span style={{ color: theme?.fg }}>Native Ghostty terminal</span>
      </div>
    )
  },
)
