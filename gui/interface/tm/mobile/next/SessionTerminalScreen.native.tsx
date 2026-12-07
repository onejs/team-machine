import { Stack, style } from 'one'
import { useSafeAreaInsets } from 'one'
import { useSession } from '~/features/session/useSession'
import { isLive } from '~/features/tm/sessionView'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import { TerminalScreen } from '../TerminalScreen'
import { getTerminalTheme } from '../terminalTheme'
import { useShadowScheme } from '../../style'
import { sessionDisplayTitle } from '../../workspaceModel'
import { column, fill } from '~/interface/layout'

const terminalPage = style(column, fill)

// agent-opened shells use a pushed screen so the edge swipe returns to chat.
export function SessionTerminalScreen({ sessionId }: { sessionId: string }) {
  const connection = useTeamMachineConnectionValue()
  const { session } = useSession(sessionId)
  const insets = useSafeAreaInsets()
  // the terminal's own ground runs under the bar and the home indicator.
  const ground = getTerminalTheme(useShadowScheme()).bg
  return (
    <div {...terminalPage} data-testid="session-terminal-screen" style={{ backgroundColor: ground }}>
      <Stack.Screen
        options={{
          headerShown: true,
          headerBackButtonDisplayMode: 'minimal',
          title: session ? sessionDisplayTitle(session) : 'Terminal',
        }}
      />
      <div {...terminalPage} style={{ marginBottom: insets.bottom }}>
        <TerminalScreen
          sessionId={sessionId}
          machineId={session?.machine_id}
          baseUrl={connection.url}
          token={connection.token}
          connected={connection.status === 'live'}
          active
          canInput={connection.status === 'live' && !!session && isLive(session)}
          showFloatingBar
        />
      </div>
    </div>
  )
}
