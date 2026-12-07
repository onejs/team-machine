import { routerStore } from 'one'
import { hasKnownSession } from '~/features/tm/knownSessions'
import { isFocusedShellWide, openFocusedChat, showShellChats } from './next/openFocusedChat'
import { dismissExpandedPipCards } from './pipDismiss'
import { setMobileOverviewSelectedSessionId } from './overviewSelection'
import { openMobileChatOnIos, type MobileChatOpenOptions } from './mobileChatOpenIntent'

export function openMobileChat(sessionId: string, options?: MobileChatOpenOptions) {
  if (sessionId.trim()) dismissExpandedPipCards()
  return openMobileChatOnIos(
    {
      isWide: isFocusedShellWide,
      isRouterReady: () => routerStore.navigationRef.isReady(),
      isKnownSession: hasKnownSession,
      pushSession: openFocusedChat,
      isSessionRouteCommitted,
      selectSession: setMobileOverviewSelectedSessionId,
      navigateToOverview: showShellChats,
    },
    sessionId,
    options
  )
}

function isSessionRouteCommitted(sessionId: string): boolean {
  const pathname = routerStore.routeInfo?.pathname
  return pathname === `/session/${encodeURIComponent(sessionId)}` || pathname === `/session/${sessionId}`
}

export function clearMobileChatSelection() {
  setMobileOverviewSelectedSessionId(undefined)
}
