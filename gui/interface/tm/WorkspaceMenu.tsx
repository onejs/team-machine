import * as UI from 'one/ui'
import type { ReactElement } from 'react'
import { menuPopup } from './menuActions'

export type WorkspaceMenuItem = {
  id: string
  title: string
  subtitle?: string
  subtitleWarning?: boolean
  checked?: boolean
  disabled?: boolean
}

export function WorkspaceMenu({
  items,
  title,
  triggerLabel,
  onSelect,
  children,
  showSingle,
  fixed,
}: {
  items: WorkspaceMenuItem[]
  title?: string
  triggerLabel?: string
  onSelect: (id: string) => void
  children: ReactElement
  showSingle?: boolean
  // keeps its width in a row that scrolls
  fixed?: boolean
}) {
  if (!items.length || (items.length === 1 && !showSingle)) return children
  return (
    <UI.Menu.Root>
      <UI.Menu.Trigger className="tm-menu-trigger" aria-label={triggerLabel} style={fixed ? { flexShrink: 0 } : undefined}>{children}</UI.Menu.Trigger>
      {menuPopup({ children: (
        <UI.Menu.Group className="tm-menu-scroll">
          {title ? <UI.Menu.GroupLabel className="tm-menu-label">{title}</UI.Menu.GroupLabel> : null}
          {items.map((item) => (
            <UI.Menu.Item
              key={item.id}
              className="tm-menu-item"
              label={item.title}
              disabled={item.disabled}
              aria-checked={item.checked}
              onClick={() => onSelect(item.id)}
            >
              {item.checked ? <UI.Menu.ItemIcon className="tm-menu-icon" ios={{ name: 'checkmark' }} /> : null}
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
