import { useParams } from 'one'
import { TaskDetailScreen } from '~/interface/tm/mobile/TasksScreen'

export default function TaskDetailRoute() {
  const { taskId } = useParams<{ taskId: string }>()
  return <TaskDetailScreen key={taskId ?? ''} taskId={taskId ?? ''} />
}
