import { useGlobalSearchParams, useParams } from 'one'
import { DraftEditorScreen } from '~/interface/tm/mobile/DraftEditorScreen.native'

export default function DraftEditorRoute() {
  const { id } = useParams<{ id?: string }>()
  // the composer this draft hands back to; absent for the overview's new-chat
  // composer, which is keyed by the empty session id.
  const { session } = useGlobalSearchParams<{ session?: string | string[] }>()
  const sessionId = Array.isArray(session) ? (session[0] ?? '') : (session ?? '')
  return <DraftEditorScreen draftId={id ?? ''} sessionId={sessionId} />
}
