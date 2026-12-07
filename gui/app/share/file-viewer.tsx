import { ShareFileViewer } from '~/interface/tm/ShareFileViewer'
import { useShareFileViewerRoute } from '~/interface/tm/useShareFileViewerRoute'

export default function ShareFileViewerRoute() {
  const { item, viewUrl, initialContent, onBack } = useShareFileViewerRoute()
  if (!item) return null
  return <ShareFileViewer {...{ item, viewUrl, initialContent, onBack }} />
}
