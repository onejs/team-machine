import { useSystemScheme } from 'one'
import { SkinProvider } from 'one/skin'
import { useEffect, type ReactNode } from 'react'
import { SessionRosterProvider } from '~/features/session/useSessionCollection'
import { ProvideZero } from '~/features/tm/zeroClient'
import { ChromeDisplayBezel } from '~/interface/skins/ChromeBezelOverlay'
import { useAppSkin } from '~/interface/skins/skinPref'
import { AppErrorBoundary } from '~/interface/tm/AppErrorBoundary'
import { AlertHost } from './AlertHost'
import { AppAppearance } from './AppAppearance'
import { ToastProvider } from './toast'
import { useAppearancePreference } from './appearancePref'
import { useNativeAppearance } from './useNativeAppearance'

export function AppProviders({ children, overlays }: { children: ReactNode; overlays?: ReactNode }) {
  const systemScheme = useSystemScheme() === 'dark' ? 'dark' : 'light'
  const appearance = useAppearancePreference()
  useNativeAppearance(appearance)
  const scheme = appearance === 'system' ? systemScheme : appearance
  const activeSkin = useAppSkin()
  useEffect(() => {
    if (!activeSkin) return
    void import('~/interface/skins/loadSkinFonts').then(({ loadSkinFonts }) => loadSkinFonts())
  }, [activeSkin])
  return (
    <SkinProvider skin={activeSkin}>
      <AppAppearance scheme={scheme}>
        <ToastProvider>
          <ProvideZero>
            {/* keep the roster subscribed while the routes recover. */}
            <SessionRosterProvider>
              <AppErrorBoundary>{children}</AppErrorBoundary>
            </SessionRosterProvider>
            <ChromeDisplayBezel />
            {overlays}
            <AlertHost />
          </ProvideZero>
        </ToastProvider>
      </AppAppearance>
    </SkinProvider>
  )
}
