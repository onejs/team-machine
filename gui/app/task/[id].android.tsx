import { Stack, useParams } from 'one'
import { TaskDetailScreen } from '~/interface/tm/mobile/TasksScreen'

export default function TaskRoute() {
  const { id } = useParams<{ id: string }>()
  return (
    <>
      <Stack.Screen options={{ headerShown: false }} />
      <TaskDetailScreen key={id ?? ''} taskId={id ?? ''} />
    </>
  )
}
