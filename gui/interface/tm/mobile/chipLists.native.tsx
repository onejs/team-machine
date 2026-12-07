import { One } from 'one'
import { memo, type ReactNode } from 'react'
import type { TaskAssignmentRow } from '~/features/tm/zeroSchema'
import { ComposerActionMenu } from '~/one-ui/ComposerActionMenu'
import { ChipBody } from '../footerChip'
import { countLabel, tasksChipButton, type ListChipProps, type SectionedListChipProps } from './chipListParts'
import { SessionTasksSheet } from './SessionTasksSheet.native'

// a phone's chips open on their own: a list chip as a native menu, the tasks chip as a sheet
export function ChipGroup({ children }: { children: ReactNode }) {
  return <>{children}</>
}

export const ListChip = memo(function ListChip({ testID, title, icon, noun, count, items, symbol, onSelect }: ListChipProps) {
  // UIKit orders upward-opening footer menus from the trigger up.
  const menuItems = items.slice().reverse()
  return (
    <ComposerActionMenu
      label={countLabel(count, noun)}
      testID={testID}
      actions={[
        {
          kind: 'section',
          id: 'items',
          title,
          items: menuItems.map((item) => ({
            id: item.id,
            title: item.label,
            subtitle: item.subtitle,
            icon: item.symbol ?? symbol,
            disabled: !onSelect,
            onSelect: () => onSelect?.(item.id),
          })),
        },
      ]}
    >
      <ChipBody icon={icon} label={String(count)} />
    </ComposerActionMenu>
  )
})

export const SectionedListChip = memo(function SectionedListChip({
  testID,
  label,
  icon,
  iconSize,
  inkInset,
  count,
  sections,
}: SectionedListChipProps) {
  // UIKit orders upward-opening footer menus from the trigger up.
  return (
    <ComposerActionMenu
      label={label}
      testID={testID}
      actions={sections.map((section) => ({
        kind: 'section' as const,
        id: section.id,
        title: section.title,
        items: section.items.slice().reverse().map((item) => ({
          id: item.id,
          title: item.label,
          subtitle: item.subtitle,
          icon: item.symbol ?? section.symbol,
          disabled: !section.onSelect,
          onSelect: () => section.onSelect?.(item.id),
        })),
      }))}
    >
      <ChipBody icon={icon} iconSize={iconSize} inkInset={inkInset} label={count === undefined ? undefined : String(count)} />
    </ComposerActionMenu>
  )
})

export const TasksChip = memo(function TasksChip({ tasks, sessionId }: { tasks: readonly TaskAssignmentRow[]; sessionId?: string }) {
  return (
    <SessionTasksSheet
      sessionId={sessionId}
      renderTrigger={(open) => tasksChipButton(tasks, () => {
        void One.Haptics.selection()
        open()
      })}
    />
  )
})
