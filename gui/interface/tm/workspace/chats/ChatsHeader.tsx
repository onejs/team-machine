import { style } from 'one'
import { Skinned } from 'one/skin'
import * as UI from 'one/ui'
import { RefreshCw } from '~/interface/icons/lucide'
import { fill, row, singleLine, textSize } from '~/interface/layout'
import { RETRO_BAR_TEXT } from '~/interface/skins/skinTokens'
import { NewChatAction } from '../../NewChatAction'
import { OwnerStatusAction } from '../../OwnerStatusAction'
import { RetroBarTitle, RetroComposeButton, retroBarButton, retroBarRow } from '../../RetroTimelineChrome'
import { useWorkspaceShell } from '../WorkspaceRoutes'

const chatsHeader = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-2)',
  padding: 'var(--c-space-4) var(--c-space-4) var(--c-space-2)',
})

const chatsTitle = style(textSize[7], fill, { fontWeight: '700' })

const liveCount = style(textSize[2], singleLine, { color: 'var(--color10)', flexShrink: 0 })

export function ChatsHeader({ live, onRefresh, top }: { live: number; onRefresh?: () => void; top?: number }) {
  const { newChat } = useWorkspaceShell()
  if (onRefresh) {
    return (
      <Skinned skin="retro.bar" {...retroBarRow} style={{ paddingTop: top }}>
        <UI.Button {...retroBarButton} skin="retro.bar.button" aria-label="Refresh timeline" onClick={onRefresh}>
          <RefreshCw size={16} color={RETRO_BAR_TEXT} />
        </UI.Button>
        <div {...fill}><RetroBarTitle>Timeline</RetroBarTitle></div>
        <RetroComposeButton onPress={newChat} />
      </Skinned>
    )
  }
  return (
    <div {...chatsHeader}>
      <span {...chatsTitle}>Chats</span>
      <OwnerStatusAction />
      <span {...liveCount}>{live} live</span>
      <NewChatAction />
    </div>
  )
}
