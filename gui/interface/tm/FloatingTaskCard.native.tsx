import { memo, useCallback } from 'react'
import { style } from 'one'
import { useTask } from '~/features/tasks/useTasks'
import { column, fill, textSize } from '~/interface/layout'
import { FloatingPipCard } from './FloatingPipCard.native'
import type { FloatingPipStackProps } from './floatingPipStack'
import { TaskDetailView } from './mobile/next/BoardTasks.native'

const taskState = style(column, fill, { alignItems: 'center', justifyContent: 'center' })
const taskStateLabel = style(textSize[3], { color: 'var(--color10)' })

export const FloatingTaskCard = memo(function FloatingTaskCard({
  taskId,
  cardId,
  onOpenTask,
  ...stack
}: {
  taskId: string
  cardId: string
  onOpenTask: (taskId: string, parentCardId: string) => void
} & FloatingPipStackProps) {
  const { task, result } = useTask(taskId)
  const openRelated = useCallback((id: string) => onOpenTask(id, cardId), [cardId, onOpenTask])
  return (
    <FloatingPipCard
      closeLabel="Close task"
      archiveLabel="Close task"
      instanceKey={cardId}
      compactTitle={task?.title ?? 'Task'}
      {...stack}
      copyText={taskId}
    >
      {({ minimize }) => task ? (
        <TaskDetailView task={task} onOpenTask={openRelated} onLeaveCard={minimize} />
      ) : (
        <div {...taskState}>
          <span {...taskStateLabel}>{result?.type === 'complete' ? 'Task unavailable' : 'Loading task…'}</span>
        </div>
      )}
    </FloatingPipCard>
  )
})
