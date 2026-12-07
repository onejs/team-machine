import * as UI from 'one/ui'
import type { ReactElement } from 'react'
import { menuPopup } from './menuActions'

export type WorkspaceMenuItem = {
  id: string
  title: string
  subtitle?: string
  subtitleWarning?: boolean
  disabled?: boolean
}

export function WorkspaceMenu({
  items,
  title,
  onSelect,
  children,
  showSingle,
}: {
  items: WorkspaceMenuItem[]
  title?: string
  onSelect: (id: string) => void
  children: ReactElement
  showSingle?: boolean
}) {
  if (!items.length || (items.length === 1 && !showSingle)) return children
  return (
    <UI.Menu.Root>
      <UI.Menu.Trigger className="tm-menu-trigger">{children}</UI.Menu.Trigger>
      {menuPopup({ children: (
        <UI.Menu.Group className="tm-menu-scroll">
          {title ? <UI.Menu.GroupLabel className="tm-menu-label">{title}</UI.Menu.GroupLabel> : null}
          {items.map((item) => (
            <UI.Menu.Item
              key={item.id}
              className="tm-menu-item"
              label={item.title}
              disabled={item.disabled}
              onClick={() => onSelect(item.id)}
            >
              <span>{item.title}</span>
              {item.subtitle ? (
                <UI.Menu.ItemSubtitle
                  className="tm-menu-subtitle"
                  style={item.subtitleWarning ? { color: 'var(--orange11)' } : undefined}
                >
                  {item.subtitle}
                </UI.Menu.ItemSubtitle>
              ) : null}
            </UI.Menu.Item>
          ))}
        </UI.Menu.Group>
      ) })}
    </UI.Menu.Root>
  )
}
