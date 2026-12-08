import { type SFSymbolName } from 'one'
import * as UI from 'one/ui'
import type { ComponentProps, ReactNode } from 'react'
import './one-ui-menu.css'

// the app's one menu model. UI.Menu and UI.ContextMenu draw it on every
// platform: UIKit's menu on iOS, the system menu on Android, a popup on the web
export type MenuAction =
  | {
      kind?: 'action'
      id: string
      title: string
      subtitle?: string
      // the item's SF Symbol where the menu is native
      icon?: SFSymbolName
      disabled?: boolean
      checked?: boolean
      destructive?: boolean
      onSelect: () => void
    }
  | {
      kind: 'separator'
      id: string
    }
  | {
      // a titled group inline in its parent menu
      kind: 'section'
      id: string
      title?: string
      items: readonly MenuAction[]
    }
  | {
      kind: 'submenu'
      id: string
      title: string
      subtitle?: string
      icon?: SFSymbolName
      disabled?: boolean
      items: readonly MenuAction[]
      // content read only while the menu is open instead of on every build:
      // every native renderer shows a placeholder until its menu opens.
      loadItems?: () => readonly MenuAction[]
    }

// a dropdown's popup, pointing at the control it opened from. a function, not a
// component: native menus find their popup among the root's children by type,
// and draw no arrow
export function menuPopup({ className, children, ...props }: ComponentProps<typeof UI.Menu.Popup>) {
  return (
    <UI.Menu.Popup className={`tm-menu ${className ?? ''}`} sideOffset={6} {...props}>
      <UI.Menu.Arrow className="tm-menu-arrow" />
      {children}
    </UI.Menu.Popup>
  )
}

// a menu's lazy submenus filled in, at any depth. call it only while the menu is open.
export function loadMenuActions(actions: readonly MenuAction[]): MenuAction[] {
  return actions.map((action) => {
    if (action.kind === 'section') return { ...action, items: loadMenuActions(action.items) }
    if (action.kind !== 'submenu') return action
    return { ...action, items: loadMenuActions(action.loadItems ? action.loadItems() : action.items), loadItems: undefined }
  })
}

// native menus read their items from the elements written under the popup, so
// these stay render functions rather than component boundaries. UIKit has no
// disabled submenu, so a disabled submenu disables its leaves.
export function renderMenuActions(actions: readonly MenuAction[], disabled = false): ReactNode {
  return actions.map((action) => renderMenuAction(action, disabled))
}

function renderMenuAction(action: MenuAction, ancestorDisabled: boolean): ReactNode {
  if (action.kind === 'separator') {
    return <UI.Menu.Separator key={action.id} className="tm-menu-separator" />
  }
  if (action.kind === 'section') {
    return (
      <UI.Menu.Group key={action.id}>
        {action.title ? <UI.Menu.GroupLabel className="tm-menu-label">{action.title}</UI.Menu.GroupLabel> : null}
        {renderMenuActions(action.items, ancestorDisabled)}
      </UI.Menu.Group>
    )
  }
  if (action.kind === 'submenu') {
    const disabled = ancestorDisabled || !!action.disabled
    return (
      <UI.Menu.SubmenuRoot key={action.id}>
        <UI.Menu.SubmenuTrigger className="tm-menu-item" label={action.title} disabled={disabled}>
          {action.icon ? <UI.Menu.ItemIcon className="tm-menu-icon" ios={{ name: action.icon }} /> : null}
          {action.title}
          {action.subtitle ? <UI.Menu.ItemSubtitle className="tm-menu-subtitle">{action.subtitle}</UI.Menu.ItemSubtitle> : null}
        </UI.Menu.SubmenuTrigger>
        <UI.Menu.Popup className="tm-menu">{renderMenuActions(action.items, disabled)}</UI.Menu.Popup>
      </UI.Menu.SubmenuRoot>
    )
  }
  const icon = action.checked ? 'checkmark' : action.icon
  const disabled = ancestorDisabled || !!action.disabled
  return (
    <UI.Menu.Item
      key={action.id}
      className={action.destructive ? 'tm-menu-item tm-menu-item-destructive' : 'tm-menu-item'}
      label={action.title}
      disabled={disabled}
      destructive={action.destructive}
      aria-checked={action.checked}
      onClick={disabled ? undefined : action.onSelect}
    >
      {icon ? <UI.Menu.ItemIcon className="tm-menu-icon" ios={{ name: icon }} /> : null}
      {action.title}
      {action.subtitle ? <UI.Menu.ItemSubtitle>{action.subtitle}</UI.Menu.ItemSubtitle> : null}
    </UI.Menu.Item>
  )
}
