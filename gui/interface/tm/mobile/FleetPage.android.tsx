import { Stack, style, useIsFocused, useRouter, useSafeAreaInsets } from 'one'
import { column, fill } from '~/interface/layout'
import { FleetDetail } from '~/screens/tabs/FleetTab'
import { ShellOverviewProvider } from '../useShellOverviewCards'
import { WorkspaceInsets } from '../workspace/insets'
import { navigateBack } from './navBack'

const page = style(column, fill, { backgroundColor: 'var(--color1)' })

// one machine or account on its own screen, so the phone's back button returns to the list
export function FleetPage({ scope }: { scope: string }) {
  const router = useRouter()
  const { top } = useSafeAreaInsets()
  const active = useIsFocused()
  return (
    <div {...page} style={{ paddingTop: top }}>
      <Stack.Screen options={{ headerShown: false }} />
      <WorkspaceInsets.Provider value={{ top: 0, wide: false, nativeSplit: false, active }}>
        <ShellOverviewProvider>
          <FleetDetail selection={{ id: scope, select: () => navigateBack(router) }} />
        </ShellOverviewProvider>
      </WorkspaceInsets.Provider>
    </div>
  )
}
