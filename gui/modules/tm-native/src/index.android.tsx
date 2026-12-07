import { One } from 'one'
import { Android } from 'one/android'
import {
  forwardRef,
  useCallback,
  useEffect,
  useImperativeHandle,
  useRef,
  type ComponentRef,
} from 'react'
import { terminalDocument, startTerminal } from './terminal-document.android'
import type {
  GhosttyTerminalTheme,
  GhosttyTerminalViewProps,
  GhosttyTerminalViewRef,
} from './types'

export type {
  GhosttyTerminalTheme,
  GhosttyTerminalViewProps,
  GhosttyTerminalViewRef,
} from './types'

type TerminalCommand =
  | {
      type: 'configure'
      fontSize: number
      avoidKeyboard: boolean
      theme?: GhosttyTerminalTheme
    }
  | { type: 'feed'; base64: string; complete: boolean }
  | { type: 'focus' | 'blur' }
  | { type: 'paste'; text: string }

const messageChunkSize = 64 * 1024

export const GhosttyTerminalView = forwardRef<
  GhosttyTerminalViewRef,
  GhosttyTerminalViewProps
>(function GhosttyTerminalView(
  {
    style,
    onTouchStart,
    fontSize = 13,
    avoidKeyboard = true,
    theme,
    onData,
    onResize,
    onFocus,
  },
  ref,
) {
  const webView = useRef<ComponentRef<typeof Android.WebView>>(null)
  const ready = useRef(false)
  const pending = useRef<TerminalCommand[]>([])

  const post = useCallback((command: TerminalCommand) => {
    const message = JSON.stringify(JSON.stringify(command))
    webView.current?.evaluateJavaScript(
      `document.dispatchEvent(new MessageEvent('message', { data: ${message} }))`,
    )
  }, [])

  const send = useCallback(
    (command: TerminalCommand) => {
      if (ready.current) post(command)
      else pending.current.push(command)
    },
    [post],
  )
  const configure = useCallback(
    () => send({ type: 'configure', fontSize, avoidKeyboard, theme }),
    [send, fontSize, avoidKeyboard, theme],
  )

  useEffect(() => {
    if (ready.current) configure()
  }, [configure])

  useImperativeHandle(
    ref,
    () => ({
      feed: (base64) => {
        // a history snapshot can exceed the android webview ipc message size.
        for (let start = 0; start < base64.length; start += messageChunkSize) {
          const end = start + messageChunkSize
          send({
            type: 'feed',
            base64: base64.slice(start, end),
            complete: end >= base64.length,
          })
        }
      },
      focus: () => send({ type: 'focus' }),
      blur: () => send({ type: 'blur' }),
      paste: () => {
        void One.Clipboard.getString().then((text) => {
          if (text && webView.current) send({ type: 'paste', text })
        })
      },
    }),
    [send],
  )

  const onMessage = (message: string) => {
    let event: unknown
    try {
      event = JSON.parse(message)
    } catch {
      return
    }
    if (!event || typeof event !== 'object' || !('type' in event)) return
    switch (event.type) {
      case 'ready':
        ready.current = true
        configure()
        for (const command of pending.current.splice(0)) post(command)
        break
      case 'data':
        if ('base64' in event && typeof event.base64 === 'string') onData?.(event.base64)
        break
      case 'resize':
        if (
          'cols' in event &&
          'rows' in event &&
          typeof event.cols === 'number' &&
          typeof event.rows === 'number' &&
          Number.isSafeInteger(event.cols) &&
          event.cols > 0 &&
          Number.isSafeInteger(event.rows) &&
          event.rows > 0
        )
          onResize?.(event.cols, event.rows)
        break
      case 'focus':
        if ('focused' in event && typeof event.focused === 'boolean') onFocus?.(event.focused)
        break
    }
  }

  return (
    <div
      style={{ display: 'flex', flexDirection: 'column', ...style }}
      onTouchStart={onTouchStart}
    >
      <Android.WebView
        ref={webView}
        source={terminalDocument}
        style={{ flex: 1, backgroundColor: theme?.bg ?? '#000' }}
        injectedJavaScript={startTerminal}
        onMessage={onMessage}
      />
    </div>
  )
})
