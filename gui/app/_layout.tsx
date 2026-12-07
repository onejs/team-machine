import { One } from 'one'
import * as UI from 'one/ui'
import { useEffect } from 'react'
import { PortalProvider } from '~/interface/platform/overlayPortals'
import { SessionDetailSubscriptions } from '~/features/session/SessionDetailSubscriptions'
import { installConsoleDiagnostics } from '~/features/tm/diagnostics'
import { SideSafeArea } from '~/interface/platform/SideSafeArea'
import { useOtaUpdateNotification } from '~/interface/platform/ota-update-notification'
import { MiniToastViewport } from '~/interface/tm/mobile/MiniToast'
import { TopLayerHost } from '~/interface/platform/topLayer'
import { MobileAlertChipViewport } from '~/interface/tm/mobile/MobileAlertChip'
import { AppProviders } from '~/interface/platform/AppProviders'
import { initializeBrowserAuth } from '~/features/tm/browserAuth'
import { installPerfProbe } from '~/features/tm/perfProbe'
import { ConformanceScenarioBoundary } from '~/features/tm/ConformanceScenarioBoundary'
import { useConformanceScenario } from '~/features/tm/conformanceScenarioContext'
import { consumeConformanceRenderFailure } from '~/features/tm/conformanceScenario'
import { useHeldValue } from '~/interface/tm/mobile/useStableMenuActions'
import { AppRoutes } from '~/interface/platform/AppRoutes'
import { readSupportEntitlement } from '~/features/tm/support/supportStore'
import { IS_LINUX, IS_MACOS } from '~/features/tm/platform'

const isWeb = One.platform === 'web'

installConsoleDiagnostics()
installPerfProbe()

function ConformanceRenderFailure() {
  const scenario = useConformanceScenario()
  const failedScenarioId = useHeldValue<string | null>(
    (previous) => {
      if (scenario?.id && (previous === scenario.id || consumeConformanceRenderFailure(scenario))) {
        return scenario.id
      }
      return previous ?? null
    },
    [scenario],
  )
  if (scenario?.id && failedScenarioId === scenario.id) {
    throw new Error('Deterministic Team Machine conformance render failure')
  }
  return null
}

function AppShell() {
  // Check for OTA updates on mount and notify the user when one is available; the
  // returned node is the "What's New" sheet (null on web / when nothing to show),
  // rendered inside the providers below so it gets theme + safe-area + gestures.
  const otaWhatsNew = useOtaUpdateNotification()

  // skins follow the subscription, so a lapsed one locks them again on the next launch.
  // when StoreKit can't answer, the saved state stands until it can.
  useEffect(() => {
    readSupportEntitlement().catch(() => {})
  }, [])

  useEffect(() => {
    if (!isWeb) return
    void initializeBrowserAuth().catch((error) => {
      console.error('browser cloud bootstrap failed', error)
    })
  }, [])

  return (
    <UI.SafeArea.Provider>
      <AppProviders overlays={
        <>
          <MobileAlertChipViewport />
          <MiniToastViewport />
          {otaWhatsNew}
        </>
      }>
        <SessionDetailSubscriptions />
        <ConformanceRenderFailure />
        <AppRoutes />
      </AppProviders>
    </UI.SafeArea.Provider>
  )
}

// a cold link to a pushed route (a notification's chat) mounts the shell under
// it, so back always reaches the chats list. one reads this, not the Stack's
// initialRouteName prop, when it builds the state for a link.
export const unstable_settings = isWeb || IS_MACOS || IS_LINUX ? undefined : { initialRouteName: '(tabs)' }

export default function Layout() {
  if (IS_MACOS || IS_LINUX) {
    return <AppProviders><AppRoutes /></AppProviders>
  }
  const contents = (
    <ConformanceScenarioBoundary>
      <AppShell />
    </ConformanceScenarioBoundary>
  )

  if (isWeb) return contents

  return (
    <SideSafeArea>
      <PortalProvider>
        {contents}
        <TopLayerHost />
      </PortalProvider>
    </SideSafeArea>
  )
}
