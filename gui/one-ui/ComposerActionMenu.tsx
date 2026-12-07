import * as UI from 'one/ui'
import type { ComponentProps } from 'react'
import { renderMenuActions, type MenuAction } from '~/interface/tm/menuActions'

// the element a trigger renders as, in place of its own box
type TriggerElement = Extract<ComponentProps<typeof UI.Menu.Trigger>['render'], { props: unknown }>

type Props = {
  actions: readonly MenuAction[]
  // a press opens it by default; long-press for a menu behind a tappable control
  trigger?: 'press' | 'long-press'
  label?: string
  testID?: string
  // the control itself becomes the trigger, with no box around it. a <button>:
  // on touch the web menu opens through the browser's popovertarget, which only buttons honor
  children: TriggerElement
}

// the composer's menus, drawn by UI.Menu on every platform
export function ComposerActionMenu({ actions, trigger = 'press', label, testID, children }: Props) {
  const Menu = trigger === 'long-press' ? UI.ContextMenu : UI.Menu
  return (
    <Menu.Root>
      <Menu.Trigger render={children} aria-label={label} data-testid={testID} />
      <Menu.Popup className="tm-menu">{renderMenuActions(actions)}</Menu.Popup>
    </Menu.Root>
  )
}

