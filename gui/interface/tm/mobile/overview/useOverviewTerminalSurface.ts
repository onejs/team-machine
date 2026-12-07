import { One } from 'one'
import { useCallback, useEffect, useInsertionEffect, useRef, useState } from 'react'
import { hasTerminal, isTerminalOnly, isWorker } from '~/features/tm/sessionView'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { useFloatingPip } from '../../FloatingPip'
import { dismissMobileKeyboard } from '~/interface/tm/mobile/keyboardControl'
import type { SessionMainSurface } from '../session/FloatingSessionPane.native'
import { setTerminalPipEnabled, useTerminalPipEnabled } from '../terminalPipPref'
import { setMainSurfacePref, useMainSurfacePref } from '~/features/session/mainSurfacePref'

// which surface the overview's chat pane shows for the targeted session, and
// whether its terminal is also floating as a PiP. the PiP and the main pane are
// two presentations of ONE native terminal, so ownership lives here rather than
// in each caller: two viewport-active clients on the same PTY would fight over
// the worker's size.
export function useOverviewTerminalSurface({
  isFocused,
  session,
  sessionId,
}: {
  isFocused: boolean
  session: SessionRow | undefined
  sessionId: string | undefined
}) {
  const pip = useFloatingPip()
  const preferredSurface = useMainSurfacePref(sessionId)
  const terminalPipEnabled = useTerminalPipEnabled()
  const focusedOwnerRef = useRef<string | undefined>(undefined)
  const longPressRef = useRef(false)

  // one predicate for "this session has a terminal": it gates the native pane,
  // PiP, and chat shortcut row, which must never disagree.
  const terminalSurfaceAvailable = !!session && hasTerminal(session) && isWorker(session)
  // a shell has no chat: it always shows its terminal and offers no switch. the
  // saved preference drives every other session and is left untouched by shells.
  const terminalOnly = terminalSurfaceAvailable && !!session && isTerminalOnly(session)
  const mainSurface: SessionMainSurface =
    terminalSurfaceAvailable && (terminalOnly || preferredSurface === 'terminal') ? 'terminal' : 'chat'

  // swapping the surface never touches the keyboard. Keyboard ownership follows
  // FOCUS: whatever had it before the swap still has it after, and the terminal
  // drops it when its own view loses focus. Dismissing here closed the composer's
  // keyboard out from under someone mid-sentence just for looking at the terminal.
  const showTerminalSurface = useCallback(() => {
    if (!sessionId || !terminalSurfaceAvailable) return
    // The PiP and main pane are two presentations of one native terminal. Clear
    // the floating descriptor in the same interaction before activating the
    // main frame so two viewport-active clients never overlap.
    focusedOwnerRef.current = undefined
    pip.registerSessionPip(null)
    setMainSurfacePref(sessionId, 'terminal')
  }, [pip, sessionId, terminalSurfaceAvailable])

  const showChatSurface = useCallback(() => {
    if (sessionId) setMainSurfacePref(sessionId, 'chat')
  }, [sessionId])

  const toggleMainSurface = useCallback(() => {
    if (terminalOnly) return
    void One.Haptics.selection()
    if (mainSurface === 'terminal') showChatSurface()
    else showTerminalSurface()
  }, [mainSurface, showChatSurface, showTerminalSurface, terminalOnly])

  const toggleTerminalPip = useCallback(() => {
    // a shell's terminal is its main pane; there is no chat to float it over.
    if (terminalOnly) return
    void One.Haptics.impact('soft')
    if (terminalPipEnabled) {
      focusedOwnerRef.current = undefined
      pip.registerSessionPip(null)
      setTerminalPipEnabled(false)
      return
    }
    // Long press always produces a visible PiP immediately. If the terminal was
    // main, return to chat first so the same PTY is not rendered twice.
    focusedOwnerRef.current = undefined
    if (sessionId) setMainSurfacePref(sessionId, 'chat')
    setTerminalPipEnabled(true)
  }, [pip, sessionId, terminalOnly, terminalPipEnabled])

  const onTerminalControlPressIn = useCallback(() => {
    longPressRef.current = false
  }, [])

  const onTerminalControlLongPress = useCallback(() => {
    longPressRef.current = true
    toggleTerminalPip()
  }, [toggleTerminalPip])

  const onTerminalControlPress = useCallback(() => {
    if (longPressRef.current) {
      longPressRef.current = false
      return
    }
    toggleMainSurface()
  }, [toggleMainSurface])

  const terminalPipVisible =
    isFocused && terminalPipEnabled && terminalSurfaceAvailable && !!sessionId && mainSurface === 'chat'

  const closeTerminalPip = useCallback(() => {
    focusedOwnerRef.current = undefined
    pip.registerSessionPip(null)
    setTerminalPipEnabled(false)
  }, [pip])

  const collapseTerminalPipRef = useRef<() => void>(() => {})
  const focusTerminalPipRef = useRef<() => void>(() => {})
  const stableCollapseTerminalPip = useCallback(() => collapseTerminalPipRef.current(), [])
  const stableFocusTerminalPip = useCallback(() => focusTerminalPipRef.current(), [])

  const publishSessionPip = useCallback(
    (focused: boolean) => {
      if (!terminalPipVisible || !sessionId) {
        pip.registerSessionPip(null)
        return
      }
      pip.registerSessionPip({
        sessionId,
        surface: 'terminal',
        focused,
        onClose: closeTerminalPip,
        onCollapse: stableCollapseTerminalPip,
        onFocus: stableFocusTerminalPip,
      })
    },
    [closeTerminalPip, pip, sessionId, stableCollapseTerminalPip, stableFocusTerminalPip, terminalPipVisible]
  )

  useInsertionEffect(() => {
    collapseTerminalPipRef.current = () => {
      focusedOwnerRef.current = undefined
      publishSessionPip(false)
    }

    focusTerminalPipRef.current = () => {
      if (!sessionId) return
      dismissMobileKeyboard()
      focusedOwnerRef.current = sessionId
      publishSessionPip(true)
    }
  })

  useEffect(() => {
    if (!terminalPipVisible || !sessionId) {
      pip.registerSessionPip(null)
      return
    }
    publishSessionPip(focusedOwnerRef.current === sessionId)
  }, [pip, publishSessionPip, sessionId, terminalPipVisible])
  useEffect(() => () => pip.registerSessionPip(null), [pip])


  return {
    mainSurface,
    onTerminalControlLongPress,
    onTerminalControlPress,
    onTerminalControlPressIn,
    showChatSurface,
    toggleMainSurface,
    terminalOnly,
    terminalPipEnabled,
    terminalSurfaceAvailable,
  }
}
