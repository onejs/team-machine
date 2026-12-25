import { Stack, useIsFocused, useParams } from 'one'
import { useKeyboardOpen } from '~/interface/tm/mobile/keyboardControl'
import { showFeedPanel } from '~/interface/tm/mobile/next/feedPanelState'
import { usePipHidden } from '~/interface/tm/FloatingPip'
import { FocusedChatScreen } from '~/interface/tm/mobile/next/FocusedChat.native'

export default function NativeDuoCoverChatRoute() {
  const { id, inspectShare } = useParams<{ id: string; inspectShare?: string }>()
  const focused = useIsFocused()
  const typing = useKeyboardOpen() && focused
  usePipHidden(focused && inspectShare === '1')
  return id ? (
    <>
      <Stack.Screen options={typing ? TYPING_HEADER : COVER_HEADER} />
      <FocusedChatScreen routeId={id} cover />
    </>
  ) : null
}

const COVER_HEADER = {
  headerBackVisible: true,
  unstable_headerRightItems: () => [
    { type: 'button' as const, identifier: 'chat-feed', label: 'Feed', icon: { type: 'sfSymbol' as const, name: 'newspaper' as const }, onClick: showFeedPanel },
  ],
}

// over the keyboard the composer runs under the side column and grows up into its buttons
const TYPING_HEADER = { headerBackVisible: false, unstable_headerRightItems: () => [] }
