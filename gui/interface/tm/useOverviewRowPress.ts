import { useCallback, useEffect, useRef } from 'react'
import { One } from 'one'
import type { OverviewAdminRowProps } from './overviewGridNativeTypes'
import { preloadSessionMessages } from '~/features/session/useSession'

type UseOverviewRowPressParams = Pick<
  OverviewAdminRowProps,
  'onOpenSession' | 'onSelectSession' | 'onDoubleTapSession'
> & {
  longPressTitle: string
  onLongPressSession?: (sessionId: string, title?: string) => void
  sessionId: string
}

// a row's press, double press and long press. the row's swipe actions are uikit's
// (One's Swipeable), which cancels the press when a swipe starts.
export function useOverviewRowPress({
  longPressTitle,
  onLongPressSession,
  onOpenSession,
  onSelectSession,
  onDoubleTapSession,
  sessionId,
}: UseOverviewRowPressParams) {
  const lastRowPressAtRef = useRef(0)

  const handleRowPress = useCallback(() => {
    const now = Date.now()
    const doubleClickWindowMs = One.platform === 'macos' ? 500 : 300
    if (now - lastRowPressAtRef.current < doubleClickWindowMs) {
      lastRowPressAtRef.current = 0
      ;(onDoubleTapSession ?? onOpenSession ?? onSelectSession)?.(sessionId)
      return
    }
    lastRowPressAtRef.current = now
    ;(onSelectSession ?? onOpenSession)?.(sessionId)
  }, [onDoubleTapSession, onOpenSession, onSelectSession, sessionId])

  // the release only changes selection, so the chat's rows start loading at
  // touch down. a press the scroll view steals just drops its preload.
  const releasePreloadRef = useRef<() => void>(undefined)
  const handleRowPressIn = useCallback(() => {
    releasePreloadRef.current?.()
    releasePreloadRef.current = preloadSessionMessages(sessionId)
  }, [sessionId])
  const handleRowPressOut = useCallback(() => {
    releasePreloadRef.current?.()
    releasePreloadRef.current = undefined
  }, [])
  useEffect(() => {
    if (One.platform === 'ios') return
    return handleRowPressOut
  }, [handleRowPressOut])

  const handleLongPress = useCallback(() => {
    onLongPressSession?.(sessionId, longPressTitle)
  }, [longPressTitle, onLongPressSession, sessionId])

  return {
    handleLongPress,
    handleRowPress,
    handleRowPressIn: One.platform === 'ios' ? undefined : handleRowPressIn,
    handleRowPressOut: One.platform === 'ios' ? undefined : handleRowPressOut,
  }
}
