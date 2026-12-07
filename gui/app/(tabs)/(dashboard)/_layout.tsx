import { DashboardDetail, DashboardSidebar } from '~/screens/tabs/DashboardTab'
import { WorkspaceRouteLayout } from '~/interface/tm/workspace/WorkspaceRoutes'

const section = { id: 'dashboard', Sidebar: DashboardSidebar, Detail: DashboardDetail } as const

export default function DashboardLayout() {
  return <WorkspaceRouteLayout section={section} />
}
