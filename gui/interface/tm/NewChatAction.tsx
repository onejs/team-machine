import * as UI from 'one/ui'
import { Plus } from '~/interface/icons/lucide'
import { commandShortcut } from './desktopCommands'
import { SessionMetaHint } from './SessionMetaHint'
import { useWorkspaceShell } from './workspace/WorkspaceRoutes'
import { sidebarHeaderButton } from './workspace/sidebarBandStyle'

export function NewChatAction() {
  const { newChat } = useWorkspaceShell()
  return (
    <SessionMetaHint hint={`New chat  ${commandShortcut('chat.new')}`}>
      <UI.Button {...sidebarHeaderButton} data-testid="new-chat" aria-label="New chat" onClick={newChat}>
        <Plus size={17} color="color11" />
      </UI.Button>
    </SessionMetaHint>
  )
}
