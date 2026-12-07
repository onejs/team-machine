import { openWindow, useCommand, useRouter, useWindow } from 'one'
import { useEffect, useLayoutEffect, useRef } from 'react'
import { hideLaunchSplash } from '~/features/tm/macLaunchState'
import { useZeroLiveRuntime } from '~/features/tm/zeroClient'
import { readInitialRoute } from '~/macos/launchConnection'
import { MacWorkspaceShortcutBindings } from '~/macos/MacWorkspaceCommands'
import { MoveToApplications } from '../../macos/native/MoveToApplicationsHost/MoveToApplications.swift'

export function MacShellLifecycle() {
  const router = useRouter()
  const routedRef = useRef(false)
  // new chat lives in the main window, so from any other window it brings main back
  useCommand('chat.new', () => openWindow('main'), { scope: 'app' })
  useCommand('help.show', () => openWindow('help'), { scope: 'app' })

  useEffect(() => {
    if (routedRef.current) return
    routedRef.current = true
    void readInitialRoute().then((route) => {
      if (typeof route === 'string' && route.startsWith('/') && route !== '/') {
        return router.replace(route)
      }
    }).catch(() => {})
  }, [router])

  const { ref } = useWindow()
  const isMain = ref.kind === 'main'
  useEffect(() => {
    if (isMain) void MoveToApplications.offerIfNeeded().catch(() => {})
  }, [isMain])
  const zero = useZeroLiveRuntime()
  useLayoutEffect(() => {
    if (ref.kind === 'main' && zero) hideLaunchSplash()
  }, [ref.kind, zero])
  return ref.kind === 'main' ? <MacWorkspaceShortcutBindings /> : null
}
