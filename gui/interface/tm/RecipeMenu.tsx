import * as UI from 'one/ui'
import type { ReactNode } from 'react'
import { menuPopup } from './menuActions'
import './one-ui-menu.css'

export type RecipeMenuOption = { id: string; label: string; disabled?: boolean }
export type RecipeMenuGroup = { label: string; options: readonly RecipeMenuOption[] }
export type RecipeMenuAction = { id: string; label: string; onSelect: () => void }
// one more choice beside the recipe, such as a running chat's throttle
export type RecipeMenuSetting = {
  key: string
  label: string
  options: readonly RecipeMenuOption[]
  value?: string
  onChange: (id: string) => void
}

// a function, not a component: native menus read their items from these elements
function settingOptions({ options, value, onChange }: RecipeMenuSetting) {
  return (
    <UI.Menu.RadioGroup value={value} onValueChange={onChange}>
      {options.map((option) => (
        <UI.Menu.RadioItem key={option.id} value={option.id} disabled={option.disabled} className="tm-menu-item" closeOnClick>
          {option.label}
        </UI.Menu.RadioItem>
      ))}
    </UI.Menu.RadioGroup>
  )
}

// one setting's choices, straight from the control that shows it
export function SettingMenu({ setting, trigger, triggerLabel, testID }: {
  setting: RecipeMenuSetting
  trigger: ReactNode
  triggerLabel: string
  testID?: string
}) {
  return (
    <UI.Menu.Root>
      <UI.Menu.Trigger className="tm-menu-trigger" aria-label={triggerLabel} data-testid={testID}>
        {trigger}
      </UI.Menu.Trigger>
      {menuPopup({
        side: 'top',
        children: (
          <UI.Menu.Group>
            <UI.Menu.GroupLabel className="tm-menu-label">{setting.label}</UI.Menu.GroupLabel>
            {settingOptions(setting)}
          </UI.Menu.Group>
        ),
      })}
    </UI.Menu.Root>
  )
}

// the model, effort and speed menu behind the composer's model chip and the new
// chat's model row. the top level names each choice with its current value, and
// each opens as a submenu; a list shows only when it offers a choice.
export function RecipeMenu({
  trigger,
  triggerClassName,
  triggerLabel,
  side,
  modelGroups,
  model,
  onModel,
  efforts,
  effort,
  onEffort,
  speeds,
  speed,
  onSpeed,
  settings = [],
  actions = [],
}: {
  trigger: ReactNode
  triggerClassName: string
  triggerLabel?: string
  side?: 'top' | 'bottom'
  modelGroups: readonly RecipeMenuGroup[]
  model?: string
  onModel: (id: string) => void
  efforts: readonly RecipeMenuOption[]
  effort?: string
  onEffort: (id: string) => void
  speeds: readonly RecipeMenuOption[]
  speed?: string
  onSpeed: (id: string) => void
  settings?: readonly RecipeMenuSetting[]
  // one-shot toggles that hold no readable state, such as Claude's fast mode
  actions?: readonly RecipeMenuAction[]
}) {
  const sections: RecipeMenuSetting[] = [
    ...modelGroups
      .filter((group) => group.options.length > 0)
      .map((group) => ({ key: `model:${group.label}`, label: group.label, options: group.options, value: model, onChange: onModel })),
    ...(efforts.length > 1 ? [{ key: 'effort', label: 'Effort', options: efforts, value: effort, onChange: onEffort }] : []),
    ...(speeds.length > 1 ? [{ key: 'speed', label: 'Speed', options: speeds, value: speed, onChange: onSpeed }] : []),
    ...settings.filter((setting) => setting.options.length > 1),
  ]
  return (
    <UI.Menu.Root>
      <UI.Menu.Trigger className={triggerClassName} aria-label={triggerLabel}>
        {trigger}
      </UI.Menu.Trigger>
      {menuPopup({
        side,
        className: 'tm-recipe-menu',
        children: (
          <>
            <UI.Menu.Group>
              {sections.map((section) => {
                const current = section.options.find((option) => option.id === section.value)?.label
                return (
                  <UI.Menu.SubmenuRoot key={section.key}>
                    <UI.Menu.SubmenuTrigger className="tm-menu-item" label={section.label}>
                      {section.label}
                      {current ? <UI.Menu.ItemSubtitle className="tm-menu-subtitle">{current}</UI.Menu.ItemSubtitle> : null}
                    </UI.Menu.SubmenuTrigger>
                    <UI.Menu.Popup className="tm-menu">
                      <div className="tm-menu-scroll">
                        {settingOptions(section)}
                      </div>
                    </UI.Menu.Popup>
                  </UI.Menu.SubmenuRoot>
                )
              })}
            </UI.Menu.Group>
            {actions.length ? (
              <UI.Menu.Group>
                {actions.map((action) => (
                  <UI.Menu.Item key={action.id} className="tm-menu-item" label={action.label} onClick={action.onSelect}>
                    {action.label}
                  </UI.Menu.Item>
                ))}
              </UI.Menu.Group>
            ) : null}
          </>
        ),
      })}
    </UI.Menu.Root>
  )
}
