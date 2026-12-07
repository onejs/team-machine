import { FeedSidebar, FeedTab } from '~/interface/tm/ControlRoomFeed'
import { WorkspaceRouteLayout } from '~/interface/tm/workspace/WorkspaceRoutes'

const section = { id: 'feed', Sidebar: FeedSidebar, Detail: FeedTab } as const

export default function FeedLayout() {
  return <WorkspaceRouteLayout section={section} />
}
