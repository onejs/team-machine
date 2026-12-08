import { installConsoleDiagnostics } from '~/features/tm/diagnostics'
import { installPerfProbe } from '~/features/tm/perfProbe'
import { AppProviders } from '~/interface/platform/AppProviders'
import { DesktopAppRoutes } from '~/interface/platform/DesktopAppRoutes'

installConsoleDiagnostics()
installPerfProbe()

export default function Layout() {
  return (
    <AppProviders>
      <DesktopAppRoutes />
    </AppProviders>
  )
}
