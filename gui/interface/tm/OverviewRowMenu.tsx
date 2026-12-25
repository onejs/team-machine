import { style } from 'one'
import * as UI from 'one/ui'
import { column } from '~/interface/layout'
import { memo, useState, type ReactElement } from 'react'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { renderMenuActions, type MenuAction } from './menuActions'
import { multipleSelectionEnabled, selectMultipleSession } from './mobile/multiSelection'
import { sessionMenuSections } from './sessionMenuSections'

// a row's long-press menu builds its items only while open (UIKit's willShow opens
// it and updates the visible menu), so scrolling the list and live session updates
// never build a 15-item menu tree per row
const CLOSED_POPUP = (
  <UI.ContextMenu.Popup className="tm-menu">
    {renderMenuActions([{ id: 'loading', title: 'Loading…', disabled: true, onSelect: () => {} }])}
  </UI.ContextMenu.Popup>
)

const rowTrigger = style(column, { alignSelf: 'stretch' })

export const OverviewRowMenu = memo(function OverviewRowMenu({
  session,
  chatTarget = false,
  getSessionMenuActions,
  children,
}: {
  session: SessionRow
  chatTarget?: boolean
  getSessionMenuActions?: (session: SessionRow, chatTarget: boolean) => readonly MenuAction[] | undefined
  children: ReactElement
}) {
  const [open, setOpen] = useState(false)
  if (!getSessionMenuActions) return children
  const actions = open ? getSessionMenuActions(session, chatTarget) : undefined
  return (
    <UI.ContextMenu.Root onOpenChange={setOpen}>
      <UI.ContextMenu.Trigger {...rowTrigger}>{children}</UI.ContextMenu.Trigger>
      {actions?.length ? (
        <UI.ContextMenu.Popup className="tm-menu">
          {renderMenuActions(sessionMenuSections(actions, multipleSelectionEnabled()
            ? { prepend: [{ id: 'select-session', title: 'Select', onSelect: () => selectMultipleSession(session.id) }] }
            : undefined))}
        </UI.ContextMenu.Popup>
      ) : CLOSED_POPUP}
    </UI.ContextMenu.Root>
  )
})
