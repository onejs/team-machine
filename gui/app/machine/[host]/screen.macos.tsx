import { useParams } from 'one'
import { RemoteScreen } from '~/interface/tm/mobile/next/RemoteScreen.native'
import { WorkspaceRoute } from '~/macos/WorkspaceRoute'

export default function ScreenRoute() {
  const { host = '' } = useParams<{ host: string }>()
  return (
    <WorkspaceRoute title={host}>
      <RemoteScreen host={host} />
    </WorkspaceRoute>
  )
}
