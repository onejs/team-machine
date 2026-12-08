import { style } from 'one'
import * as UI from 'one/ui'
import type { ReactNode } from 'react'
import { IS_MACOS } from '~/features/tm/platform'
import { column } from './layout'

// a panel that drops from a toolbar button. the Mac presents it in a system popover,
// which brings its own material, arrow and edge; web and Linux draw the card here.
const panel = style(column, {
  boxSizing: 'border-box',
  maxWidth: 'calc(100vw - 24px)',
  padding: 14,
  outlineStyle: 'none',
  ...(IS_MACOS ? {} : {
    borderRadius: 12,
    backgroundColor: 'var(--tm-elevated-bg)',
    borderWidth: 0.5,
    borderStyle: 'solid',
    borderColor: 'var(--tm-elevated-border)',
    boxShadow: 'var(--tm-elevated-shadow)',
    overflow: 'visible',
  }),
})

export function PopoverPanel({ width, gap, children, 'data-testid': testId }: {
  width: number
  gap: string
  children: ReactNode
  'data-testid'?: string
}) {
  return (
    <UI.Popover.Popup {...panel} style={{ width, gap }} side="bottom" align={IS_MACOS ? 'end' : 'start'} sideOffset={6} data-testid={testId}>
      {IS_MACOS ? null : <UI.Popover.Arrow className="tm-menu-arrow" />}
      {children}
    </UI.Popover.Popup>
  )
}
