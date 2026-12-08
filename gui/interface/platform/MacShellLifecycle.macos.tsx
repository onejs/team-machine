import { openWindow, useCommand, usePathname, useRouter, useWindow } from 'one'
import { useEffect, useLayoutEffect, useRef } from 'react'
import { getStartupDefaultChatId, hideLaunchSplash, useMacStartupSettled } from '~/features/tm/macLaunchState'
import { useZeroLiveRuntime } from '~/features/tm/zeroClient'
import { readInitialRoute } from '~/macos/launchConnection'
import { MacWorkspaceShortcutBindings } from '~/macos/MacWorkspaceCommands'
import { MoveToApplications } from '../../macos/native/MoveToApplicationsHost/MoveToApplications.swift'

export function MacShellLifecycle() {
  const router = useRouter()
  const pathname = usePathname()
  const routedRef = useRef(false)
  // new chat lives in the main window, so from any other window it brings main back
  useCommand('chat.new', () => openWindow('main'), { scope: 'app' })
  useCommand('help.show', () => openWindow('help'), { scope: 'app' })

  useEffect(() => {
    if (routedRef.current) return
    routedRef.current = true
    void readInitialRoute().then((route) => {
      if (typeof route === 'string' && route.startsWith('/') && route !== '/' && route !== pathname) {
        return router.replace(route)
      }
    }).catch(() => {})
  }, [pathname, router])

  const { ref } = useWindow()
  const isMain = ref.kind === 'main'
  const startupSettled = useMacStartupSettled()
  useEffect(() => {
    if (isMain && startupSettled) void MoveToApplications.offerIfNeeded().catch(() => {})
  }, [isMain, startupSettled])
  const zero = useZeroLiveRuntime()
  useLayoutEffect(() => {
    if (ref.kind !== 'main' || !zero) return
    // on a cold start, let ChatsIndexRedirect replace '/' with the prefetched
    // default chat before revealing the window so frame 1 paints both panes.
    if (pathname === '/' && getStartupDefaultChatId()) return
    hideLaunchSplash()
  }, [pathname, ref.kind, zero])
  return ref.kind === 'main' ? <MacWorkspaceShortcutBindings /> : null
}
