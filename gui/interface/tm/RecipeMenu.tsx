import * as UI from 'one/ui'
import { Fragment, type ReactNode } from 'react'
import { menuPopup } from './menuActions'
import './one-ui-menu.css'

export type RecipeMenuOption = { id: string; label: string; disabled?: boolean }
export type RecipeMenuGroup = { label: string; options: readonly RecipeMenuOption[] }
export type RecipeMenuAction = { id: string; label: string; onSelect: () => void }

// the model, effort and speed menu behind the composer's model chip and the new
// chat's model row. each list shows only when it offers a choice.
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
  // one-shot toggles that hold no readable state, such as Claude's fast mode
  actions?: readonly RecipeMenuAction[]
}) {
  const sections = [
    ...modelGroups
      .filter((group) => group.options.length > 0)
      .map((group) => ({ key: `model:${group.label}`, label: group.label, options: group.options, value: model, onChange: onModel })),
    ...(efforts.length > 1 ? [{ key: 'effort', label: 'Effort', options: efforts, value: effort, onChange: onEffort }] : []),
    ...(speeds.length > 1 ? [{ key: 'speed', label: 'Speed', options: speeds, value: speed, onChange: onSpeed }] : []),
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
          <div className="tm-menu-scroll">
            {sections.map((section, index) => (
              <Fragment key={section.key}>
                {index > 0 ? <UI.Menu.Separator className="tm-menu-separator" /> : null}
                <UI.Menu.Group>
                  <UI.Menu.GroupLabel className="tm-menu-label">{section.label}</UI.Menu.GroupLabel>
                  <UI.Menu.RadioGroup value={section.value} onValueChange={section.onChange}>
                    {section.options.map((option) => (
                      <UI.Menu.RadioItem
                        key={option.id}
                        value={option.id}
                        disabled={option.disabled}
                        className="tm-menu-item"
                        closeOnClick
                      >
                        {option.label}
                      </UI.Menu.RadioItem>
                    ))}
                  </UI.Menu.RadioGroup>
                </UI.Menu.Group>
              </Fragment>
            ))}
            {actions.length ? (
              <>
                {sections.length ? <UI.Menu.Separator className="tm-menu-separator" /> : null}
                <UI.Menu.Group>
                  {actions.map((action) => (
                    <UI.Menu.Item key={action.id} className="tm-menu-item" label={action.label} onClick={action.onSelect}>
                      {action.label}
                    </UI.Menu.Item>
                  ))}
                </UI.Menu.Group>
              </>
            ) : null}
          </div>
        ),
      })}
    </UI.Menu.Root>
  )
}
