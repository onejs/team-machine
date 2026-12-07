import { forwardRef, useId, useImperativeHandle, useRef } from 'react'
import { Terminal, TerminalCommands } from '../../../native/TerminalHost/Terminal.swift'
import type { GhosttyTerminalViewProps, GhosttyTerminalViewRef } from './types'

export type { GhosttyTerminalTheme, GhosttyTerminalViewProps, GhosttyTerminalViewRef } from './types'

const noop = () => {}

export const GhosttyTerminalView = forwardRef<GhosttyTerminalViewRef, GhosttyTerminalViewProps>(
  function GhosttyTerminalView({ style, onTouchStart, active = true, fontSize = 13, avoidKeyboard = true, showFloatingBar = false, theme, onData, onResize, onFocus }, ref) {
    const instanceId = useId()
    const ready = useRef(false)
    const pending = useRef<Array<() => Promise<void>>>([])
    const dispatch = (command: () => Promise<void>) => {
      if (ready.current) void command()
      else pending.current.push(command)
    }

    useImperativeHandle(ref, () => ({
      feed: (base64: string) => dispatch(() => TerminalCommands.feed(instanceId, base64)),
      paste: () => dispatch(() => TerminalCommands.paste(instanceId)),
      focus: () => dispatch(() => TerminalCommands.focus(instanceId)),
      blur: () => dispatch(() => TerminalCommands.blur(instanceId)),
    }), [instanceId])

    return (
      <div style={{ display: 'flex', flexDirection: 'column', ...style }} onTouchStart={onTouchStart}>
        <Terminal
          style={{ flex: 1 }}
          instanceId={instanceId}
          active={active}
          fontSize={fontSize}
          avoidKeyboard={avoidKeyboard}
          showFloatingBar={showFloatingBar}
          theme={theme ?? null}
          onData={onData ?? noop}
          onResize={onResize ?? noop}
          onFocus={onFocus ?? noop}
          onReady={() => {
            ready.current = true
            for (const command of pending.current.splice(0)) void command()
          }}
        />
      </div>
    )
  }
)

export { ScreenShareView, ScreenShareCredentials, type ScreenShareViewRef, type ScreenShareStatus } from './screen-share.ios'
