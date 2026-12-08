import { useCommand } from 'one'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { isLive } from '~/features/tm/sessionView'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { adjacentChatSessionId, getMainChatOrder, useMainChatOrder } from './mobile/mainChatOrder'
import { useLatestRef } from './useStableCallback'
import { useWorkspaceWindow } from './useWorkspaceWindow'

export function useDesktopChatCommands(
  selectedId: string,
  session: SessionRow | undefined,
  openSession: (id: string) => void,
  active = true,
) {
  const terminalId = session && isLive(session) ? session.id : undefined
  const openWindow = useWorkspaceWindow()
  const visibleOrder = useMainChatOrder()
  const [lastSelectedId, setLastSelectedId] = useState<string | undefined>(() => selectedId || undefined)
  useEffect(() => {
    if (selectedId) setLastSelectedId(selectedId)
  }, [selectedId])
  const selectedRef = useLatestRef(selectedId)
  const lastSelectedRef = useLatestRef(lastSelectedId)
  const openSessionRef = useLatestRef(openSession)

  const moveHistory = useCallback((offset: number) => {
    const target = adjacentChatSessionId(selectedRef.current, offset, getMainChatOrder(), lastSelectedRef.current)
    if (!target) return
    openSessionRef.current(target)
  }, [lastSelectedRef, openSessionRef, selectedRef])
  const canGoBack = adjacentChatSessionId(selectedId, -1, visibleOrder, lastSelectedId) !== undefined
  const canGoForward = adjacentChatSessionId(selectedId, 1, visibleOrder, lastSelectedId) !== undefined
  useCommand('chat.previous', () => moveHistory(-1), { enabled: active && canGoBack })
  useCommand('chat.next', () => moveHistory(1), { enabled: active && canGoForward })
  useCommand('terminal.detach', () => terminalId && openWindow({ kind: 'terminal', id: terminalId }), {
    enabled: active && !!terminalId,
  })
  return useMemo(
    () => ({ canGoBack, canGoForward, currentId: lastSelectedId, moveHistory }),
    [canGoBack, canGoForward, lastSelectedId, moveHistory],
  )
}
