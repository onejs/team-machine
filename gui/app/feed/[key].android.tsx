import { useParams } from 'one'
import { FeedShareScreen } from '~/interface/tm/mobile/next/FeedShareScreen.native'

export default function FeedAgentRoute() {
  const { key } = useParams<{ key: string }>()
  return <FeedShareScreen entryKey={key ?? ''} />
}
