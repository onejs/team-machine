import { CodeDetail, CodeSidebar, CodeTab, CodeWorkspaceState } from '~/screens/tabs/CodeTab'
import { WorkspaceRouteLayout } from '~/interface/tm/workspace/WorkspaceRoutes'

const section = { id: 'code', Sidebar: CodeSidebar, Detail: CodeDetail, Narrow: CodeTab, State: CodeWorkspaceState } as const

export default function CodeLayout() {
  return <WorkspaceRouteLayout section={section} />
}
