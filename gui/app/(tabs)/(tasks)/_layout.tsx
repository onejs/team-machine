import { TasksDetail, TasksNarrow, TasksSidebar } from '~/screens/tabs/TasksTab'
import { WorkspaceRouteLayout } from '~/interface/tm/workspace/WorkspaceRoutes'

const section = { id: 'tasks', Sidebar: TasksSidebar, Detail: TasksDetail, Narrow: TasksNarrow } as const

export default function TasksLayout() {
  return <WorkspaceRouteLayout section={section} />
}
