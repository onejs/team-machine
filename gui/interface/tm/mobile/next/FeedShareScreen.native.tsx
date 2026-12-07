import { Stack, style, useHeaderHeight, useIsFocused, useSafeAreaInsets } from 'one'
import { useEffect, useId, useMemo } from 'react'
import { PortalHost } from '~/interface/platform/overlayPortals'
import type { FeedEntry } from '~/features/tm/feed/model'
import { useFeedEntry } from '~/features/tm/feed/useFeed'
import { ShareMessage } from '../../FloatingFeedCard.native'
import { useFeedReply } from '../../feedReply'
import { PipReplyComposer } from '../../PipReplyComposer.native'
import { openFocusedChat } from './openFocusedChat'
import { useAppSkinId } from '~/interface/skins/skinPref'
import { headerKeyItems } from '../../HeaderKey.native'
import { barSkinOf } from './ShellTabBar.native'
import { column, fill } from '~/interface/layout'

const feedSharePage = style(column, fill)

// room under the last note for the reply composer floating over the bottom.
const COMPOSER_CLEARANCE = 96

const composerHostFill = { position: 'absolute', top: 0, right: 0, bottom: 0, left: 0 } as const

export function FeedShareScreen({ entryKey, active = true, onOpenChat = openFocusedChat }: { entryKey: string; active?: boolean; onOpenChat?: (id: string) => void }) {
  const entry = useFeedEntry(entryKey)
  if (!entry) return <Stack.Screen options={{ title: '' }} />
  return <FeedShare entry={entry} active={active} onOpenChat={onOpenChat} />
}

function FeedShare({ entry, active, onOpenChat }: { entry: FeedEntry; active: boolean; onOpenChat: (id: string) => void }) {
  const composerHost = `feed-composer:${useId()}`
  const focused = useIsFocused()
  const isFocused = active && focused
  const insets = useSafeAreaInsets()
  const headerHeight = useHeaderHeight()
  const { question, markRead, reply, approvalMessage } = useFeedReply(entry)
  const sessionId = entry.sessionId
  const barSkin = barSkinOf(useAppSkinId())
  const options = useMemo(() => ({
    title: entry.title,
    unstable_headerRightItems: barSkin && sessionId ? headerKeyItems(barSkin, () => [{
      type: 'button', identifier: 'feed-share-open-chat', label: 'Open Chat', onClick: () => onOpenChat(sessionId),
    }]) : undefined,
  }), [barSkin, entry.title, onOpenChat, sessionId])
  useEffect(() => {
    if (isFocused) markRead()
  }, [isFocused, markRead])
  return (
    <div {...feedSharePage} data-testid="feed-share-screen">
      <Stack.Screen options={options}>
        {sessionId && !barSkin ? (
          <Stack.Toolbar placement="right">
            <Stack.Toolbar.Button identifier="feed-share-open-chat" onClick={() => onOpenChat(sessionId)}>
              Open Chat
            </Stack.Toolbar.Button>
          </Stack.Toolbar>
        ) : null}
      </Stack.Screen>
      <ShareMessage entry={entry} topInset={headerHeight} bottomInset={2 * insets.bottom + COMPOSER_CLEARANCE} />
      <PortalHost name={composerHost} style={composerHostFill} />
      {sessionId || question ? <PipReplyComposer
        host={composerHost}
        active={isFocused}
        hidden={false}
        lift={insets.bottom}
        sideInset={12}
        frameLeftInset={0}
        frameRightInset={0}
        sessionId={sessionId}
        onSend={reply}
        onApprove={() => void reply(approvalMessage)}
      /> : null}
    </div>
  )
}
