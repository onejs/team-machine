import { useParams } from 'one'
import { TaskScreen } from '~/interface/tm/mobile/next/BoardTasks.native'

// the /tasks/<id> spelling opens the same task screen as /task/<id>.
export default function TaskDetailRoute() {
  const { taskId } = useParams<{ taskId: string }>()
  return <TaskScreen taskId={taskId ?? ''} />
}
