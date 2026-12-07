import { useIsFocused, useParams } from 'one'
import { usePipHidden } from '~/interface/tm/FloatingPip'
import { TaskScreen } from '~/interface/tm/mobile/next/BoardTasks.native'

export default function TaskRoute() {
  const { id, inspectShare } = useParams<{ id: string; inspectShare?: string }>()
  const isFocused = useIsFocused()
  usePipHidden(isFocused && inspectShare === '1')
  return <TaskScreen taskId={id ?? ''} />
}
