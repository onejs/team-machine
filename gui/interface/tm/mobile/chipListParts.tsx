import { style } from 'one'
import * as UI from 'one/ui'
import type { ComponentProps, ReactNode } from 'react'
import type { TaskAssignmentRow } from '~/features/tm/zeroSchema'
import { ListChecks } from '~/interface/icons/lucide'
import { column } from '~/interface/layout'
import { CHIP_GLYPH, ChipBody } from '../footerChip'

export type SFSymbolName = NonNullable<ComponentProps<typeof UI.Menu.ItemIcon>['ios']>['name']

export type ChipListItem = { id: string; label: string; subtitle?: string; symbol?: SFSymbolName }

export type ChipSection = {
  id: string
  title: string
  items: readonly ChipListItem[]
  symbol?: SFSymbolName
  onSelect?: (id: string) => void
}

// one kind of thing the chat has, as its icon and count; a tap lists them, and
// a list without onSelect only shows them
export type ListChipProps = {
  testID: string
  title: string
  icon: ReactNode
  noun: readonly [string, string]
  count: number
  items: readonly ChipListItem[]
  symbol?: SFSymbolName
  onSelect?: (id: string) => void
}

export type SectionedListChipProps = {
  testID: string
  label: string
  icon: ReactNode
  iconSize?: number
  inkInset?: number
  count?: number
  sections: readonly ChipSection[]
}

export function countLabel(count: number, noun: readonly [string, string]) {
  return `${count} ${count === 1 ? noun[0] : noun[1]}`
}

export const chipButton = style(column, { padding: 0, borderWidth: 0, backgroundColor: 'transparent' })

// a render function, not a component: a popover trigger renders as this element.
function TasksGlyph() {
  return <ListChecks {...CHIP_GLYPH} />
}

// a <button>, since the web popover opens through popovertarget, which only buttons honor
export function tasksChipButton(tasks: readonly TaskAssignmentRow[], onPress?: () => void) {
  return (
    <button
      {...chipButton}
      type="button"
      data-testid="in-chat-tasks-button"
      aria-label={tasks.length ? `View ${countLabel(tasks.length, ['task', 'tasks'])} for this session` : 'Tasks for this session'}
      aria-description="Shows this chat's open tasks"
      // a popover trigger brings its own press handler, which an undefined onClick would replace
      {...(onPress ? { onClick: onPress } : null)}
    >
      <ChipBody
        icon={<TasksGlyph />}
        label={tasks.length ? String(tasks.length) : undefined}
      />
    </button>
  )
}
