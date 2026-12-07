import { useIsFocused, useParams } from 'one'
import { usePipHidden } from '~/interface/tm/FloatingPip'
import { FocusedChatScreen } from '~/interface/tm/mobile/next/FocusedChat.native'

export default function NativeSessionChatRoute() {
  const { id, inspectShare } = useParams<{ id: string; inspectShare?: string }>()
  const focused = useIsFocused()
  usePipHidden(focused && inspectShare === '1')
  return id ? <FocusedChatScreen routeId={id} /> : null
}
