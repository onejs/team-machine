import { style } from 'one'
import * as UI from 'one/ui'
import { createContext, lazy, memo, Suspense, use, useRef, useState, type ReactNode } from 'react'
import { IS_MACOS } from '~/features/tm/platform'
import type { TaskAssignmentRow } from '~/features/tm/zeroSchema'
import { column } from '~/interface/layout'
import { ChipBody } from '../footerChip'
import { chipButton, countLabel, tasksChipButton, type ChipListItem, type ChipSection, type ListChipProps, type SectionedListChipProps } from './chipListParts'
import { openMobileChat } from './openMobileChat'
import '../one-ui-menu.css'

// the Tasks view loads with its first popover: it reaches the workspace sections, which
// load the chat pane these chips sit in
const TasksTab = lazy(() => import('~/screens/tabs/TasksTab').then((module) => ({ default: module.TasksTab })))

type ChipPayload =
  | { kind: 'tasks'; sessionId?: string }
  | { kind: 'list'; title: string; items: readonly ChipListItem[]; onSelect?: (id: string) => void }
  | { kind: 'sections'; label: string; sections: readonly ChipSection[] }

type ChipHandle = ReturnType<typeof UI.Popover.createHandle<ChipPayload>>

const ChipGroupContext = createContext<ChipHandle | null>(null)

// a sheet at phone width fills it
const tasksBody = style(column, { width: { default: 380, compact: '100%' }, height: { default: 460, compact: '70vh' } })
const listBody = style(column, { minWidth: 220, maxWidth: 360, maxHeight: 420, overflowY: 'auto' })
// the Mac presents an NSPopover, which draws its own surface, arrow and shadow, and
// shows one chip's content at a time, so it takes neither the web surface nor its glide
const popupClass = IS_MACOS ? undefined : 'tm-menu tm-chip-popover'
const viewportClass = IS_MACOS ? undefined : 'tm-chip-viewport'

// web and the Mac: the chips share one popover, so with one open, the pointer
// moving to another chip carries the popover over to it
export function ChipGroup({ children }: { children: ReactNode }) {
  const [handle] = useState(() => UI.Popover.createHandle<ChipPayload>())
  // appkit assigns the first trigger's payload while the popover is closed.
  const [contentMounted, setContentMounted] = useState(!IS_MACOS)
  const actions = useRef<{ close: () => void }>(null)
  return (
    <ChipGroupContext value={handle}>
      {children}
      <UI.Popover.Root
        handle={handle}
        presentation="adaptive"
        actionsRef={actions}
        onOpenChange={contentMounted ? undefined : setContentMounted}
      >
        {({ payload }) => (
          <UI.Popover.Popup className={popupClass} side="top" sideOffset={6}>
            <UI.Popover.Arrow className="tm-menu-arrow" />
            <UI.Popover.Viewport className={viewportClass}>
              {contentMounted && payload ? <ChipContent payload={payload} close={() => actions.current?.close()} /> : null}
            </UI.Popover.Viewport>
          </UI.Popover.Popup>
        )}
      </UI.Popover.Root>
    </ChipGroupContext>
  )
}

function ChipContent({ payload, close }: { payload: ChipPayload; close: () => void }) {
  if (payload.kind === 'tasks') {
    return (
      <div {...tasksBody}>
        <Suspense fallback={null}>
          <TasksTab
            wide={false}
            sessionId={payload.sessionId}
            onOpenSession={(id) => {
              close()
              void openMobileChat(id)
            }}
          />
        </Suspense>
      </div>
    )
  }
  if (payload.kind === 'sections') {
    return (
      <div {...listBody} role="group" aria-label={payload.label}>
        {payload.sections.map((section) => (
          <div key={section.id}>
            <div className="tm-menu-label">{section.title}</div>
            {section.items.map((item) => (
              <button
                key={item.id}
                type="button"
                className="tm-menu-item tm-chip-row"
                disabled={!section.onSelect}
                data-disabled={section.onSelect ? undefined : ''}
                onClick={section.onSelect && (() => {
                  close()
                  section.onSelect!(item.id)
                })}
              >
                <span>{item.label}</span>
                {item.subtitle ? <span className="tm-menu-subtitle">{item.subtitle}</span> : null}
              </button>
            ))}
          </div>
        ))}
      </div>
    )
  }
  const { title, items, onSelect } = payload
  return (
    <div {...listBody} role="group" aria-label={title}>
      <div className="tm-menu-label">{title}</div>
      {items.map((item) => (
        <button
          key={item.id}
          type="button"
          className="tm-menu-item tm-chip-row"
          disabled={!onSelect}
          data-disabled={onSelect ? undefined : ''}
          onClick={onSelect && (() => {
            close()
            onSelect(item.id)
          })}
        >
          <span>{item.label}</span>
          {item.subtitle ? <span className="tm-menu-subtitle">{item.subtitle}</span> : null}
        </button>
      ))}
    </div>
  )
}

export const ListChip = memo(function ListChip({ testID, title, icon, noun, count, items, onSelect }: ListChipProps) {
  const handle = use(ChipGroupContext)
  if (!handle) throw new Error('ListChip must be inside a ChipGroup')
  return (
    <UI.Popover.Trigger
      handle={handle}
      payload={{ kind: 'list', title, items, onSelect }}
      render={(
        <button {...chipButton} type="button" data-testid={testID} aria-label={countLabel(count, noun)}>
          <ChipBody icon={icon} label={String(count)} />
        </button>
      )}
    />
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
  const handle = use(ChipGroupContext)
  if (!handle) throw new Error('SectionedListChip must be inside a ChipGroup')
  return (
    <UI.Popover.Trigger
      handle={handle}
      payload={{ kind: 'sections', label, sections }}
      render={(
        <button {...chipButton} type="button" data-testid={testID} aria-label={label}>
          <ChipBody icon={icon} iconSize={iconSize} inkInset={inkInset} label={count === undefined ? undefined : String(count)} />
        </button>
      )}
    />
  )
})

export const TasksChip = memo(function TasksChip({ tasks, sessionId }: { tasks: readonly TaskAssignmentRow[]; sessionId?: string }) {
  const handle = use(ChipGroupContext)
  if (!handle) throw new Error('TasksChip must be inside a ChipGroup')
  return <UI.Popover.Trigger handle={handle} payload={{ kind: 'tasks', sessionId }} render={tasksChipButton(tasks)} />
})
