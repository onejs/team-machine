import { useSession } from '~/features/session/useSession'
import { isLive } from '~/features/tm/sessionView'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import { TerminalScreen } from '../../mobile/TerminalScreen'

export function TerminalPane({
  sessionId = '',
  windowMaterial = false,
  topInset = 0,
  bottomInset = 0,
}: {
  sessionId?: string
  windowMaterial?: boolean
  topInset?: number
  bottomInset?: number
}) {
  const { session } = useSession(sessionId)
  const connection = useTeamMachineConnectionValue()
  return (
    <TerminalScreen
      sessionId={sessionId}
      machineId={session?.machine_id}
      baseUrl={connection.url}
      token={connection.token}
      connected={connection.status === 'live'}
      canInput={connection.status === 'live' && !!session && isLive(session)}
      contentTopInset={topInset}
      contentBottomInset={bottomInset}
      nativeKeyboardAvoidance={false}
      windowMaterial={windowMaterial}
      focusToken={1}
      active
    />
  )
}
