import * as One from 'one'
import { EVERYONE, openPeopleSheet } from '../../access/PeopleSheet'
import { useSystemScheme } from 'one'
import * as UI from 'one/ui'
import { memo, useState } from 'react'
import '~/theme/one-ui.css'
import { generatedThemes } from '~/theme/generatedThemes'
import { overviewRowTitleToggleLabel, toggleOverviewRowTitle, useOverviewRowTitle } from '../../overviewTitlePref'
import { sessionMenuSections } from '../../sessionMenuSections'
import type { ConnectSheetMode } from '../ConnectSheet'
import { menuPopup, renderMenuActions, type MenuAction } from '../../menuActions'
import { CONNECT_MODES } from './constants'
import { FLEET_PANELS, type FleetPanel } from './fleetMenu'

export type OverviewSendToSessionItem = {
  sessionId: string
  title: string
  subtitle?: string
}

// the overflow menu that rides in the composer's send row: a native UIMenu,
// so every row is a real menu item.
export const OverviewMoreMenu = memo(function OverviewMoreMenu({
  color,
  size,
  variant = 'overview',
  sessionActions,
  appActions = [],
  hasSendToSessions,
  loadSendToSessions,
  canSendTo,
  onSendToSession,
  onOpenConnect,
  onOpenSettings,
  onOpenHelp,
  onOpenFleet,
  onRefresh,
  reconnectMenuSubtitle,
  reconnectMenuTitle,
}: {
  color?: string
  size?: number
  variant?: 'overview' | 'chat'
  sessionActions: readonly MenuAction[]
  // the host's own destinations, ahead of the app's
  appActions?: readonly MenuAction[]
  hasSendToSessions?: boolean
  loadSendToSessions?: () => readonly OverviewSendToSessionItem[]
  canSendTo?: boolean
  onSendToSession?: (sessionId: string) => void
  // absent where no connect sheet can open; the submenu then only refreshes.
  onOpenConnect?: (mode: ConnectSheetMode) => void
  onOpenSettings?: () => void
  onOpenHelp?: () => void
  onOpenFleet?: (panel: FleetPanel) => void
  onRefresh: () => void
  reconnectMenuSubtitle: string
  reconnectMenuTitle: string
}) {
  const rowTitle = useOverviewRowTitle()
  const scheme = useSystemScheme()
  // lazy rows are read only while the menu is open
  const [open, setOpen] = useState(false)
  const isChat = variant === 'chat'
  const ink = color ?? generatedThemes[scheme].color12
  const triggerSize = { width: size ?? 38, height: size ?? 30 }
  // authored first lands nearest the finger, so the selected session's actions
  // come first and everything global to the app sits above them. each half is
  // an inline section, which is what draws the divider between them. no icons:
  // one icon indents every other title. read only while the menu is open.
  function actions(): MenuAction[] {
    // sends the draft as a message to another session; it never moves anything
    const sendTo: MenuAction[] = hasSendToSessions && loadSendToSessions
      ? [{
          kind: 'submenu',
          id: 'send-to',
          title: 'Send To',
          items: loadSendToSessions().map((target) => ({
            id: `send-to:${target.sessionId}`,
            title: target.title,
            subtitle: target.subtitle,
            disabled: !canSendTo,
            onSelect: () => onSendToSession?.(target.sessionId),
          })),
        }]
      : []
    const session = sessionMenuSections(sessionActions, { reverse: isChat, prepend: sendTo })
    if (isChat) return session
    const connect: MenuAction[] = onOpenConnect
      ? CONNECT_MODES.map((item) => ({ id: `connect:${item.mode}`, title: item.title, subtitle: item.subtitle, onSelect: () => onOpenConnect(item.mode) }))
      : []
    const app: MenuAction[] = [
      ...appActions,
      { id: 'row-title', title: overviewRowTitleToggleLabel(rowTitle), onSelect: toggleOverviewRowTitle },
      ...(onOpenSettings ? [{ id: 'settings', title: 'Settings', onSelect: onOpenSettings }] : []),
      ...(One.platform === 'ios' ? [{ id: 'people', title: 'People', onSelect: () => openPeopleSheet(EVERYONE) }] : []),
      ...(onOpenHelp ? [{ id: 'help', title: 'Help', onSelect: onOpenHelp }] : []),
      ...(onOpenFleet ? [{
        kind: 'submenu' as const,
        id: 'fleet',
        title: 'Fleet',
        items: FLEET_PANELS.map(({ id, title }) => ({ id, title, onSelect: () => onOpenFleet(id) })),
      }] : []),
      {
        kind: 'submenu',
        id: 'connection',
        title: 'Connection',
        items: [...connect, { id: 'refresh', title: reconnectMenuTitle, subtitle: reconnectMenuSubtitle, onSelect: onRefresh }],
      },
    ]
    return [...session, { kind: 'section', id: 'app', items: app }]
  }

  return (
    <UI.Menu.Root onOpenChange={setOpen}>
      <UI.Menu.Trigger aria-label="More" data-testid="overview-more" style={triggerSize}>
        <span style={{ display: 'flex', alignItems: 'center', justifyContent: 'center', ...triggerSize }}>
          <svg aria-hidden="true" width={20} height={20} viewBox="0 0 24 24" fill="none" stroke={ink} strokeWidth={2} strokeLinecap="round" strokeLinejoin="round">
            <circle cx={12} cy={12} r={1} />
            <circle cx={12} cy={5} r={1} />
            <circle cx={12} cy={19} r={1} />
          </svg>
        </span>
      </UI.Menu.Trigger>
      {menuPopup({ children: renderMenuActions(open ? actions() : LOADING) })}
    </UI.Menu.Root>
  )
})

const LOADING: readonly MenuAction[] = [{ id: 'loading', title: 'Loading…', disabled: true, onSelect: () => {} }]
