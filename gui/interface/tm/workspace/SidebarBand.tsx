import { style } from 'one'
import * as UI from 'one/ui'
import { useTeamMachineConnection } from '~/features/tm/store'
import { Search, Settings } from '~/interface/icons/lucide'
import { setChatSearchOpen, useChatSearchOpen } from '../chatSearch'
import { column, fill, row } from '~/interface/layout'
import { SidebarHelpAction } from './SidebarHelpAction'
import { SessionMetaHint } from '../SessionMetaHint'
import { MobileBrandLogo } from '../mobile/MobileHeaderTitleContent'
import { sidebarHeaderButton } from './sidebarBandStyle'
import { NewChatAction } from '../NewChatAction'
import { OwnerStatusAction } from '../OwnerStatusAction'
import { SavedAction } from '../SavedAction'
import { useWorkspaceWindow } from '~/interface/tm/useWorkspaceWindow'

const webSidebarBand = style(row, {
  flexShrink: 0,
  height: 44,
  alignItems: 'center',
  gap: 8,
  paddingLeft: 14,
  paddingRight: 12,
})

const dragFill = style(fill, { appRegion: 'drag' })

const wordmarkWrap = style(row, {
  position: 'relative',
  alignItems: 'center',
  flexShrink: 0,
  marginRight: 4,
})

const connectionDot = style(column, {
  position: 'absolute',
  top: -2,
  right: -3,
  width: 6,
  height: 6,
  borderRadius: 3,
  flexShrink: 0,
})

// the web sidebar's own header; the Mac's controls are native toolbar items
export function SidebarBand({ search = false }: { search?: boolean }) {
  const searchOpen = useChatSearchOpen()
  const { connection } = useTeamMachineConnection()
  const live = connection.status === 'live'
  const openWindow = useWorkspaceWindow()
  return (
    <div {...webSidebarBand}>
      <div {...wordmarkWrap}>
        <MobileBrandLogo height={22} />
        {!live && connection.error ? (
          <SessionMetaHint hint={`Disconnected: ${connection.error}`}>
            <div
              {...connectionDot}
              style={{ backgroundColor: 'var(--red10)' }}
              aria-label="Disconnected"
            />
          </SessionMetaHint>
        ) : null}
      </div>
      <OwnerStatusAction />
      <SavedAction />
      {search ? (
        <UI.Button
          {...sidebarHeaderButton}
          data-testid="sidebar-search"
          aria-label="Search chats"
          aria-pressed={searchOpen}
          onClick={() => setChatSearchOpen(!searchOpen)}
        >
          <Search size={16} color="color11" />
        </UI.Button>
      ) : null}
      <div {...dragFill} />
      <NewChatAction />
      <SidebarHelpAction />
      <UI.Button
        {...sidebarHeaderButton}
        data-testid="sidebar-settings"
        aria-label="Settings"
        onClick={() => openWindow({ kind: 'settings' })}
      >
        <Settings size={16} color="color11" />
      </UI.Button>
    </div>
  )
}
