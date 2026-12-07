import { startPendingSessionLaunch } from '~/features/tm/pendingSessionLaunch'
import { useTeamMachineOverviewRowData } from '~/features/tm/store'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { LaunchSheetHost, type LaunchSheetRequest } from '~/screens/launch/LaunchSheetHost'
import { useSpawnMenuItemsForRows } from './mobile/useSpawnMenuItems'
import { stopSessionWithFeedback } from './sessionMenuActions'
import { useFloatingPip } from './FloatingPip'

// a handoff or child launches beside its source chat, in that chat's tree
export function DesktopLaunchSheetHost({
  open,
  openSeq,
  request,
  onOpen,
  onOpenChange,
}: {
  open: boolean
  openSeq: number
  request: LaunchSheetRequest
  onOpen: (sessionId: string) => void
  onOpenChange: (open: boolean) => void
}) {
  const rows = useTeamMachineOverviewRowData()
  const { spawnTargets, newChatMenuItems } = useSpawnMenuItemsForRows(rows)
  const { openCloseReason } = useFloatingPip()
  return (
    <LaunchSheetHost
      open={open}
      requestKey={openSeq}
      request={request}
      targets={spawnTargets}
      workspaces={newChatMenuItems}
      onOpenChange={onOpenChange}
      onOpenLaunched={async (row: SessionRow, launch) => onOpen(await startPendingSessionLaunch(row, launch))}
      onStopSource={(commands, sessionId, sessions) => {
        void stopSessionWithFeedback(commands, sessionId, sessions, openCloseReason)
      }}
    />
  )
}
