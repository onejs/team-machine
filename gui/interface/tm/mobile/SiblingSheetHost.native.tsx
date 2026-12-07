import { forwardRef, useImperativeHandle, useState } from 'react'
import { startPendingSessionLaunch, type PendingCheckout, type RunPendingLaunch } from '~/features/tm/pendingSessionLaunch'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { requestComposerFocus } from '../composerFocus'
import type { WorkspaceMenuItem } from '../WorkspaceMenu'
import { dismissMobileKeyboard } from '~/interface/tm/mobile/keyboardControl'
import { stopSessionWithFeedback } from '../sessionMenuActions'
import { useFloatingPip } from '../FloatingPip'
import { openFocusedChat } from './next/openFocusedChat'
import type { HandoffMode, SiblingSheetMode, SpawnTarget } from './overview/constants'
import { LaunchSheetHost, type LaunchSheetRequest } from '~/screens/launch/LaunchSheetHost'
export { useSpawnMenuItems } from './useSpawnMenuItems'

export type SiblingSheetHandle = {
  // a target seeds the sheet's destination (the board's create row opens the
  // sheet already set to that project); no target keeps the source's own tree.
  open: (mode: SiblingSheetMode, prompt: string, sourceSessionId?: string, handoffMode?: HandoffMode, target?: SpawnTarget) => void
}

// a launched sibling/chat/child from a focused chat: the pending row covers the
// launch while the new chat pushes over the current one, the way the overview
// selects its pending row.
export async function openLaunchedChat(row: SessionRow, launch: RunPendingLaunch, _retry: LaunchSheetRequest, checkout?: PendingCheckout) {
  const placeholderId = await startPendingSessionLaunch(row, launch, checkout)
  openFocusedChat(placeholderId)
  requestComposerFocus(placeholderId)
}

type SiblingSheetProps = {
  defaultSourceSessionId?: string
  menuItems: WorkspaceMenuItem[]
  targets: SpawnTarget[]
  onOpenLaunched: typeof openLaunchedChat
}

export const SiblingSheetHost = forwardRef<SiblingSheetHandle, SiblingSheetProps>(function SiblingSheetHost({
  defaultSourceSessionId,
  menuItems,
  targets,
  onOpenLaunched,
}, ref) {
  const { openCloseReason } = useFloatingPip()
  const [request, setRequest] = useState<LaunchSheetRequest>()
  const [open, setOpen] = useState(false)
  useImperativeHandle(ref, () => ({
    open: (mode, prompt, sourceSessionId, handoffMode = 'replace', target) => {
      dismissMobileKeyboard()
      setRequest({
        mode,
        prompt,
        sourceSessionId: sourceSessionId ?? defaultSourceSessionId,
        handoffMode,
        target,
        checkout: mode === 'new-chat',
      })
      setOpen(true)
    },
  }), [defaultSourceSessionId])
  return request ? (
    <LaunchSheetHost
      open={open}
      requestKey={request}
      request={request}
      workspaces={menuItems}
      targets={targets}
      onOpenChange={setOpen}
      onOpenLaunched={onOpenLaunched}
      onStopSource={(commands, sessionId, rows) => {
        void stopSessionWithFeedback(commands, sessionId, rows, openCloseReason)
      }}
    />
  ) : null
})
