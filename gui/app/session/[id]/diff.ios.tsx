import { useParams } from 'one'
import { SessionDiffScreen } from '~/interface/tm/mobile/SessionDiffScreen.native'

export default function SessionDiffRoute() {
  const { id } = useParams<{ id?: string }>()
  return <SessionDiffScreen sessionId={id ?? ''} />
}
