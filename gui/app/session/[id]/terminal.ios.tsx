import { useParams } from 'one'
import { SessionTerminalScreen } from '~/interface/tm/mobile/next/SessionTerminalScreen.native'

export default function SessionTerminalRoute() {
  const { id } = useParams<{ id?: string }>()
  return <SessionTerminalScreen sessionId={id ?? ''} />
}
