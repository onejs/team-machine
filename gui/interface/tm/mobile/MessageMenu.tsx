import { One, style } from 'one'
import * as UI from 'one/ui'
import type { ReactElement } from 'react'
import { column } from '~/interface/layout'
import { renderMenuActions, type MenuAction } from '../menuActions'

// a message's long-press (or right-click) menu: copy it, and for one of yours,
// rewind to it or fork the chat there, resend or delete it, or send or cancel it while queued
export function MessageMenu({
  children,
  text,
  queued = false,
  onFork,
  onResend,
  onDelete,
}: {
  children: ReactElement
  text: string
  queued?: boolean
  onFork?: (rewind: boolean) => void
  onResend?: () => void
  onDelete?: () => void
}) {
  const actions: MenuAction[] = [{
    id: 'copy',
    title: 'Copy',
    icon: 'doc.on.doc',
    onSelect: () => {
      void One.Clipboard.setString(text)
      void One.Haptics.impact('soft')
    },
  }]
  if (onFork) {
    actions.push(
      { id: 'rewind', title: 'Rewind to Here', icon: 'arrow.uturn.backward', onSelect: () => onFork(true) },
      { id: 'fork', title: 'Fork from Here', icon: 'arrow.triangle.branch', onSelect: () => onFork(false) },
    )
  }
  if (onResend) {
    actions.push({
      id: 'resend',
      title: queued ? 'Send Now' : 'Resend',
      icon: queued ? 'paperplane' : 'arrow.clockwise',
      onSelect: () => {
        void One.Haptics.selection()
        onResend()
      },
    })
  }
  if (onDelete) {
    actions.push({
      id: 'delete',
      title: queued ? 'Cancel Send' : 'Delete',
      icon: queued ? 'xmark' : 'trash',
      destructive: true,
      onSelect: () => {
        void One.Haptics.impact('soft')
        onDelete()
      },
    })
  }
  return (
    <UI.ContextMenu.Root>
      <UI.ContextMenu.Trigger {...messageTrigger}>{children}</UI.ContextMenu.Trigger>
      <UI.ContextMenu.Popup className="tm-menu">{renderMenuActions(actions)}</UI.ContextMenu.Popup>
    </UI.ContextMenu.Root>
  )
}

const messageTrigger = style(column)
