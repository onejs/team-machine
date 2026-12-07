import { router, style } from 'one'
import * as UI from 'one/ui'
import { Android } from 'one/android'
import { useCallback } from 'react'
import { spawnIntentForSession } from '~/features/tm/spawnModel'
import { useTeamMachineCommands, useTeamMachineMachineRows, useTeamMachineSessionsReader } from '~/features/tm/store'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { Ellipsis } from '~/interface/icons/lucide'
import { column } from '~/interface/layout'
import { IS_ANDROID } from '~/features/tm/platform'
import { useLaunchSheet } from './DesktopLaunchSheet'
import { useFloatingPip } from './FloatingPip'
import { menuPopup, renderMenuActions, type MenuAction } from './menuActions'
import { sessionMenuActions } from './sessionMenuActions'
import { sessionMenuSections } from './sessionMenuSections'
import { useLatestRef } from './useStableCallback'
import { chatHref } from './workspace/chats/chatUrl'
import './one-ui-menu.css'

// material's overflow button
const androidTrigger = style(column, { width: 48, height: 48, borderRadius: 24, alignItems: 'center', justifyContent: 'center', backgroundColor: { default: 'transparent', active: 'var(--color4)' } })

const ANDROID_ICON = { width: 24, height: 24 }

const trigger = style(column, {
  width: 28,
  height: 28,
  borderRadius: 14,
  alignItems: 'center',
  justifyContent: 'center',
  userSelect: 'none',
  backgroundColor: { default: 'transparent', hover: 'var(--color3)', active: 'var(--color4)' },
})

export function SessionMenu({ session, side }: {
  session: SessionRow
  side?: 'top' | 'bottom'
}) {
  const actions = useSessionMenuActions(session)
  return (
    <UI.Menu.Root>
      <UI.Menu.Trigger className="tm-menu-trigger" aria-label="Chat settings" data-testid="session-menu">
        {IS_ANDROID ? (
          <div {...androidTrigger}>
            <Android.Icon name="more_vert" size={24} style={ANDROID_ICON} />
          </div>
        ) : (
          <div {...trigger}>
            <Ellipsis size={16} color="color10" />
          </div>
        )}
      </UI.Menu.Trigger>
      {menuPopup({ side, children: renderMenuActions(sessionMenuSections(actions, { reverse: side === 'top' })) })}
    </UI.Menu.Root>
  )
}

// lazy builder shared by the chat header menu and desktop sidebar right-click menu;
// reads live machines and catalog through refs so sidebar rows keep a stable prop.
export function useSessionMenuActionsBuilder(): (session: SessionRow) => MenuAction[] {
  const commands = useTeamMachineCommands()
  const readSessions = useTeamMachineSessionsReader()
  const machinesRef = useLatestRef(useTeamMachineMachineRows())
  const { openCloseReason } = useFloatingPip()
  const openLaunchSheet = useLaunchSheet()
  return useCallback((session: SessionRow) => {
    const sessionId = session.id
    return sessionMenuActions({
      session,
      commands,
      openCloseReason,
      relaunchAvailable: !!spawnIntentForSession(session),
      getSessions: readSessions,
      getMachines: () => machinesRef.current,
      handoffSheet: openLaunchSheet && {
        onReplacement: () => openLaunchSheet({ mode: 'handoff', sourceSessionId: sessionId, handoffMode: 'replace' }),
        onAdditional: () => openLaunchSheet({ mode: 'handoff', sourceSessionId: sessionId, handoffMode: 'additional' }),
      },
      addChildAction: openLaunchSheet && {
        id: 'add-child-session',
        title: 'New Child Session',
        onSelect: () => openLaunchSheet({ mode: 'child', sourceSessionId: sessionId }),
      },
      onAfterRestart: (id) => void router.push(chatHref(id)),
    })
  }, [commands, machinesRef, openCloseReason, openLaunchSheet, readSessions])
}

// the chat's menu on web and the Mac, built by the same builder as the iPhone's
export function useSessionMenuActions(session: SessionRow): MenuAction[]
export function useSessionMenuActions(session: SessionRow | undefined): MenuAction[]
export function useSessionMenuActions(session: SessionRow | undefined): MenuAction[] {
  const build = useSessionMenuActionsBuilder()
  return session ? build(session) : []
}
