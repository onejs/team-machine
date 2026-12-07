import { One, style, useIsFocused } from 'one'
import { iOS } from 'one/ios'
import { memo, useState, type ReactElement } from 'react'
import { column } from '~/interface/layout'
import { Sheet } from '~/interface/Sheet'
import { TasksTab } from '~/screens/tabs/TasksTab'
import { openMobileChat } from './openMobileChat'
import { BoardTasks } from './next/BoardTasks.native'

const Swift = iOS
const androidSheetContent = style(column, { height: '50vh' })

// chat surfaces without the board present the same Tasks view in a native sheet.
export const SessionTasksSheet = memo(function SessionTasksSheet({
  sessionId,
  renderTrigger,
}: {
  sessionId?: string
  renderTrigger: (open: () => void) => ReactElement
}) {
  const isFocused = useIsFocused()
  const [open, onOpenChange] = useState(false)
  const trigger = renderTrigger(() => onOpenChange(true))
  if (One.platform === 'android') {
    return (
      <>
        {trigger}
        <Sheet open={open && isFocused} onOpenChange={onOpenChange} contentPadding={false}>
          {open && (
            <div {...androidSheetContent}>
              <TasksTab
                wide={false}
                sessionId={sessionId}
                onOpenSession={(id) => {
                  onOpenChange(false)
                  void openMobileChat(id)
                }}
              />
            </div>
          )}
        </Sheet>
      </>
    )
  }
  return (
    <>
      {trigger}
      <Swift.Sheet
        isPresented={open && isFocused}
        onIsPresentedChange={onOpenChange}
        presentationDetents={['medium', 'large']}
        presentationDragIndicator="visible"
      >
        {open ? <BoardTasks sessionId={sessionId} /> : null}
      </Swift.Sheet>
    </>
  )
})
