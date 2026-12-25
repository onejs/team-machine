import { Stack, useIsFocused, useParams } from 'one'
import { showFeedPanel } from '~/interface/tm/mobile/next/feedPanelState'
import { usePipHidden } from '~/interface/tm/FloatingPip'
import { FocusedChatScreen } from '~/interface/tm/mobile/next/FocusedChat.native'

export default function NativeDuoCoverChatRoute() {
  const { id, inspectShare } = useParams<{ id: string; inspectShare?: string }>()
  const focused = useIsFocused()
  usePipHidden(focused && inspectShare === '1')
  return id ? (
    <>
      <Stack.Screen options={COVER_HEADER} />
      <FocusedChatScreen routeId={id} cover />
    </>
  ) : null
}

const COVER_HEADER = {
  unstable_headerRightItems: () => [
    { type: 'button' as const, identifier: 'chat-feed', label: 'Feed', icon: { type: 'sfSymbol' as const, name: 'newspaper' as const }, onClick: showFeedPanel },
  ],
}
